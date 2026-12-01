//! 导出与交接文件(方案第 11 节)。

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{Datelike, Local, TimeZone};

use crate::i18n::{Lang, lang, tr};
use crate::index::{STATUS_MISSING, STATUS_TRASHED};
use crate::t;
use crate::model::{Agent, Block, ContentLevel, Message, Role, SessionMeta};

/// 导出与交接时工具输入、输出保留的字节数。
pub const TOOL_LIMIT_BYTES: usize = 2048;

/// 会话内容的完整度，页面、交接文件与启动提示词共用。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Completeness {
    Full,
    Preview,
    IndexedOnly,
    PreviewAndMissing,
}

impl Completeness {
    /// 由内容级别与索引状态判定完整度；原始会话已不存在或在回收区中时，只有索引中的正文。
    pub fn of(meta: &SessionMeta, status: &str) -> Completeness {
        match (meta.content_level, status == STATUS_MISSING || status == STATUS_TRASHED) {
            (ContentLevel::Full, false) => Completeness::Full,
            (ContentLevel::Full, true) => Completeness::IndexedOnly,
            (ContentLevel::Preview, false) => Completeness::Preview,
            (ContentLevel::Preview, true) => Completeness::PreviewAndMissing,
        }
    }

    /// 方案 11.2 表中的说明原文。
    pub fn note(self) -> &'static str {
        match self {
            Completeness::Full => tr("对话正文完整，工具输出已截断", "The conversation text is complete; tool output is truncated"),
            Completeness::Preview => tr("源会话只保留了预览片段，内容不完整", "The source session only kept preview snippets, so the content is incomplete"),
            Completeness::IndexedOnly => tr(
                "原始会话已不存在或在回收区中，只有已索引的对话正文，不含工具调用",
                "The original session no longer exists or is in the trash; only the indexed conversation text is kept, without tool calls",
            ),
            Completeness::PreviewAndMissing => tr(
                "原始会话已不存在或在回收区中，且源会话只保留了预览片段，内容不完整",
                "The original session no longer exists or is in the trash, and the source only kept preview snippets, so the content is incomplete",
            ),
        }
    }

    /// 简短标签。
    pub fn label(self) -> &'static str {
        match self {
            Completeness::Full => tr("完整", "Complete"),
            Completeness::Preview => tr("仅预览", "Preview only"),
            Completeness::IndexedOnly => tr("仅索引正文", "Indexed text only"),
            Completeness::PreviewAndMissing => tr("仅预览且只有索引正文", "Preview only, indexed text only"),
        }
    }
}

/// 毫秒时间按本地时区格式化：中文为“2026年11月27日(周五) 15:15”，英文为“Fri, Nov 27, 2026 15:15”。
pub fn format_time(ms: i64) -> String {
    let Some(t) = Local.timestamp_millis_opt(ms).single() else { return String::new() };
    if lang() == Lang::En {
        return t.format("%a, %b %-d, %Y %H:%M").to_string();
    }
    const WEEKDAYS: [&str; 7] = ["一", "二", "三", "四", "五", "六", "日"]; // i18n: 仅中文
    let weekday = WEEKDAYS[t.weekday().num_days_from_monday() as usize];
    format!("{}(周{weekday}) {}", t.format("%Y年%m月%d日"), t.format("%H:%M")) // i18n: 仅中文
}

