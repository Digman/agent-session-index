//! Codex 适配器：元数据在 `state_N.sqlite`，内容在 `thread_history_N.sqlite` 或 rollout JSONL。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::Value;

use super::{Source, content_text, file_fingerprint, non_empty, parse_rfc3339_ms, read_jsonl, truncate_chars};
use crate::model::{Agent, Block, ContentLevel, Detection, Message, ParsedSession, Role, SessionMeta, SessionStub};
use crate::trash::{StepKind, TrashPlan};

const TITLE_FROM_PROMPT_CHARS: usize = 80;

/// Codex 数据源。
pub struct CodexSource {
    home: PathBuf,
}

impl CodexSource {
    /// `home` 为 Codex 数据根目录(默认 `~/.codex`)。
    pub fn new(home: PathBuf) -> CodexSource {
        CodexSource { home }
    }
}

/// 在 `home` 下找到 `<prefix>_<N>.sqlite` 中 N 最大的文件；目录不存在时为 None，
/// 其他读取错误照实返回，避免把“读不到”误判为“没有会话”。
pub(crate) fn latest_db(home: &Path, prefix: &str) -> Result<Option<PathBuf>> {
    let entries = match std::fs::read_dir(home) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| crate::t!("读取目录失败：{}", "Failed to read directory: {}", home.display())),
    };
    let head = format!("{prefix}_");
    let mut best: Option<(u32, PathBuf)> = None;
    for entry in entries {
        let entry = entry.with_context(|| crate::t!("读取目录失败：{}", "Failed to read directory: {}", home.display()))?;
        let Ok(name) = entry.file_name().into_string() else { continue };
        let Some(n) = name.strip_prefix(&head).and_then(|r| r.strip_suffix(".sqlite")).and_then(|n| n.parse::<u32>().ok()) else {
            continue;
        };
        if best.as_ref().is_none_or(|(b, _)| n > *b) {
            best = Some((n, entry.path()));
        }
    }
    Ok(best.map(|(_, p)| p))
}

/// 以只读方式打开 agent 的 SQLite，`busy_timeout` 2 秒。
pub(crate) fn open_ro(path: &Path) -> Result<Connection> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .with_context(|| crate::t!("只读打开数据库失败：{}", "Failed to open the database read-only: {}", path.display()))?;
    conn.busy_timeout(std::time::Duration::from_secs(2))?;
    Ok(conn)
}

/// 表是否存在；不同版本的 Codex 表结构可能不同。
pub(crate) fn has_table(conn: &Connection, table: &str) -> Result<bool> {
    Ok(conn
        .query_row("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1", [table], |_| Ok(()))
        .optional()?
        .is_some())
}

/// rollout 中由 Codex 注入的上下文(非用户亲自输入)的开头。
const INJECTED_PREFIXES: [&str; 6] = [
    "<environment_context>",
    "<user_instructions>",
    "<permissions",
    "# AGENTS.md instructions",
    "<turn_aborted>",
    "<user_shell_command>",
];

/// `threads` 中单个线程的元数据列。
struct ThreadRow {
    rollout_path: String,
    created_at: i64,
    updated_at: i64,
    source: String,
    cwd: String,
    title: String,
    archived: bool,
    git_branch: Option<String>,
    first_user_message: String,
    model: Option<String>,
    preview: String,
    name: Option<String>,
}

fn read_thread(conn: &Connection, id: &str) -> Result<ThreadRow> {
    conn.query_row(
        "SELECT rollout_path, COALESCE(created_at_ms, created_at * 1000), COALESCE(updated_at_ms, updated_at * 1000),
           source, cwd, title, archived, git_branch, first_user_message, model, preview, name
         FROM threads WHERE id = ?1",
        [id],
        |r| {
            Ok(ThreadRow {
                rollout_path: r.get(0)?,
                created_at: r.get(1)?,
                updated_at: r.get(2)?,
                source: r.get(3)?,
                cwd: r.get(4)?,
                title: r.get(5)?,
                archived: r.get(6)?,
                git_branch: r.get(7)?,
                first_user_message: r.get(8)?,
                model: r.get(9)?,
                preview: r.get(10)?,
                name: r.get(11)?,
            })
        },
    )
    .optional()?
    .ok_or_else(|| anyhow::anyhow!(crate::t!("Codex 线程不存在：{}", "Codex thread not found: {}", id)))
}

