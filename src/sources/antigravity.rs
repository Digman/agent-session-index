//! Antigravity CLI(`agy`)适配器：只读 `<数据目录>/conversation_summaries.db`。
//!
//! 每个对话的步骤存在 `conversations/<id>.db` 的二进制字段中(没有公开格式)，本适配器不读它，
//! 改读 agy 自己维护的全文表 `conversations_fts`：表头行 `chunk_index = -1`，正文按块存
//! (`chunk_index >= 0`)，每块有一段用户文字 `user_body` 和一段 AI 文字 `agent_body`。
//!
//! 第一版每块记“一条提问 + 一条回复”，内容标为仅预览(没有工具调用)。两组字节偏移列的格式和
//! 穿插规则还没有真实样本核对；拿到后只需改 `load` 把每块细分为逐步的消息，并把
//! `index::PARSE_VERSION` 加一。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

use super::codex::{has_table, open_ro};
use super::{Source, file_present, no_cli_fork, truncate_chars};
use crate::model::{Agent, Block, ContentLevel, Detection, Message, ParsedSession, Role, SessionMeta, SessionStub};

const TITLE_FROM_PROMPT_CHARS: usize = 80;

/// Antigravity CLI 数据源。不支持删除，`trash_plan` 使用默认的 None。
pub struct AntigravitySource {
    home: PathBuf,
}

impl AntigravitySource {
    /// `home` 为 agy 数据目录(默认 `~/.gemini/antigravity-cli`)。
    pub fn new(home: PathBuf) -> AntigravitySource {
        AntigravitySource { home }
    }

    fn db_path(&self) -> PathBuf {
        self.home.join("conversation_summaries.db")
    }
}

impl Source for AntigravitySource {
    fn agent(&self) -> Agent {
        Agent::Antigravity
    }

    fn detect(&self) -> Detection {
        Detection { home: self.home.clone(), exists: self.db_path().is_file() }
    }

    /// 只列出全文表中有正文块的对话；没有正文的对话(例如还没聊过)等 agy 写入正文后再出现。
    /// 指纹覆盖解析时读取的两张表：摘要的修改时间与步骤数，全文表的块数与最大步骤号。
    fn scan(&self) -> Result<Vec<SessionStub>> {
        let path = self.db_path();
        if !file_present(&path)? {
            return Ok(Vec::new());
        }
        let db = open_ro(&path)?;
        if !has_table(&db, "conversations_fts")? {
            return Ok(Vec::new());
        }
        let mut stubs: BTreeMap<String, String> = BTreeMap::new();
        let mut stmt = db.prepare(
            "SELECT conversation_id, count(*), max(chunk_last_step) FROM conversations_fts WHERE chunk_index >= 0 GROUP BY conversation_id",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)))?;
        for row in rows {
            let (id, chunks, last_step) = row?;
            stubs.insert(id, format!("chunks:{chunks}:{last_step}"));
        }
        let mut stmt = db.prepare("SELECT conversation_id, CAST(last_modified_time AS TEXT), step_count FROM conversation_summaries")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, i64>(2)?)))?;
        for row in rows {
            let (id, modified, steps) = row?;
            if let Some(fp) = stubs.get_mut(&id) {
                fp.push_str(&format!("|{}|{steps}", modified.unwrap_or_default()));
            }
        }
        Ok(stubs.into_iter().map(|(id, fp)| SessionStub { native_id: id, fingerprint: fp, location: path.clone() }).collect())
    }

    fn load(&self, stub: &SessionStub) -> Result<ParsedSession> {
        let id = stub.native_id.as_str();
        let db = open_ro(&stub.location)?;
        let summary = db
            .query_row(
                "SELECT title, workspace_uris, CAST(last_modified_time AS TEXT), parent_conversation_id
                 FROM conversation_summaries WHERE conversation_id = ?1",
                [id],
                |r| {
                    Ok((
                        r.get::<_, Option<String>>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, Option<String>>(3)?,
                    ))
                },
            )
            .optional()?;
        let (title, uris, modified, parent) = summary.unwrap_or_default();
        let messages = read_messages(&db, id)?;

        let mut meta = SessionMeta::new(Agent::Antigravity, id);
        meta.content_level = ContentLevel::Preview;
        meta.cwd = uris.as_deref().and_then(first_file_uri);
        meta.updated_at = modified.as_deref().and_then(parse_time);
        meta.parent_native_id = parent.filter(|p| !p.is_empty());
        meta.is_subagent = meta.parent_native_id.is_some();
        meta.source_path = Some(stub.location.to_string_lossy().into_owned());
        let user_texts: Vec<String> = messages.iter().filter(|m| m.role == Role::User).map(|m| m.text()).collect();
        meta.user_message_count = user_texts.len() as u32;
        meta.first_prompt = user_texts.first().cloned().unwrap_or_default();
        meta.title = title
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| truncate_chars(&meta.first_prompt, TITLE_FROM_PROMPT_CHARS));
        meta.message_count = messages.len() as u32;
        Ok(ParsedSession { meta, messages })
    }

    fn resume_args(&self, meta: &SessionMeta) -> Vec<String> {
        vec![format!("--conversation={}", meta.native_id)]
    }

    /// 命令行没有 fork，只有会话内的 `/fork`。
    fn fork_args(&self, _meta: &SessionMeta) -> Result<Vec<String>> {
        Err(no_cli_fork(Agent::Antigravity))
    }

    /// `-i` 以初始提问打开交互界面并继续该会话；位置参数形式的提问会被 agy 忽略。
    fn new_session_args(&self, prompt: &str, _handoff_dir: &Path) -> Vec<String> {
        vec!["-i".to_string(), prompt.to_string()]
    }
}

