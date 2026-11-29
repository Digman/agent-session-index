//! Gemini CLI 适配器：`~/.gemini/tmp/<项目短 ID>/chats/session-*.json(l)`，
//! 解析规则对齐 Gemini CLI 0.59.0 的 `loadConversationRecord`。

use std::collections::HashMap;
use std::io::BufRead;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::Value;

use super::{Source, content_text, dir_present, is_absent, file_fingerprint, non_empty, parse_rfc3339_ms, read_jsonl, truncate_chars};
use crate::model::{Agent, Block, Detection, Message, ParsedSession, Role, SessionMeta, SessionStub};
use crate::trash::TrashPlan;

const TITLE_FROM_PROMPT_CHARS: usize = 80;

/// Gemini CLI 数据源。
pub struct GeminiSource {
    home: PathBuf,
}

impl GeminiSource {
    /// `home` 为 Gemini 主目录(默认 `~/.gemini`)。
    pub fn new(home: PathBuf) -> GeminiSource {
        GeminiSource { home }
    }

    /// Gemini 主目录。
    pub fn home(&self) -> &Path {
        &self.home
    }
}

impl Source for GeminiSource {
    fn agent(&self) -> Agent {
        Agent::Gemini
    }

    fn detect(&self) -> Detection {
        Detection { home: self.home.clone(), exists: self.home.join("tmp").is_dir() }
    }

    fn scan(&self) -> Result<Vec<SessionStub>> {
        let tmp = self.home.join("tmp");
        if !dir_present(&tmp)? {
            return Ok(Vec::new());
        }
        let mut stubs = Vec::new();
        for project in std::fs::read_dir(&tmp).with_context(|| crate::t!("读取目录失败：{}", "Failed to read directory: {}", tmp.display()))? {
            let chats = project?.path().join("chats");
            match std::fs::metadata(&chats) {
                Ok(m) if m.is_dir() => {}
                Ok(_) => continue,
                Err(e) if is_absent(&e) => continue,
                Err(e) => return Err(e).with_context(|| crate::t!("读取目录失败：{}", "Failed to read directory: {}", chats.display())),
            }
            for entry in std::fs::read_dir(&chats)? {
                let path = entry?.path();
                if !is_session_name(&path) {
                    continue;
                }
                match std::fs::metadata(&path) {
                    Ok(m) if m.is_file() => {}
                    Ok(_) => continue,
                    Err(e) if is_absent(&e) => continue,
                    Err(e) => return Err(e).with_context(|| crate::t!("读取文件失败：{}", "Failed to read file: {}", path.display())),
                }
                let fingerprint = match file_fingerprint(&path) {
                    Ok(fp) => fp,
                    Err(e) if is_absent(&e) => continue,
                    Err(e) => return Err(e).with_context(|| crate::t!("读取文件失败：{}", "Failed to read file: {}", path.display())),
                };
                let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or_default().to_string();
                let native_id = session_id_of(&path)?.unwrap_or(stem);
                stubs.push(SessionStub { native_id, fingerprint, location: path });
            }
        }
        Ok(stubs)
    }

    fn load(&self, stub: &SessionStub) -> Result<ParsedSession> {
        let path = &stub.location;
        let (metadata, records) = if path.extension().and_then(|e| e.to_str()) == Some("json") {
            let doc: Value = serde_json::from_slice(&std::fs::read(path)?)
                .with_context(|| crate::t!("解析失败：{}", "Failed to parse: {}", path.display()))?;
            let records = doc["messages"].as_array().cloned().unwrap_or_default();
            (doc, records)
        } else {
            read_conversation(path)?
        };

        let messages: Vec<Message> = records.iter().filter_map(record_message).collect();
        let native_id = non_empty(&metadata["sessionId"]).filter(|id| is_uuid(id)).unwrap_or_else(|| stub.native_id.clone());
        let mut meta = SessionMeta::new(Agent::Gemini, native_id);
        meta.created_at = metadata["startTime"].as_str().and_then(parse_rfc3339_ms);
        meta.updated_at = metadata["lastUpdated"].as_str().and_then(parse_rfc3339_ms);
        meta.cwd = project_root(&self.home, path);
        meta.source_path = Some(path.to_string_lossy().into_owned());
        let user_texts: Vec<String> =
            messages.iter().filter(|m| m.role == Role::User).map(|m| m.text()).filter(|t| !t.trim().is_empty()).collect();
        meta.user_message_count = user_texts.len() as u32;
        meta.first_prompt = user_texts.first().cloned().unwrap_or_default();
        meta.title = non_empty(&metadata["summary"]).unwrap_or_else(|| truncate_chars(&meta.first_prompt, TITLE_FROM_PROMPT_CHARS));
        meta.message_count = messages.len() as u32;
        Ok(ParsedSession { meta, messages })
    }