/// `thread_items` 中的一条转换为信息；未知类型返回 None。
fn item_message(item: &Value, ts: Option<i64>) -> Option<Message> {
    let (role, blocks) = match item["type"].as_str()? {
        "userMessage" => {
            let text = content_text(&item["content"]);
            (Role::User, vec![Block::Text { text }])
        }
        "agentMessage" => (Role::Assistant, vec![Block::Text { text: non_empty(&item["text"])? }]),
        "reasoning" => {
            let text = summary_text(&item["summary"]);
            if text.is_empty() {
                return None;
            }
            (Role::Assistant, vec![Block::Thinking { text }])
        }
        "commandExecution" => (
            Role::Assistant,
            vec![
                Block::ToolCall { name: "shell".into(), input: item["command"].as_str().unwrap_or_default().to_string() },
                Block::ToolResult {
                    output: item["aggregatedOutput"].as_str().unwrap_or_default().to_string(),
                    is_error: item["exitCode"].as_i64().is_some_and(|c| c != 0),
                },
            ],
        ),
        "fileChange" => (Role::Assistant, vec![Block::ToolCall { name: "apply_patch".into(), input: item["changes"].to_string() }]),
        "mcpToolCall" => {
            let name = format!("{}.{}", item["server"].as_str().unwrap_or("mcp"), item["tool"].as_str().unwrap_or("tool"));
            let is_error = !item["error"].is_null();
            let output = if is_error { item["error"].to_string() } else { content_text(&item["result"]["content"]) };
            (
                Role::Assistant,
                vec![Block::ToolCall { name, input: item["arguments"].to_string() }, Block::ToolResult { output, is_error }],
            )
        }
        "webSearch" => (
            Role::Assistant,
            vec![Block::ToolCall { name: "web_search".into(), input: item["query"].as_str().unwrap_or_default().to_string() }],
        ),
        _ => return None,
    };
    Some(Message { role, ts, blocks })
}

/// 推理摘要：字符串数组或 `{text}` 对象数组。
fn summary_text(v: &Value) -> String {
    v.as_array()
        .map(|items| {
            items.iter().filter_map(|i| i.as_str().or_else(|| i["text"].as_str())).collect::<Vec<_>>().join("\n")
        })
        .unwrap_or_default()
}

/// rollout JSONL 中的一条 `response_item` 转换为信息；开发者指令等不收录。
fn rollout_message(payload: &Value, ts: Option<i64>) -> Option<Message> {
    let (role, blocks) = match payload["type"].as_str()? {
        "message" => {
            let text = content_text(&payload["content"]);
            if text.trim().is_empty() {
                return None;
            }
            let role = match payload["role"].as_str()? {
                "user" if INJECTED_PREFIXES.iter().any(|p| text.trim_start().starts_with(p)) => Role::System,
                "user" => Role::User,
                "assistant" => Role::Assistant,
                _ => return None,
            };
            (role, vec![Block::Text { text }])
        }
        "reasoning" => {
            let text = summary_text(&payload["summary"]);
            if text.is_empty() {
                return None;
            }
            (Role::Assistant, vec![Block::Thinking { text }])
        }
        "function_call" => (
            Role::Assistant,
            vec![Block::ToolCall {
                name: payload["name"].as_str().unwrap_or("tool").to_string(),
                input: payload["arguments"].as_str().unwrap_or_default().to_string(),
            }],
        ),
        "custom_tool_call" => (
            Role::Assistant,
            vec![Block::ToolCall {
                name: payload["name"].as_str().unwrap_or("tool").to_string(),
                input: payload["input"].as_str().unwrap_or_default().to_string(),
            }],
        ),
        "function_call_output" | "custom_tool_call_output" => {
            (Role::Assistant, vec![Block::ToolResult { output: content_text(&payload["output"]), is_error: false }])
        }
        _ => return None,
    };
    Some(Message { role, ts, blocks })
}


impl Source for CodexSource {
    fn agent(&self) -> Agent {
        Agent::Codex
    }

    fn detect(&self) -> Detection {
        Detection { home: self.home.clone(), exists: latest_db(&self.home, "state").ok().flatten().is_some() }
    }

