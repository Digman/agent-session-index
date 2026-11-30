//! 数据源适配器：每个 agent 一个实现，只读解析原始数据(方案第 5、6 节)。

pub mod antigravity;
pub mod claude;
pub mod codex;
pub mod gemini;
pub mod grok;
pub mod opencode;
pub mod zcode;

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::Result;

use crate::config::Config;
use crate::model::{Agent, Detection, ParsedSession, SessionMeta, SessionStub};
use crate::trash::TrashPlan;

/// 统一的数据源接口；每个 agent 一个实现，各自只读访问对应 agent 的原始数据。
pub trait Source: Send + Sync {
    /// 适配器对应的 agent。
    fn agent(&self) -> Agent;
    /// 检测数据目录是否存在，供导入向导展示。
    fn detect(&self) -> Detection;
    /// 低成本列出全部会话及指纹，不解析正文；任一底层读取失败即返回错误。
    fn scan(&self) -> Result<Vec<SessionStub>>;
    /// 解析单个会话的元数据与完整对话。
    fn load(&self, stub: &SessionStub) -> Result<ParsedSession>;
    /// 恢复会话的命令参数(不含 CLI 路径与 cd)，每个元素是一个独立参数。
    fn resume_args(&self, meta: &SessionMeta) -> Vec<String>;
    /// fork 会话的命令参数(不含 CLI 路径与 cd)：基于原会话开一个新会话，原会话不变；无法 fork 时返回冲突错误。
    fn fork_args(&self, meta: &SessionMeta) -> Result<Vec<String>>;
    /// 以初始提示词启动新会话的命令参数。
    fn new_session_args(&self, prompt: &str, handoff_dir: &Path) -> Vec<String>;
    /// 移入回收区需要执行的步骤；不支持删除的 agent 返回 None。
    fn trash_plan(&self, meta: &SessionMeta) -> Result<Option<TrashPlan>> {
        let _ = meta;
        Ok(None)
    }
}

/// 按配置创建全部适配器，顺序与 `Agent::ALL` 一致。
pub fn build_sources(config: &Config) -> Vec<Box<dyn Source>> {
    let home = |a: Agent| config.agent(a).home.clone();
    vec![
        Box::new(claude::ClaudeSource::new(home(Agent::Claude))),
        Box::new(codex::CodexSource::new(home(Agent::Codex))),
        Box::new(opencode::OpenCodeSource::new(home(Agent::OpenCode))),
        Box::new(grok::GrokSource::new(home(Agent::Grok))),
        Box::new(gemini::GeminiSource::new(home(Agent::Gemini))),
        Box::new(zcode::ZCodeSource::new(home(Agent::ZCode))),
        Box::new(antigravity::AntigravitySource::new(home(Agent::Antigravity))),
    ]
}

/// 不能从命令行 fork 的 agent 拒绝 fork 时的冲突错误，文字取登记表的 `fork_note`(说明替代办法)。
pub(crate) fn no_cli_fork(agent: Agent) -> anyhow::Error {
    crate::error::conflict(agent.spec().fork_note.map(|f| f()).unwrap_or_default())
}

/// 取某个 agent 的适配器。
pub fn source_for(sources: &[Box<dyn Source>], agent: Agent) -> Option<&dyn Source> {
    sources.iter().find(|s| s.agent() == agent).map(|s| s.as_ref())
}

/// 读取 JSONL 的统计结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct JsonlStats {
    pub lines: usize,
    pub bad_lines: usize,
}

/// 把 RFC 3339 时间解析为毫秒级 Unix 时间。
pub fn parse_rfc3339_ms(s: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(s).ok().map(|d| d.timestamp_millis())
}

/// 文件指纹：大小与修改时间(纳秒)。
pub fn file_fingerprint(path: &Path) -> std::io::Result<String> {
    let meta = std::fs::metadata(path)?;
    Ok(format!("{}-{}", meta.len(), mtime_nanos(&meta)))
}

/// 逐行读取 JSONL 并回调每个 JSON 值。非 UTF-8 或无法解析的完整行计入 `bad_lines`；
/// 文件末尾没有换行且无法解析的行视为正在写入，静默跳过。
pub fn read_jsonl(path: &Path, mut f: impl FnMut(serde_json::Value)) -> std::io::Result<JsonlStats> {
    let mut reader = BufReader::with_capacity(1 << 20, std::fs::File::open(path)?);
    let mut buf = Vec::new();
    let mut stats = JsonlStats::default();
    loop {
        buf.clear();
        if reader.read_until(b'\n', &mut buf)? == 0 {
            break;
        }
        let complete = buf.last() == Some(&b'\n');
        let line = buf.trim_ascii();
        if line.is_empty() {
            continue;
        }
        match serde_json::from_slice::<serde_json::Value>(line) {
            Ok(v) => {
                stats.lines += 1;
                f(v);
            }
            Err(_) if !complete => {}
            Err(_) => stats.bad_lines += 1,
        }
    }
    Ok(stats)
}

/// 是否属于“路径不存在”类错误：这类错误表示没有会话，其余错误表示扫描失败。
pub(crate) fn is_absent(e: &std::io::Error) -> bool {
    matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory)
}