    fn resume_args(&self, meta: &SessionMeta) -> Vec<String> {
        vec!["--resume".to_string(), meta.native_id.clone()]
    }

    /// Gemini 没有 fork 命令：`--session-file` 把原会话文件导入成新会话(新 ID)，原文件不变，
    /// 只保留用户和模型的文字消息。
    fn fork_args(&self, meta: &SessionMeta) -> Result<Vec<String>> {
        match &meta.source_path {
            Some(path) => Ok(vec!["--session-file".to_string(), path.clone()]),
            None => Err(crate::error::conflict(crate::i18n::tr(
                "找不到 Gemini 原会话文件，无法 fork",
                "The original Gemini session file was not found, so it cannot be forked",
            ))),
        }
    }

    fn new_session_args(&self, prompt: &str, handoff_dir: &Path) -> Vec<String> {
        vec![
            "--include-directories".to_string(),
            handoff_dir.to_string_lossy().into_owned(),
            "-i".to_string(),
            prompt.to_string(),
        ]
    }

    /// 移动会话文件及 Gemini 删除会话时会一并删除的关联产物(含子代理的关联产物)。
    fn trash_plan(&self, meta: &SessionMeta) -> Result<Option<TrashPlan>> {
        let file = PathBuf::from(meta.source_path.as_deref().unwrap_or_default());
        let (Some(chats), true) = (file.parent(), file.is_file()) else { return Ok(Some(TrashPlan::default())) };
        let Some(project) = chats.parent() else { return Ok(Some(TrashPlan::default())) };
        let mut paths = vec![file.clone()];
        if !is_uuid(&meta.native_id) {
            // ID 不是原生格式时只移动会话文件本身，不拼接任何关联路径。
            return Ok(Some(TrashPlan { steps: vec![crate::trash::StepKind::MovePath { from: file.clone(), to_rel: PathBuf::from("chats").join(file.file_name().unwrap_or_default()) }] }));
        }
        let sub_dir = chats.join(&meta.native_id);
        let mut ids = vec![meta.native_id.clone()];
        if let Ok(rd) = std::fs::read_dir(&sub_dir) {
            for e in rd.flatten() {
                let p = e.path();
                if matches!(p.extension().and_then(|x| x.to_str()), Some("json" | "jsonl"))
                    && let Some(stem) = p.file_stem().and_then(|x| x.to_str())
                    && is_uuid(stem)
                {
                    ids.push(stem.to_string());
                }
            }
            paths.push(sub_dir);
        }
        for id in &ids {
            paths.push(project.join("logs").join(format!("session-{id}.jsonl")));
            paths.push(project.join("tool-outputs").join(format!("session-{id}")));
            paths.push(project.join(id));
        }
        let steps = paths
            .into_iter()
            .filter(|p| p.symlink_metadata().is_ok())
            .map(|p| {
                let rel = p.strip_prefix(project).map(Path::to_path_buf).unwrap_or_else(|_| p.clone());
                crate::trash::StepKind::MovePath { from: p, to_rel: rel }
            })
            .collect();
        Ok(Some(TrashPlan { steps }))
    }
}

/// 是否为 Gemini 原生会话 ID 格式(标准 UUID)。会话文件内容不可信，只有符合时才用它拼接
/// 关联路径；不符合时退回文件名，且不移动任何项目级目录(如 `logs`、`chats`)。
fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.char_indices().all(|(i, c)| if matches!(i, 8 | 13 | 18 | 23) { c == '-' } else { c.is_ascii_hexdigit() })
}

