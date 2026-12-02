//! 接口处理函数(方案第 13 节)。读取类直接只读打开索引库；写类经后台串行队列执行。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::anyhow;
use axum::Json;
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::AppState;
use crate::config::{Config, Language, MAX_SYNC_INTERVAL_MINUTES, Terminal, Theme};
use crate::error::{Conflict, conflict};
use crate::i18n::tr;
use crate::t;
use crate::index::search::{CleanupFilter, MATCHING_LIMIT, SearchQuery, SearchSort};
use crate::index::{IndexedSession, Index, STATUS_ACTIVE, STATUS_MISSING, STATUS_TRASHED};
use crate::launch::gemini::{GeminiEnv, gemini_launch_plan, retention_disabled};
use crate::launch::terminal::{app_dirs, cmux_invocation, find_cmux, run_invocation, terminal_invocation, terminal_problem};
use crate::launch::{LaunchPlan, PreparedLaunch, prepare, resolve_launch};
use crate::model::{Agent, Block, Message};
use crate::render::{Completeness, TOOL_LIMIT_BYTES, export_file_name, export_zip, handoff_prompt, render_json, render_markdown, write_handoff};
use crate::sources::{Source, source_for};
use crate::trash;

/// 详情接口中工具块与思考块保留的字节数。
const DETAIL_BLOCK_LIMIT: usize = 4096;

/// 接口错误：统一返回 `{ "error": "…" }`。
pub struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn new(status: StatusCode, message: impl Into<String>) -> ApiError {
        ApiError { status, message: message.into() }
    }
    fn bad_request(message: impl Into<String>) -> ApiError {
        ApiError::new(StatusCode::BAD_REQUEST, message)
    }
    fn not_found(message: impl Into<String>) -> ApiError {
        ApiError::new(StatusCode::NOT_FOUND, message)
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> ApiError {
        match e.downcast_ref::<Conflict>() {
            Some(c) => ApiError::new(StatusCode::CONFLICT, c.0.clone()),
            None => ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "error": self.message }))).into_response()
    }
}

type ApiResult<T> = Result<Json<T>, ApiError>;

/// 在阻塞线程池中执行同步代码。
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, ApiError> + Send + 'static) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(f).await.map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, t!("内部错误：{}", "Internal error: {}", e)))?
}

fn parse_agent(s: &str) -> Result<Agent, ApiError> {
    s.parse().map_err(|_| ApiError::not_found(t!("不支持的 agent：{}", "Unsupported agent: {}", s)))
}

fn open_index(state: &AppState) -> Result<Index, ApiError> {
    Ok(Index::open_readonly(&state.0.paths.index_db())?)
}

fn source(state: &AppState, agent: Agent) -> Result<&dyn Source, ApiError> {
    source_for(&state.0.sources, agent).ok_or_else(|| ApiError::not_found(t!("不支持的 agent：{}", "Unsupported agent: {}", agent)))
}

fn find_session(state: &AppState, agent: Agent, id: &str) -> Result<IndexedSession, ApiError> {
    open_index(state)?.get_session(agent, id)?.ok_or_else(|| ApiError::not_found(tr("会话不存在", "Session not found")))
}

/// 一期只有 OpenCode 不支持删除(方案 12.3)。
fn deletable(agent: Agent) -> bool {
    agent.spec().deletable
}

/// 读取会话的完整对话：原始数据可读时实时解析，否则退回索引中的正文；回收区中的会话直接用索引中的正文。
fn read_messages(state: &AppState, session: &IndexedSession) -> Result<(Vec<Message>, Option<String>), ApiError> {
    let index = open_index(state)?;
    // 原始会话已不存在或已移入回收区(原始文件不在原位置)时，直接使用索引中的正文。
    if session.status == STATUS_MISSING || session.status == STATUS_TRASHED {
        return Ok((index.indexed_messages(session.meta.agent, &session.meta.native_id)?, None));
    }
    match source(state, session.meta.agent)?.load(&session.stub()) {
        Ok(parsed) => Ok((parsed.messages, None)),
        Err(e) => Ok((index.indexed_messages(session.meta.agent, &session.meta.native_id)?, Some(t!("读取原始会话失败：{:#}", "Failed to read the original session: {:#}", e)))),
    }
}

// ---- agent 登记表 ----

/// `GET /api/agents`：按页面展示顺序列出登记表中的 agent，供网页、Raycast 等客户端生成名单、图标与 fork 说明；
/// `fork_note` 按服务当前语言返回，没有时为 null。
pub async fn agents() -> Json<Value> {
    Json(Value::Array(
        crate::agents::AGENTS
            .iter()
            .map(|s| {
                json!({
                    "id": s.id,
                    "name": s.name,
                    "icon": s.icon,
                    "icon_dark": s.icon_dark,
                    "deletable": s.deletable,
                    "forkable": s.forkable,
                    "desktop_app": s.desktop_url.is_some(),
                    "fork_note": s.fork_note.map(|f| f()),
                })
            })
            .collect(),
    ))
}

// ---- 数据源与同步 ----

