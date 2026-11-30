//! Claude Code 适配器：`~/.claude/projects/<编码目录>/<会话ID>.jsonl`。

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::Value;

use super::{Source, content_text, dir_present, file_fingerprint, non_empty, parse_rfc3339_ms, read_jsonl, truncate_chars};
use super::move_step;
use crate::model::{Agent, Block, Detection, Message, ParsedSession, Role, SessionMeta, SessionStub};
use crate::trash::TrashPlan;

/// 标题缺失时用首条提问生成标题的长度。
const TITLE_FROM_PROMPT_CHARS: usize = 80;
/// 以用户身份写入、实为 Claude Code 生成的内容(命令输出、通知等)的开头；这些消息记为系统消息。
const INJECTED_PREFIXES: [&str; 6] =
    ["<local-command-stdout>", "<local-command-caveat>", "<task-notification>", "Caveat:", "<bash-stdout>", "<bash-stderr>"];

/// Claude Code 数据源。
pub struct ClaudeSource {
    home: PathBuf,
}

impl ClaudeSource {
    /// `home` 为 Claude Code 数据根目录(默认 `~/.claude`)。
    pub fn new(home: PathBuf) -> ClaudeSource {
        ClaudeSource { home }
    }

    fn projects_dir(&self) -> PathBuf {
        self.home.join("projects")
    }
}

impl Source for ClaudeSource {
    fn agent(&self) -> Agent {
        Agent::Claude
    }

    fn detect(&self) -> Detection {
        Detection { home: self.home.clone(), exists: self.projects_dir().is_dir() }
    }

    fn scan(&self) -> Result<Vec<SessionStub>> {
        let dir = self.projects_dir();
        if !dir_present(&dir)? {
            return Ok(Vec::new());
        }
        let mut stubs = Vec::new();
        for project in std::fs::read_dir(&dir).with_context(|| crate::t!("读取目录失败：{}", "Failed to read directory: {}", dir.display()))? {
            let project = project?;
            if !project.file_type()?.is_dir() {
                continue;
            }
            for entry in std::fs::read_dir(project.path())? {
                let path = entry?.path();
                if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                    continue;
                }
                let Some(id) = path.file_stem().and_then(|s| s.to_str()).map(str::to_string) else { continue };
                match file_fingerprint(&path) {
                    Ok(fingerprint) => stubs.push(SessionStub { native_id: id, fingerprint, location: path }),
                    // 扫描期间被删除的文件不算扫描失败。
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e).with_context(|| crate::t!("读取文件失败：{}", "Failed to read file: {}", path.display())),
                }
            }
        }
        Ok(stubs)
    }

    fn load(&self, stub: &SessionStub) -> Result<ParsedSession> {
        let mut meta = SessionMeta::new(Agent::Claude, stub.native_id.clone());
        meta.source_path = Some(stub.location.to_string_lossy().into_owned());
        let mut messages: Vec<Message> = Vec::new();
        let mut last_assistant_id: Option<String> = None;
        let (mut custom_title, mut ai_title) = (None, None);

        read_jsonl(&stub.location, |v| {
            match v["type"].as_str() {
                Some("custom-title") => custom_title = v["customTitle"].as_str().map(str::to_string),
                Some("ai-title") => ai_title = v["aiTitle"].as_str().map(str::to_string),
                Some(kind @ ("user" | "assistant")) => {
                    if v["isMeta"].as_bool() == Some(true) || v["isSidechain"].as_bool() == Some(true) {
                        return;
                    }
                    let ts = v["timestamp"].as_str().and_then(parse_rfc3339_ms);
                    if let Some(ts) = ts {
                        meta.created_at = Some(meta.created_at.map_or(ts, |c| c.min(ts)));
                        meta.updated_at = Some(meta.updated_at.map_or(ts, |u| u.max(ts)));
                    }
                    if meta.cwd.is_none() {
                        meta.cwd = non_empty(&v["cwd"]);
                    }
                    if meta.git_branch.is_none() {
                        meta.git_branch = non_empty(&v["gitBranch"]);
                    }
                    let msg = &v["message"];
                    let blocks = content_blocks(&msg["content"]);
                    if blocks.is_empty() {
                        return;
                    }
                    if kind == "assistant" {
                        if let Some(model) = non_empty(&msg["model"]).filter(|m| !m.starts_with('<')) {
                            meta.model = Some(model);
                        }
                        let id = msg["id"].as_str().map(str::to_string);
                        // 流式写入时同一条助手回复会拆成多行，按 message.id 合并。
                        if id.is_some()
                            && id == last_assistant_id
                            && let Some(last) = messages.last_mut()
                        {
                            last.blocks.extend(blocks);
                            return;
                        }
                        last_assistant_id = id;
                        messages.push(Message { role: Role::Assistant, ts, blocks });
                        return;
                    }
                    last_assistant_id = None;
                    // 上下文压缩摘要以用户身份写入，但不是用户输入。
                    let human = v["origin"]["kind"].as_str().is_none_or(|k| k == "human")
                        && v["isCompactSummary"].as_bool() != Some(true);
                    let mut message = Message { role: Role::System, ts, blocks };
                    let injected = INJECTED_PREFIXES.iter().any(|p| message.text().trim_start().starts_with(p));
                    if human && !injected {
                        message.role = Role::User;
                    }
                    let role = message.role;
                    if role == Role::User && message.blocks.iter().any(|b| matches!(b, Block::Text { .. })) {
                        meta.user_message_count += 1;
                        if meta.first_prompt.is_empty()
                            && let Some(p) = prompt_from_user_text(&message.text())
                        {
                            meta.first_prompt = p;
                        }
                    }
                    messages.push(message);
                }
                _ => {}
            }
        })
        .with_context(|| crate::t!("读取会话失败：{}", "Failed to read session: {}", stub.location.display()))?;

        meta.title = custom_title
            .or(ai_title)
            .filter(|t| !t.trim().is_empty())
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

    /// 移动会话文件与同名目录(子代理记录、工具结果)。
    fn trash_plan(&self, meta: &SessionMeta) -> Result<Option<TrashPlan>> {
        let file = PathBuf::from(meta.source_path.as_deref().unwrap_or_default());
        let mut steps = Vec::new();
        if file.is_file() {
            steps.push(move_step(&file));
        }
        let dir = file.with_file_name(&meta.native_id);
        if dir.is_dir() {
            steps.push(move_step(&dir));
        }
        Ok(Some(TrashPlan { steps }))
    }
}

