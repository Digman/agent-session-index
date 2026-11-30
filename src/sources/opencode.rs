//! OpenCode 适配器：`opencode.db` 中 v2 表(`session_v2` + `session_message`)与旧表
//! (`session` + `message` + `part`)并存，按记录 ID 合并。

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

use super::codex::{has_table, open_ro};
use super::{Source, content_text, file_present, non_empty, truncate_chars};
use crate::model::{Agent, Block, Detection, Message, ParsedSession, Role, SessionMeta, SessionStub};

const TITLE_FROM_PROMPT_CHARS: usize = 80;
/// 以用户身份写入、实为 OpenCode 展开的内容(斜杠命令与 skill 正文、系统提醒)的开头；这些消息记为系统消息。
const INJECTED_PREFIXES: [&str; 4] = ["<auto-slash-command>", "<skill-instruction>", "<system-reminder>", "<available_skills>"];

/// OpenCode 数据源。一期不支持删除(方案 12.3)，`trash_plan` 使用默认的 None。
pub struct OpenCodeSource {
    home: PathBuf,
}

impl OpenCodeSource {
    /// `home` 为 OpenCode 数据目录(默认 `~/.local/share/opencode`)。
    pub fn new(home: PathBuf) -> OpenCodeSource {
        OpenCodeSource { home }
    }

    fn db_path(&self) -> PathBuf {
        self.home.join("opencode.db")
    }
}

impl Source for OpenCodeSource {
    fn agent(&self) -> Agent {
        Agent::OpenCode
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
        // native_id -> 指纹各组成部分；同一会话在两套表中的值拼在一起。
        let mut parts: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for table in ["session_v2", "session"] {
            if !has_table(&db, table)? {
                continue;
            }
            let mut stmt = db.prepare(&format!("SELECT id, time_updated FROM {table}"))?;
            for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
                let (id, updated) = row?;
                parts.entry(id).or_default().push(format!("{table}:{updated}"));
            }
        }
        for table in ["session_message", "message", "part"] {
            if !has_table(&db, table)? {
                continue;
            }
            let mut stmt =
                db.prepare(&format!("SELECT session_id, count(*), max(time_updated) FROM {table} GROUP BY session_id"))?;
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
        let row = read_session(&db, "session_v2", id)?.or(read_session(&db, "session", id)?);
        let row = row.ok_or_else(|| anyhow::anyhow!(crate::t!("OpenCode 会话不存在：{}", "OpenCode session not found: {}", id)))?;

        // 记录 ID -> (创建时间, v2 序号, 信息)；同 ID 以 v2 为准。
        let mut records: HashMap<String, (i64, i64, Message)> = HashMap::new();
        if has_table(&db, "message")? && has_table(&db, "part")? {
            for (mid, time, msg) in read_v1_messages(&db, id)? {
                records.insert(mid, (time, i64::MAX, msg));
            }
        }
        if has_table(&db, "session_message")? {
            let mut stmt = db.prepare(
                "SELECT id, type, seq, time_created, data FROM session_message WHERE session_id = ?1",
            )?;
            let rows = stmt.query_map(params![id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?, r.get::<_, String>(4)?))
            })?;
            for row in rows {
                let (mid, kind, seq, time, data) = row?;
                let Ok(data) = serde_json::from_str::<Value>(&data) else { continue };
                if let Some(msg) = v2_message(&kind, &data, time) {
                    records.insert(mid, (time, seq, msg));
                } else {
                    records.remove(&mid);
                }
            }
        }
        let mut ordered: Vec<(String, (i64, i64, Message))> = records.into_iter().collect();
        ordered.sort_by(|a, b| (a.1.0, a.1.1, &a.0).cmp(&(b.1.0, b.1.1, &b.0)));
        let messages: Vec<Message> = ordered
            .into_iter()
            .map(|(_, (_, _, mut m))| {
                if m.role == Role::User && INJECTED_PREFIXES.iter().any(|p| m.text().trim_start().starts_with(p)) {
                    m.role = Role::System;
                }
                m
            })
            .collect();

        let mut meta = SessionMeta::new(Agent::OpenCode, id);
        meta.cwd = Some(row.directory).filter(|d| !d.is_empty());
        meta.created_at = Some(row.time_created);
        meta.updated_at = Some(row.time_updated);
        meta.archived = row.time_archived.is_some();
        meta.is_subagent = row.parent_id.is_some();
        meta.parent_native_id = row.parent_id;
        meta.model = row.model.map(|m| serde_json::from_str::<Value>(&m).ok().and_then(|v| non_empty(&v["id"])).unwrap_or(m));
        meta.source_path = Some(stub.location.to_string_lossy().into_owned());
        let user_texts: Vec<String> =
            messages.iter().filter(|m| m.role == Role::User).map(|m| m.text()).filter(|t| !t.trim().is_empty()).collect();
        meta.user_message_count = user_texts.len() as u32;
        meta.first_prompt = user_texts.first().cloned().unwrap_or_default();
        meta.title = row
            .title
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| truncate_chars(&meta.first_prompt, TITLE_FROM_PROMPT_CHARS));
        meta.message_count = messages.len() as u32;
        Ok(ParsedSession { meta, messages })
    }

    fn resume_args(&self, meta: &SessionMeta) -> Vec<String> {
        vec!["-s".to_string(), meta.native_id.clone()]
    }

    /// 完整界面没有 `--fork`，只有精简界面 `mini` 支持交互式 fork。
    fn fork_args(&self, meta: &SessionMeta) -> Result<Vec<String>> {
        Ok(vec!["mini".to_string(), "-s".to_string(), meta.native_id.clone(), "--fork".to_string()])
    }

    fn new_session_args(&self, prompt: &str, _handoff_dir: &Path) -> Vec<String> {
        vec!["--prompt".to_string(), prompt.to_string()]
    }
}