/// `GET /api/sources`：各家数据源的检测结果、导入与同步状态；未导入的 agent 附带扫描到的会话数。
pub async fn sources(State(state): State<AppState>) -> ApiResult<Value> {
    blocking(move || {
        let states = open_index(&state)?.agent_states()?;
        let config = state.0.config.read().map_err(|_| anyhow!(tr("配置锁中毒", "Config lock poisoned")))?.clone();
        let path_env = std::env::var_os("PATH").unwrap_or_default();
        let mut out = Vec::new();
        for st in states {
            let src = source(&state, st.agent)?;
            let detection = src.detect();
            // 只有未导入的 agent 才统计扫描到的会话数，供导入向导展示。
            let found = if st.imported { None } else { src.scan().ok().map(|s| s.len()) };
            let launch_error = resolve_launch(config.agent(st.agent), &path_env, st.agent.display_name()).err().map(|e| e.to_string());
            out.push(json!({
                "agent": st.agent,
                "name": st.agent.display_name(),
                "home": detection.home,
                "exists": detection.exists,
                "imported": st.imported,
                "session_count": st.session_count,
                "found": found,
                "last_sync_at": st.last_sync_at,
                "last_error": st.last_error,
                "deletable": deletable(st.agent),
                "launch_error": launch_error,
            }));
        }
        Ok(Json(Value::Array(out)))
    })
    .await
}

/// `POST /api/sources/{agent}/import`：标记导入并排队全量同步；agent 未知时返回 404。
pub async fn import(State(state): State<AppState>, UrlPath(agent): UrlPath<String>) -> ApiResult<Value> {
    let agent = parse_agent(&agent)?;
    let worker = state.worker();
    blocking(move || {
        worker.run(move |ctx| ctx.index.set_imported(agent, true))??;
        worker.enqueue_sync(Some(agent));
        Ok(Json(json!({ "ok": true })))
    })
    .await
}

/// `POST /api/sync` 的请求体；`agent` 为空表示同步全部已导入的 agent；`wait` 为 true 时等这次同步完成再返回。
#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct SyncBody {
    agent: Option<String>,
    wait: bool,
}

/// `POST /api/sync`：立即同步并返回同步进度；agent 未知时返回 404。
/// 默认排队后马上返回；`wait` 为 true 时在后台队列中执行完这次同步再返回，供 Raycast 等客户端刷新后立即重新搜索。
pub async fn sync(State(state): State<AppState>, body: Option<Json<SyncBody>>) -> ApiResult<Value> {
    let Json(body) = body.unwrap_or_default();
    let agent = match body.agent {
        Some(a) => Some(parse_agent(&a)?),
        None => None,
    };
    let worker = state.worker();
    if body.wait {
        return blocking(move || Ok(Json(json!(worker.sync_and_wait(agent)?)))).await;
    }
    worker.enqueue_sync(agent);
    Ok(Json(json!(worker.status())))
}

/// `GET /api/sync/status`：同步进度快照。
pub async fn sync_status(State(state): State<AppState>) -> ApiResult<Value> {
    Ok(Json(json!(state.worker().status())))
}

// ---- 搜索与详情 ----

/// `GET /api/sessions` 的查询参数。
#[derive(Deserialize, Default)]
#[serde(default)]
pub struct SearchParams {
    q: String,
    /// 逗号分隔的 agent 列表。
    agents: String,
    cwd: Option<String>,
    days: Option<u32>,
    subagents: bool,
    /// 逗号分隔的状态列表，默认 active、missing。
    status: String,
    /// 有关键词时的排序：`relevance`(默认)或 `updated`。
    sort: Option<String>,
    offset: u32,
    limit: Option<u32>,
}

fn split_list(s: &str) -> impl Iterator<Item = &str> {
    s.split(',').map(str::trim).filter(|x| !x.is_empty())
}

/// 把搜索参数转成搜索条件；agents 或 sort 含未知值时返回 400。
fn search_query(p: SearchParams) -> Result<SearchQuery, ApiError> {
    let sort = match p.sort.as_deref() {
        None | Some("relevance") => SearchSort::Relevance,
        Some("updated") => SearchSort::Updated,
        Some(_) => return Err(ApiError::bad_request(crate::t!("排序方式只能是 relevance 或 updated", "Sort must be relevance or updated"))),
    };
    let mut query =
        SearchQuery { q: p.q, cwd: p.cwd, days: p.days, include_subagents: p.subagents, sort, offset: p.offset, ..SearchQuery::default() };
    for a in split_list(&p.agents) {
        query.agents.push(parse_agent(a).map_err(|e| ApiError::bad_request(e.message))?);
    }
    let statuses: Vec<String> = split_list(&p.status).map(String::from).collect();
    if !statuses.is_empty() {
        query.statuses = statuses;
    }
    if let Some(limit) = p.limit {
        query.limit = limit;
    }
    Ok(query)
}

/// `GET /api/sessions`：按关键词与过滤条件分页搜索；agents 或 sort 含未知值时返回 400。
pub async fn search(State(state): State<AppState>, Query(p): Query<SearchParams>) -> ApiResult<Value> {
    let query = search_query(p)?;
    blocking(move || Ok(Json(json!(open_index(&state)?.search(&query)?)))).await
}