/// 按块顺序把每块的用户文字、AI 文字各记一条消息，空的跳过。
fn read_messages(db: &Connection, id: &str) -> Result<Vec<Message>> {
    let mut stmt = db.prepare(
        "SELECT user_body, agent_body FROM conversations_fts WHERE conversation_id = ?1 AND chunk_index >= 0 ORDER BY chunk_index",
    )?;
    let rows = stmt.query_map(params![id], |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?)))?;
    let mut messages = Vec::new();
    for row in rows {
        let (user, agent) = row?;
        for (role, text) in [(Role::User, user), (Role::Assistant, agent)] {
            if let Some(text) = text.filter(|t| !t.trim().is_empty()) {
                messages.push(Message { role, ts: None, blocks: vec![Block::Text { text }] });
            }
        }
    }
    Ok(messages)
}

/// `workspace_uris`(JSON 字符串数组)中第一个 `file://` 地址对应的本机路径，百分号编码解码后返回。
fn first_file_uri(uris: &str) -> Option<String> {
    let list: Vec<String> = serde_json::from_str::<Value>(uris).ok().and_then(|v| serde_json::from_value(v).ok())?;
    let path = list.iter().find_map(|u| u.strip_prefix("file://"))?;
    Some(percent_encoding::percent_decode_str(path).decode_utf8_lossy().into_owned()).filter(|p| !p.is_empty())
}

