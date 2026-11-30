//! zcode 适配器：`<数据目录>/cli/db/db.sqlite`，桌面版与命令行共用(桌面任务 ID 即会话 ID)。
//! 消息与片段的格式与 OpenCode 旧表相同(`message` + `part`)，片段解析共用
//! `opencode::v1_part_blocks`；顺序以 `sequence` 为准，同一毫秒写入的提问与回复按时间排会颠倒。

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use anyhow::Result;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

use super::codex::open_ro;
use super::opencode::v1_part_blocks;
use super::{Source, file_present, no_cli_fork, non_empty, truncate_chars};
use crate::model::{Agent, Detection, Message, ParsedSession, Role, SessionMeta, SessionStub};

const TITLE_FROM_PROMPT_CHARS: usize = 80;

/// JavaScript `encodeURIComponent` 不编码的字符之外全部编码。
const URI_COMPONENT: &AsciiSet =
    &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'!').remove(b'~').remove(b'*').remove(b'\'').remove(b'(').remove(b')');

/// 在 ZCode 桌面版中打开某个工作目录的链接，与桌面版自带的 Finder 服务“在 ZCode 中打开”相同。
/// 应用包里的命令行程序不带终端界面组件(`@zcode/tui`)，桌面版链接也不能指定会话，所以恢复与接续都只能
/// 打开会话的工作目录，再由你在任务列表中选择会话。
pub fn workspace_url(cwd: &Path) -> String {
    format!("zcode://workspace/open?path={}", utf8_percent_encode(&cwd.to_string_lossy(), URI_COMPONENT))
}

/// zcode 数据源。不支持删除，`trash_plan` 使用默认的 None。
pub struct ZCodeSource {
    home: PathBuf,
}

impl ZCodeSource {
    /// `home` 为 zcode 数据目录(默认 `~/.zcode`)。
    pub fn new(home: PathBuf) -> ZCodeSource {
        ZCodeSource { home }
    }

    fn db_path(&self) -> PathBuf {
        self.home.join("cli/db/db.sqlite")
    }
}

impl Source for ZCodeSource {
    fn agent(&self) -> Agent {
        Agent::ZCode
    }

    fn detect(&self) -> Detection {
        Detection { home: self.home.clone(), exists: self.db_path().is_file() }
    }

