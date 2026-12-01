//! 本地网页服务：路由、安全校验、内嵌静态资源与服务启动(方案第 13、16 节)。

mod api;

use std::io::IsTerminal;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::{Context, Result};
use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use rust_embed::RustEmbed;

use crate::config::{Config, Paths};
use crate::index::Index;
use crate::launch::cleanup_old_scripts;
use crate::sources::{Source, build_sources};
use crate::trash;
use crate::worker::{WorkerCtx, WorkerHandle};

/// 写请求必须携带的令牌头。
pub const TOKEN_HEADER: &str = "x-agent-session-index-token";

#[derive(RustEmbed)]
#[folder = "web/"]
struct Assets;

/// 接口共享的状态。
#[derive(Clone)]
pub struct AppState(Arc<Inner>);

struct Inner {
    config: Arc<RwLock<Config>>,
    paths: Paths,
    worker: WorkerHandle,
    token: String,
    port: u16,
    /// 接口线程只读使用的适配器(与后台线程各自一份)。
    sources: Vec<Box<dyn Source>>,
    self_exe: PathBuf,
}

impl AppState {
    /// 打开索引库并启动后台线程：先做回收区对账，配置开启时再同步一次已导入的 agent；
    /// `schedule` 为 true 时按配置中的间隔定时同步，测试中传 false。
    pub fn new(paths: Paths, config: Config, port: u16, token: String, schedule: bool) -> Result<AppState> {
        let index = Index::open(&paths.index_db())?;
        let ctx_sources = build_sources(&config);
        let sources = build_sources(&config);
        let sync_on_start = config.sync_on_start;
        let config = Arc::new(RwLock::new(config));
        let ctx = WorkerCtx { index, sources: ctx_sources, paths: paths.clone(), config: config.clone() };
        let worker = WorkerHandle::start(ctx, |ctx| {
            let report = trash::reconcile(ctx);
            for e in &report.errors {
                eprintln!("{}", crate::t!("回收区对账：{}", "Trash reconciliation: {}", e));
            }
        });
        if sync_on_start {
            worker.enqueue_sync(None);
        }
        if schedule {
            let config = config.clone();
            // 配置锁中毒时按关闭处理，不让定时线程崩溃。
            worker.spawn_scheduler(move || config.read().map(|c| c.sync_interval_minutes).unwrap_or(0));
        }
        let self_exe = std::env::current_exe().context(crate::i18n::tr("无法确定本程序路径", "Cannot determine the path of this program"))?;
        Ok(AppState(Arc::new(Inner { config, paths, worker, token, port, sources, self_exe })))
    }

    /// 后台队列句柄。
    pub fn worker(&self) -> WorkerHandle {
        self.0.worker.clone()
    }
}

/// 构造全部路由并挂上安全校验中间件。
pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/", get(index_html))
        .route("/assets/{*path}", get(asset))
        .route("/api/agents", get(api::agents))
        .route("/api/sources", get(api::sources))
        .route("/api/sources/{agent}/import", post(api::import))
        .route("/api/sync", post(api::sync))
        .route("/api/sync/status", get(api::sync_status))
        .route("/api/sessions", get(api::search))
        .route("/api/sessions/matching", get(api::matching))
        .route("/api/sessions/{agent}/{id}", get(api::detail))
        .route("/api/sessions/{agent}/{id}/launch", post(api::launch))
        .route("/api/sessions/{agent}/{id}/export", get(api::export))
        .route("/api/sessions/{agent}/{id}/handoff", post(api::handoff))
        .route("/api/sessions/{agent}/{id}/trash", post(api::trash))
        .route("/api/sessions/{agent}/{id}/alias", put(api::set_alias))
        .route("/api/export", post(api::export_batch))
        .route("/api/cleanup/preview", post(api::cleanup_preview))
        .route("/api/cleanup/apply", post(api::cleanup_apply))
        .route("/api/trash", get(api::trash_list).delete(api::trash_clear))
        .route("/api/trash/batch", post(api::trash_batch))
        .route("/api/trash/{entry}/restore", post(api::trash_restore))
        .route("/api/trash/{entry}/retry", post(api::trash_retry))
        .route("/api/trash/{entry}", delete(api::trash_purge))
        .route("/api/settings", get(api::settings).put(api::update_settings))
        .layer(middleware::from_fn_with_state(state.clone(), guard))
        .with_state(state)
}

/// 所有路由校验 Host(防 DNS rebinding)；非 GET 请求校验令牌与 Origin(防 CSRF)。
async fn guard(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let port = state.0.port;
    let allowed = [format!("127.0.0.1:{port}"), format!("localhost:{port}")];
    let headers = req.headers();
    let host_ok = headers.get(header::HOST).and_then(|h| h.to_str().ok()).is_some_and(|h| allowed.iter().any(|a| a == h));
    if !host_ok {
        return forbidden();
    }
    if req.method() != Method::GET && req.method() != Method::HEAD {
        let token_ok = headers.get(TOKEN_HEADER).and_then(|h| h.to_str().ok()) == Some(state.0.token.as_str());
        let origin_ok = headers
            .get(header::ORIGIN)
            .and_then(|h| h.to_str().ok())
            .is_none_or(|o| allowed.iter().any(|a| o == format!("http://{a}")));
        if !token_ok || !origin_ok {
            return forbidden();
        }
    }
    next.run(req).await
}

fn forbidden() -> Response {
    (StatusCode::FORBIDDEN, axum::Json(serde_json::json!({ "error": crate::i18n::tr("拒绝访问", "Access denied") }))).into_response()
}