/// 会话表中的一行。
struct SessionRow {
    parent_id: Option<String>,
    directory: String,
    title: Option<String>,
    time_created: i64,
    time_updated: i64,
    time_archived: Option<i64>,
    model: Option<String>,
}

fn read_session(db: &Connection, table: &str, id: &str) -> Result<Option<SessionRow>> {
    if !has_table(db, table)? {
        return Ok(None);
    }
    Ok(db
        .query_row(
            &format!(
                "SELECT parent_id, directory, title, time_created, time_updated, time_archived, model FROM {table} WHERE id = ?1"
            ),
            [id],
            |r| {
                Ok(SessionRow {
                    parent_id: r.get(0)?,
                    directory: r.get(1)?,
                    title: r.get(2)?,
                    time_created: r.get(3)?,
                    time_updated: r.get(4)?,
                    time_archived: r.get(5)?,
                    model: r.get(6)?,
                })
            },
        )
        .optional()?)
}

/// 工具调用块与结果块；`name` 为工具名，`state` 含 input、output/content、status。失败的调用
/// 只在 `error` 中有错误正文，output、content 为空时用它。
fn tool_blocks(name: &str, state: &Value) -> [Block; 2] {
    let mut output = if state["output"].is_null() { content_text(&state["content"]) } else { content_text(&state["output"]) };
    if output.is_empty() {
        output = content_text(&state["error"]);
    }
    [
        Block::ToolCall { name: name.to_string(), input: state["input"].to_string() },
        Block::ToolResult { output, is_error: state["status"].as_str() == Some("error") },
    ]
}