    fn scan(&self) -> Result<Vec<SessionStub>> {
        let path = self.db_path();
        if !file_present(&path)? {
            return Ok(Vec::new());
        }
        let db = open_ro(&path)?;
        // 会话 ID -> 指纹各组成部分：会话更新时间，加消息、片段各自的数量与最大更新时间。
        let mut parts: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut stmt = db.prepare("SELECT id, time_updated FROM session")?;
        for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
            let (id, updated) = row?;
            parts.entry(id).or_default().push(updated.to_string());
        }
        for table in ["message", "part"] {
            let mut stmt = db.prepare(&format!("SELECT session_id, count(*), max(time_updated) FROM {table} GROUP BY session_id"))?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)))?;
            for row in rows {
                let (id, count, max) = row?;
                if let Some(v) = parts.get_mut(&id) {
                    v.push(format!("{table}:{count}:{max}"));
                }
            }
        }
        Ok(parts
            .into_iter()
            .map(|(id, p)| SessionStub { native_id: id, fingerprint: p.join("|"), location: path.clone() })
            .collect())
    }

    fn load(&self, stub: &SessionStub) -> Result<ParsedSession> {
        let id = stub.native_id.as_str();
        let db = open_ro(&stub.location)?;
        let row = db
            .query_row(
                "SELECT parent_id, directory, title, time_created, time_updated, time_archived FROM session WHERE id = ?1",
                [id],
                |r| {
                    Ok((
                        r.get::<_, Option<String>>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, Option<i64>>(5)?,
                    ))
                },
            )
            .optional()?
            .ok_or_else(|| anyhow::anyhow!(crate::t!("ZCode 会话不存在：{}", "ZCode session not found: {}", id)))?;
        let (parent_id, directory, title, created, updated, archived) = row;
        let (messages, model) = read_messages(&db, id)?;

        let mut meta = SessionMeta::new(Agent::ZCode, id);
        meta.cwd = Some(directory).filter(|d| !d.is_empty());
        meta.created_at = Some(created);
        meta.updated_at = Some(updated);
        meta.archived = archived.is_some();
        meta.is_subagent = parent_id.is_some();
        meta.parent_native_id = parent_id;
        meta.model = model;
        meta.source_path = Some(stub.location.to_string_lossy().into_owned());
        let user_texts: Vec<String> =
            messages.iter().filter(|m| m.role == Role::User).map(|m| m.text()).filter(|t| !t.trim().is_empty()).collect();
        meta.user_message_count = user_texts.len() as u32;
        meta.first_prompt = user_texts.first().cloned().unwrap_or_default();
        meta.title = Some(title)
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| truncate_chars(&meta.first_prompt, TITLE_FROM_PROMPT_CHARS));
        meta.message_count = messages.len() as u32;
        Ok(ParsedSession { meta, messages })
    }

    /// 恢复与接续都用桌面版链接(登记表 `desktop_url`)，不调用这里；保留命令行版的写法。
    fn resume_args(&self, meta: &SessionMeta) -> Vec<String> {
        vec!["--resume".to_string(), meta.native_id.clone()]
    }

    /// 命令行没有 fork，只有会话内的 `/fork`。
    fn fork_args(&self, _meta: &SessionMeta) -> Result<Vec<String>> {
        Err(no_cli_fork(Agent::ZCode))
    }

    /// 接续用桌面版链接(登记表 `desktop_url`)，不调用这里。zcode 带提问启动只有不打开界面的
    /// `--prompt`(默认 yolo 权限)，不能用于接续。
    fn new_session_args(&self, _prompt: &str, _handoff_dir: &Path) -> Vec<String> {
        Vec::new()
    }
}

