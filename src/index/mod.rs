//! 本工具的索引库：会话元数据、可搜索正文、导入状态与回收区索引(方案第 7 节)。

pub mod search;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, params};
use serde::Serialize;

use crate::model::{Agent, Block, ContentLevel, Message, Role, SessionMeta, SessionStub};

/// 会话状态：原始数据存在。
pub const STATUS_ACTIVE: &str = "active";
/// 会话状态：原始数据已消失，只保留索引中的正文。
pub const STATUS_MISSING: &str = "missing";
/// 会话状态：已移入回收区。
pub const STATUS_TRASHED: &str = "trashed";

/// 按编号执行的迁移；只增不改，已发布的迁移不再修改。
const MIGRATIONS: &[&str] = &[MIGRATION_1, MIGRATION_2, MIGRATION_3];

/// 记录每个会话按哪一版解析规则写入(见 `PARSE_VERSION`)；已有会话为 0，同步时会被重新解析。
/// 不改指纹：回收区移入前要用指纹确认原始会话没有变化。
const MIGRATION_2: &str = "ALTER TABLE sessions ADD COLUMN parse_version INTEGER NOT NULL DEFAULT 0;";

/// 用户在本工具中给会话起的别名；只存在本工具索引里，同步写入会话时不覆盖。
const MIGRATION_3: &str = "ALTER TABLE sessions ADD COLUMN alias TEXT;";

/// 适配器解析规则的版本。识别规则改变时加一：同步会重新解析版本更低、原始会话仍能扫描到的会话
/// (包括之后从回收区还原的会话)；原始会话已不存在的会话无法重新解析，保持原样。
/// 1：以用户身份写入的机器内容(压缩摘要、命令输出、skill 展开等)改记为系统消息。
/// 2：失败的工具调用保留 `state.error` 中的错误正文(OpenCode、zcode)。
pub const PARSE_VERSION: i64 = 2;

const MIGRATION_1: &str = r#"
CREATE TABLE sessions (
  id                 INTEGER PRIMARY KEY,
  agent              TEXT NOT NULL,
  native_id          TEXT NOT NULL,
  title              TEXT NOT NULL,
  first_prompt       TEXT NOT NULL,
  cwd                TEXT,
  git_branch         TEXT,
  model              TEXT,
  created_at         INTEGER,
  updated_at         INTEGER,
  message_count      INTEGER NOT NULL,
  user_message_count INTEGER NOT NULL,
  is_subagent        INTEGER NOT NULL DEFAULT 0,
  parent_native_id   TEXT,
  archived           INTEGER NOT NULL DEFAULT 0,
  content_level      TEXT NOT NULL DEFAULT 'full',
  source_path        TEXT,
  location           TEXT NOT NULL DEFAULT '',
  fingerprint        TEXT NOT NULL,
  status             TEXT NOT NULL DEFAULT 'active',
  indexed_at         INTEGER NOT NULL,
  UNIQUE (agent, native_id)
);
CREATE INDEX sessions_updated ON sessions(updated_at DESC);

CREATE TABLE messages (
  id         INTEGER PRIMARY KEY,
  session_id INTEGER NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
  seq        INTEGER NOT NULL,
  role       TEXT NOT NULL,
  ts         INTEGER,
  text       TEXT NOT NULL
);
CREATE INDEX messages_session ON messages(session_id, seq);

CREATE VIRTUAL TABLE messages_fts USING fts5(
  text, content='messages', content_rowid='id', tokenize='trigram case_sensitive 0');
CREATE VIRTUAL TABLE sessions_fts USING fts5(
  title, first_prompt, content='sessions', content_rowid='id', tokenize='trigram case_sensitive 0');

CREATE TRIGGER messages_ai AFTER INSERT ON messages BEGIN
  INSERT INTO messages_fts(rowid, text) VALUES (new.id, new.text);
END;
CREATE TRIGGER messages_ad AFTER DELETE ON messages BEGIN
  INSERT INTO messages_fts(messages_fts, rowid, text) VALUES ('delete', old.id, old.text);
END;
CREATE TRIGGER messages_au AFTER UPDATE ON messages BEGIN
  INSERT INTO messages_fts(messages_fts, rowid, text) VALUES ('delete', old.id, old.text);
  INSERT INTO messages_fts(rowid, text) VALUES (new.id, new.text);