/// v2 `session_message` 的一条记录；不展示的类型(空闲、模型切换、系统指令)返回 None。
fn v2_message(kind: &str, data: &Value, time: i64) -> Option<Message> {
    let (role, blocks) = match kind {
        "user" => (Role::User, vec![Block::Text { text: non_empty(&data["text"])? }]),
        "assistant" => {
            let mut blocks = Vec::new();
            for c in data["content"].as_array()? {
                match c["type"].as_str() {
                    Some("text") => blocks.extend(non_empty(&c["text"]).map(|text| Block::Text { text })),
                    Some("reasoning") => blocks.extend(non_empty(&c["text"]).map(|text| Block::Thinking { text })),
                    Some("tool") => blocks.extend(tool_blocks(c["name"].as_str().unwrap_or("tool"), &c["state"])),
                    _ => {}
                }
            }
            (Role::Assistant, blocks)
        }
        "compaction" => (Role::System, vec![Block::Text { text: non_empty(&data["summary"])? }]),
        "synthetic" => (Role::System, vec![Block::Text { text: non_empty(&data["text"])? }]),
        "shell" => (
            Role::Assistant,
            vec![
                Block::ToolCall { name: "shell".into(), input: data["command"].as_str().unwrap_or_default().to_string() },
                Block::ToolResult {
                    output: content_text(&data["output"]["output"]),
                    is_error: data["exit"].as_i64().is_some_and(|c| c != 0),
                },
            ],
        ),
        _ => return None,
    };
    if blocks.is_empty() {
        return None;
    }
    Some(Message { role, ts: Some(time), blocks })
}

/// 旧表 `message` + `part` 中某个会话的全部信息：`(记录 ID, 创建时间, 信息)`。
/// 旧表(`part.data`)一个片段对应的块：文字、思考、工具调用与结果，其他类型(如 step-start)没有块。
/// zcode 的片段格式与此相同，两家共用。
pub(crate) fn v1_part_blocks(part: &Value) -> Vec<Block> {
    match part["type"].as_str() {
        Some("text") => non_empty(&part["text"]).map(|text| Block::Text { text }).into_iter().collect(),
        Some("reasoning") => non_empty(&part["text"]).map(|text| Block::Thinking { text }).into_iter().collect(),
        Some("tool") => tool_blocks(part["tool"].as_str().unwrap_or("tool"), &part["state"]).into(),
        _ => Vec::new(),
    }
}