/// `GET /api/sessions/matching`：参数同搜索，按最后更新倒序列出全部命中的会话(最多 1000 个)，
/// 每项 `{ session, status, fingerprint, alias }`，不含摘要；供“选择全部符合条件的”使用。
pub async fn matching(State(state): State<AppState>, Query(p): Query<SearchParams>) -> ApiResult<Value> {
    let query = search_query(p)?;
    blocking(move || {
        let (total, items) = open_index(&state)?.matching(&query)?;
        let items: Vec<Value> = items
            .into_iter()
            .map(|s| json!({ "session": s.meta, "status": s.status, "fingerprint": s.fingerprint, "alias": s.alias }))
            .collect();
        Ok(Json(json!({ "total": total, "items": items })))
    })
    .await
}

/// 截断工具块与思考块，避免详情响应过大；正文不截断。
fn trim_blocks(messages: Vec<Message>) -> Vec<Message> {
    let cut = |s: String| -> String {
        if s.len() <= DETAIL_BLOCK_LIMIT {
            return s;
        }
        let mut end = DETAIL_BLOCK_LIMIT;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}…", &s[..end])
    };
    messages
        .into_iter()
        .map(|mut m| {
            m.blocks = m
                .blocks
                .into_iter()
                .map(|b| match b {
                    Block::Thinking { text } => Block::Thinking { text: cut(text) },
                    Block::ToolCall { name, input } => Block::ToolCall { name, input: cut(input) },
                    Block::ToolResult { output, is_error } => Block::ToolResult { output: cut(output), is_error },
                    other => other,
                })
                .collect();
            m
        })
        .collect()
}

/// `GET /api/sessions/{agent}/{id}`：元数据、完整度、指纹与对话记录；会话不存在时返回 404。
/// 原始数据读取失败时退回索引中的正文，并在 `load_error` 中说明。
pub async fn detail(State(state): State<AppState>, UrlPath((agent, id)): UrlPath<(String, String)>) -> ApiResult<Value> {
    let agent = parse_agent(&agent)?;
    blocking(move || {
        let session = find_session(&state, agent, &id)?;
        let (messages, load_error) = read_messages(&state, &session)?;
        let completeness = Completeness::of(&session.meta, &session.status);
        Ok(Json(json!({
            "session": session.meta,
            "alias": session.alias,
            "status": session.status,
            "fingerprint": session.fingerprint,
            "completeness": completeness,
            "completeness_label": completeness.label(),
            "completeness_note": completeness.note(),
            "deletable": deletable(agent),
            "load_error": load_error,
            "messages": trim_blocks(messages),
        })))
    })
    .await
}

/// 别名最多的字符数，与 agent 自动截取标题的长度一致。
const MAX_ALIAS_CHARS: usize = 80;

/// `PUT /api/sessions/{agent}/{id}/alias` 的请求体。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AliasBody {
    alias: String,
}

/// `PUT /api/sessions/{agent}/{id}/alias`：设置会话别名，去掉首尾空白后为空表示删除；只写本工具索引，不碰 agent 数据。
/// 请求体含其他字段或别名超过 `MAX_ALIAS_CHARS` 个字符时返回 400，会话不存在时返回 404。
pub async fn set_alias(
    State(state): State<AppState>,
    UrlPath((agent, id)): UrlPath<(String, String)>,
    body: Result<Json<AliasBody>, axum::extract::rejection::JsonRejection>,
) -> ApiResult<Value> {
    let agent = parse_agent(&agent)?;
    let Json(body) = body.map_err(|_| ApiError::bad_request(tr("请求体只能包含 alias", "The request body can only contain alias")))?;
    let alias = body.alias.trim().to_string();
    if alias.chars().count() > MAX_ALIAS_CHARS {
        return Err(ApiError::bad_request(t!("别名最多 {} 个字", "An alias can be at most {} characters", MAX_ALIAS_CHARS)));
    }
    let alias = (!alias.is_empty()).then_some(alias);
    let worker = state.worker();
    blocking(move || {
        let value = alias.clone();
        if !worker.run(move |ctx| ctx.index.set_alias(agent, &id, value.as_deref()))?? {
            return Err(ApiError::not_found(tr("会话不存在", "Session not found")));
        }
        Ok(Json(json!({ "alias": alias })))
    })
    .await
}

// ---- 启动与交接 ----

/// 恢复会话的请求体。
#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct LaunchBody {
    /// 只生成一次性命令，不打开终端(“复制命令”)。
    dry_run: bool,
    /// 基于原会话开一个新会话，原会话不变(fork)；否则恢复原会话。
    fork: bool,
}

