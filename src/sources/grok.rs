//! Grok Build 适配器：`~/.grok/sessions/<URL 编码的目录>/<会话ID>/`。

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::Value;

use super::{Source, content_text, dir_present, is_absent, file_fingerprint, non_empty, parse_rfc3339_ms, read_jsonl, truncate_chars};
use super::move_step;
use crate::model::{Agent, Block, Detection, Message, ParsedSession, Role, SessionMeta, SessionStub};
use crate::trash::TrashPlan;

const TITLE_FROM_PROMPT_CHARS: usize = 80;
/// 以用户身份写入、实为 Grok Build 补充的环境信息的开头；这些消息记为系统消息。
const INJECTED_PREFIXES: [&str; 1] = ["<user_info>"];

/// Grok Build 数据源。
pub struct GrokSource {
    home: PathBuf,
}

impl GrokSource {
    /// `home` 为 Grok 数据根目录(默认 `~/.grok`)。
    pub fn new(home: PathBuf) -> GrokSource {
        GrokSource { home }
    }

    fn sessions_dir(&self) -> PathBuf {
        self.home.join("sessions")
    }
}

impl Source for GrokSource {
    fn agent(&self) -> Agent {
        Agent::Grok
    }

    fn detect(&self) -> Detection {
        Detection { home: self.home.clone(), exists: self.sessions_dir().is_dir() }
    }

    fn scan(&self) -> Result<Vec<SessionStub>> {
        let root = self.sessions_dir();
        if !dir_present(&root)? {
            return Ok(Vec::new());
        }
        let mut stubs = Vec::new();
        for project in std::fs::read_dir(&root).with_context(|| crate::t!("读取目录失败：{}", "Failed to read directory: {}", root.display()))? {
            let project = project?;
            if !project.file_type()?.is_dir() {
                continue;
            }
            for entry in std::fs::read_dir(project.path())? {
                let dir = entry?.path();
                let summary = dir.join("summary.json");
                let summary_fp = match file_fingerprint(&summary) {
                    Ok(fp) => fp,
                    Err(e) if is_absent(&e) => continue,
                    Err(e) => return Err(e).with_context(|| crate::t!("读取文件失败：{}", "Failed to read file: {}", summary.display())),
                };
                let Some(id) = dir.file_name().and_then(|n| n.to_str()).map(str::to_string) else { continue };
                let history_fp = file_fingerprint(&dir.join("chat_history.jsonl")).unwrap_or_else(|_| "-".into());
                stubs.push(SessionStub { native_id: id, fingerprint: format!("{summary_fp}|{history_fp}"), location: dir });
            }
        }
        Ok(stubs)
    }

    fn load(&self, stub: &SessionStub) -> Result<ParsedSession> {
        let dir = &stub.location;
        let summary_path = dir.join("summary.json");
        let summary: Value = serde_json::from_slice(
            &std::fs::read(&summary_path).with_context(|| crate::t!("读取文件失败：{}", "Failed to read file: {}", summary_path.display()))?,
        )
        .with_context(|| crate::t!("解析失败：{}", "Failed to parse: {}", summary_path.display()))?;

        let mut meta = SessionMeta::new(Agent::Grok, stub.native_id.clone());
        meta.cwd = non_empty(&summary["info"]["cwd"]);
        meta.git_branch = non_empty(&summary["head_branch"]);
        meta.model = non_empty(&summary["current_model_id"]);
        meta.created_at = summary["created_at"].as_str().and_then(parse_rfc3339_ms);
        meta.updated_at = summary["updated_at"].as_str().and_then(parse_rfc3339_ms);
        meta.source_path = Some(dir.to_string_lossy().into_owned());

        let mut messages = Vec::new();
        let history = dir.join("chat_history.jsonl");
        if history.is_file() {
            read_jsonl(&history, |v| {
                if let Some(m) = history_message(&v) {
                    messages.push(m);
                }
            })
            .with_context(|| crate::t!("读取会话失败：{}", "Failed to read session: {}", history.display()))?;
        }
        let user_texts: Vec<String> =
            messages.iter().filter(|m| m.role == Role::User).map(|m| m.text()).filter(|t| !t.trim().is_empty()).collect();
        meta.user_message_count = user_texts.len() as u32;
        meta.first_prompt = user_texts.first().cloned().unwrap_or_default();
        meta.title = non_empty(&summary["generated_title"])
            .or_else(|| non_empty(&summary["session_summary"]))
            .unwrap_or_else(|| truncate_chars(&meta.first_prompt, TITLE_FROM_PROMPT_CHARS));
        meta.message_count = messages.len() as u32;
        Ok(ParsedSession { meta, messages })
    }