fn read_v1_messages(db: &Connection, session_id: &str) -> Result<Vec<(String, i64, Message)>> {
    let mut stmt = db.prepare("SELECT id, time_created, data FROM message WHERE session_id = ?1")?;
    let rows = stmt.query_map([session_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)))?;
    let mut messages: Vec<(String, i64, Role, Vec<Block>)> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for row in rows {
        let (id, time, data) = row?;
        let role = match serde_json::from_str::<Value>(&data).ok().and_then(|v| v["role"].as_str().map(str::to_string)) {
            Some(r) if r == "user" => Role::User,
            Some(r) if r == "assistant" => Role::Assistant,
            _ => Role::System,
        };
        index.insert(id.clone(), messages.len());
        messages.push((id, time, role, Vec::new()));
    }
    let mut stmt = db.prepare("SELECT message_id, data FROM part WHERE session_id = ?1 ORDER BY time_created, id")?;
    for row in stmt.query_map([session_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (mid, data) = row?;
        let (Some(&i), Ok(p)) = (index.get(&mid), serde_json::from_str::<Value>(&data)) else { continue };
        messages[i].3.extend(v1_part_blocks(&p));
    }
    Ok(messages
        .into_iter()
        .filter(|(_, _, _, blocks)| !blocks.is_empty())
        .map(|(id, time, role, blocks)| (id, time, Message { role, ts: Some(time), blocks }))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Fixture {
        dir: tempfile::TempDir,
        db: Connection,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let db = Connection::open(dir.path().join("opencode.db")).unwrap();
        db.execute_batch(
            "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, project_id TEXT NOT NULL, parent_id TEXT, directory TEXT NOT NULL,
               title TEXT, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, time_archived INTEGER, model TEXT);
             CREATE TABLE session (id TEXT PRIMARY KEY, project_id TEXT NOT NULL, parent_id TEXT, directory TEXT NOT NULL,
               title TEXT NOT NULL, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, time_archived INTEGER, model TEXT);
             CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, type TEXT NOT NULL,
               seq INTEGER NOT NULL, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL);
             CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, time_created INTEGER NOT NULL,
               time_updated INTEGER NOT NULL, data TEXT NOT NULL);
             CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT NOT NULL, session_id TEXT NOT NULL,
               time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL);",
        )
        .unwrap();
        Fixture { dir, db }
    }

    impl Fixture {
        fn session(&self, table: &str, id: &str, parent: Option<&str>) {
            self.db
                .execute(
                    &format!(
                        "INSERT INTO {table} (id, project_id, parent_id, directory, title, time_created, time_updated, model)
                         VALUES (?1, 'p', ?2, '/work/oc', '会话标题', 1000, 2000, '{{\"id\":\"gpt-5\",\"providerID\":\"x\"}}')"
                    ),
                    params![id, parent],
                )
                .unwrap();
        }

        fn v2(&self, sid: &str, id: &str, kind: &str, seq: i64, time: i64, data: Value) {
            self.db
                .execute(
                    "INSERT INTO session_message VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6)",
                    params![id, sid, kind, seq, time, data.to_string()],
                )
                .unwrap();
        }

        fn v1(&self, sid: &str, id: &str, role: &str, time: i64, parts: &[Value]) {
            self.db
                .execute("INSERT INTO message VALUES (?1, ?2, ?3, ?3, ?4)", params![id, sid, time, json!({"role": role}).to_string()])
                .unwrap();
            for (i, p) in parts.iter().enumerate() {
                self.db
                    .execute(
                        "INSERT INTO part VALUES (?1, ?2, ?3, ?4, ?4, ?5)",
                        params![format!("{id}-p{i}"), id, sid, time + i as i64, p.to_string()],
                    )
                    .unwrap();
            }
        }

        fn source(&self) -> OpenCodeSource {
            OpenCodeSource::new(self.dir.path().to_path_buf())
        }
    }

    fn load(src: &OpenCodeSource, id: &str) -> ParsedSession {
        let stub = src.scan().unwrap().into_iter().find(|s| s.native_id == id).unwrap();
        src.load(&stub).unwrap()
    }

    #[test]
    fn union_of_v1_and_v2_sessions() {
        let fx = fixture();
        fx.session("session_v2", "both", None);
        fx.session("session", "both", None);
        fx.session("session", "only_v1", None);
        fx.session("session_v2", "only_v2", None);
        let mut ids: Vec<String> = fx.source().scan().unwrap().into_iter().map(|s| s.native_id).collect();
        ids.sort();
        assert_eq!(ids, vec!["both", "only_v1", "only_v2"]);
    }

    #[test]
    fn record_only_in_v1_is_included_and_same_id_prefers_v2() {
        let fx = fixture();
        fx.session("session_v2", "s", None);
        fx.v2("s", "m1", "user", 1, 100, json!({"text":"v2 的提问"}));
        fx.v1("s", "m1", "user", 100, &[json!({"type":"text","text":"v1 的旧版本"})]);
        fx.v1("s", "m2", "assistant", 200, &[
            json!({"type":"reasoning","text":"思考"}),
            json!({"type":"tool","tool":"bash","state":{"input":{"command":"ls"},"output":"a","status":"completed"}}),
            json!({"type":"step-start"}),
            json!({"type":"text","text":"只在旧表的回答"}),
        ]);
        let s = load(&fx.source(), "s");
        assert_eq!(s.messages.len(), 2);
        assert_eq!(s.messages[0].text(), "v2 的提问");
        assert_eq!(
            s.messages[1].blocks,
            vec![
                Block::Thinking { text: "思考".into() },
                Block::ToolCall { name: "bash".into(), input: "{\"command\":\"ls\"}".into() },
                Block::ToolResult { output: "a".into(), is_error: false },
                Block::Text { text: "只在旧表的回答".into() },
            ]
        );
    }

    #[test]
    fn v2_assistant_content_and_ordering() {
        let fx = fixture();
        fx.session("session_v2", "s", None);
        fx.v2("s", "b", "assistant", 2, 100, json!({"content":[
            {"type":"text","text":"同一时间第二条"},
            {"type":"tool","name":"read","state":{"input":{"path":"a"},"content":[{"type":"text","text":"内容"}],"status":"error"}}
        ]}));
        fx.v2("s", "a", "user", 1, 100, json!({"text":"同一时间第一条"}));
        fx.v2("s", "c", "compaction", 3, 300, json!({"summary":"压缩摘要"}));
        fx.v2("s", "d", "idle", 4, 400, json!({"outcome":"x"}));
        let s = load(&fx.source(), "s");
        let texts: Vec<String> = s.messages.iter().map(|m| m.text()).collect();
        assert_eq!(texts, vec!["同一时间第一条", "同一时间第二条", "压缩摘要"]);
        assert_eq!(s.messages[1].blocks[2], Block::ToolResult { output: "内容".into(), is_error: true });
        assert_eq!(s.messages[2].role, Role::System);
    }

    #[test]
    fn injected_user_parts_are_system() {
        let fx = fixture();
        fx.session("session_v2", "s", None);
        fx.v1("s", "m1", "user", 100, &[
            json!({"type":"text","text":"<auto-slash-command>\n# /gitlab-commit-helper Command"}),
            json!({"type":"text","text":"<skill-instruction>\nBase directory for this skill"}),
        ]);
        fx.v1("s", "m2", "user", 200, &[json!({"type":"text","text":"<system-reminder>\n提醒</system-reminder>"})]);
        fx.v1("s", "m3", "user", 300, &[json!({"type":"text","text":"我的问题"})]);
        fx.v2("s", "m4", "user", 4, 400, json!({"text":"<skill-instruction>\n另一段 skill 正文"}));
        let s = load(&fx.source(), "s");
        let roles: Vec<Role> = s.messages.iter().map(|m| m.role).collect();
        assert_eq!(roles, vec![Role::System, Role::System, Role::User, Role::System]);
        assert_eq!(s.meta.first_prompt, "我的问题");
        assert_eq!(s.meta.user_message_count, 1);
    }

    #[test]
    fn meta_fields() {
        let fx = fixture();
        fx.session("session_v2", "parent", None);
        fx.session("session_v2", "child", Some("parent"));
        fx.db.execute("UPDATE session_v2 SET time_archived = 5 WHERE id = 'child'", []).unwrap();
        fx.v2("child", "m", "user", 1, 100, json!({"text":"子会话提问"}));
        let s = load(&fx.source(), "child");
        assert!(s.meta.is_subagent);
        assert!(s.meta.archived);
        assert_eq!(s.meta.parent_native_id.as_deref(), Some("parent"));
        assert_eq!(s.meta.cwd.as_deref(), Some("/work/oc"));
        assert_eq!(s.meta.model.as_deref(), Some("gpt-5"));
        assert_eq!(s.meta.title, "会话标题");
        assert_eq!(s.meta.first_prompt, "子会话提问");
        assert_eq!((s.meta.created_at, s.meta.updated_at), (Some(1000), Some(2000)));
    }

    #[test]
    fn fingerprint_changes_when_v1_part_changes() {
        let fx = fixture();
        fx.session("session_v2", "s", None);
        fx.v1("s", "m", "assistant", 100, &[json!({"type":"text","text":"旧"})]);
        let src = fx.source();
        let before = src.scan().unwrap()[0].fingerprint.clone();
        fx.db.execute("UPDATE part SET time_updated = 999, data = '{\"type\":\"text\",\"text\":\"新\"}'", []).unwrap();
        assert_ne!(before, src.scan().unwrap()[0].fingerprint);
    }

    #[test]
    fn trash_plan_is_none() {
        let fx = fixture();
        fx.session("session_v2", "s", None);
        let src = fx.source();
        let s = load(&src, "s");
        assert!(src.trash_plan(&s.meta).unwrap().is_none());
    }

    #[test]
    fn unreadable_home_is_scan_error() {
        use std::os::unix::fs::PermissionsExt;
        let fx = fixture();
        fx.session("session_v2", "s", None);
        let src = fx.source();
        std::fs::set_permissions(fx.dir.path(), std::fs::Permissions::from_mode(0o000)).unwrap();
        let result = src.scan();
        std::fs::set_permissions(fx.dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(result.is_err());
    }

    #[test]
    fn missing_db_scans_empty() {
        let dir = tempfile::tempdir().unwrap();
        assert!(OpenCodeSource::new(dir.path().to_path_buf()).scan().unwrap().is_empty());
    }
}