/// 构造 `agent` 的启动脚本：程序与固定参数取自启动命令，`args` 为会话参数，排在固定参数之后；
/// Gemini 先做清理检查并经 `gemini-exec` 启动。
/// 生成启动脚本；登记表有 `desktop_url` 的 agent 改为用 `open` 打开桌面版链接(忽略 `args`)，
/// `clipboard` 为启动前复制到剪贴板的文字(见 `LaunchPlan::clipboard`)。
fn build_launch(
    state: &AppState,
    agent: Agent,
    cwd: &Path,
    args: Vec<String>,
    title: &str,
    clipboard: Option<String>,
) -> Result<PreparedLaunch, ApiError> {
    if !cwd.is_dir() {
        return Err(conflict(t!("工作目录已不存在：{}", "Working directory no longer exists: {}", cwd.display())).into());
    }
    if let Some(url) = agent.spec().desktop_url {
        let plan = LaunchPlan { cwd: cwd.to_path_buf(), program: "/usr/bin/open".into(), args: vec![url(cwd)], title: title.to_string(), clipboard };
        return Ok(prepare(&plan, &state.0.paths.launch_dir())?);
    }
    let config = state.0.config.read().map_err(|_| anyhow!(tr("配置锁中毒", "Config lock poisoned")))?.clone();
    let path_env = std::env::var_os("PATH").unwrap_or_default();
    let (bin, mut fixed) = resolve_launch(config.agent(agent), &path_env, agent.display_name()).map_err(|e| conflict(e.to_string()))?;
    fixed.extend(args);
    let args = fixed;
    let plan = if agent == Agent::Gemini {
        let base = std::env::current_dir().map_err(|e| anyhow!(t!("无法读取当前目录：{}", "Cannot read the current directory: {}", e)))?;
        let env = GeminiEnv::from_process(&config.agent(Agent::Gemini).home, &base).map_err(|e| conflict(e.to_string()))?;
        retention_disabled(&env, cwd).map_err(|b| conflict(b.message()))?;
        gemini_launch_plan(&env, &state.0.self_exe, &bin, cwd, &args, title)
    } else {
        LaunchPlan { cwd: cwd.to_path_buf(), program: bin, args, title: title.to_string(), clipboard }
    };
    Ok(prepare(&plan, &state.0.paths.launch_dir())?)
}

/// 在默认终端中执行已生成的命令；失败时返回错误说明，命令仍可复制使用。
fn open_terminal(state: &AppState, prepared: &PreparedLaunch, cwd: &Path, title: &str) -> Option<String> {
    let terminal = state.0.config.read().map(|c| c.terminal).unwrap_or_default();
    let invocation = if terminal == Terminal::Cmux {
        find_cmux(&std::env::var_os("PATH").unwrap_or_default(), &app_dirs()).and_then(|cmux| cmux_invocation(prepared, cwd, title, &cmux))
    } else {
        Ok(terminal_invocation(terminal, prepared, cwd, title, Path::new("")))
    };
    let (program, args) = match invocation {
        Ok(invocation) => invocation,
        Err(e) => return Some(e.to_string()),
    };
    run_invocation(&program, &args).err().map(|e| e.to_string())
}

/// 执行启动脚本并组装返回值。用桌面版打开的 agent(登记表 `desktop_url`)直接执行脚本，不打开终端。
fn launch_response(
    state: &AppState,
    agent: Agent,
    prepared: PreparedLaunch,
    cwd: &Path,
    title: &str,
    dry_run: bool,
    extra: Value,
) -> Json<Value> {
    let error = if dry_run {
        None
    } else if agent.spec().desktop_url.is_some() {
        run_invocation(Path::new("/bin/sh"), &[prepared.script.to_string_lossy().into_owned()]).err().map(|e| e.to_string())
    } else {
        open_terminal(state, &prepared, cwd, title)
    };
    let mut out = json!({ "launched": !dry_run && error.is_none(), "command": prepared.command, "error": error });
    if let (Some(o), Some(e)) = (out.as_object_mut(), extra.as_object()) {
        o.extend(e.clone());
    }
    Json(out)
}

/// 会话的工作目录；没有记录时报冲突。
fn session_cwd(session: &IndexedSession) -> Result<PathBuf, ApiError> {
    session.meta.cwd.as_ref().map(PathBuf::from).ok_or_else(|| conflict(tr("该会话没有记录工作目录", "This session has no recorded working directory")).into())
}

/// `POST /api/sessions/{agent}/{id}/launch`：在默认终端恢复会话，请求体 `fork` 为真时改为 fork 会话，返回一次性命令；
/// 会话已不存在、工作目录缺失、无法 fork 或 Gemini 清理未关闭时返回 409 且不返回命令。
pub async fn launch(
    State(state): State<AppState>,
    UrlPath((agent, id)): UrlPath<(String, String)>,
    body: Option<Json<LaunchBody>>,
) -> ApiResult<Value> {
    let agent = parse_agent(&agent)?;
    let LaunchBody { dry_run, fork } = body.map(|b| b.0).unwrap_or_default();
    blocking(move || {
        let session = find_session(&state, agent, &id)?;
        if session.status == STATUS_TRASHED {
            return Err(conflict(tr("会话在回收区中，无法恢复", "The session is in the trash and cannot be resumed")).into());
        }
        let src = source(&state, agent)?;
        let exists = session.status == STATUS_ACTIVE && src.scan()?.iter().any(|s| s.native_id == id);
        if !exists {
            return Err(conflict(tr("原始会话已不存在，无法恢复", "The original session no longer exists and cannot be resumed")).into());
        }
        let cwd = session_cwd(&session)?;
        let args = if fork { src.fork_args(&session.meta)? } else { src.resume_args(&session.meta) };
        let prepared = build_launch(&state, agent, &cwd, args, &session.meta.title, None)?;
        Ok(launch_response(&state, agent, prepared, &cwd, &session.meta.title, dry_run, json!({})))
    })
    .await
}