END;
CREATE TRIGGER sessions_ai AFTER INSERT ON sessions BEGIN
  INSERT INTO sessions_fts(rowid, title, first_prompt) VALUES (new.id, new.title, new.first_prompt);
END;
CREATE TRIGGER sessions_ad AFTER DELETE ON sessions BEGIN
  INSERT INTO sessions_fts(sessions_fts, rowid, title, first_prompt)
    VALUES ('delete', old.id, old.title, old.first_prompt);
END;
CREATE TRIGGER sessions_au AFTER UPDATE OF title, first_prompt ON sessions BEGIN
  INSERT INTO sessions_fts(sessions_fts, rowid, title, first_prompt)
    VALUES ('delete', old.id, old.title, old.first_prompt);
  INSERT INTO sessions_fts(rowid, title, first_prompt) VALUES (new.id, new.title, new.first_prompt);
END;

CREATE TABLE agents (
  agent         TEXT PRIMARY KEY,
  imported      INTEGER NOT NULL DEFAULT 0,
  last_sync_at  INTEGER,
  last_error    TEXT
);

CREATE TABLE trash_entries (
  id          TEXT PRIMARY KEY,
  agent       TEXT NOT NULL,
  native_id   TEXT NOT NULL,
  title       TEXT NOT NULL,
  cwd         TEXT,
  state       TEXT NOT NULL,
  trashed_at  INTEGER NOT NULL
);
"#;

/// 一次写入的会话：元数据、指纹与完整信息列表。
#[derive(Debug, Clone)]
pub struct SessionRecord {
    pub meta: SessionMeta,
    pub fingerprint: String,
    /// 扫描得到的定位路径，详情页据此直接读取原始数据。
    pub location: PathBuf,
    pub messages: Vec<Message>,
}

/// 索引中某个 agent 的导入与同步状态。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AgentState {
    pub agent: Agent,
    pub imported: bool,
    pub last_sync_at: Option<i64>,
    pub last_error: Option<String>,
    pub session_count: u64,
}

/// `trash_entries` 中的一行。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TrashEntryRow {
    pub id: String,
    pub agent: Agent,
    pub native_id: String,
    pub title: String,
    pub cwd: Option<String>,
    pub state: String,
    pub trashed_at: i64,
}

/// 索引中的单个会话。
#[derive(Debug, Clone, PartialEq)]
pub struct IndexedSession {
    pub meta: SessionMeta,
    pub status: String,
    pub fingerprint: String,
    pub location: PathBuf,
    /// 本工具中的别名；`meta` 仍是 agent 的原始信息。
    pub alias: Option<String>,
}

impl IndexedSession {
    /// 用索引中保存的定位信息还原扫描结果，供适配器直接 `load`。
    pub fn stub(&self) -> SessionStub {
        SessionStub { native_id: self.meta.native_id.clone(), fingerprint: self.fingerprint.clone(), location: self.location.clone() }
    }
}

/// 索引库连接。
pub struct Index {
    conn: Connection,
}

/// 当前毫秒级 Unix 时间。
pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