/// 路径是否存在且为目录；不存在时为 false，其他读取错误照实返回。
pub(crate) fn dir_present(p: &Path) -> Result<bool> {
    match std::fs::metadata(p) {
        Ok(m) => Ok(m.is_dir()),
        Err(e) if is_absent(&e) => Ok(false),
        Err(e) => Err(anyhow::Error::new(e).context(crate::t!("读取目录失败：{}", "Failed to read directory: {}", p.display()))),
    }
}

/// 路径是否存在且为文件；不存在时为 false，其他读取错误照实返回。
pub(crate) fn file_present(p: &Path) -> Result<bool> {
    match std::fs::metadata(p) {
        Ok(m) => Ok(m.is_file()),
        Err(e) if is_absent(&e) => Ok(false),
        Err(e) => Err(anyhow::Error::new(e).context(crate::t!("读取文件失败：{}", "Failed to read file: {}", p.display()))),
    }
}

/// 超过 `n` 个字符时截断并以“…”结尾。
pub fn truncate_chars(s: &str, n: usize) -> String {
    match s.char_indices().nth(n) {
        Some((idx, _)) => format!("{}…", &s[..idx]),
        None => s.to_string(),
    }
}

/// 非空字符串字段。
pub(crate) fn non_empty(v: &serde_json::Value) -> Option<String> {
    v.as_str().filter(|s| !s.trim().is_empty()).map(str::to_string)
}

/// 工具输出等内容的纯文本：字符串原样返回，数组取各项的 `text` 并用换行连接。
pub(crate) fn content_text(v: &serde_json::Value) -> String {
    use serde_json::Value;
    match v {
        Value::String(s) => s.clone(),
        Value::Array(items) => items.iter().filter_map(|i| i["text"].as_str()).collect::<Vec<_>>().join("\n"),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// 把路径原样移入回收区 `payload/<文件名>` 的步骤。
pub(crate) fn move_step(path: &Path) -> crate::trash::StepKind {
    let name = path.file_name().map(PathBuf::from).unwrap_or_else(|| PathBuf::from("item"));
    crate::trash::StepKind::MovePath { from: path.to_path_buf(), to_rel: name }
}

/// 修改时间的纳秒数，取不到时为 0。
fn mtime_nanos(meta: &std::fs::Metadata) -> u128 {
    meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_nanos()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn rfc3339_parsing() {
        assert_eq!(parse_rfc3339_ms("2026-11-27T05:01:37.074Z"), Some(1_795_755_697_074));
        assert_eq!(parse_rfc3339_ms("2026-11-27T13:01:37.074+08:00"), Some(1_795_755_697_074));
        assert_eq!(parse_rfc3339_ms("not a time"), None);
    }

    #[test]
    fn jsonl_bad_and_truncated_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jsonl");
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(b"{\"a\":1}\n{bad json}\n\xff\xfe\n{\"a\":2}\n{\"a\":").unwrap();
        let mut seen = Vec::new();
        let stats = read_jsonl(&path, |v| seen.push(v["a"].as_i64().unwrap())).unwrap();
        assert_eq!(seen, vec![1, 2]);
        assert_eq!(stats, JsonlStats { lines: 2, bad_lines: 2 });
    }

    #[test]
    fn jsonl_last_line_without_newline_still_parsed_when_complete() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jsonl");
        std::fs::write(&path, "{\"a\":1}\n{\"a\":2}").unwrap();
        let mut n = 0;
        read_jsonl(&path, |_| n += 1).unwrap();
        assert_eq!(n, 2);
    }

    #[test]
    fn fingerprint_changes_on_append() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jsonl");
        std::fs::write(&path, "x\n").unwrap();
        let a = file_fingerprint(&path).unwrap();
        std::fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(b"y\n").unwrap();
        assert_ne!(a, file_fingerprint(&path).unwrap());
    }

    #[test]
    fn truncate_with_ellipsis() {
        assert_eq!(truncate_chars("一二三四", 2), "一二…");
        assert_eq!(truncate_chars("一二", 2), "一二");
    }

    #[test]
    fn fork_args_per_agent() {
        let sources = build_sources(&Config::default());
        let args = |agent: Agent| {
            let mut meta = SessionMeta::new(agent, "s-1");
            meta.source_path = Some("/d/session-a.jsonl".into());
            source_for(&sources, agent).unwrap().fork_args(&meta).unwrap()
        };
        assert_eq!(args(Agent::Claude), ["--resume", "s-1", "--fork-session"]);
        assert_eq!(args(Agent::Codex), ["fork", "s-1"]);
        assert_eq!(args(Agent::OpenCode), ["mini", "-s", "s-1", "--fork"]);
        assert_eq!(args(Agent::Grok), ["--resume", "s-1", "--fork-session"]);
        assert_eq!(args(Agent::Gemini), ["--session-file", "/d/session-a.jsonl"]);
    }

    #[test]
    fn gemini_fork_without_source_path_is_conflict() {
        let sources = build_sources(&Config::default());
        let err = source_for(&sources, Agent::Gemini).unwrap().fork_args(&SessionMeta::new(Agent::Gemini, "u1")).unwrap_err();
        assert!(err.downcast_ref::<crate::error::Conflict>().is_some(), "{err}");
    }
}