/// 跨 agent 接续的请求体：`target` 为目标 agent，`dry_run` 时只生成命令不打开终端。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HandoffBody {
    target: String,
    #[serde(default)]
    dry_run: bool,
}

/// `POST /api/sessions/{agent}/{id}/handoff`：写入交接文件并以提示词启动目标 agent；
/// 目标用桌面版打开时(登记表 `desktop_url`，如 ZCode)打开原工作目录，提示词由启动脚本复制到剪贴板。
/// 目标未知时返回 400，会话在回收区或目标为未放行的 Gemini 时返回 409。
pub async fn handoff(
    State(state): State<AppState>,
    UrlPath((agent, id)): UrlPath<(String, String)>,
    Json(body): Json<HandoffBody>,
) -> ApiResult<Value> {
    let agent = parse_agent(&agent)?;
    let target = body.target.parse::<Agent>().map_err(|_| ApiError::bad_request(t!("不支持的目标 agent：{}", "Unsupported target agent: {}", body.target)))?;
    blocking(move || {
        let session = find_session(&state, agent, &id)?;
        if session.status == STATUS_TRASHED {
            return Err(conflict(tr("会话在回收区中，无法接续", "The session is in the trash and cannot be handed off")).into());
        }
        let (messages, load_error) = read_messages(&state, &session)?;
        if let Some(e) = load_error {
            return Err(ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, t!("读取源会话失败：{}", "Failed to read the source session: {}", e)));
        }
        let cwd = session_cwd(&session)?;
        let completeness = Completeness::of(&session.meta, &session.status);
        let handoff_dir = state.0.paths.handoff_dir();
        let file = write_handoff(&handoff_dir, &session.meta, &messages, completeness)?;
        let prompt = handoff_prompt(agent, &file, completeness);
        let args = source(&state, target)?.new_session_args(&prompt, &handoff_dir);
        let clipboard = target.spec().desktop_url.is_some().then_some(prompt);
        let prepared = build_launch(&state, target, &cwd, args, &session.meta.title, clipboard)?;
        Ok(launch_response(&state, target, prepared, &cwd, &session.meta.title, body.dry_run, json!({ "handoff_file": file })))
    })
    .await
}

// ---- 导出 ----

/// 导出参数：`format` 为 `md`(默认)或 `json`。
#[derive(Deserialize, Default)]
#[serde(default)]
pub struct ExportParams {
    format: String,
}

/// `GET /api/sessions/{agent}/{id}/export`：以附件形式下载 Markdown 或 JSON；格式未知时返回 400。
pub async fn export(
    State(state): State<AppState>,
    UrlPath((agent, id)): UrlPath<(String, String)>,
    Query(p): Query<ExportParams>,
) -> Result<Response, ApiError> {
    let agent = parse_agent(&agent)?;
    let format = export_format(&p.format)?;
    blocking(move || {
        let session = find_session(&state, agent, &id)?;
        let body = export_body(&state, &session, format)?;
        let short: String = id.chars().filter(|c| c.is_ascii_alphanumeric()).take(8).collect();
        let disposition = format!("attachment; filename=\"{}-{short}.{}\"", agent.as_str(), format.ext());
        Ok(([(header::CONTENT_TYPE, format.mime().to_string()), (header::CONTENT_DISPOSITION, disposition)], body).into_response())
    })
    .await
}

/// 导出格式。
#[derive(Clone, Copy)]
enum ExportFormat {
    Markdown,
    Json,
}

impl ExportFormat {
    fn ext(self) -> &'static str {
        match self {
            ExportFormat::Markdown => "md",
            ExportFormat::Json => "json",
        }
    }

    fn mime(self) -> &'static str {
        match self {
            ExportFormat::Markdown => "text/markdown; charset=utf-8",
            ExportFormat::Json => "application/json; charset=utf-8",
        }
    }
}

/// 解析导出格式：`md`(默认，可省略)或 `json`，其他返回 400。
fn export_format(format: &str) -> Result<ExportFormat, ApiError> {
    match format {
        "" | "md" => Ok(ExportFormat::Markdown),
        "json" => Ok(ExportFormat::Json),
        other => Err(ApiError::bad_request(t!("不支持的导出格式：{}", "Unsupported export format: {}", other))),
    }
}

/// 按格式生成单个会话的导出正文。
fn export_body(state: &AppState, session: &IndexedSession, format: ExportFormat) -> Result<String, ApiError> {
    let (messages, _) = read_messages(state, session)?;
    Ok(match format {
        ExportFormat::Json => serde_json::to_string_pretty(&render_json(&session.meta, &messages)).map_err(anyhow::Error::from)?,
        ExportFormat::Markdown => render_markdown(&session.meta, &messages, Completeness::of(&session.meta, &session.status), TOOL_LIMIT_BYTES),
    })
}

/// 批量导出中的一个会话。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportItem {
    agent: Agent,
    native_id: String,
}

/// `POST /api/export` 的请求体；`format` 为 `md`(默认)或 `json`。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportBatch {
    items: Vec<ExportItem>,
    #[serde(default)]
    format: String,
}