/// agy 写入的时间(`2026-11-30 10:00:00.5+08:00` 或 RFC 3339)转为毫秒；Go 的零值时间
/// (`0001-01-01`)与无法解析的值返回 None。
fn parse_time(s: &str) -> Option<i64> {
    let t = chrono::DateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S%.f%:z")
        .or_else(|_| chrono::DateTime::parse_from_rfc3339(s))
        .ok()?;
    Some(t.timestamp_millis()).filter(|ms| *ms > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Conflict;
    use crate::model::ContentLevel;

    /// 摘要表(列取子集)与 agy 原样的全文表建表语句。
    const SUMMARIES: &str = "
        CREATE TABLE conversation_summaries (conversation_id TEXT PRIMARY KEY, title TEXT NOT NULL DEFAULT '',
          step_count INTEGER NOT NULL DEFAULT 0, last_modified_time DATETIME NOT NULL, workspace_uris TEXT NOT NULL,
          parent_conversation_id TEXT NOT NULL DEFAULT '');";
    const FTS: &str = "
        CREATE VIRTUAL TABLE conversations_fts USING fts5(conversation_id UNINDEXED, chunk_index UNINDEXED,
          chunk_first_step UNINDEXED, chunk_last_step UNINDEXED, last_modified_time UNINDEXED, step_count UNINDEXED,
          last_step_created_at UNINDEXED, archived UNINDEXED, user_step_byte_offsets UNINDEXED,
          agent_step_byte_offsets UNINDEXED, title, workspace, project, user_body, agent_body,
          tokenize = 'unicode61 remove_diacritics 2', prefix = '1 2 3');";

    struct Fixture {
        dir: tempfile::TempDir,
        db: Connection,
    }

    fn fixture(with_fts: bool) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let db = Connection::open(dir.path().join("conversation_summaries.db")).unwrap();
        db.execute_batch(SUMMARIES).unwrap();
        if with_fts {
            db.execute_batch(FTS).unwrap();
        }
        Fixture { dir, db }
    }

    impl Fixture {
        fn source(&self) -> AntigravitySource {
            AntigravitySource::new(self.dir.path().to_path_buf())
        }

        fn summary(&self, id: &str, title: &str, steps: i64, time: &str, uris: &str, parent: &str) {
            self.db
                .execute(
                    "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![id, title, steps, time, uris, parent],
                )
                .unwrap();
        }

        /// 全文表的一行；`index` 为 -1 时是表头行。
        fn fts_row(&self, id: &str, index: i64, last_step: i64, user: &str, agent: &str) {
            self.db
                .execute(
                    "INSERT INTO conversations_fts (conversation_id, chunk_index, chunk_first_step, chunk_last_step,
                       last_modified_time, step_count, last_step_created_at, archived, user_step_byte_offsets,
                       agent_step_byte_offsets, title, workspace, project, user_body, agent_body)
                     VALUES (?1, ?2, 0, ?3, 0, 0, 0, 0, '', '', '', '', '', ?4, ?5)",
                    params![id, index, last_step, user, agent],
                )
                .unwrap();
        }

        /// 对话 A：摘要、表头行与两个正文块(先插入第 1 块，再插入第 0 块)。
        fn conversation_a(&self) {
            self.summary(
                "c-a",
                "迁移计划",
                4,
                "2026-11-30 10:00:00.5+08:00",
                r#"["file:///Users/x/my%20%E9%A1%B9%E7%9B%AE","file:///other"]"#,
                "p1",
            );
            self.fts_row("c-a", -1, 0, "", "");
            self.fts_row("c-a", 1, 3, "第二问", "");
            self.fts_row("c-a", 0, 1, "第一问", "第一答");
        }

        fn load(&self, id: &str) -> ParsedSession {
            let src = self.source();
            let stub = src.scan().unwrap().into_iter().find(|s| s.native_id == id).unwrap();
            src.load(&stub).unwrap()
        }
    }

    #[test]
    fn scan_without_fts_table_is_empty() {
        let empty = tempfile::tempdir().unwrap();
        let src = AntigravitySource::new(empty.path().to_path_buf());
        assert!(src.scan().unwrap().is_empty());
        assert!(!src.detect().exists);
        let f = fixture(false);
        f.summary("c-a", "", 0, "0001-01-01 00:00:00+00:00", "[]", "");
        assert!(f.source().scan().unwrap().is_empty());
        assert!(f.source().detect().exists);
    }

    #[test]
    fn scan_lists_only_conversations_with_body() {
        let f = fixture(true);
        f.conversation_a();
        f.summary("c-b", "", 0, "0001-01-01 00:00:00+00:00", r#"["file:///Users/x"]"#, "");
        let stubs = f.source().scan().unwrap();
        assert_eq!(stubs.iter().map(|s| s.native_id.as_str()).collect::<Vec<_>>(), ["c-a"]);
        assert_eq!(stubs[0].location, f.dir.path().join("conversation_summaries.db"));
    }

    #[test]
    fn fingerprint_changes_when_fts_catches_up() {
        let f = fixture(true);
        f.conversation_a();
        let before = f.source().scan().unwrap()[0].fingerprint.clone();
        f.fts_row("c-a", 2, 5, "第三问", "第三答");
        assert_ne!(f.source().scan().unwrap()[0].fingerprint, before);
    }

    #[test]
    fn load_builds_preview_messages_in_chunk_order() {
        let f = fixture(true);
        f.conversation_a();
        let s = f.load("c-a");
        let got: Vec<(Role, String)> = s.messages.iter().map(|m| (m.role, m.text())).collect();
        assert_eq!(
            got,
            [
                (Role::User, "第一问".to_string()),
                (Role::Assistant, "第一答".to_string()),
                (Role::User, "第二问".to_string())
            ]
        );
        assert_eq!(s.meta.content_level, ContentLevel::Preview);
        assert_eq!(s.meta.title, "迁移计划");
        assert_eq!(s.meta.cwd.as_deref(), Some("/Users/x/my 项目"));
        assert!(s.meta.is_subagent);
        assert_eq!(s.meta.parent_native_id.as_deref(), Some("p1"));
        assert_eq!(s.meta.updated_at, Some(1796004000500));
        assert_eq!(s.meta.first_prompt, "第一问");
        assert_eq!(s.meta.user_message_count, 2);
    }

    #[test]
    fn title_falls_back_to_first_prompt() {
        let f = fixture(true);
        f.summary("c-c", "", 2, "2026-11-30 10:00:00+08:00", "[]", "");
        f.fts_row("c-c", 0, 1, "第一问", "第一答");
        let s = f.load("c-c");
        assert_eq!(s.meta.title, "第一问");
        assert!(!s.meta.is_subagent);
        assert_eq!(s.meta.cwd, None);
    }

    #[test]
    fn parse_time_accepts_agy_formats() {
        assert_eq!(parse_time("2026-11-30 10:00:00+08:00"), Some(1796004000000));
        assert_eq!(parse_time("2026-11-30T02:00:00Z"), Some(1796004000000));
        assert_eq!(parse_time("0001-01-01 00:00:00+00:00"), None);
        assert_eq!(parse_time("坏值"), None);
    }

    #[test]
    fn resume_fork_and_handoff_args() {
        let f = fixture(true);
        let src = f.source();
        let meta = SessionMeta::new(Agent::Antigravity, "c-a");
        assert_eq!(src.resume_args(&meta), ["--conversation=c-a"]);
        assert_eq!(src.new_session_args("提问", f.dir.path()), ["-i", "提问"]);
        let err = src.fork_args(&meta).unwrap_err();
        assert!(err.downcast_ref::<Conflict>().is_some());
        assert!(err.to_string().contains("/fork"), "{err}");
    }
}