/// 文件名是否为 `session-*.json` 或 `session-*.jsonl`(只看名字，类型由调用方用 metadata 判断)。
fn is_session_name(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else { return false };
    name.starts_with("session-") && (name.ends_with(".json") || name.ends_with(".jsonl"))
}

/// 读取会话 UUID：JSONL 取前几行中的元数据记录，旧版 JSON 取整文档的 `sessionId`。
/// 读取失败返回错误(扫描随之失败)；内容格式不符时返回 None，由调用方退回文件名。
fn session_id_of(path: &Path) -> Result<Option<String>> {
    if path.extension().and_then(|e| e.to_str()) == Some("json") {
        let bytes = std::fs::read(path).with_context(|| crate::t!("读取文件失败：{}", "Failed to read file: {}", path.display()))?;
        let doc: Option<Value> = serde_json::from_slice(&bytes).ok();
        return Ok(doc.and_then(|d| non_empty(&d["sessionId"])).filter(|id| is_uuid(id)));
    }
    let file = std::fs::File::open(path).with_context(|| crate::t!("读取文件失败：{}", "Failed to read file: {}", path.display()))?;
    let mut lines = Vec::new();
    for line in std::io::BufReader::new(file).split(b'\n').take(5) {
        lines.push(line.with_context(|| crate::t!("读取文件失败：{}", "Failed to read file: {}", path.display()))?);
    }
    Ok(lines
        .iter()
        .filter_map(|l| serde_json::from_slice::<Value>(l).ok())
        .find_map(|v| non_empty(&v["sessionId"]))
        .filter(|id| is_uuid(id)))
}

/// 按 Gemini 的规则重放 JSONL：返回合并后的元数据与按首次出现顺序排列的信息记录。
fn read_conversation(path: &Path) -> Result<(Value, Vec<Value>)> {
    let mut metadata = serde_json::Map::new();
    let mut order: Vec<String> = Vec::new();
    let mut records: HashMap<String, Value> = HashMap::new();
    read_jsonl(path, |v| {
        if let Some(target) = v["$rewindTo"].as_str() {
            match order.iter().position(|id| id == target) {
                Some(pos) => {
                    for id in order.drain(pos..) {
                        records.remove(&id);
                    }
                }
                None => {
                    order.clear();
                    records.clear();
                }
            }
        } else if let Some(id) = v["id"].as_str().map(str::to_string) {
            if !records.contains_key(&id) {
                order.push(id.clone());
            }
            records.insert(id, v);
        } else if let Some(set) = v["$set"].as_object() {
            for (key, value) in set {
                if key == "messages" {
                    order.clear();
                    records.clear();
                    for m in value.as_array().into_iter().flatten() {
                        if let Some(id) = m["id"].as_str() {
                            order.push(id.to_string());
                            records.insert(id.to_string(), m.clone());
                        }
                    }
                } else {
                    metadata.insert(key.clone(), value.clone());
                }
            }
        } else if let Some(obj) = v.as_object().filter(|o| o.contains_key("sessionId")) {
            metadata.extend(obj.clone());
        }
    })
    .with_context(|| crate::t!("读取会话失败：{}", "Failed to read session: {}", path.display()))?;
    let ordered = order.into_iter().filter_map(|id| records.remove(&id)).collect();
    Ok((Value::Object(metadata), ordered))
}