/// `POST /api/export`：把多个会话导出为一个 zip，每个会话一个文件(含回收区中和原始会话已不存在的)。
/// 条目为空或超过 1000 个、格式未知时返回 400，会话不存在时返回 404。
pub async fn export_batch(State(state): State<AppState>, Json(body): Json<ExportBatch>) -> Result<Response, ApiError> {
    let format = export_format(&body.format)?;
    if body.items.is_empty() {
        return Err(ApiError::bad_request(tr("没有要导出的会话", "No sessions to export")));
    }
    if body.items.len() > MATCHING_LIMIT as usize {
        return Err(ApiError::bad_request(t!("一次最多导出 {} 个会话", "You can export at most {} sessions at a time", MATCHING_LIMIT)));
    }
    blocking(move || {
        let mut files = Vec::with_capacity(body.items.len());
        for item in &body.items {
            let session = find_session(&state, item.agent, &item.native_id)?;
            let title = session.alias.clone().unwrap_or_else(|| session.meta.title.clone());
            files.push((export_file_name(item.agent, &item.native_id, &title, format.ext()), export_body(&state, &session, format)?));
        }
        let zip = export_zip(&files)?;
        let disposition = format!("attachment; filename=\"agent-sessions-{}.zip\"", chrono::Local::now().format("%Y%m%d-%H%M"));
        Ok(([(header::CONTENT_TYPE, "application/zip".to_string()), (header::CONTENT_DISPOSITION, disposition)], zip).into_response())
    })
    .await
}

// ---- 回收区与清理 ----

/// 移入回收区的请求体：`fingerprint` 为用户确认时页面展示的指纹。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrashBody {
    fingerprint: String,
}

/// 不支持在本工具中删除的 agent(见登记表)返回 409。
fn reject_undeletable(agent: Agent) -> Result<(), ApiError> {
    if !deletable(agent) {
        let name = agent.display_name();
        let message = t!("{} 会话请在 {} 中删除(本工具不支持删除)", "Delete {} sessions in {}; deleting them here is not supported", name, name);
        return Err(ApiError::new(StatusCode::CONFLICT, message));
    }
    Ok(())
}

/// 批量清理的条件或条目含不支持删除的 agent 时返回 400。
fn reject_cleanup(agents: impl IntoIterator<Item = Agent>) -> Result<(), ApiError> {
    match agents.into_iter().find(|a| !deletable(*a)) {
        Some(a) => Err(ApiError::bad_request(t!("{} 会话不支持批量清理", "{} sessions cannot be cleaned up in bulk", a.display_name()))),
        None => Ok(()),
    }
}

/// `POST /api/sessions/{agent}/{id}/trash`：移入回收区；OpenCode、指纹不一致等冲突返回 409。
pub async fn trash(
    State(state): State<AppState>,
    UrlPath((agent, id)): UrlPath<(String, String)>,
    Json(body): Json<TrashBody>,
) -> ApiResult<Value> {
    let agent = parse_agent(&agent)?;
    reject_undeletable(agent)?;
    let worker = state.worker();
    blocking(move || {
        let entry = worker.run(move |ctx| trash::trash_session(ctx, agent, &id, &body.fingerprint))??;
        Ok(Json(json!({ "entry": entry })))
    })
    .await
}

/// `POST /api/cleanup/preview`：按条件预览可清理的会话(最多 1000 条)；条件含 OpenCode 时返回 400。
pub async fn cleanup_preview(State(state): State<AppState>, Json(filter): Json<CleanupFilter>) -> ApiResult<Value> {
    reject_cleanup(filter.agents.iter().copied())?;
    blocking(move || {
        let (total, items) = open_index(&state)?.cleanup_candidates(&filter)?;
        let items: Vec<Value> =
            items.into_iter().map(|s| json!({ "session": s.meta, "status": s.status, "fingerprint": s.fingerprint })).collect();
        Ok(Json(json!({ "total": total, "items": items })))
    })
    .await
}

/// 批量清理中的一条：会话定位与预览时的指纹。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CleanupItem {
    agent: Agent,
    native_id: String,
    fingerprint: String,
}

/// `POST /api/cleanup/apply` 的请求体。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CleanupApply {
    items: Vec<CleanupItem>,
}

#[derive(Serialize)]
struct CleanupResult {
    agent: Agent,
    native_id: String,
    entry: Option<String>,
    error: Option<String>,
}

/// `POST /api/cleanup/apply`：逐条移入回收区并返回每条结果；含 OpenCode 时返回 400。
pub async fn cleanup_apply(State(state): State<AppState>, Json(body): Json<CleanupApply>) -> ApiResult<Value> {
    reject_cleanup(body.items.iter().map(|i| i.agent))?;
    let worker = state.worker();
    blocking(move || {
        let results = worker.run(move |ctx| {
            body.items
                .into_iter()
                .map(|i| match trash::trash_session(ctx, i.agent, &i.native_id, &i.fingerprint) {
                    Ok(entry) => CleanupResult { agent: i.agent, native_id: i.native_id, entry: Some(entry), error: None },
                    Err(e) => CleanupResult { agent: i.agent, native_id: i.native_id, entry: None, error: Some(format!("{e:#}")) },
                })
                .collect::<Vec<_>>()
        })?;
        Ok(Json(json!(results)))
    })
    .await
}