/// 按 `sequence` 读出会话的消息，并取第一条带模型的用户消息中的模型 ID。文字片段全部带
/// `synthetic: true` 的用户消息是程序注入的提醒，记为系统消息；没有块的消息丢弃。
fn read_messages(db: &Connection, session_id: &str) -> Result<(Vec<Message>, Option<String>)> {
    let mut stmt = db.prepare("SELECT id, time_created, data FROM message WHERE session_id = ?1 ORDER BY sequence, id")?;
    let rows = stmt.query_map(params![session_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)))?;
    let mut messages: Vec<Message> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut model = None;
    for row in rows {
        let (id, time, data) = row?;
        let data = serde_json::from_str::<Value>(&data).unwrap_or(Value::Null);
        let role = match data["role"].as_str() {
            Some("user") => Role::User,
            Some("assistant") => Role::Assistant,
            _ => Role::System,
        };
        if role == Role::User && model.is_none() {
            model = non_empty(&data["model"]["modelID"]);
        }
        index.insert(id, messages.len());
        messages.push(Message { role, ts: Some(time), blocks: Vec::new() });
    }
    // 消息下标 -> (是否有文字片段, 文字片段是否全为 synthetic)。
    let mut synthetic: HashMap<usize, bool> = HashMap::new();
    let mut stmt = db.prepare("SELECT message_id, data FROM part WHERE session_id = ?1 ORDER BY sequence, id")?;
    for row in stmt.query_map(params![session_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (mid, data) = row?;
        let (Some(&i), Ok(p)) = (index.get(&mid), serde_json::from_str::<Value>(&data)) else { continue };
        if p["type"].as_str() == Some("text") {
            let all = synthetic.entry(i).or_insert(true);
            *all &= p["synthetic"].as_bool() == Some(true);
        }
        messages[i].blocks.extend(v1_part_blocks(&p));
    }
    for (i, all) in synthetic {
        if all && messages[i].role == Role::User {
            messages[i].role = Role::System;
        }
    }
    let messages = messages.into_iter().filter(|m| !m.blocks.is_empty()).collect();
    Ok((messages, model))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Conflict;
    use crate::model::Block;
    use serde_json::json;

    /// zcode 命令行数据库中与本工具有关的表(列取子集)。
    const SCHEMA: &str = "
        CREATE TABLE session (id TEXT PRIMARY KEY, parent_id TEXT, directory TEXT NOT NULL, title TEXT NOT NULL,
          time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, time_archived INTEGER);
        CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, time_created INTEGER NOT NULL,
          time_updated INTEGER NOT NULL, data TEXT NOT NULL, sequence INTEGER NOT NULL);
        CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT NOT NULL, session_id TEXT NOT NULL,
          time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL, sequence INTEGER NOT NULL);";

    struct Fixture {
        dir: tempfile::TempDir,
        db: Connection,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cli/db/db.sqlite");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let db = Connection::open(&path).unwrap();
        db.execute_batch(SCHEMA).unwrap();
        Fixture { dir, db }
    }

    impl Fixture {
        fn source(&self) -> ZCodeSource {
            ZCodeSource::new(self.dir.path().to_path_buf())
        }

        fn session(&self, id: &str, title: &str, parent: Option<&str>) {
            self.db
                .execute(
                    "INSERT INTO session (id, parent_id, directory, title, time_created, time_updated)
                     VALUES (?1, ?2, '/work/zc', ?3, 1000, 2000)",
                    params![id, parent, title],
                )
                .unwrap();
        }

        fn message(&self, sid: &str, id: &str, seq: i64, time: i64, data: Value) {
            self.db
                .execute("INSERT INTO message VALUES (?1, ?2, ?3, ?3, ?4, ?5)", params![id, sid, time, data.to_string(), seq])
                .unwrap();
        }

        fn part(&self, sid: &str, mid: &str, id: &str, seq: i64, time: i64, data: Value) {
            self.db
                .execute("INSERT INTO part VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?6)", params![id, mid, sid, time, data.to_string(), seq])
                .unwrap();
        }

        fn load(&self, id: &str) -> ParsedSession {
            let src = self.source();
            let stub = src.scan().unwrap().into_iter().find(|s| s.native_id == id).unwrap();
            src.load(&stub).unwrap()
        }
    }

    #[test]
    fn scan_missing_db_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let src = ZCodeSource::new(dir.path().to_path_buf());
        assert!(src.scan().unwrap().is_empty());
        assert!(!src.detect().exists);
    }

    #[test]
    fn scan_fingerprint_changes_with_new_part() {
        let f = fixture();
        f.session("sess_1", "标题", None);
        f.message("sess_1", "m1", 0, 1000, json!({"role": "user"}));
        f.part("sess_1", "m1", "p1", 0, 1000, json!({"type": "text", "text": "你好"}));
        let src = f.source();
        assert!(src.detect().exists);
        let before = src.scan().unwrap();
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].native_id, "sess_1");
        assert_eq!(before[0].location, f.dir.path().join("cli/db/db.sqlite"));
        f.part("sess_1", "m1", "p2", 1, 1500, json!({"type": "text", "text": "再说一句"}));
        assert_ne!(src.scan().unwrap()[0].fingerprint, before[0].fingerprint);
    }

    #[test]
    fn load_orders_by_sequence_and_marks_synthetic() {
        let f = fixture();
        f.session("sess_1", "会话标题", Some("sess_0"));
        // 提问与回复同一毫秒写入，且回复的 ID 排在前面：只能按 sequence 排。
        f.message("sess_1", "m_b", 0, 1000, json!({"role": "user", "model": {"providerID": "x", "modelID": "GLM-5.3"}}));
        f.message("sess_1", "m_a", 1, 1000, json!({"role": "assistant"}));
        f.message("sess_1", "m_c", 2, 2000, json!({"role": "user"}));
        f.part("sess_1", "m_b", "p0", 0, 1000, json!({"type": "text", "text": "排查回调超时"}));
        f.part("sess_1", "m_a", "p1", 0, 1001, json!({"type": "step-start"}));
        f.part("sess_1", "m_a", "p2", 1, 999, json!({"type": "reasoning", "text": "先看日志"}));
        f.part("sess_1", "m_a", "p3", 2, 999, json!({"type": "text", "text": "已定位"}));
        f.part(
            "sess_1",
            "m_a",
            "p4",
            3,
            1002,
            // 真实数据中失败的调用只有 state.error，没有 output、content。
            json!({"type": "tool", "tool": "bash", "state": {"input": {"command": "ls"}, "error": "没有权限", "status": "error"}}),
        );
        f.part("sess_1", "m_c", "p5", 0, 2000, json!({"type": "text", "text": "提醒", "synthetic": true}));

        let s = f.load("sess_1");
        let roles: Vec<Role> = s.messages.iter().map(|m| m.role).collect();
        assert_eq!(roles, [Role::User, Role::Assistant, Role::System]);
        let blocks = &s.messages[1].blocks;
        assert!(matches!(&blocks[0], Block::Thinking { text } if text == "先看日志"), "{blocks:?}");
        assert!(matches!(&blocks[1], Block::Text { text } if text == "已定位"), "{blocks:?}");
        assert!(matches!(&blocks[2], Block::ToolCall { name, .. } if name == "bash"), "{blocks:?}");
        assert!(matches!(&blocks[3], Block::ToolResult { output, is_error: true } if output == "没有权限"), "{blocks:?}");
        assert_eq!(blocks.len(), 4);
        assert_eq!(s.meta.user_message_count, 1);
        assert_eq!(s.meta.first_prompt, "排查回调超时");
        assert_eq!(s.meta.title, "会话标题");
        assert_eq!(s.meta.model.as_deref(), Some("GLM-5.3"));
        assert_eq!(s.meta.cwd.as_deref(), Some("/work/zc"));
        assert!(s.meta.is_subagent);
        assert_eq!(s.meta.parent_native_id.as_deref(), Some("sess_0"));
        assert_eq!(s.meta.message_count, 3);
    }

    #[test]
    fn empty_title_skips_synthetic_prompt() {
        let f = fixture();
        f.session("sess_2", "", None);
        f.message("sess_2", "m1", 0, 1000, json!({"role": "user"}));
        f.message("sess_2", "m2", 1, 1100, json!({"role": "user"}));
        f.part("sess_2", "m1", "p1", 0, 1000, json!({"type": "text", "text": "The TodoWrite tool hasn't been used", "synthetic": true}));
        f.part("sess_2", "m2", "p2", 0, 1100, json!({"type": "text", "text": "真实提问"}));
        assert_eq!(f.load("sess_2").meta.title, "真实提问");
    }

    #[test]
    fn workspace_url_encodes_like_encode_uri_component() {
        assert_eq!(workspace_url(Path::new("/Users/x/my proj(1)/项目")), "zcode://workspace/open?path=%2FUsers%2Fx%2Fmy%20proj(1)%2F%E9%A1%B9%E7%9B%AE");
    }

    #[test]
    fn resume_fork_and_handoff_args() {
        let f = fixture();
        f.session("sess_1", "标题", None);
        let meta = SessionMeta::new(Agent::ZCode, "sess_1");
        let src = f.source();
        assert_eq!(src.resume_args(&meta), ["--resume", "sess_1"]);
        let err = src.fork_args(&meta).unwrap_err();
        assert!(err.downcast_ref::<Conflict>().is_some());
        assert!(err.to_string().contains("/fork"), "{err}");
    }
}