/// 一条信息记录转换为统一模型；`user` 为用户，`gemini` 为助手，其余类型作为系统信息。
fn record_message(r: &Value) -> Option<Message> {
    let ts = r["timestamp"].as_str().and_then(parse_rfc3339_ms);
    let text = content_text(&r["content"]);
    let (role, blocks) = match r["type"].as_str()? {
        "user" => (Role::User, vec![Block::Text { text }]),
        "gemini" => {
            let mut blocks = Vec::new();
            for t in r["thoughts"].as_array().into_iter().flatten() {
                let parts: Vec<String> = [non_empty(&t["subject"]), non_empty(&t["description"])].into_iter().flatten().collect();
                if !parts.is_empty() {
                    blocks.push(Block::Thinking { text: parts.join(crate::i18n::tr("：", ": ")) });
                }
            }
            blocks.push(Block::Text { text });
            for call in r["toolCalls"].as_array().into_iter().flatten() {
                blocks.push(Block::ToolCall {
                    name: call["name"].as_str().unwrap_or("tool").to_string(),
                    input: call["args"].to_string(),
                });
                let output = non_empty(&call["resultDisplay"]).unwrap_or_else(|| content_text(&call["result"]));
                blocks.push(Block::ToolResult { output, is_error: call["status"].as_str() == Some("error") });
            }
            (Role::Assistant, blocks)
        }
        _ => (Role::System, vec![Block::Text { text }]),
    };
    let blocks: Vec<Block> = blocks.into_iter().filter(|b| !matches!(b, Block::Text { text } if text.trim().is_empty())).collect();
    if blocks.is_empty() {
        return None;
    }
    Some(Message { role, ts, blocks })
}