/// 截断到 `limit` 字节(不切断字符)，超出时以“…”结尾。
fn truncate_bytes(s: &str, limit: usize) -> String {
    if s.len() <= limit {
        return s.to_string();
    }
    let mut end = limit;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

/// 比内容中最长的连续反引号多一个、至少三个反引号的代码围栏。
fn fence_for(content: &str) -> String {
    let mut longest = 0;
    let mut run = 0;
    for c in content.chars() {
        run = if c == '`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    "`".repeat((longest + 1).max(3))
}

fn push_code(out: &mut String, content: &str) {
    let fence = fence_for(content);
    out.push_str(&format!("{fence}\n{content}\n{fence}\n\n"));
}

/// 渲染 Markdown：头部为会话信息与完整度，正文按顺序输出用户、助手、系统段落；
/// 工具输入与结果截断到 `tool_limit_bytes` 字节，思考内容不输出。
pub fn render_markdown(meta: &SessionMeta, messages: &[Message], completeness: Completeness, tool_limit_bytes: usize) -> String {
    let dash = |v: Option<&str>| v.filter(|s| !s.is_empty()).unwrap_or("-").to_string();
    let time = |v: Option<i64>| v.map(format_time).unwrap_or_else(|| "-".to_string());
    let mut out = format!("# {}\n\n| {} | {} |\n| --- | --- |\n", meta.title.trim(), tr("项目", "Field"), tr("内容", "Value"));
    for (k, v) in [
        ("Agent", meta.agent.display_name().to_string()),
        (tr("会话 ID", "Session ID"), meta.native_id.clone()),
        (tr("工作目录", "Working directory"), dash(meta.cwd.as_deref())),
        (tr("分支", "Branch"), dash(meta.git_branch.as_deref())),
        (tr("模型", "Model"), dash(meta.model.as_deref())),
        (tr("开始时间", "Started"), time(meta.created_at)),
        (tr("最后更新", "Last updated"), time(meta.updated_at)),
        (tr("内容完整度", "Completeness"), t!("{}：{}", "{}: {}", completeness.label(), completeness.note())),
    ] {
        out.push_str(&format!("| {k} | {} |\n", v.replace('|', "\\|")));
    }
    out.push('\n');
    if matches!(completeness, Completeness::IndexedOnly | Completeness::PreviewAndMissing) {
        out.push_str(tr(
            "> 原始会话已不存在或在回收区中，以下为已索引的对话正文，不含工具调用。\n\n",
            "> The original session no longer exists or is in the trash. Below is the indexed conversation text, without tool calls.\n\n",
        ));
    }
    for msg in messages {
        let visible: Vec<&Block> = msg.blocks.iter().filter(|b| !matches!(b, Block::Thinking { .. })).collect();
        if visible.is_empty() {
            continue;
        }
        let who = match msg.role {
            Role::User => tr("用户", "User"),
            Role::Assistant => tr("助手", "Assistant"),
            Role::System => tr("系统", "System"),
        };
        match msg.ts {
            Some(ts) => out.push_str(&format!("## {who} · {}\n\n", format_time(ts))),
            None => out.push_str(&format!("## {who}\n\n")),
        }
        for block in visible {
            match block {
                Block::Text { text } => out.push_str(&format!("{}\n\n", text.trim_end())),
                Block::ToolCall { name, input } => {
                    out.push_str(&t!("> 工具调用：{}\n\n", "> Tool call: {}\n\n", name));
                    push_code(&mut out, &truncate_bytes(input, tool_limit_bytes));
                }
                Block::ToolResult { output, is_error } => {
                    out.push_str(if *is_error { tr("> 工具结果(出错)：\n\n", "> Tool result (error):\n\n") } else { tr("> 工具结果：\n\n", "> Tool result:\n\n") });
                    push_code(&mut out, &truncate_bytes(output, tool_limit_bytes));
                }
                Block::Thinking { .. } => {}
            }
        }
    }
    out
}

/// 统一模型的 JSON 导出，顶层带格式标识。
pub fn render_json(meta: &SessionMeta, messages: &[Message]) -> serde_json::Value {
    serde_json::json!({ "format": "agent-session-index/v1", "session": meta, "messages": messages })
}

/// 交接时给目标 agent 的初始提示词(方案 11.2 第 4 条)。
pub fn handoff_prompt(source_agent: Agent, path: &Path, completeness: Completeness) -> String {
    t!(
        "这是从 {} 接续过来的会话记录，保存在 {}。{}。请先阅读该文件(较长时分段阅读)，了解之前的目标、进展和未完成事项，然后简要复述当前状态，等待我的下一步指示。",
        "This is a session record handed off from {} and saved at {}. {}. Read the file first (in parts if it is long) to understand the earlier goals, progress and unfinished work, then briefly summarize the current state and wait for my next instruction.",
        source_agent.display_name(),
        path.display(),
        completeness.note()
    )
}

/// 写入交接文件 `<目录>/<agent>-<短ID>-<时间戳>.md`，返回文件路径。
pub fn write_handoff(handoff_dir: &Path, meta: &SessionMeta, messages: &[Message], completeness: Completeness) -> Result<PathBuf> {
    std::fs::create_dir_all(handoff_dir).with_context(|| t!("创建目录失败：{}", "Failed to create directory: {}", handoff_dir.display()))?;
    let short: String = meta.native_id.chars().filter(|c| c.is_ascii_alphanumeric()).take(8).collect();
    let stamp = Local::now().format("%Y%m%d%H%M%S");
    let path = handoff_dir.join(format!("{}-{short}-{stamp}.md", meta.agent.as_str()));
    std::fs::write(&path, render_markdown(meta, messages, completeness, TOOL_LIMIT_BYTES))
        .with_context(|| t!("写入交接文件失败：{}", "Failed to write the handoff file: {}", path.display()))?;
    Ok(path)
}

/// 批量导出时 zip 内的文件名：`<agent>-<会话 ID 前 8 个字母数字>-<标题>.<ext>`。标题去掉路径分隔符、
/// Windows 不允许的字符与控制字符，最多 40 个字符；标题为空时省略这一段。
pub fn export_file_name(agent: Agent, native_id: &str, title: &str, ext: &str) -> String {
    let short: String = native_id.chars().filter(|c| c.is_ascii_alphanumeric()).take(8).collect();
    let clean: String = title.chars().filter(|c| !c.is_control() && !"/\\:*?\"<>|".contains(*c)).collect();
    let clean: String = clean.trim().chars().take(40).collect();
    let clean = clean.trim();
    if clean.is_empty() { format!("{}-{short}.{ext}", agent.as_str()) } else { format!("{}-{short}-{clean}.{ext}", agent.as_str()) }
}

/// 把 (文件名, 正文) 写成 deflate 压缩的 zip；文件名重复时在扩展名前加 `-2`、`-3`…。文件时间为当前本地时间。
pub fn export_zip(files: &[(String, String)]) -> Result<Vec<u8>> {
    use std::io::Write;
    let now = Local::now().naive_local();
    let time = zip::DateTime::from_date_and_time(
        now.year() as u16,
        now.month() as u8,
        now.day() as u8,
        chrono::Timelike::hour(&now) as u8,
        chrono::Timelike::minute(&now) as u8,
        chrono::Timelike::second(&now) as u8,
    )
    .unwrap_or_default();
    let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated).last_modified_time(time);
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let mut used = std::collections::HashSet::new();
    for (name, body) in files {
        let mut unique = name.clone();
        let (stem, ext) = name.rsplit_once('.').map_or((name.as_str(), None), |(s, e)| (s, Some(e)));
        let mut n = 2;
        while !used.insert(unique.clone()) {
            unique = match ext {
                Some(e) => format!("{stem}-{n}.{e}"),
                None => format!("{stem}-{n}"),
            };
            n += 1;
        }
        writer.start_file(unique, options).context(tr("生成 zip 失败", "Failed to build the zip"))?;
        writer.write_all(body.as_bytes()).context(tr("生成 zip 失败", "Failed to build the zip"))?;
    }
    Ok(writer.finish().context(tr("生成 zip 失败", "Failed to build the zip"))?.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::STATUS_ACTIVE;

    fn meta() -> SessionMeta {
        let mut m = SessionMeta::new(Agent::Codex, "019dbe72-2217-7f01");
        m.title = "修复登录".into();
        m.cwd = Some("/work/app".into());
        m.git_branch = Some("dev".into());
        m.model = Some("gpt-5".into());
        m.created_at = Some(1_795_755_697_074);
        m.updated_at = Some(1_795_755_697_074);
        m
    }

    fn msgs() -> Vec<Message> {
        vec![
            Message { role: Role::User, ts: Some(1_795_755_697_074), blocks: vec![Block::Text { text: "登录失败了".into() }] },
            Message {
                role: Role::Assistant,
                ts: None,
                blocks: vec![
                    Block::Thinking { text: "秘密思考".into() },
                    Block::ToolCall { name: "shell".into(), input: "cat log".into() },
                    Block::ToolResult { output: "x".repeat(5000), is_error: false },
                    Block::Text { text: "已修复".into() },
                ],
            },
        ]
    }

    #[test]
    fn completeness_matrix() {
        let mut m = meta();
        assert_eq!(Completeness::of(&m, STATUS_ACTIVE), Completeness::Full);
        assert_eq!(Completeness::of(&m, STATUS_MISSING), Completeness::IndexedOnly);
        assert_eq!(Completeness::of(&m, STATUS_TRASHED), Completeness::IndexedOnly);
        m.content_level = ContentLevel::Preview;
        assert_eq!(Completeness::of(&m, STATUS_ACTIVE), Completeness::Preview);
        assert_eq!(Completeness::of(&m, STATUS_MISSING), Completeness::PreviewAndMissing);
        assert_eq!(Completeness::of(&m, STATUS_TRASHED), Completeness::PreviewAndMissing);
        assert_eq!(Completeness::PreviewAndMissing.label(), "仅预览且只有索引正文");
    }

    #[test]
    fn time_format_has_weekday() {
        let t = format_time(1_795_755_697_074);
        assert!(t.starts_with("2026年11月27日(周五) "), "{t}");
        assert_eq!(t.chars().count(), "2026年11月27日(周五) 13:01".chars().count());
    }

    #[test]
    fn markdown_has_header_and_roles() {
        let md = render_markdown(&meta(), &msgs(), Completeness::Full, TOOL_LIMIT_BYTES);
        assert!(md.starts_with("# 修复登录\n"));
        for s in ["Codex", "/work/app", "dev", "gpt-5", "019dbe72-2217-7f01", "对话正文完整，工具输出已截断", "## 用户", "## 助手", "登录失败了", "已修复", "工具调用：shell", "cat log"] {
            assert!(md.contains(s), "缺少 {s}");
        }
    }

    #[test]
    fn tool_output_truncated_with_ellipsis() {
        let md = render_markdown(&meta(), &msgs(), Completeness::Full, TOOL_LIMIT_BYTES);
        assert!(md.contains(&format!("{}…", "x".repeat(TOOL_LIMIT_BYTES))));
        assert!(!md.contains(&"x".repeat(TOOL_LIMIT_BYTES + 1)));
    }

    #[test]
    fn thinking_omitted() {
        assert!(!render_markdown(&meta(), &msgs(), Completeness::Full, TOOL_LIMIT_BYTES).contains("秘密思考"));
    }

    #[test]
    fn missing_header_note() {
        let md = render_markdown(&meta(), &msgs(), Completeness::IndexedOnly, TOOL_LIMIT_BYTES);
        assert!(md.contains("原始会话已不存在或在回收区中，以下为已索引的对话正文，不含工具调用"));
    }

    #[test]
    fn code_fence_longer_than_backticks_in_content() {
        let mut m = msgs();
        m[1].blocks = vec![Block::ToolResult { output: "```rust\nfn x() {}\n```".into(), is_error: false }];
        let md = render_markdown(&meta(), &m, Completeness::Full, TOOL_LIMIT_BYTES);
        assert!(md.contains("````\n```rust"));
    }

    #[test]
    fn json_has_format_tag() {
        let v = render_json(&meta(), &msgs());
        assert_eq!(v["format"], "agent-session-index/v1");
        assert_eq!(v["session"]["native_id"], "019dbe72-2217-7f01");
        assert_eq!(v["messages"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn prompt_text_per_completeness() {
        let p = Path::new("/data/handoff/a.md");
        let full = handoff_prompt(Agent::Codex, p, Completeness::Full);
        assert_eq!(
            full,
            "这是从 Codex 接续过来的会话记录，保存在 /data/handoff/a.md。对话正文完整，工具输出已截断。请先阅读该文件(较长时分段阅读)，了解之前的目标、进展和未完成事项，然后简要复述当前状态，等待我的下一步指示。"
        );
        assert!(handoff_prompt(Agent::Codex, p, Completeness::Preview).contains("源会话只保留了预览片段，内容不完整。"));
        assert!(handoff_prompt(Agent::Codex, p, Completeness::IndexedOnly).contains("原始会话已不存在或在回收区中，只有已索引的对话正文，不含工具调用。"));
        assert!(
            handoff_prompt(Agent::Codex, p, Completeness::PreviewAndMissing)
                .contains("原始会话已不存在或在回收区中，且源会话只保留了预览片段，内容不完整。")
        );
    }

    #[test]
    fn handoff_keeps_all_text() {
        let dir = tempfile::tempdir().unwrap();
        let big = "正文".repeat(150_000);
        let m = vec![Message { role: Role::User, ts: None, blocks: vec![Block::Text { text: big.clone() }] }];
        let path = write_handoff(dir.path(), &meta(), &m, Completeness::Full).unwrap();
        let name = path.file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with("codex-019dbe72-") && name.ends_with(".md"), "{name}");
        assert!(std::fs::read_to_string(&path).unwrap().contains(&big));
    }

    #[test]
    fn export_file_name_is_safe() {
        assert_eq!(export_file_name(Agent::Claude, "c-111/abc", "修复: a/b\n😀", "md"), "claude-c111abc-修复 ab😀.md");
        assert_eq!(export_file_name(Agent::Codex, "0199aa-bb", "", "json"), "codex-0199aabb.json");
        let long = export_file_name(Agent::Claude, "x", &"长".repeat(60), "md");
        assert_eq!(long.chars().filter(|c| *c == '长').count(), 40);
    }

    #[test]
    fn export_zip_dedupes_names() {
        let bytes = export_zip(&[("a.md".into(), "1".into()), ("a.md".into(), "2".into())]).unwrap();
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
        let names: Vec<String> = (0..zip.len()).map(|i| zip.by_index(i).unwrap().name().unwrap().to_string()).collect();
        assert_eq!(names, ["a.md", "a-2.md"]);
    }
}