    fn scan(&self) -> Result<Vec<SessionStub>> {
        let Some(state_path) = latest_db(&self.home, "state")? else { return Ok(Vec::new()) };
        let state = open_ro(&state_path)?;
        let mut items: HashMap<String, (i64, i64)> = HashMap::new();
        let mut projection: HashMap<String, i64> = HashMap::new();
        if let Some(history_path) = latest_db(&self.home, "thread_history")? {
            let history = open_ro(&history_path)?;
            if has_table(&history, "thread_items")? {
                let mut stmt = history.prepare(
                    "SELECT thread_id, count(*), max(updated_at_ordinal) FROM thread_items GROUP BY thread_id",
                )?;
                for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, (r.get(1)?, r.get(2)?))))? {
                    let (id, v) = row?;
                    items.insert(id, v);
                }
            }
            if has_table(&history, "thread_history_projection_state")? {
                let mut stmt = history.prepare("SELECT thread_id, next_rollout_ordinal FROM thread_history_projection_state")?;
                for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get(1)?)))? {
                    let (id, v) = row?;
                    projection.insert(id, v);
                }
            }
        }
        let mut stmt = state.prepare(
            "SELECT id, rollout_path, COALESCE(updated_at_ms, updated_at * 1000), archived FROM threads",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?))
        })?;
        let mut stubs = Vec::new();
        for row in rows {
            let (id, rollout, updated, archived) = row?;
            let (count, max_ord) = items.get(&id).copied().unwrap_or((0, 0));
            let next_ord = projection.get(&id).copied().unwrap_or(0);
            let rollout_fp = file_fingerprint(Path::new(&rollout)).unwrap_or_else(|_| "-".into());
            let fingerprint = format!("{updated}|{archived}|{count}|{max_ord}|{next_ord}|{rollout_fp}");
            stubs.push(SessionStub { native_id: id, fingerprint, location: state_path.clone() });
        }
        Ok(stubs)
    }

    fn load(&self, stub: &SessionStub) -> Result<ParsedSession> {
        let id = stub.native_id.as_str();
        let state = open_ro(&stub.location)?;
        let t = read_thread(&state, id)?;
        let mut meta = SessionMeta::new(Agent::Codex, id);
        meta.cwd = Some(t.cwd).filter(|c| !c.is_empty());
        meta.git_branch = t.git_branch.filter(|b| !b.is_empty());
        meta.model = t.model.filter(|m| !m.is_empty());
        meta.created_at = Some(t.created_at);
        meta.updated_at = Some(t.updated_at);
        meta.archived = t.archived;
        meta.is_subagent = serde_json::from_str::<Value>(&t.source).is_ok_and(|v| v.get("subagent").is_some());
        if has_table(&state, "thread_spawn_edges")? {
            meta.parent_native_id = state
                .query_row("SELECT parent_thread_id FROM thread_spawn_edges WHERE child_thread_id = ?1", [id], |r| r.get(0))
                .optional()?;
        }

        let mut messages = Vec::new();
        if let Some(history_path) = latest_db(&self.home, "thread_history")? {
            let history = open_ro(&history_path)?;
            if has_table(&history, "thread_items")? {
                let mut stmt = history
                    .prepare("SELECT item_json, created_at_ms FROM thread_items WHERE thread_id = ?1 ORDER BY rollout_ordinal")?;
                for row in stmt.query_map(params![id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?)))? {
                    let (json, ts) = row?;
                    if let Some(m) = serde_json::from_str::<Value>(&json).ok().and_then(|v| item_message(&v, ts)) {
                        messages.push(m);
                    }
                }
            }
        }
        let rollout = Path::new(&t.rollout_path);
        if messages.is_empty() && rollout.is_file() {
            read_jsonl(rollout, |v| {
                if v["type"].as_str() == Some("response_item") {
                    let ts = v["timestamp"].as_str().and_then(parse_rfc3339_ms);
                    if let Some(m) = rollout_message(&v["payload"], ts) {
                        messages.push(m);
                    }
                }
            })
            .with_context(|| crate::t!("读取 rollout 失败：{}", "Failed to read rollout: {}", rollout.display()))?;
            meta.source_path = Some(t.rollout_path.clone());
        }
        if messages.is_empty() {
            meta.content_level = ContentLevel::Preview;
            if !t.first_user_message.trim().is_empty() {
                messages.push(Message { role: Role::User, ts: Some(t.created_at), blocks: vec![Block::Text { text: t.first_user_message.clone() }] });
            }
            if !t.preview.trim().is_empty() && t.preview != t.first_user_message {
                messages.push(Message { role: Role::System, ts: Some(t.updated_at), blocks: vec![Block::Text { text: t.preview.clone() }] });
            }
        }

        let user_texts: Vec<String> =
            messages.iter().filter(|m| m.role == Role::User).map(|m| m.text()).filter(|t| !t.trim().is_empty()).collect();
        meta.user_message_count = user_texts.len() as u32;
        meta.first_prompt = Some(t.first_user_message)
            .filter(|f| !f.trim().is_empty())
            .or_else(|| user_texts.first().cloned())
            .unwrap_or_default();
        meta.title = t
            .name
            .filter(|n| !n.trim().is_empty())
            .or(Some(t.title).filter(|x| !x.trim().is_empty()))
            .unwrap_or_else(|| truncate_chars(&meta.first_prompt, TITLE_FROM_PROMPT_CHARS));
        meta.message_count = messages.len() as u32;
        Ok(ParsedSession { meta, messages })
    }

    fn resume_args(&self, meta: &SessionMeta) -> Vec<String> {
        vec!["resume".to_string(), meta.native_id.clone()]
    }

    fn fork_args(&self, meta: &SessionMeta) -> Result<Vec<String>> {
        Ok(vec!["fork".to_string(), meta.native_id.clone()])
    }

    fn new_session_args(&self, prompt: &str, _handoff_dir: &Path) -> Vec<String> {
        vec![prompt.to_string()]
    }

    /// 通过官方命令归档，不写入 Codex 正在使用的数据库。
    fn trash_plan(&self, meta: &SessionMeta) -> Result<Option<TrashPlan>> {
        let state_db = latest_db(&self.home, "state")?.ok_or_else(|| anyhow::anyhow!(crate::i18n::tr("找不到 Codex 状态库", "Codex state database not found")))?;
        Ok(Some(TrashPlan { steps: vec![StepKind::CodexArchive { thread_id: meta.native_id.clone(), state_db }] }))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    /// 测试用的最小 Codex 数据目录。
    pub struct Fixture {
        pub dir: tempfile::TempDir,
        pub state: Connection,
        pub history: Connection,
    }

    pub fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let state = Connection::open(dir.path().join("state_5.sqlite")).unwrap();
        state
            .execute_batch(
                "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT NOT NULL, created_at INTEGER NOT NULL,
                   updated_at INTEGER NOT NULL, source TEXT NOT NULL, cwd TEXT NOT NULL, title TEXT NOT NULL,
                   archived INTEGER NOT NULL DEFAULT 0, git_branch TEXT, first_user_message TEXT NOT NULL DEFAULT '',
                   model TEXT, created_at_ms INTEGER, updated_at_ms INTEGER, preview TEXT NOT NULL DEFAULT '', name TEXT);
                 CREATE TABLE thread_spawn_edges (parent_thread_id TEXT NOT NULL, child_thread_id TEXT NOT NULL PRIMARY KEY,
                   status TEXT NOT NULL);",
            )
            .unwrap();
        let history = Connection::open(dir.path().join("thread_history_1.sqlite")).unwrap();
        history
            .execute_batch(
                "CREATE TABLE thread_items (thread_id TEXT NOT NULL, turn_id TEXT NOT NULL, item_id TEXT NOT NULL,
                   rollout_ordinal INTEGER NOT NULL, created_at_ms INTEGER NOT NULL, item_json TEXT NOT NULL,
                   item_type TEXT NOT NULL DEFAULT '', updated_at_ordinal INTEGER NOT NULL DEFAULT 0);
                 CREATE TABLE thread_history_projection_state (thread_id TEXT PRIMARY KEY,
                   next_rollout_byte_offset INTEGER NOT NULL, next_rollout_ordinal INTEGER NOT NULL);",
            )
            .unwrap();
        Fixture { dir, state, history }
    }

    impl Fixture {
        pub fn add_thread(&self, id: &str, title: &str, first: &str, source: &str, rollout: &str) {
            self.state
                .execute(
                    "INSERT INTO threads (id, rollout_path, created_at, updated_at, source, cwd, title, git_branch,
                       first_user_message, model, created_at_ms, updated_at_ms, preview)
                     VALUES (?1, ?2, 1795755600, 1795755700, ?3, '/work/codex', ?4, 'dev', ?5, 'gpt-5', 1795755600000,
                       1795755700000, '预览文本')",
                    params![id, rollout, source, title, first],
                )
                .unwrap();
        }

        pub fn add_item(&self, thread: &str, ordinal: i64, item: Value) {
            let kind = item["type"].as_str().unwrap().to_string();
            self.history
                .execute(
                    "INSERT INTO thread_items (thread_id, turn_id, item_id, rollout_ordinal, created_at_ms, item_json,
                       item_type, updated_at_ordinal) VALUES (?1, 't', ?2, ?3, ?4, ?5, ?6, ?3)",
                    params![thread, format!("i{ordinal}"), ordinal, 1795755600000_i64 + ordinal, item.to_string(), kind],
                )
                .unwrap();
        }

        pub fn source(&self) -> CodexSource {
            CodexSource::new(self.dir.path().to_path_buf())
        }
    }

    fn load(src: &CodexSource, id: &str) -> ParsedSession {
        let stub = src.scan().unwrap().into_iter().find(|s| s.native_id == id).unwrap();
        src.load(&stub).unwrap()
    }

    #[test]
    fn latest_db_picks_highest_version() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["state_4.sqlite", "state_12.sqlite", "state_5.sqlite-wal", "goals_1.sqlite"] {
            std::fs::write(dir.path().join(name), "").unwrap();
        }
        assert_eq!(latest_db(dir.path(), "state").unwrap().unwrap(), dir.path().join("state_12.sqlite"));
        assert!(latest_db(dir.path(), "thread_history").unwrap().is_none());
    }

    #[test]
    fn load_from_thread_items() {
        let fx = fixture();
        fx.add_thread("th1", "自动标题", "修复登录问题", "cli", "/nope.jsonl");
        fx.add_item("th1", 1, json!({"type":"userMessage","id":"u","content":[{"type":"text","text":"修复登录问题"}]}));
        fx.add_item("th1", 2, json!({"type":"reasoning","id":"r","summary":["先看日志"],"content":[]}));
        fx.add_item("th1", 3, json!({"type":"commandExecution","id":"c","command":"cat app.log","aggregatedOutput":"ERROR x","exitCode":1}));
        fx.add_item("th1", 4, json!({"type":"agentMessage","id":"a","text":"已修复"}));
        let s = load(&fx.source(), "th1");
        assert_eq!(s.meta.title, "自动标题");
        assert_eq!(s.meta.cwd.as_deref(), Some("/work/codex"));
        assert_eq!(s.meta.git_branch.as_deref(), Some("dev"));
        assert_eq!(s.meta.model.as_deref(), Some("gpt-5"));
        assert_eq!(s.meta.updated_at, Some(1795755700000));
        assert_eq!(s.meta.first_prompt, "修复登录问题");
        assert_eq!(s.meta.content_level, ContentLevel::Full);
        assert_eq!(s.meta.user_message_count, 1);
        let texts: Vec<String> = s.messages.iter().map(|m| m.text()).collect();
        assert_eq!(texts, vec!["修复登录问题", "", "", "已修复"]);
        assert_eq!(s.messages[1].blocks, vec![Block::Thinking { text: "先看日志".into() }]);
        assert_eq!(
            s.messages[2].blocks,
            vec![
                Block::ToolCall { name: "shell".into(), input: "cat app.log".into() },
                Block::ToolResult { output: "ERROR x".into(), is_error: true },
            ]
        );
    }

    #[test]
    fn name_wins_over_title() {
        let fx = fixture();
        fx.add_thread("th1", "自动标题", "问题", "cli", "/nope.jsonl");
        fx.state.execute("UPDATE threads SET name = '我的命名' WHERE id = 'th1'", []).unwrap();
        assert_eq!(load(&fx.source(), "th1").meta.title, "我的命名");
    }

    #[test]
    fn load_falls_back_to_rollout() {
        let fx = fixture();
        let rollout = fx.dir.path().join("rollout.jsonl");
        let lines = [
            json!({"type":"session_meta","payload":{"id":"th2"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"developer","content":[{"type":"input_text","text":"系统指令"}]}}),
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<environment_context>cwd</environment_context>"}]}}),
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"写个脚本"}]}}),
            json!({"type":"response_item","payload":{"type":"custom_tool_call","name":"apply_patch","input":"*** Begin Patch"}}),
            json!({"type":"response_item","payload":{"type":"custom_tool_call_output","output":[{"type":"text","text":"ok"}]}}),
            json!({"type":"response_item","payload":{"type":"function_call","name":"shell","arguments":"{\"cmd\":\"ls\"}"}}),
            json!({"type":"response_item","payload":{"type":"function_call_output","output":"a b"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"写好了"}]}}),
        ];
        std::fs::write(&rollout, lines.iter().map(|l| l.to_string() + "\n").collect::<String>()).unwrap();
        fx.add_thread("th2", "t", "写个脚本", "cli", rollout.to_str().unwrap());
        let s = load(&fx.source(), "th2");
        assert_eq!(s.meta.content_level, ContentLevel::Full);
        let roles: Vec<Role> = s.messages.iter().map(|m| m.role).collect();
        assert_eq!(roles, vec![Role::System, Role::User, Role::Assistant, Role::Assistant, Role::Assistant, Role::Assistant, Role::Assistant]);
        assert_eq!(s.messages[1].text(), "写个脚本");
        assert_eq!(s.messages[3].blocks, vec![Block::ToolResult { output: "ok".into(), is_error: false }]);
        assert_eq!(s.messages[6].text(), "写好了");
        assert_eq!(s.meta.user_message_count, 1);
    }

    #[test]
    fn preview_only_when_no_content() {
        let fx = fixture();
        fx.add_thread("th3", "t", "只剩首条提问", "cli", "/missing/rollout.jsonl");
        let s = load(&fx.source(), "th3");
        assert_eq!(s.meta.content_level, ContentLevel::Preview);
        assert_eq!(s.messages[0].text(), "只剩首条提问");
        assert_eq!(s.messages[1].text(), "预览文本");
    }

    #[test]
    fn parent_from_spawn_edges() {
        let fx = fixture();
        fx.add_thread("parent", "t", "p", "cli", "/x");
        fx.add_thread("child", "t", "c", "{\"subagent\":{\"thread_spawn\":{}}}", "/x");
        fx.add_thread("review", "t", "r", "{\"subagent\":\"review\"}", "/x");
        fx.state.execute("INSERT INTO thread_spawn_edges VALUES ('parent','child','done')", []).unwrap();
        let src = fx.source();
        let child = load(&src, "child");
        assert!(child.meta.is_subagent);
        assert_eq!(child.meta.parent_native_id.as_deref(), Some("parent"));
        assert!(load(&src, "review").meta.is_subagent);
        assert!(!load(&src, "parent").meta.is_subagent);
    }

    #[test]
    fn archived_flag() {
        let fx = fixture();
        fx.add_thread("th1", "t", "p", "cli", "/x");
        fx.state.execute("UPDATE threads SET archived = 1", []).unwrap();
        assert!(load(&fx.source(), "th1").meta.archived);
    }

    #[test]
    fn scan_fingerprint_changes_when_items_change() {
        let fx = fixture();
        fx.add_thread("th1", "t", "p", "cli", "/x");
        let src = fx.source();
        let before = src.scan().unwrap()[0].fingerprint.clone();
        fx.add_item("th1", 1, json!({"type":"agentMessage","id":"a","text":"新内容"}));
        assert_ne!(before, src.scan().unwrap()[0].fingerprint);
    }

    #[test]
    fn missing_history_db_is_empty_not_error() {
        let fx = fixture();
        fx.add_thread("th1", "t", "p", "cli", "/x");
        drop(fx.history);
        std::fs::remove_file(fx.dir.path().join("thread_history_1.sqlite")).unwrap();
        let src = CodexSource::new(fx.dir.path().to_path_buf());
        assert_eq!(src.scan().unwrap().len(), 1);
        assert_eq!(load(&src, "th1").meta.content_level, ContentLevel::Preview);
    }

    #[test]
    fn unreadable_home_is_scan_error() {
        use std::os::unix::fs::PermissionsExt;
        let fx = fixture();
        fx.add_thread("th1", "t", "p", "cli", "/x");
        let src = fx.source();
        std::fs::set_permissions(fx.dir.path(), std::fs::Permissions::from_mode(0o000)).unwrap();
        let result = src.scan();
        std::fs::set_permissions(fx.dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(result.is_err(), "目录无法读取时不能当作没有会话");
    }

    #[test]
    fn scan_without_state_db_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        assert!(CodexSource::new(dir.path().to_path_buf()).scan().unwrap().is_empty());
    }
}