/// `GET /api/trash`：回收区条目，附带清单中的错误与步骤状态，以及会话的记录数、最后更新时间与别名
/// (会话已不在索引中时为 null)。
pub async fn trash_list(State(state): State<AppState>) -> ApiResult<Value> {
    blocking(move || {
        let index = open_index(&state)?;
        let rows = index.trash_entries()?;
        let trash_dir = state.0.paths.trash_dir();
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let manifest = trash::read_manifest(&trash_dir.join(&r.id)).ok();
            let session = index.get_session(r.agent, &r.native_id)?;
            let mut v = json!(r);
            v["error"] = json!(manifest.as_ref().and_then(|m| m.error.clone()));
            v["steps"] = json!(manifest.map(|m| m.steps).unwrap_or_default());
            v["message_count"] = json!(session.as_ref().map(|s| s.meta.message_count));
            v["updated_at"] = json!(session.as_ref().and_then(|s| s.meta.updated_at));
            v["alias"] = json!(session.and_then(|s| s.alias));
            out.push(v);
        }
        Ok(Json(Value::Array(out)))
    })
    .await
}

/// 回收区批量操作。
#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub enum TrashAction {
    Restore,
    Purge,
    Retry,
}

/// `POST /api/trash/batch` 的请求体。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrashBatch {
    action: TrashAction,
    entries: Vec<String>,
}

/// `POST /api/trash/batch`：在后台队列中逐条还原、彻底删除或重试，返回每条的结果 `[{ entry, error }]`；
/// 还原成功的会话按 agent 各排队同步一次。entries 为空时返回 400。
pub async fn trash_batch(State(state): State<AppState>, Json(body): Json<TrashBatch>) -> ApiResult<Value> {
    if body.entries.is_empty() {
        return Err(ApiError::bad_request(tr("没有选中回收区中的会话", "No sessions in the trash are selected")));
    }
    let worker = state.worker();
    blocking(move || {
        let action = body.action;
        let (results, restored) = worker.run(move |ctx| {
            let mut restored = std::collections::BTreeSet::new();
            let results: Vec<Value> = body
                .entries
                .into_iter()
                .map(|entry| {
                    let outcome = match action {
                        TrashAction::Restore => trash::restore(ctx, &entry).map(|agent| {
                            restored.insert(agent);
                        }),
                        TrashAction::Purge => trash::purge(ctx, &entry),
                        TrashAction::Retry => trash::retry(ctx, &entry),
                    };
                    json!({ "entry": entry, "error": outcome.err().map(|e| format!("{e:#}")) })
                })
                .collect();
            (results, restored)
        })?;
        for agent in restored {
            worker.enqueue_sync(Some(agent));
        }
        Ok(Json(Value::Array(results)))
    })
    .await
}

/// `POST /api/trash/{entry}/restore`：还原条目并排队同步该 agent；原路径已存在等冲突返回 409。
pub async fn trash_restore(State(state): State<AppState>, UrlPath(entry): UrlPath<String>) -> ApiResult<Value> {
    let worker = state.worker();
    blocking(move || {
        let agent = worker.run(move |ctx| trash::restore(ctx, &entry))??;
        worker.enqueue_sync(Some(agent));
        Ok(Json(json!({ "ok": true })))
    })
    .await
}

/// `POST /api/trash/{entry}/retry`：按原操作类型重试需要处理的条目。
pub async fn trash_retry(State(state): State<AppState>, UrlPath(entry): UrlPath<String>) -> ApiResult<Value> {
    let worker = state.worker();
    blocking(move || {
        worker.run(move |ctx| trash::retry(ctx, &entry))??;
        Ok(Json(json!({ "ok": true })))
    })
    .await
}

/// `DELETE /api/trash/{entry}`：彻底删除条目，无法还原。
pub async fn trash_purge(State(state): State<AppState>, UrlPath(entry): UrlPath<String>) -> ApiResult<Value> {
    let worker = state.worker();
    blocking(move || {
        worker.run(move |ctx| trash::purge(ctx, &entry))??;
        Ok(Json(json!({ "ok": true })))
    })
    .await
}

/// 清空回收区：逐条彻底删除状态为 trashed 的条目，需要处理的条目保留。
pub async fn trash_clear(State(state): State<AppState>) -> ApiResult<Value> {
    let worker = state.worker();
    blocking(move || {
        let (purged, errors) = worker.run(|ctx| {
            let rows = ctx.index.trash_entries().unwrap_or_default();
            let mut purged = 0;
            let mut errors = Vec::new();
            for r in rows.into_iter().filter(|r| r.state == trash::State::Trashed.as_str()) {
                match trash::purge(ctx, &r.id) {
                    Ok(()) => purged += 1,
                    Err(e) => errors.push(t!("{}：{:#}", "{}: {:#}", r.title, e)),
                }
            }
            (purged, errors)
        })?;
        Ok(Json(json!({ "purged": purged, "errors": errors })))
    })
    .await
}

// ---- 设置 ----