/// 首页：写入本次启动的令牌、界面语言与外观设置，禁止缓存。
/// 外观在服务端写入，首屏绘制前由页面头部的小脚本换算成浅色或深色，不会先闪一下另一种颜色。
async fn index_html(State(state): State<AppState>) -> Response {
    let Some(file) = Assets::get("index.html") else { return StatusCode::NOT_FOUND.into_response() };
    let theme = state.0.config.read().map(|c| c.theme).unwrap_or_default();
    let theme = serde_json::to_value(theme).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
    let html = String::from_utf8_lossy(&file.data)
        .replace("{{TOKEN}}", &state.0.token)
        .replace("{{LANG}}", crate::i18n::lang().html())
        .replace("{{THEME}}", &theme);
    let mut resp = Html(html).into_response();
    resp.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

/// 内嵌静态资源。
async fn asset(axum::extract::Path(path): axum::extract::Path<String>) -> Response {
    let Some(file) = Assets::get(&path) else { return StatusCode::NOT_FOUND.into_response() };
    let mime = match path.rsplit('.').next() {
        Some("js") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("html") => "text/html; charset=utf-8",
        _ => "application/octet-stream",
    };
    ([(header::CONTENT_TYPE, mime), (header::CACHE_CONTROL, "no-cache")], file.data.into_owned()).into_response()
}

/// 本机 `port` 上是否已经运行着 agent-session-index：请求首页，看有没有令牌 meta。
/// 只在启动时端口被占用后调用一次，连接与读取各最多等 2 秒。
fn existing_instance(port: u16) -> bool {
    use std::io::{Read, Write};
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut stream) = std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(2)) else { return false };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let request = format!("GET / HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\n\r\n");
    if stream.write_all(request.as_bytes()).is_err() {
        return false;
    }
    let mut body = Vec::new();
    let _ = stream.read_to_end(&mut body);
    String::from_utf8_lossy(&body).contains(r#"<meta name="agent-session-index-token""#)
}

fn open_in_browser(url: &str) {
    let _ = std::process::Command::new("open").arg(url).spawn();
}

/// 启动服务：只监听 127.0.0.1，启动时清理 1 天前的启动脚本，可选打开浏览器。
/// 端口已被另一个 agent-session-index 占用时(例如再次双击运行)只打开页面并正常退出。
pub async fn serve(port_override: Option<u16>, open_browser: bool) -> Result<()> {
    let paths = Paths::resolve();
    let mut config = Config::load(&paths.config_file)?;
    // 第一次运行还没有配置文件：默认终端选一个已安装的，用户在设置页改过后才写入配置文件。
    if !paths.config_file.exists() {
        let path_env = std::env::var_os("PATH").unwrap_or_default();
        // cmux 会在它的终端里设置 CMUX_SOCKET_PATH；有它说明本服务是在 cmux 中启动的，cmux 才允许连接。
        let inside_cmux = std::env::var_os("CMUX_SOCKET_PATH").is_some();
        config.terminal = crate::launch::terminal::pick_default_terminal(&path_env, &crate::launch::terminal::app_dirs(), inside_cmux);
    }
    crate::i18n::set_lang(config.language.resolve());
    let port = port_override.unwrap_or(config.port);
    let url = format!("http://127.0.0.1:{port}/");
    let listener = match tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
        Ok(listener) => listener,
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse && existing_instance(port) => {
            println!("{}", crate::t!("agent-session-index 已在运行：{}", "agent-session-index is already running: {}", url));
            if open_browser {
                open_in_browser(&url);
            }
            return Ok(());
        }
        Err(e) => {
            return Err(e).with_context(|| {
                crate::t!(
                    "无法监听 127.0.0.1:{}，端口可能已被其他程序占用，可在配置文件 {} 中修改 port",
                    "Cannot listen on 127.0.0.1:{}; the port may be in use by another program. You can change port in the config file {}",
                    port,
                    paths.config_file.display()
                )
            });
        }
    };
    cleanup_old_scripts(&paths.launch_dir(), Duration::from_secs(86_400));
    let token = format!("{:016x}{:016x}", rand::random::<u64>(), rand::random::<u64>());
    let state = AppState::new(paths, config, port, token, true)?;
    println!("{}", crate::t!("agent-session-index 已启动：{}", "agent-session-index started: {}", url));
    // 只在终端窗口中运行(例如双击)时提示；script/start.sh 在后台运行，输出写进日志，不需要这句。
    if std::io::stdout().is_terminal() {
        println!("{}", crate::i18n::tr("关闭这个窗口或按 Ctrl+C 停止服务。", "Close this window or press Ctrl+C to stop the service."));
    }
    if open_browser {
        open_in_browser(&url);
    }
    axum::serve(listener, router(state))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
        .context(crate::i18n::tr("网页服务异常退出", "The web service exited unexpectedly"))
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    use super::existing_instance;

    /// 在随机端口上起一个只应答一次的服务，返回端口。
    fn answer_once(body: &'static str) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut req = Vec::new();
            let mut buf = [0u8; 256];
            while !req.ends_with(b"\r\n\r\n") {
                let Ok(n @ 1..) = s.read(&mut buf) else { break };
                req.extend_from_slice(&buf[..n]);
            }
            let _ = write!(s, "HTTP/1.0 200 OK\r\nContent-Type: text/html\r\n\r\n{body}");
        });
        port
    }

    #[test]
    fn existing_instance_recognizes_only_agent_session_index() {
        assert!(existing_instance(answer_once(r#"<meta name="agent-session-index-token" content="abc">"#)));
        assert!(!existing_instance(answer_once("<html>其他程序</html>")));
        let closed = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        assert!(!existing_instance(closed));
    }
}