/// 把 `message.content`(字符串或块数组)转换为内容块；图片等无文本的块忽略。
fn content_blocks(content: &Value) -> Vec<Block> {
    match content {
        Value::String(s) if !s.trim().is_empty() => vec![Block::Text { text: s.clone() }],
        Value::Array(items) => items
            .iter()
            .filter_map(|item| {
                let kind = item["type"].as_str()?;
                match kind {
                    "text" => non_empty(&item["text"]).map(|text| Block::Text { text }),
                    "thinking" => non_empty(&item["thinking"]).map(|text| Block::Thinking { text }),
                    "tool_use" | "server_tool_use" => Some(Block::ToolCall {
                        name: item["name"].as_str().unwrap_or("tool").to_string(),
                        input: item["input"].to_string(),
                    }),
                    k if k == "tool_result" || k.ends_with("_tool_result") => Some(Block::ToolResult {
                        output: content_text(&item["content"]),
                        is_error: item["is_error"].as_bool().unwrap_or(false),
                    }),
                    _ => None,
                }
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// 从用户正文提取可作为首条提问的文本；斜杠命令还原为“/命令 参数”，空白正文返回 None。
/// 命令输出、任务通知等已按 `INJECTED_PREFIXES` 记为系统消息，不会传到这里。
fn prompt_from_user_text(text: &str) -> Option<String> {
    let t = text.trim();
    if t.is_empty() {
        return None;
    }
    if let Some(name) = between(t, "<command-name>", "</command-name>") {
        let args = between(t, "<command-args>", "</command-args>").unwrap_or_default();
        return Some(format!("{} {}", name.trim(), args.trim()).trim().to_string());
    }
    Some(t.to_string())
}

fn between<'a>(s: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let start = s.find(open)? + open.len();
    let end = s[start..].find(close)? + start;
    Some(&s[start..end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;

    fn write_lines(path: &Path, lines: &[Value]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut f = std::fs::File::create(path).unwrap();
        for l in lines {
            writeln!(f, "{l}").unwrap();
        }
    }

    fn user(text: Value, ts: &str) -> Value {
        json!({"type":"user","cwd":"/work/proj","gitBranch":"main","timestamp":ts,
               "origin":{"kind":"human"},"message":{"role":"user","content":text}})
    }

    fn assistant(id: &str, content: Value, ts: &str) -> Value {
        json!({"type":"assistant","timestamp":ts,
               "message":{"id":id,"role":"assistant","model":"claude-opus-5-5","content":content}})
    }

    /// 构造包含一个会话的 Claude 数据目录，返回 (临时目录, 数据源, 会话文件)。
    fn fixture(lines: &[Value]) -> (tempfile::TempDir, ClaudeSource, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("projects/-work-proj/11111111-2222.jsonl");
        write_lines(&file, lines);
        let src = ClaudeSource::new(dir.path().to_path_buf());
        (dir, src, file)
    }

    fn load_one(src: &ClaudeSource) -> ParsedSession {
        let stubs = src.scan().unwrap();
        src.load(&stubs[0]).unwrap()
    }

    #[test]
    fn scan_lists_top_level_jsonl_only() {
        let (dir, src, _) = fixture(&[user(json!("你好"), "2026-11-27T01:00:00Z")]);
        write_lines(&dir.path().join("projects/-work-proj/11111111-2222/subagents/agent-a.jsonl"), &[json!({})]);
        std::fs::write(dir.path().join("projects/-work-proj/notes.txt"), "x").unwrap();
        let stubs = src.scan().unwrap();
        assert_eq!(stubs.len(), 1);
        assert_eq!(stubs[0].native_id, "11111111-2222");
        assert!(src.detect().exists);
    }

    #[test]
    fn unreadable_home_is_scan_error() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, src, _) = fixture(&[user(json!("你好"), "2026-11-27T01:00:00Z")]);
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o000)).unwrap();
        let result = src.scan();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(result.is_err());
    }

    #[test]
    fn load_extracts_meta() {
        let (_d, src, file) = fixture(&[
            json!({"type":"permission-mode","permissionMode":"default","sessionId":"x"}),
            user(json!("帮我看看这个问题"), "2026-11-27T01:00:00Z"),
            assistant("m1", json!([{"type":"text","text":"好的"}]), "2026-11-27T01:00:05Z"),
        ]);
        let s = load_one(&src);
        assert_eq!(s.meta.cwd.as_deref(), Some("/work/proj"));
        assert_eq!(s.meta.git_branch.as_deref(), Some("main"));
        assert_eq!(s.meta.model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(s.meta.created_at, parse_rfc3339_ms("2026-11-27T01:00:00Z"));
        assert_eq!(s.meta.updated_at, parse_rfc3339_ms("2026-11-27T01:00:05Z"));
        assert_eq!(s.meta.first_prompt, "帮我看看这个问题");
        assert_eq!(s.meta.title, "帮我看看这个问题");
        assert_eq!(s.meta.user_message_count, 1);
        assert_eq!(s.messages.len(), 2);
        assert_eq!(s.meta.source_path.as_deref(), Some(file.to_str().unwrap()));
    }

    #[test]
    fn custom_title_wins_over_ai_title() {
        let (_d, src, _) = fixture(&[
            user(json!("问题"), "2026-11-27T01:00:00Z"),
            json!({"type":"custom-title","customTitle":"我起的名字","sessionId":"x"}),
            json!({"type":"ai-title","aiTitle":"自动标题","sessionId":"x"}),
        ]);
        assert_eq!(load_one(&src).meta.title, "我起的名字");
        let (_d, src, _) = fixture(&[
            user(json!("问题"), "2026-11-27T01:00:00Z"),
            json!({"type":"ai-title","aiTitle":"旧标题","sessionId":"x"}),
            json!({"type":"ai-title","aiTitle":"新标题","sessionId":"x"}),
        ]);
        assert_eq!(load_one(&src).meta.title, "新标题");
    }

    #[test]
    fn non_human_origin_not_first_prompt() {
        let mut notice = user(json!("<task-notification>任务完成</task-notification>"), "2026-11-27T01:00:00Z");
        notice["origin"] = json!({"kind":"task-notification"});
        let mut meta = user(json!("Caveat: 内部说明"), "2026-11-27T01:00:01Z");
        meta["isMeta"] = json!(true);
        let mut side = user(json!("侧链"), "2026-11-27T01:00:01Z");
        side["isSidechain"] = json!(true);
        let (_d, src, _) = fixture(&[
            notice,
            meta,
            side,
            user(json!("<local-command-stdout>输出</local-command-stdout>"), "2026-11-27T01:00:02Z"),
            user(json!("<command-name>/init</command-name>\n<command-args>整理项目</command-args>"), "2026-11-27T01:00:03Z"),
            user(json!("<bash-input>ls</bash-input>"), "2026-11-27T01:00:04Z"),
            user(json!("<bash-stdout>ok</bash-stdout><bash-stderr></bash-stderr>"), "2026-11-27T01:00:05Z"),
        ]);
        let s = load_one(&src);
        assert_eq!(s.meta.first_prompt, "/init 整理项目");
        // 只有斜杠命令和 `!` 命令是用户输入；命令输出与通知都是机器内容。
        assert_eq!(s.meta.user_message_count, 2);
        let roles: Vec<Role> = s.messages.iter().map(|m| m.role).collect();
        assert_eq!(roles, vec![Role::System, Role::System, Role::User, Role::User, Role::System]);
    }

    #[test]
    fn compact_summary_is_system_not_first_prompt() {
        let mut summary = user(json!("This session is being continued from a previous conversation…"), "2026-11-27T01:00:00Z");
        summary["isCompactSummary"] = json!(true);
        let (_d, src, _) = fixture(&[summary, user(json!("真正的问题"), "2026-11-27T01:00:01Z")]);
        let s = load_one(&src);
        assert_eq!(s.messages[0].role, Role::System);
        assert_eq!(s.meta.first_prompt, "真正的问题");
        assert_eq!(s.meta.user_message_count, 1);
        assert_eq!(s.meta.title, "真正的问题");
    }

    #[test]
    fn blocks_mapping() {
        let (_d, src, _) = fixture(&[
            user(json!([{"type":"text","text":"运行一下"}]), "2026-11-27T01:00:00Z"),
            assistant("m1", json!([{"type":"thinking","thinking":"想一想","signature":"s"}]), "2026-11-27T01:00:01Z"),
            assistant("m1", json!([{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}}]), "2026-11-27T01:00:01Z"),
            user(json!([{"type":"tool_result","tool_use_id":"t1","content":"a.txt"}]), "2026-11-27T01:00:02Z"),
            user(json!([{"type":"tool_result","tool_use_id":"t2","is_error":true,
                         "content":[{"type":"text","text":"失败"}]}]), "2026-11-27T01:00:03Z"),
        ]);
        let s = load_one(&src);
        assert_eq!(s.messages.len(), 4, "同一 message.id 的助手记录合并为一条");
        assert_eq!(
            s.messages[1].blocks,
            vec![
                Block::Thinking { text: "想一想".into() },
                Block::ToolCall { name: "Bash".into(), input: "{\"command\":\"ls\"}".into() },
            ]
        );
        assert_eq!(s.messages[2].blocks, vec![Block::ToolResult { output: "a.txt".into(), is_error: false }]);
        assert_eq!(s.messages[3].blocks, vec![Block::ToolResult { output: "失败".into(), is_error: true }]);
        assert_eq!(s.meta.user_message_count, 1, "工具结果不计为用户提问");
    }

    #[test]
    fn bad_line_skipped_and_counted() {
        let (_d, src, file) = fixture(&[user(json!("第一句"), "2026-11-27T01:00:00Z")]);
        let mut f = std::fs::OpenOptions::new().append(true).open(&file).unwrap();
        f.write_all(b"{oops\n\xff\xfe\n").unwrap();
        writeln!(f, "{}", user(json!("第二句"), "2026-11-27T01:00:09Z")).unwrap();
        assert_eq!(load_one(&src).messages.len(), 2);
    }

    #[test]
    fn truncated_last_line_ignored() {
        let (_d, src, file) = fixture(&[user(json!("完整的一行"), "2026-11-27T01:00:00Z")]);
        let mut f = std::fs::OpenOptions::new().append(true).open(&file).unwrap();
        f.write_all("{\"type\":\"user\",\"message\":{\"content\":\"写到一半".as_bytes()).unwrap();
        assert_eq!(load_one(&src).messages.len(), 1);
    }

    #[test]
    fn very_long_line_parses() {
        let long = "长".repeat(500_000);
        let (_d, src, _) = fixture(&[user(json!(long), "2026-11-27T01:00:00Z")]);
        assert_eq!(load_one(&src).messages[0].text().chars().count(), 500_000);
    }

    #[test]
    fn title_falls_back_to_truncated_prompt() {
        let prompt = "问".repeat(200);
        let (_d, src, _) = fixture(&[user(json!(prompt), "2026-11-27T01:00:00Z")]);
        assert_eq!(load_one(&src).meta.title.chars().count(), TITLE_FROM_PROMPT_CHARS + 1);
    }
}