/// 会话文件所属项目的工作目录：先读 `.project_root`，再按 `projects.json` 反查。
fn project_root(home: &Path, session_file: &Path) -> Option<String> {
    let project_dir = session_file.parent()?.parent()?;
    if let Ok(root) = std::fs::read_to_string(project_dir.join(".project_root"))
        && !root.trim().is_empty()
    {
        return Some(root.trim().to_string());
    }
    let short_id = project_dir.file_name()?.to_str()?;
    let registry: Value = serde_json::from_slice(&std::fs::read(home.join("projects.json")).ok()?).ok()?;
    registry["projects"].as_object()?.iter().find(|(_, v)| v.as_str() == Some(short_id)).map(|(k, _)| k.clone())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    /// 在 `home/tmp/<project>/chats/` 下写入会话文件，并写入 `.project_root`。
    pub fn write_chat(home: &Path, project: &str, root: Option<&str>, file: &str, body: &str) -> PathBuf {
        let pdir = home.join("tmp").join(project);
        std::fs::create_dir_all(pdir.join("chats")).unwrap();
        if let Some(root) = root {
            std::fs::write(pdir.join(".project_root"), root).unwrap();
        }
        let path = pdir.join("chats").join(file);
        std::fs::write(&path, body).unwrap();
        path
    }

    fn jsonl(lines: &[Value]) -> String {
        lines.iter().map(|l| l.to_string() + "\n").collect()
    }

    fn meta_line(id: &str) -> Value {
        json!({"sessionId":id,"projectHash":"h","startTime":"2026-09-03T05:55:00.000Z","lastUpdated":"2026-09-03T06:01:00.000Z"})
    }

    fn msg(id: &str, kind: &str, text: &str) -> Value {
        json!({"id":id,"type":kind,"timestamp":"2026-09-03T05:56:00.000Z","content":[{"text":text}]})
    }

    fn load_one(home: &Path) -> ParsedSession {
        let src = GeminiSource::new(home.to_path_buf());
        let stubs = src.scan().unwrap();
        assert_eq!(stubs.len(), 1);
        src.load(&stubs[0]).unwrap()
    }

    fn texts(s: &ParsedSession) -> Vec<String> {
        s.messages.iter().map(|m| m.text()).collect()
    }

    #[test]
    fn jsonl_same_id_last_write_wins_first_order() {
        let dir = tempfile::tempdir().unwrap();
        write_chat(dir.path(), "proj", Some("/work/gem"), "session-a.jsonl", &jsonl(&[
            meta_line("11111111-1111-4111-8111-111111111111"),
            msg("m1", "user", "问题"),
            msg("m2", "gemini", "初稿"),
            msg("m1", "user", "改过的问题"),
            msg("m2", "gemini", "终稿"),
        ]));
        let s = load_one(dir.path());
        assert_eq!(s.meta.native_id, "11111111-1111-4111-8111-111111111111");
        assert_eq!(texts(&s), vec!["改过的问题", "终稿"]);
        assert_eq!(s.meta.cwd.as_deref(), Some("/work/gem"));
        assert_eq!(s.meta.created_at, parse_rfc3339_ms("2026-09-03T05:55:00.000Z"));
        assert_eq!(s.meta.updated_at, parse_rfc3339_ms("2026-09-03T06:01:00.000Z"));
    }

    #[test]
    fn set_replaces_messages_and_updates_meta() {
        let dir = tempfile::tempdir().unwrap();
        write_chat(dir.path(), "proj", Some("/w"), "session-a.jsonl", &jsonl(&[
            meta_line("11111111-1111-4111-8111-111111111111"),
            msg("m1", "user", "旧"),
            json!({"$set":{"summary":"会话总结","messages":[msg("n1","user","替换后的提问"), msg("n2","gemini","替换后的回答")]}}),
        ]));
        let s = load_one(dir.path());
        assert_eq!(texts(&s), vec!["替换后的提问", "替换后的回答"]);
        assert_eq!(s.meta.title, "会话总结");
    }

    #[test]
    fn rewind_removes_tail() {
        let dir = tempfile::tempdir().unwrap();
        write_chat(dir.path(), "proj", Some("/w"), "session-a.jsonl", &jsonl(&[
            meta_line("11111111-1111-4111-8111-111111111111"),
            msg("m1", "user", "保留"),
            msg("m2", "gemini", "删除一"),
            msg("m3", "user", "删除二"),
            json!({"$rewindTo":"m2"}),
            msg("m4", "user", "新的提问"),
        ]));
        assert_eq!(texts(&load_one(dir.path())), vec!["保留", "新的提问"]);
    }

    #[test]
    fn rewind_unknown_id_clears_all() {
        let dir = tempfile::tempdir().unwrap();
        write_chat(dir.path(), "proj", Some("/w"), "session-a.jsonl", &jsonl(&[
            meta_line("11111111-1111-4111-8111-111111111111"),
            msg("m1", "user", "都会被清掉"),
            json!({"$rewindTo":"nope"}),
            msg("m2", "user", "之后的"),
        ]));
        assert_eq!(texts(&load_one(dir.path())), vec!["之后的"]);
    }

    #[test]
    fn legacy_json_document() {
        let dir = tempfile::tempdir().unwrap();
        let doc = json!({"sessionId":"22222222-2222-4222-8222-222222222222","projectHash":"h","startTime":"2026-01-01T00:00:00Z",
                         "lastUpdated":"2026-01-01T01:00:00Z","messages":[msg("m1","user","旧版提问"), msg("m2","gemini","旧版回答")]});
        write_chat(dir.path(), "proj", Some("/w"), "session-old.json", &doc.to_string());
        let s = load_one(dir.path());
        assert_eq!(s.meta.native_id, "22222222-2222-4222-8222-222222222222");
        assert_eq!(texts(&s), vec!["旧版提问", "旧版回答"]);
    }

    #[test]
    fn cwd_from_project_root_then_registry() {
        let dir = tempfile::tempdir().unwrap();
        write_chat(dir.path(), "short-id", None, "session-a.jsonl", &jsonl(&[meta_line("11111111-1111-4111-8111-111111111111"), msg("m1", "user", "x")]));
        std::fs::write(dir.path().join("projects.json"), json!({"projects":{"/from/registry":"short-id"}}).to_string()).unwrap();
        assert_eq!(load_one(dir.path()).meta.cwd.as_deref(), Some("/from/registry"));
    }

    #[test]
    fn gemini_blocks_and_title_fallback() {
        let dir = tempfile::tempdir().unwrap();
        write_chat(dir.path(), "proj", Some("/w"), "session-a.jsonl", &jsonl(&[
            meta_line("11111111-1111-4111-8111-111111111111"),
            msg("m1", "user", "查一下天气"),
            json!({"id":"m2","type":"gemini","content":"今天晴",
                   "thoughts":[{"subject":"计划","description":"调用工具"}],
                   "toolCalls":[{"name":"web_fetch","args":{"url":"x"},"resultDisplay":"晴","status":"success"}]}),
            json!({"id":"m3","type":"info","content":"已切换模型"}),
        ]));
        let s = load_one(dir.path());
        assert_eq!(s.meta.title, "查一下天气");
        assert_eq!(
            s.messages[1].blocks,
            vec![
                Block::Thinking { text: "计划：调用工具".into() },
                Block::Text { text: "今天晴".into() },
                Block::ToolCall { name: "web_fetch".into(), input: "{\"url\":\"x\"}".into() },
                Block::ToolResult { output: "晴".into(), is_error: false },
            ]
        );
        assert_eq!(s.messages[2].role, Role::System);
        assert_eq!(s.meta.user_message_count, 1);
    }

    #[test]
    fn truncated_last_line_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let mut body = jsonl(&[meta_line("11111111-1111-4111-8111-111111111111"), msg("m1", "user", "完整")]);
        body.push_str("{\"id\":\"m2\",\"type\":\"gemini\",\"content\":\"写到一");
        write_chat(dir.path(), "proj", Some("/w"), "session-a.jsonl", &body);
        assert_eq!(texts(&load_one(dir.path())), vec!["完整"]);
    }

    #[test]
    fn unsafe_session_id_falls_back_to_file_stem() {
        let dir = tempfile::tempdir().unwrap();
        let file = write_chat(dir.path(), "proj", Some("/w"), "session-a.jsonl", &jsonl(&[meta_line("../../escape"), msg("m1", "user", "x")]));
        std::fs::create_dir_all(dir.path().join("tmp/escape")).unwrap();
        let src = GeminiSource::new(dir.path().to_path_buf());
        let stub = src.scan().unwrap().pop().unwrap();
        assert_eq!(stub.native_id, "session-a");
        let s = src.load(&stub).unwrap();
        assert_eq!(s.meta.native_id, "session-a");
        let plan = src.trash_plan(&s.meta).unwrap().unwrap();
        let project = dir.path().join("tmp/proj");
        for step in plan.steps {
            let crate::trash::StepKind::MovePath { from, .. } = step else { panic!() };
            assert!(from.starts_with(&project), "{}", from.display());
        }
        assert!(file.exists());
    }

    #[test]
    fn unreadable_project_dir_is_scan_error() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        write_chat(dir.path(), "proj", Some("/w"), "session-a.jsonl", &jsonl(&[meta_line("11111111-1111-4111-8111-111111111111")]));
        let project = dir.path().join("tmp/proj");
        std::fs::set_permissions(&project, std::fs::Permissions::from_mode(0o000)).unwrap();
        let result = GeminiSource::new(dir.path().to_path_buf()).scan();
        std::fs::set_permissions(&project, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(result.is_err(), "项目目录无法读取时不能当作会话已消失");
    }

    #[test]
    fn non_uuid_session_id_moves_only_chat_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = write_chat(dir.path(), "proj", Some("/w"), "session-a.jsonl", &jsonl(&[meta_line("logs"), msg("m1", "user", "x")]));
        std::fs::create_dir_all(dir.path().join("tmp/proj/logs")).unwrap();
        let src = GeminiSource::new(dir.path().to_path_buf());
        let stub = src.scan().unwrap().pop().unwrap();
        assert_eq!(stub.native_id, "session-a");
        let plan = src.trash_plan(&src.load(&stub).unwrap().meta).unwrap().unwrap();
        assert_eq!(plan.steps.len(), 1);
        assert!(matches!(&plan.steps[0], crate::trash::StepKind::MovePath { from, .. } if *from == file));
    }

    #[test]
    fn unreadable_session_file_is_scan_error() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let file = write_chat(dir.path(), "proj", Some("/w"), "session-a.jsonl", &jsonl(&[meta_line("11111111-1111-4111-8111-111111111111")]));
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
        let result = GeminiSource::new(dir.path().to_path_buf()).scan();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(result.is_err(), "读不到会话 ID 时不能改用文件名，否则原会话会被误判为消失");
    }

    #[test]
    fn subagent_dir_not_scanned() {
        let dir = tempfile::tempdir().unwrap();
        write_chat(dir.path(), "proj", Some("/w"), "session-a.jsonl", &jsonl(&[meta_line("11111111-1111-4111-8111-111111111111")]));
        let sub = dir.path().join("tmp/proj/chats/11111111-1111-4111-8111-111111111111");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("session-sub.jsonl"), jsonl(&[meta_line("33333333-3333-4333-8333-333333333333")])).unwrap();
        assert_eq!(GeminiSource::new(dir.path().to_path_buf()).scan().unwrap().len(), 1);
    }
}