impl Index {
    /// 以读写方式打开索引库(不存在则创建)，开启 WAL 并执行未执行过的迁移。
    pub fn open(path: &Path) -> Result<Index> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).with_context(|| crate::t!("创建数据目录失败：{}", "Failed to create data directory: {}", parent.display()))?;
        }
        let conn = Connection::open(path).with_context(|| crate::t!("打开索引库失败：{}", "Failed to open index database: {}", path.display()))?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON; PRAGMA busy_timeout=5000;")?;
        let mut index = Index { conn };
        index.migrate()?;
        Ok(index)
    }

    /// 以只读方式打开索引库，供接口线程查询。
    pub fn open_readonly(path: &Path) -> Result<Index> {
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
            .with_context(|| crate::t!("打开索引库失败：{}", "Failed to open index database: {}", path.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        Ok(Index { conn })
    }

    /// 执行尚未执行的迁移；`meta` 表记录版本，先于所有迁移创建。
    fn migrate(&mut self) -> Result<()> {
        self.conn.execute_batch("CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);")?;
        let current = self.schema_version()?;
        let tx = self.conn.transaction()?;
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(current as usize) {
            tx.execute_batch(sql).with_context(|| crate::t!("执行索引库迁移 {} 失败", "Index database migration {} failed", i + 1))?;
            tx.execute(
                "INSERT INTO meta(key, value) VALUES ('schema_version', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                [(i + 1).to_string()],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// 当前 schema 版本。
    pub fn schema_version(&self) -> Result<u32> {
        let v: Option<String> = self
            .conn
            .query_row("SELECT value FROM meta WHERE key = 'schema_version'", [], |r| r.get(0))
            .optional()?;
        Ok(v.map(|s| s.parse().unwrap_or(0)).unwrap_or(0))
    }

    /// 在一个事务中写入一批会话：按 `(agent, native_id)` 插入或更新，整体替换正文；
    /// 状态置为 active，已在回收区的保持 trashed。只写入有正文的信息，正文不截断。
    pub fn upsert_sessions(&mut self, batch: &[SessionRecord]) -> Result<()> {
        let tx = self.conn.transaction()?;
        let now = now_ms();
        for rec in batch {
            let m = &rec.meta;
            let id: i64 = tx.query_row(
                "INSERT INTO sessions (agent, native_id, title, first_prompt, cwd, git_branch, model,
                    created_at, updated_at, message_count, user_message_count, is_subagent,
                    parent_native_id, archived, content_level, source_path, fingerprint, status, indexed_at, location, parse_version)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,'active',?18,?19,?20)
                 ON CONFLICT(agent, native_id) DO UPDATE SET
                    title = excluded.title, first_prompt = excluded.first_prompt, cwd = excluded.cwd,
                    git_branch = excluded.git_branch, model = excluded.model,
                    created_at = excluded.created_at, updated_at = excluded.updated_at,
                    message_count = excluded.message_count, user_message_count = excluded.user_message_count,
                    is_subagent = excluded.is_subagent, parent_native_id = excluded.parent_native_id,
                    archived = excluded.archived, content_level = excluded.content_level,
                    source_path = excluded.source_path, fingerprint = excluded.fingerprint,
                    status = CASE WHEN sessions.status = 'trashed' THEN 'trashed' ELSE 'active' END,
                    indexed_at = excluded.indexed_at, location = excluded.location,
                    parse_version = excluded.parse_version
                 RETURNING id",
                params![
                    m.agent.as_str(),
                    m.native_id,
                    m.title,
                    m.first_prompt,
                    m.cwd,
                    m.git_branch,
                    m.model,
                    m.created_at,
                    m.updated_at,
                    m.message_count,
                    m.user_message_count,
                    m.is_subagent,
                    m.parent_native_id,
                    m.archived,
                    m.content_level.as_str(),
                    m.source_path,
                    rec.fingerprint,
                    now,
                    rec.location.to_string_lossy(),
                    PARSE_VERSION,
                ],
                |r| r.get(0),
            )?;
            tx.execute("DELETE FROM messages WHERE session_id = ?1", [id])?;
            let mut insert = tx.prepare_cached("INSERT INTO messages (session_id, seq, role, ts, text) VALUES (?1,?2,?3,?4,?5)")?;
            for (seq, msg) in rec.messages.iter().enumerate() {
                let text = msg.text();
                if text.trim().is_empty() {
                    continue;
                }
                insert.execute(params![id, seq as i64, msg.role.as_str(), msg.ts, text])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// 某个 agent 已索引会话的 `native_id -> (指纹, 状态, 解析版本)`。
    pub fn fingerprints(&self, agent: Agent) -> Result<HashMap<String, (String, String, i64)>> {
        let mut stmt = self.conn.prepare("SELECT native_id, fingerprint, status, parse_version FROM sessions WHERE agent = ?1")?;
        let rows = stmt.query_map([agent.as_str()], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?, r.get(3)?))))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// 把不在 `keep` 中、状态为 active 的会话标记为 missing，返回标记数量。
    pub fn mark_missing(&mut self, agent: Agent, keep: &HashSet<String>) -> Result<usize> {
        let tx = self.conn.transaction()?;
        let ids: Vec<String> = {
            let mut stmt = tx.prepare("SELECT native_id FROM sessions WHERE agent = ?1 AND status = 'active'")?;
            let rows = stmt.query_map([agent.as_str()], |r| r.get::<_, String>(0))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut n = 0;
        for id in ids.iter().filter(|id| !keep.contains(*id)) {
            n += tx.execute(
                "UPDATE sessions SET status = 'missing' WHERE agent = ?1 AND native_id = ?2",
                params![agent.as_str(), id],
            )?;
        }
        tx.commit()?;
        Ok(n)
    }

    /// 直接设置会话状态。
    pub fn set_status(&mut self, agent: Agent, native_id: &str, status: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE sessions SET status = ?3 WHERE agent = ?1 AND native_id = ?2",
            params![agent.as_str(), native_id, status],
        )?;
        Ok(())
    }

    /// 设置或删除(`None`)会话别名，返回是否找到该会话。只改本工具索引，不碰 agent 数据。
    pub fn set_alias(&mut self, agent: Agent, native_id: &str, alias: Option<&str>) -> Result<bool> {
        let n = self.conn.execute(
            "UPDATE sessions SET alias = ?3 WHERE agent = ?1 AND native_id = ?2",
            params![agent.as_str(), native_id, alias],
        )?;
        Ok(n > 0)
    }

    /// 删除会话及其正文。
    pub fn delete_session(&mut self, agent: Agent, native_id: &str) -> Result<()> {
        let tx = self.conn.transaction()?;
        // 显式先删正文，确保 FTS 删除触发器逐行执行。
        tx.execute(
            "DELETE FROM messages WHERE session_id IN (SELECT id FROM sessions WHERE agent = ?1 AND native_id = ?2)",
            params![agent.as_str(), native_id],
        )?;
        tx.execute("DELETE FROM sessions WHERE agent = ?1 AND native_id = ?2", params![agent.as_str(), native_id])?;
        tx.commit()?;
        Ok(())
    }

    /// 读取单个会话。
    pub fn get_session(&self, agent: Agent, native_id: &str) -> Result<Option<IndexedSession>> {
        let sql = format!("SELECT {SESSION_COLUMNS} FROM sessions WHERE agent = ?1 AND native_id = ?2");
        Ok(self
            .conn
            .query_row(&sql, params![agent.as_str(), native_id], indexed_session_from_row)
            .optional()?)
    }

    /// 索引中保存的正文(只含 Text 块)，供原始数据缺失时展示与导出。
    pub fn indexed_messages(&self, agent: Agent, native_id: &str) -> Result<Vec<Message>> {
        let mut stmt = self.conn.prepare(
            "SELECT m.role, m.ts, m.text FROM messages m JOIN sessions s ON s.id = m.session_id
             WHERE s.agent = ?1 AND s.native_id = ?2 ORDER BY m.seq",
        )?;
        let rows = stmt.query_map(params![agent.as_str(), native_id], |r| {
            Ok(Message {
                role: Role::from_db(&r.get::<_, String>(0)?),
                ts: r.get(1)?,
                blocks: vec![Block::Text { text: r.get(2)? }],
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// 标记某个 agent 是否已导入。
    pub fn set_imported(&mut self, agent: Agent, imported: bool) -> Result<()> {
        self.conn.execute(
            "INSERT INTO agents(agent, imported) VALUES (?1, ?2)
             ON CONFLICT(agent) DO UPDATE SET imported = excluded.imported",
            params![agent.as_str(), imported],
        )?;
        Ok(())
    }

    /// 已导入的 agent。
    pub fn imported_agents(&self) -> Result<Vec<Agent>> {
        let mut stmt = self.conn.prepare("SELECT agent FROM agents WHERE imported = 1")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out: Vec<Agent> = rows.filter_map(|r| r.ok()?.parse().ok()).collect();
        out.sort();
        Ok(out)
    }

    /// 记录一次同步的完成时间与错误(无错误时清空)。
    pub fn record_sync(&mut self, agent: Agent, error: Option<&str>) -> Result<()> {
        self.conn.execute(
            "INSERT INTO agents(agent, imported, last_sync_at, last_error) VALUES (?1, 0, ?2, ?3)
             ON CONFLICT(agent) DO UPDATE SET last_sync_at = excluded.last_sync_at, last_error = excluded.last_error",
            params![agent.as_str(), now_ms(), error],
        )?;
        Ok(())
    }

    /// 各家 agent 的导入与同步状态。
    pub fn agent_states(&self) -> Result<Vec<AgentState>> {
        let mut out = Vec::new();
        for agent in Agent::ALL {
            let row: Option<(bool, Option<i64>, Option<String>)> = self
                .conn
                .query_row(
                    "SELECT imported, last_sync_at, last_error FROM agents WHERE agent = ?1",
                    [agent.as_str()],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let session_count: i64 = self.conn.query_row(
                "SELECT count(*) FROM sessions WHERE agent = ?1 AND status != 'trashed'",
                [agent.as_str()],
                |r| r.get(0),
            )?;
            let session_count = session_count as u64;
            let (imported, last_sync_at, last_error) = row.unwrap_or((false, None, None));
            out.push(AgentState { agent, imported, last_sync_at, last_error, session_count });
        }
        Ok(out)
    }

    /// 写入或更新回收区条目索引。
    pub fn upsert_trash_entry(&mut self, row: &TrashEntryRow) -> Result<()> {
        self.conn.execute(
            "INSERT INTO trash_entries (id, agent, native_id, title, cwd, state, trashed_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7)
             ON CONFLICT(id) DO UPDATE SET state = excluded.state, title = excluded.title, cwd = excluded.cwd",
            params![row.id, row.agent.as_str(), row.native_id, row.title, row.cwd, row.state, row.trashed_at],
        )?;
        Ok(())
    }

    /// 删除回收区条目索引。
    pub fn remove_trash_entry(&mut self, id: &str) -> Result<()> {
        self.conn.execute("DELETE FROM trash_entries WHERE id = ?1", [id])?;
        Ok(())
    }

    /// 全部回收区条目，按移入时间倒序。
    pub fn trash_entries(&self) -> Result<Vec<TrashEntryRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, agent, native_id, title, cwd, state, trashed_at FROM trash_entries ORDER BY trashed_at DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(TrashEntryRow {
                id: r.get(0)?,
                agent: parse_agent(r, 1)?,
                native_id: r.get(2)?,
                title: r.get(3)?,
                cwd: r.get(4)?,
                state: r.get(5)?,
                trashed_at: r.get(6)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// 在一个事务中写入回收区条目并设置会话状态。
    pub fn apply_trash_entry(&mut self, row: &TrashEntryRow, status: &str) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO trash_entries (id, agent, native_id, title, cwd, state, trashed_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7)
             ON CONFLICT(id) DO UPDATE SET state = excluded.state, title = excluded.title, cwd = excluded.cwd",
            params![row.id, row.agent.as_str(), row.native_id, row.title, row.cwd, row.state, row.trashed_at],
        )?;
        tx.execute(
            "UPDATE sessions SET status = ?3 WHERE agent = ?1 AND native_id = ?2",
            params![row.agent.as_str(), row.native_id, status],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// 在一个事务中删除回收区条目，并把会话状态设为 `status`；`status` 为 None 时连同正文删除会话。
    pub fn clear_trash_entry(&mut self, id: &str, agent: Agent, native_id: &str, status: Option<&str>) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM trash_entries WHERE id = ?1", [id])?;
        match status {
            Some(status) => {
                tx.execute(
                    "UPDATE sessions SET status = ?3 WHERE agent = ?1 AND native_id = ?2",
                    params![agent.as_str(), native_id, status],
                )?;
            }
            None => {
                tx.execute(
                    "DELETE FROM messages WHERE session_id IN (SELECT id FROM sessions WHERE agent = ?1 AND native_id = ?2)",
                    params![agent.as_str(), native_id],
                )?;
                tx.execute("DELETE FROM sessions WHERE agent = ?1 AND native_id = ?2", params![agent.as_str(), native_id])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// 按外部内容表重建两个 FTS 表。
    pub fn rebuild_fts(&mut self) -> Result<()> {
        self.conn.execute_batch(
            "INSERT INTO messages_fts(messages_fts) VALUES ('rebuild');
             INSERT INTO sessions_fts(sessions_fts) VALUES ('rebuild');",
        )?;
        Ok(())
    }

    /// 供搜索模块使用的底层连接。
    pub(crate) fn conn(&self) -> &Connection {
        &self.conn
    }
}

/// `sessions` 表中构造 `IndexedSession` 所需的列，顺序与 `indexed_session_from_row` 对应。
pub(crate) const SESSION_COLUMNS: &str = "agent, native_id, title, first_prompt, cwd, git_branch, model, created_at, \
    updated_at, message_count, user_message_count, is_subagent, parent_native_id, archived, content_level, \
    source_path, status, fingerprint, location, alias";

fn parse_agent(row: &Row<'_>, idx: usize) -> rusqlite::Result<Agent> {
    let s: String = row.get(idx)?;
    s.parse()
        .map_err(|_| rusqlite::Error::FromSqlConversionFailure(idx, rusqlite::types::Type::Text, crate::t!("未知 agent：{}", "Unknown agent: {}", s).into()))
}

/// 按 `SESSION_COLUMNS` 的列顺序还原会话。
pub(crate) fn indexed_session_from_row(r: &Row<'_>) -> rusqlite::Result<IndexedSession> {
    let content_level: String = r.get(14)?;
    Ok(IndexedSession {
        meta: SessionMeta {
            agent: parse_agent(r, 0)?,
            native_id: r.get(1)?,
            title: r.get(2)?,
            first_prompt: r.get(3)?,
            cwd: r.get(4)?,
            git_branch: r.get(5)?,
            model: r.get(6)?,
            created_at: r.get(7)?,
            updated_at: r.get(8)?,
            message_count: r.get(9)?,
            user_message_count: r.get(10)?,
            is_subagent: r.get(11)?,
            parent_native_id: r.get(12)?,
            archived: r.get(13)?,
            content_level: if content_level == "preview" { ContentLevel::Preview } else { ContentLevel::Full },
            source_path: r.get(15)?,
        },
        status: r.get(16)?,
        fingerprint: r.get(17)?,
        location: PathBuf::from(r.get::<_, String>(18)?),
        alias: r.get(19)?,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// 构造测试用会话：正文为 `texts`，第一条为用户提问。
    pub fn record(agent: Agent, id: &str, title: &str, texts: &[&str]) -> SessionRecord {
        let mut meta = SessionMeta::new(agent, id);
        meta.title = title.to_string();
        meta.first_prompt = texts.first().map(|s| s.to_string()).unwrap_or_default();
        meta.cwd = Some("/work/demo".into());
        meta.updated_at = Some(1_700_000_000_000);
        meta.message_count = texts.len() as u32;
        meta.user_message_count = 1;
        let messages = texts
            .iter()
            .enumerate()
            .map(|(i, t)| Message {
                role: if i == 0 { Role::User } else { Role::Assistant },
                ts: Some(1_700_000_000_000 + i as i64),
                blocks: vec![Block::Text { text: t.to_string() }],
            })
            .collect();
        SessionRecord { meta, fingerprint: format!("fp-{id}"), location: PathBuf::from(format!("/loc/{id}")), messages }
    }

    pub fn temp_index() -> (tempfile::TempDir, Index) {
        let dir = tempfile::tempdir().unwrap();
        let index = Index::open(&dir.path().join("index.db")).unwrap();
        (dir, index)
    }

    fn fts_hits(index: &Index, term: &str) -> i64 {
        index
            .conn
            .query_row("SELECT count(*) FROM messages_fts WHERE messages_fts MATCH ?1", [term], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn open_creates_schema_and_version() {
        let (_dir, index) = temp_index();
        assert_eq!(index.schema_version().unwrap(), 3);
        assert!(index.imported_agents().unwrap().is_empty());
        assert_eq!(index.agent_states().unwrap().len(), Agent::ALL.len());
    }

    #[test]
    fn reopen_runs_no_migration_twice() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("index.db");
        let mut index = Index::open(&path).unwrap();
        index.upsert_sessions(&[record(Agent::Claude, "a", "标题", &["你好世界"])]).unwrap();
        drop(index);
        let index = Index::open(&path).unwrap();
        assert_eq!(index.schema_version().unwrap(), 3);
        assert!(index.get_session(Agent::Claude, "a").unwrap().is_some());
        // 迁移 2 只在升级时清空一次指纹，之后重新打开不再清空。
        assert_eq!(index.fingerprints(Agent::Claude).unwrap()["a"].0, "fp-a");
    }

    #[test]
    fn migration_2_adds_parse_version_keeping_fingerprints() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("index.db");
        let mut index = Index::open(&path).unwrap();
        let recs = [record(Agent::Claude, "a", "t", &["x"]), record(Agent::Claude, "m", "t", &["x"]), record(Agent::Claude, "t", "t", &["x"])];
        index.upsert_sessions(&recs).unwrap();
        index.set_status(Agent::Claude, "m", STATUS_MISSING).unwrap();
        index.set_status(Agent::Claude, "t", STATUS_TRASHED).unwrap();
        // 退回迁移 2 之前的库：去掉迁移 2、3 加的列，版本记为 1。
        index
            .conn
            .execute_batch(
                "ALTER TABLE sessions DROP COLUMN alias; ALTER TABLE sessions DROP COLUMN parse_version;
                 UPDATE meta SET value = '1' WHERE key = 'schema_version';",
            )
            .unwrap();
        drop(index);
        let mut index = Index::open(&path).unwrap();
        assert_eq!(index.schema_version().unwrap(), 3);
        // 指纹保持不变(回收区确认要用)，旧会话的解析版本为 0，同步时据此重新解析。
        let known = index.fingerprints(Agent::Claude).unwrap();
        assert_eq!(known["a"], ("fp-a".to_string(), STATUS_ACTIVE.to_string(), 0));
        assert_eq!(known["m"], ("fp-m".to_string(), STATUS_MISSING.to_string(), 0));
        assert_eq!(known["t"], ("fp-t".to_string(), STATUS_TRASHED.to_string(), 0));
        index.upsert_sessions(&[record(Agent::Claude, "a", "t", &["x"])]).unwrap();
        assert_eq!(index.fingerprints(Agent::Claude).unwrap()["a"].2, PARSE_VERSION);
    }

    #[test]
    fn alias_survives_upsert() {
        let (_dir, mut index) = temp_index();
        index.upsert_sessions(&[record(Agent::Claude, "a", "周报", &["正文"])]).unwrap();
        assert!(index.set_alias(Agent::Claude, "a", Some("回复老板：周报")).unwrap());
        assert_eq!(index.get_session(Agent::Claude, "a").unwrap().unwrap().alias.as_deref(), Some("回复老板：周报"));
        // 同步重新写入会话时不覆盖别名。
        index.upsert_sessions(&[record(Agent::Claude, "a", "新标题", &["新正文"])]).unwrap();
        assert_eq!(index.get_session(Agent::Claude, "a").unwrap().unwrap().alias.as_deref(), Some("回复老板：周报"));
        assert!(index.set_alias(Agent::Claude, "a", None).unwrap());
        assert_eq!(index.get_session(Agent::Claude, "a").unwrap().unwrap().alias, None);
    }

    #[test]
    fn set_alias_unknown_session_returns_false() {
        let (_dir, mut index) = temp_index();
        assert!(!index.set_alias(Agent::Claude, "nope", Some("x")).unwrap());
    }

    #[test]
    fn upsert_replaces_messages() {
        let (_dir, mut index) = temp_index();
        index.upsert_sessions(&[record(Agent::Claude, "a", "旧标题", &["第一版正文内容"])]).unwrap();
        index.upsert_sessions(&[record(Agent::Claude, "a", "新标题", &["第二版正文内容", "回答"])]).unwrap();
        let s = index.get_session(Agent::Claude, "a").unwrap().unwrap();
        assert_eq!(s.meta.title, "新标题");
        assert_eq!(index.indexed_messages(Agent::Claude, "a").unwrap().len(), 2);
        assert_eq!(fts_hits(&index, "\"第一版\""), 0);
        assert_eq!(fts_hits(&index, "\"第二版\""), 1);
    }

    #[test]
    fn upsert_keeps_trashed_status() {
        let (_dir, mut index) = temp_index();
        index.upsert_sessions(&[record(Agent::Grok, "g", "t", &["正文"])]).unwrap();
        index.set_status(Agent::Grok, "g", STATUS_TRASHED).unwrap();
        index.upsert_sessions(&[record(Agent::Grok, "g", "t", &["正文"])]).unwrap();
        assert_eq!(index.get_session(Agent::Grok, "g").unwrap().unwrap().status, STATUS_TRASHED);
        index.set_status(Agent::Grok, "g", STATUS_MISSING).unwrap();
        index.upsert_sessions(&[record(Agent::Grok, "g", "t", &["正文"])]).unwrap();
        assert_eq!(index.get_session(Agent::Grok, "g").unwrap().unwrap().status, STATUS_ACTIVE);
    }

    #[test]
    fn mark_missing_only_active() {
        let (_dir, mut index) = temp_index();
        index
            .upsert_sessions(&[
                record(Agent::Codex, "keep", "t", &["a"]),
                record(Agent::Codex, "gone", "t", &["b"]),
                record(Agent::Codex, "trashed", "t", &["c"]),
                record(Agent::Claude, "other", "t", &["d"]),
            ])
            .unwrap();
        index.set_status(Agent::Codex, "trashed", STATUS_TRASHED).unwrap();
        let keep: HashSet<String> = ["keep".to_string()].into();
        assert_eq!(index.mark_missing(Agent::Codex, &keep).unwrap(), 1);
        let fps = index.fingerprints(Agent::Codex).unwrap();
        assert_eq!(fps["gone"].1, STATUS_MISSING);
        assert_eq!(fps["trashed"].1, STATUS_TRASHED);
        assert_eq!(fps["keep"], ("fp-keep".to_string(), STATUS_ACTIVE.to_string(), PARSE_VERSION));
        assert_eq!(index.get_session(Agent::Claude, "other").unwrap().unwrap().status, STATUS_ACTIVE);
    }

    #[test]
    fn missing_session_text_survives_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("index.db");
        let long_text = "长".repeat(100_000);
        {
            let mut index = Index::open(&path).unwrap();
            index.upsert_sessions(&[record(Agent::Gemini, "m", "t", &[long_text.as_str()])]).unwrap();
            index.mark_missing(Agent::Gemini, &HashSet::new()).unwrap();
        }
        let index = Index::open(&path).unwrap();
        let msgs = index.indexed_messages(Agent::Gemini, "m").unwrap();
        assert_eq!(msgs[0].text().chars().count(), 100_000);
        assert_eq!(index.get_session(Agent::Gemini, "m").unwrap().unwrap().status, STATUS_MISSING);
    }

    #[test]
    fn fts_rebuild_keeps_search_results() {
        let (_dir, mut index) = temp_index();
        index.upsert_sessions(&[record(Agent::Claude, "a", "t", &["重建全文索引"])]).unwrap();
        index.rebuild_fts().unwrap();
        assert_eq!(fts_hits(&index, "\"全文索引\""), 1);
    }

    #[test]
    fn delete_session_removes_text() {
        let (_dir, mut index) = temp_index();
        index.upsert_sessions(&[record(Agent::Claude, "a", "t", &["待删除的正文"])]).unwrap();
        index.delete_session(Agent::Claude, "a").unwrap();
        assert!(index.get_session(Agent::Claude, "a").unwrap().is_none());
        assert_eq!(fts_hits(&index, "\"待删除\""), 0);
    }

    #[test]
    fn agent_state_and_trash_rows() {
        let (_dir, mut index) = temp_index();
        index.set_imported(Agent::Grok, true).unwrap();
        index.record_sync(Agent::Grok, Some("读取失败")).unwrap();
        index.upsert_sessions(&[record(Agent::Grok, "g", "t", &["x"])]).unwrap();
        assert_eq!(index.imported_agents().unwrap(), vec![Agent::Grok]);
        let st = index.agent_states().unwrap().into_iter().find(|s| s.agent == Agent::Grok).unwrap();
        assert_eq!(st.last_error.as_deref(), Some("读取失败"));
        assert_eq!(st.session_count, 1);
        index.record_sync(Agent::Grok, None).unwrap();
        let st = index.agent_states().unwrap().into_iter().find(|s| s.agent == Agent::Grok).unwrap();
        assert!(st.last_error.is_none() && st.last_sync_at.is_some());

        let row = TrashEntryRow {
            id: "e1".into(),
            agent: Agent::Grok,
            native_id: "g".into(),
            title: "t".into(),
            cwd: None,
            state: "trashed".into(),
            trashed_at: 5,
        };
        index.upsert_trash_entry(&row).unwrap();
        assert_eq!(index.trash_entries().unwrap(), vec![row]);
        index.remove_trash_entry("e1").unwrap();
        assert!(index.trash_entries().unwrap().is_empty());
    }
}