    fn resume_args(&self, meta: &SessionMeta) -> Vec<String> {
        vec!["--resume".to_string(), meta.native_id.clone()]
    }

    fn fork_args(&self, meta: &SessionMeta) -> Result<Vec<String>> {
        Ok(vec!["--resume".to_string(), meta.native_id.clone(), "--fork-session".to_string()])
    }

    fn new_session_args(&self, prompt: &str, _handoff_dir: &Path) -> Vec<String> {
        vec![prompt.to_string()]
    }

    /// 移动整个会话目录。
    fn trash_plan(&self, meta: &SessionMeta) -> Result<Option<TrashPlan>> {
        let dir = PathBuf::from(meta.source_path.as_deref().unwrap_or_default());
        let steps = if dir.is_dir() { vec![move_step(&dir)] } else { Vec::new() };
        Ok(Some(TrashPlan { steps }))
    }
}

/// `chat_history.jsonl` 的一行转换为信息；系统提示词不收录。
fn history_message(v: &Value) -> Option<Message> {
    let (role, blocks) = match v["type"].as_str()? {
        "user" => {
            let text = content_text(&v["content"]);
            if text.trim().is_empty() {
                return None;
            }
            let injected = INJECTED_PREFIXES.iter().any(|p| text.trim_start().starts_with(p));
            let role = if v["synthetic_reason"].is_null() && !injected { Role::User } else { Role::System };
            (role, vec![Block::Text { text }])
        }
        "assistant" => {
            let mut blocks: Vec<Block> = non_empty(&v["content"]).map(|text| Block::Text { text }).into_iter().collect();
            for call in v["tool_calls"].as_array().into_iter().flatten() {
                blocks.push(Block::ToolCall {
                    name: call["name"].as_str().unwrap_or("tool").to_string(),
                    input: call["arguments"].as_str().map(str::to_string).unwrap_or_else(|| call["arguments"].to_string()),
                });
            }
            (Role::Assistant, blocks)
        }
        "reasoning" => {
            let text = content_text(&v["summary"]);
            (Role::Assistant, vec![Block::Thinking { text }])
        }
        "tool_result" => (Role::Assistant, vec![Block::ToolResult { output: content_text(&v["content"]), is_error: false }]),
        _ => return None,
    };
    let blocks: Vec<Block> = blocks
        .into_iter()
        .filter(|b| !matches!(b, Block::Text { text } | Block::Thinking { text } if text.trim().is_empty()))
        .collect();
    if blocks.is_empty() {
        return None;
    }
    Some(Message { role, ts: None, blocks })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    /// 构造一个 Grok 会话目录，返回会话目录路径。
    pub fn make_session(home: &Path, id: &str, summary: Value, history: &[Value]) -> PathBuf {
        let dir = home.join("sessions/%2Fwork%2Fgrok").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("summary.json"), summary.to_string()).unwrap();
        let body: String = history.iter().map(|l| l.to_string() + "\n").collect();
        std::fs::write(dir.join("chat_history.jsonl"), body).unwrap();
        dir
    }

    pub fn summary(id: &str) -> Value {
        json!({"info":{"id":id,"cwd":"/work/grok"},"generated_title":"生成的标题","session_summary":"会话摘要",
               "created_at":"2026-10-21T09:56:51.414066Z","updated_at":"2026-10-22T00:54:07.686370Z",
               "head_branch":"master","current_model_id":"grok-4.7"})
    }

    fn load_one(home: &Path) -> ParsedSession {
        let src = GrokSource::new(home.to_path_buf());
        let stubs = src.scan().unwrap();
        src.load(&stubs[0]).unwrap()
    }

    #[test]
    fn scan_finds_summary_json() {
        let dir = tempfile::tempdir().unwrap();
        make_session(dir.path(), "01a1", summary("01a1"), &[]);
        std::fs::create_dir_all(dir.path().join("sessions/%2Fwork%2Fgrok/not-a-session")).unwrap();
        std::fs::write(dir.path().join("sessions/session_search.sqlite"), "").unwrap();
        let stubs = GrokSource::new(dir.path().to_path_buf()).scan().unwrap();
        assert_eq!(stubs.len(), 1);
        assert_eq!(stubs[0].native_id, "01a1");
    }

    #[test]
    fn load_meta_from_summary() {
        let dir = tempfile::tempdir().unwrap();
        make_session(dir.path(), "01a1", summary("01a1"), &[json!({"type":"user","content":[{"type":"text","text":"开始"}]})]);
        let s = load_one(dir.path());
        assert_eq!(s.meta.title, "生成的标题");
        assert_eq!(s.meta.cwd.as_deref(), Some("/work/grok"));
        assert_eq!(s.meta.git_branch.as_deref(), Some("master"));
        assert_eq!(s.meta.model.as_deref(), Some("grok-4.7"));
        assert_eq!(s.meta.created_at, parse_rfc3339_ms("2026-10-21T09:56:51.414066Z"));
        assert_eq!(s.meta.updated_at, parse_rfc3339_ms("2026-10-22T00:54:07.686370Z"));
        assert_eq!(s.meta.first_prompt, "开始");
    }

    #[test]
    fn title_falls_back_to_session_summary() {
        let dir = tempfile::tempdir().unwrap();
        let mut sm = summary("01a1");
        sm["generated_title"] = Value::Null;
        make_session(dir.path(), "01a1", sm, &[]);
        assert_eq!(load_one(dir.path()).meta.title, "会话摘要");
    }

    #[test]
    fn chat_history_blocks() {
        let dir = tempfile::tempdir().unwrap();
        make_session(dir.path(), "01a1", summary("01a1"), &[
            json!({"type":"system","content":"你是 Grok"}),
            json!({"type":"user","content":[{"type":"text","text":"读一下文件"}],"prompt_index":0}),
            json!({"type":"reasoning","summary":[{"type":"summary_text","text":"准备读取"}]}),
            json!({"type":"assistant","content":"好的","tool_calls":[{"id":"t1","name":"read_file","arguments":"{\"path\":\"a\"}"}]}),
            json!({"type":"tool_result","tool_call_id":"t1","content":"文件内容"}),
        ]);
        let s = load_one(dir.path());
        assert_eq!(s.messages.len(), 4);
        assert_eq!(s.messages[1].blocks, vec![Block::Thinking { text: "准备读取".into() }]);
        assert_eq!(
            s.messages[2].blocks,
            vec![Block::Text { text: "好的".into() }, Block::ToolCall { name: "read_file".into(), input: "{\"path\":\"a\"}".into() }]
        );
        assert_eq!(s.messages[3].blocks, vec![Block::ToolResult { output: "文件内容".into(), is_error: false }]);
    }

    #[test]
    fn synthetic_user_not_counted() {
        let dir = tempfile::tempdir().unwrap();
        make_session(dir.path(), "01a1", summary("01a1"), &[
            json!({"type":"user","content":[{"type":"text","text":"系统补充"}],"synthetic_reason":"recap"}),
            json!({"type":"user","content":[{"type":"text","text":"真正的提问"}]}),
        ]);
        let s = load_one(dir.path());
        assert_eq!(s.meta.user_message_count, 1);
        assert_eq!(s.meta.first_prompt, "真正的提问");
        assert_eq!(s.messages[0].role, Role::System);
    }

    #[test]
    fn user_info_is_system() {
        let dir = tempfile::tempdir().unwrap();
        make_session(dir.path(), "01a1", summary("01a1"), &[
            json!({"type":"user","content":[{"type":"text","text":"<user_info>\nOS Version: macos\n</user_info>"}]}),
            json!({"type":"user","content":[{"type":"text","text":"<user_query>真问题</user_query>"}]}),
        ]);
        let s = load_one(dir.path());
        assert_eq!(s.messages[0].role, Role::System);
        assert_eq!(s.messages[1].role, Role::User);
        assert_eq!(s.meta.user_message_count, 1);
    }

    #[test]
    fn unreadable_session_dir_is_scan_error() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let sdir = make_session(dir.path(), "01a1", summary("01a1"), &[]);
        std::fs::set_permissions(&sdir, std::fs::Permissions::from_mode(0o000)).unwrap();
        let result = GrokSource::new(dir.path().to_path_buf()).scan();
        std::fs::set_permissions(&sdir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(result.is_err(), "会话目录无法读取时不能当作会话已消失");
    }

    #[test]
    fn bad_utf8_line_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let sdir = make_session(dir.path(), "01a1", summary("01a1"), &[json!({"type":"user","content":"第一句"})]);
        let mut body = std::fs::read(sdir.join("chat_history.jsonl")).unwrap();
        body.extend_from_slice(b"\xff\xfe\n");
        body.extend_from_slice(format!("{}\n", json!({"type":"assistant","content":"回答"})).as_bytes());
        std::fs::write(sdir.join("chat_history.jsonl"), body).unwrap();
        assert_eq!(load_one(dir.path()).messages.len(), 2);
    }
}