/// 设置页数据：默认终端、端口，以及各 agent 的数据目录、CLI 路径、启动命令和启动命令解析结果。
fn settings_json(config: &Config) -> Value {
    let path_env = std::env::var_os("PATH").unwrap_or_default();
    let agents: Vec<Value> = Agent::ALL
        .iter()
        .map(|a| {
            let cfg = config.agent(*a);
            let resolved = resolve_launch(cfg, &path_env, a.display_name());
            json!({
                "agent": a,
                "name": a.display_name(),
                "home": cfg.home,
                "bin": cfg.bin,
                "launch": cfg.launch,
                "launch_program": resolved.as_ref().ok().map(|(p, _)| p),
                "launch_error": resolved.err().map(|e| e.to_string()),
            })
        })
        .collect();
    let dirs = app_dirs();
    // 各终端能否使用；error 为 null 表示可用，否则是不能用的原因。
    let terminals: Vec<Value> = [Terminal::Terminal, Terminal::Iterm2, Terminal::Ghostty, Terminal::Cmux]
        .into_iter()
        .map(|t| json!({ "id": t, "error": terminal_problem(t, &path_env, &dirs) }))
        .collect();
    json!({
        "terminal": config.terminal,
        "terminals": terminals,
        "port": config.port,
        "sync_on_start": config.sync_on_start,
        "sync_interval_minutes": config.sync_interval_minutes,
        "theme": config.theme,
        "language": config.language,
        "agents": agents,
    })
}

/// `GET /api/settings`：设置页数据，见 `settings_json`。
pub async fn settings(State(state): State<AppState>) -> ApiResult<Value> {
    let config = state.0.config.read().map_err(|_| anyhow!(tr("配置锁中毒", "Config lock poisoned")))?.clone();
    Ok(Json(settings_json(&config)))
}

/// `PUT /api/settings` 的请求体：只允许修改默认终端、启动命令与同步设置，字段都可省略。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsUpdate {
    terminal: Option<Terminal>,
    /// 各 agent 的启动命令；空字符串表示恢复使用配置文件中的 `bin`。
    #[serde(default)]
    launch: BTreeMap<Agent, String>,
    sync_on_start: Option<bool>,
    /// 定时同步间隔(分钟)，0 表示关闭，最大 `MAX_SYNC_INTERVAL_MINUTES`。
    sync_interval_minutes: Option<u32>,
    theme: Option<Theme>,
    language: Option<Language>,
}

/// 修改默认终端、启动命令与同步设置，立即生效并写入配置文件，返回新的设置页数据。
/// 端口、数据目录、CLI 路径只能在配置文件中修改，请求含其他字段时返回 400；
/// 终端不可用、同步间隔超出范围、非空启动命令格式错误或找不到程序时返回 400，且不保存任何改动；清空启动命令不做校验。
pub async fn update_settings(State(state): State<AppState>, body: Result<Json<SettingsUpdate>, axum::extract::rejection::JsonRejection>) -> ApiResult<Value> {
    let Json(update) = body.map_err(|_| ApiError::bad_request(tr(
            "只能修改默认终端、启动命令、同步设置、外观和语言",
            "Only the default terminal, launch commands, sync settings, appearance and language can be changed",
        )))?;
    if update.sync_interval_minutes.is_some_and(|m| m > MAX_SYNC_INTERVAL_MINUTES) {
        return Err(ApiError::bad_request(t!("定时同步间隔最多 {} 分钟", "The sync interval can be at most {} minutes", MAX_SYNC_INTERVAL_MINUTES)));
    }
    blocking(move || {
        let path_env = std::env::var_os("PATH").unwrap_or_default();
        let mut config = state.0.config.write().map_err(|_| anyhow!(tr("配置锁中毒", "Config lock poisoned")))?;
        let mut next = config.clone();
        if let Some(terminal) = update.terminal {
            if let Some(problem) = terminal_problem(terminal, &path_env, &app_dirs()) {
                return Err(ApiError::bad_request(problem));
            }
            next.terminal = terminal;
        }
        if let Some(on) = update.sync_on_start {
            next.sync_on_start = on;
        }
        if let Some(minutes) = update.sync_interval_minutes {
            next.sync_interval_minutes = minutes;
        }
        if let Some(theme) = update.theme {
            next.theme = theme;
        }
        if let Some(language) = update.language {
            next.language = language;
        }
        for (agent, launch) in update.launch {
            let cfg = next.agents.get_mut(&agent).ok_or_else(|| anyhow!(t!("缺少 {} 的配置", "Missing config for {}", agent.display_name())))?;
            cfg.launch = launch.trim().to_string();
            // 清空表示恢复使用 bin，即使 bin 暂时找不到也允许保存，问题在设置页展示。
            if !cfg.launch.is_empty() {
                resolve_launch(cfg, &path_env, agent.display_name()).map_err(|e| ApiError::bad_request(e.to_string()))?;
            }
        }
        next.save(&state.0.paths.config_file)?;
        // 语言保存成功后才切换，之后返回给页面的文字、导出与交接文件都用新语言。
        if update.language.is_some() {
            crate::i18n::set_lang(next.language.resolve());
        }
        *config = next;
        Ok(Json(settings_json(&config)))
    })
    .await
}
