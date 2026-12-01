//! 接口集成测试：用 `tower::ServiceExt::oneshot` 直接调用路由，数据源指向临时样本。

use std::path::{Path, PathBuf};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

use agent_session_index::config::{Config, Paths};
use agent_session_index::model::Agent;
use agent_session_index::web::{AppState, router};

const PORT: u16 = 7788;
const TOKEN: &str = "test-token";
const HOST: &str = "127.0.0.1:7788";

struct App {
    /// 只有最初创建的实例持有临时目录；“重启”出来的实例共用它。
    _dir: Option<tempfile::TempDir>,
    root: PathBuf,
    state: AppState,
    router: Router,
}

/// 夹具配置：各家数据目录都指向 root 下的临时目录。
fn fixture_config(root: &std::path::Path) -> Config {
    let mut config = Config::default();
    for agent in Agent::ALL {
        let a = config.agents.get_mut(&agent).unwrap();
        a.home = root.join(agent.as_str());
        a.bin = "/usr/bin/false".into();
    }
    config.agents.get_mut(&Agent::Gemini).unwrap().home = root.join("gemini-user/.gemini");
    // 模拟没有安装 Grok：命令行程序找不到。
    config.agents.get_mut(&Agent::Grok).unwrap().bin = "as-no-such-grok".into();
    config
}

/// 各家数据目录都指向临时目录；Claude 写入一个会话样本，Gemini 写入一个会话样本。
fn app() -> App {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let config = fixture_config(&root);

    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let claude = root.join("claude/projects/-work/c-111.jsonl");
    std::fs::create_dir_all(claude.parent().unwrap()).unwrap();
    let line = json!({"type":"user","cwd":work,"timestamp":"2026-11-27T01:00:00Z","origin":{"kind":"human"},
                      "message":{"content":"排查支付回调超时的问题"}});
    std::fs::write(&claude, format!("{line}\n")).unwrap();

    let gem = root.join("gemini-user/.gemini/tmp/p/chats/session-a.jsonl");
    std::fs::create_dir_all(gem.parent().unwrap()).unwrap();
    std::fs::write(gem.parent().unwrap().parent().unwrap().join(".project_root"), work.to_str().unwrap()).unwrap();
    std::fs::write(
        &gem,
        format!("{}\n{}\n", json!({"sessionId":"44444444-4444-4444-8444-444444444444","projectHash":"h"}), json!({"id":"m","type":"user","content":"双子座提问"})),
    )
    .unwrap();

    let paths = Paths { config_file: root.join("config.toml"), data_dir: root.join("data") };
    let state = AppState::new(paths, config, PORT, TOKEN.to_string(), false).unwrap();
    let router = router(state.clone());
    App { _dir: Some(dir), root, state, router }
}

impl App {
    async fn call(&self, req: Request<Body>) -> (StatusCode, Value, axum::http::HeaderMap) {
        let resp = self.router.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let headers = resp.headers().clone();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let body = serde_json::from_slice(&bytes).unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
        (status, body, headers)
    }

    async fn get(&self, uri: &str) -> (StatusCode, Value) {
        let (s, b, _) = self.call(Request::get(uri).header(header::HOST, HOST).body(Body::empty()).unwrap()).await;
        (s, b)
    }

    async fn send(&self, method: &str, uri: &str, body: Value) -> (StatusCode, Value) {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, HOST)
            .header("x-agent-session-index-token", TOKEN)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let (s, b, _) = self.call(req).await;
        (s, b)
    }

    /// 与 `send` 相同的请求，返回原始字节(用于 zip 等非 JSON 响应)。
    async fn send_bytes(&self, method: &str, uri: &str, body: Value) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, HOST)
            .header("x-agent-session-index-token", TOKEN)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = self.router.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let headers = resp.headers().clone();
        (status, headers, resp.into_body().collect().await.unwrap().to_bytes().to_vec())
    }

    /// 模拟重启服务：沿用同一数据目录，用改过的夹具配置新建状态，并等后台启动任务跑完。
    async fn restart(&self, tweak: impl FnOnce(&mut Config)) -> App {
        let mut config = fixture_config(&self.root);
        tweak(&mut config);
        let paths = Paths { config_file: self.root.join("config.toml"), data_dir: self.root.join("data") };
        let state = AppState::new(paths, config, PORT, TOKEN.to_string(), false).unwrap();
        let worker = state.worker();
        tokio::task::spawn_blocking(move || worker.run(|_| ()).unwrap()).await.unwrap();
        App { _dir: None, root: self.root.clone(), router: router(state.clone()), state }
    }

    /// 导入 agent 并等待后台同步完成。
    async fn import(&self, agent: &str) {
        let (s, _) = self.send("POST", &format!("/api/sources/{agent}/import"), json!({})).await;
        assert_eq!(s, StatusCode::OK);
        let worker = self.state.worker();
        tokio::task::spawn_blocking(move || worker.run(|_| ()).unwrap()).await.unwrap();
    }
}

#[tokio::test]
async fn wrong_host_403() {
    let a = app();
    let req = Request::get("/api/sources").header(header::HOST, "evil.example:7788").body(Body::empty()).unwrap();
    assert_eq!(a.call(req).await.0, StatusCode::FORBIDDEN);
    let req = Request::get("/").header(header::HOST, "127.0.0.1:9999").body(Body::empty()).unwrap();
    assert_eq!(a.call(req).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn post_without_or_with_wrong_token_403() {
    let a = app();
    let req = Request::post("/api/sync").header(header::HOST, HOST).body(Body::from("{}")).unwrap();
    assert_eq!(a.call(req).await.0, StatusCode::FORBIDDEN);
    let req = Request::post("/api/sync").header(header::HOST, HOST).header("x-agent-session-index-token", "old").body(Body::from("{}")).unwrap();
    assert_eq!(a.call(req).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn cross_origin_403() {
    let a = app();
    let req = Request::post("/api/sync")
        .header(header::HOST, HOST)
        .header("x-agent-session-index-token", TOKEN)
        .header(header::ORIGIN, "http://evil.example")
        .body(Body::from("{}"))
        .unwrap();
    assert_eq!(a.call(req).await.0, StatusCode::FORBIDDEN);
    let req = Request::post("/api/sync")
        .header(header::HOST, HOST)
        .header("x-agent-session-index-token", TOKEN)
        .header(header::ORIGIN, "http://127.0.0.1:7788")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from("{}"))
        .unwrap();
    assert_eq!(a.call(req).await.0, StatusCode::OK);
}

#[tokio::test]
async fn index_html_no_store_and_token_meta() {
    let a = app();
    let (s, body, headers) = a.call(Request::get("/").header(header::HOST, HOST).body(Body::empty()).unwrap()).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert!(headers.get(header::ACCESS_CONTROL_ALLOW_ORIGIN).is_none());
    assert!(body.as_str().unwrap().contains(&format!("content=\"{TOKEN}\"")));
    let (s, _, headers) = a.call(Request::get("/assets/app.js").header(header::HOST, HOST).body(Body::empty()).unwrap()).await;
    assert_eq!(s, StatusCode::OK);
    assert!(headers[header::CONTENT_TYPE].to_str().unwrap().starts_with("text/javascript"));
}

#[tokio::test]
async fn favicon_linked_from_index_and_served_as_svg() {
    let a = app();
    let (_, body, _) = a.call(Request::get("/").header(header::HOST, HOST).body(Body::empty()).unwrap()).await;
    assert!(body.as_str().unwrap().contains(r#"<link rel="icon" href="/assets/favicon.svg" type="image/svg+xml">"#));
    let (s, body, headers) = a.call(Request::get("/assets/favicon.svg").header(header::HOST, HOST).body(Body::empty()).unwrap()).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], "image/svg+xml");
    assert!(body.as_str().unwrap().starts_with("<svg"));
}

#[tokio::test]
async fn import_then_search_finds_fixture() {
    let a = app();
    let (_, sources) = a.get("/api/sources").await;
    let claude = sources.as_array().unwrap().iter().find(|s| s["agent"] == "claude").unwrap().clone();
    assert_eq!(claude["imported"], false);
    assert_eq!(claude["found"], 1);
    a.import("claude").await;
    let (s, page) = a.get("/api/sessions?q=%E5%9B%9E%E8%B0%83").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(page["total"], 1);
    let item = &page["items"][0];
    assert_eq!(item["meta"]["native_id"], "c-111");
    assert_eq!(item["status"], "active");
    assert!(item["snippet"]["text"].as_str().unwrap().contains("回调"));
}

#[tokio::test]
async fn agents_api_lists_registry_in_order() {
    let a = app();
    let (s, agents) = a.get("/api/agents").await;
    assert_eq!(s, StatusCode::OK);
    let list = agents.as_array().unwrap();
    let ids: Vec<&str> = list.iter().map(|x| x["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["claude", "codex", "opencode", "grok", "gemini", "zcode", "antigravity"]);
    let by_id = |id: &str| list.iter().find(|x| x["id"] == id).unwrap().clone();
    assert_eq!(by_id("opencode")["deletable"], false);
    assert_eq!(by_id("codex")["icon_dark"], "codex-dark");
    assert_eq!(by_id("claude")["name"], "Claude Code");
    assert!(by_id("claude")["fork_note"].is_null());
    assert!(by_id("gemini")["fork_note"].as_str().unwrap().contains("导入会话文件"));
    assert_eq!(by_id("claude")["forkable"], true);
    assert_eq!(by_id("zcode")["forkable"], false);
    assert_eq!(by_id("zcode")["desktop_app"], true);
    assert_eq!(by_id("antigravity")["desktop_app"], false);
}

#[tokio::test]
async fn handoff_to_zcode_opens_desktop_and_copies_prompt() {
    let a = app();
    a.import("claude").await;
    let (s, r) = a.send("POST", "/api/sessions/claude/c-111/handoff", json!({"target": "zcode", "dry_run": true})).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let script = PathBuf::from(r["command"].as_str().unwrap().strip_prefix("/bin/sh ").unwrap());
    let body = std::fs::read_to_string(&script).unwrap();
    // 交接提示(含交接文件路径)先复制到剪贴板，再用桌面版链接打开原工作目录。
    let url = agent_session_index::sources::zcode::workspace_url(&a.root.join("work"));
    assert!(body.ends_with(&format!("| /usr/bin/pbcopy\nexec '/usr/bin/open' '{url}'\n")), "{body}");
    assert!(body.contains(r["handoff_file"].as_str().unwrap()), "{body}");
    let (s, r) = a.send("POST", "/api/sessions/claude/c-111/handoff", json!({"target": "codex", "dry_run": true})).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let body = std::fs::read_to_string(r["command"].as_str().unwrap().strip_prefix("/bin/sh ").unwrap()).unwrap();
    assert!(!body.contains("pbcopy"), "{body}");
}

#[tokio::test]
async fn launch_zcode_opens_desktop_workspace() {
    let a = app();
    let db = a.root.join("zcode/cli/db/db.sqlite");
    std::fs::create_dir_all(db.parent().unwrap()).unwrap();
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(&format!(
        "CREATE TABLE session (id TEXT PRIMARY KEY, parent_id TEXT, directory TEXT NOT NULL, title TEXT NOT NULL,
           time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, time_archived INTEGER);
         CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, time_created INTEGER NOT NULL,
           time_updated INTEGER NOT NULL, data TEXT NOT NULL, sequence INTEGER NOT NULL);
         CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT NOT NULL, session_id TEXT NOT NULL,
           time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL, sequence INTEGER NOT NULL);
         INSERT INTO session VALUES ('sess_1', NULL, '{}', '标题', 1000, 2000, NULL);
         INSERT INTO message VALUES ('m1', 'sess_1', 1000, 1000, '{{\"role\":\"user\"}}', 0);
         INSERT INTO part VALUES ('p1', 'm1', 'sess_1', 1000, 1000, '{{\"type\":\"text\",\"text\":\"提问\"}}', 0);",
        a.root.join("work").display()
    ))
    .unwrap();
    drop(conn);
    a.import("zcode").await;
    let (s, r) = a.send("POST", "/api/sessions/zcode/sess_1/launch", json!({"dry_run": true})).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let body = std::fs::read_to_string(r["command"].as_str().unwrap().strip_prefix("/bin/sh ").unwrap()).unwrap();
    let url = agent_session_index::sources::zcode::workspace_url(&a.root.join("work"));
    assert!(body.ends_with(&format!("exec '/usr/bin/open' '{url}'\n")), "{body}");
    assert!(!body.contains("pbcopy"), "{body}");
}

#[tokio::test]
async fn sync_wait_returns_after_new_session_indexed() {
    let a = app();
    a.import("claude").await;
    let line = json!({"type":"user","cwd":a.root.join("work"),"timestamp":"2026-11-30T01:00:00Z","origin":{"kind":"human"},
                      "message":{"content":"刚刚新建的会话"}});
    std::fs::write(a.root.join("claude/projects/-work/c-222.jsonl"), format!("{line}\n")).unwrap();
    let (s, status) = a.send("POST", "/api/sync", json!({"wait": true})).await;
    assert_eq!(s, StatusCode::OK, "{status}");
    assert_eq!(status["running"], false);
    assert_eq!(status["last"]["claude"]["scanned"], 2);
    // 返回时新会话已写入索引，立即能搜到。
    let (_, page) = a.get("/api/sessions?q=%E5%88%9A%E5%88%9A%E6%96%B0%E5%BB%BA").await; // 刚刚新建
    assert_eq!(page["total"], 1);
}

#[tokio::test]
async fn alias_set_clear_and_validate() {
    let a = app();
    a.import("claude").await;
    let uri = "/api/sessions/claude/c-111/alias";
    let (s, r) = a.send("PUT", uri, json!({"alias": "  起个名  "})).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["alias"], "起个名");
    let (_, detail) = a.get("/api/sessions/claude/c-111").await;
    assert_eq!(detail["alias"], "起个名");
    let (_, page) = a.get("/api/sessions?q=%E8%B5%B7%E4%B8%AA%E5%90%8D").await; // 起个名
    assert_eq!(page["total"], 1);
    assert_eq!(page["items"][0]["alias"], "起个名");
    // 长度按字符计：80 个汉字可以，81 个不行。
    let (s, _) = a.send("PUT", uri, json!({"alias": "字".repeat(80)})).await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = a.send("PUT", uri, json!({"alias": "字".repeat(81)})).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, r) = a.send("PUT", uri, json!({"alias": ""})).await;
    assert_eq!(s, StatusCode::OK);
    assert!(r["alias"].is_null());
    let (_, detail) = a.get("/api/sessions/claude/c-111").await;
    assert!(detail["alias"].is_null());
    let (s, _) = a.send("PUT", "/api/sessions/claude/nope/alias", json!({"alias": "x"})).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = a.send("PUT", uri, json!({"alias": "x", "title": "y"})).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn search_items_and_matching_carry_fingerprint() {
    let a = app();
    a.import("claude").await;
    let (_, d) = a.get("/api/sessions/claude/c-111").await;
    let (_, page) = a.get("/api/sessions?q=%E5%9B%9E%E8%B0%83").await;
    assert_eq!(page["items"][0]["fingerprint"], d["fingerprint"]);
    let (s, m) = a.get("/api/sessions/matching?q=%E5%9B%9E%E8%B0%83").await;
    assert_eq!(s, StatusCode::OK, "{m}");
    assert_eq!(m["total"], 1);
    assert_eq!(m["items"][0]["session"]["native_id"], "c-111");
    assert_eq!(m["items"][0]["fingerprint"], d["fingerprint"]);
    assert!(m["items"][0].get("snippet").is_none());
}

#[tokio::test]
async fn export_batch_returns_zip_with_one_file_per_session() {
    let a = app();
    a.import("claude").await;
    a.import("gemini").await;
    let body = json!({"items": [{"agent":"claude","native_id":"c-111"},
                                {"agent":"gemini","native_id":"44444444-4444-4444-8444-444444444444"}], "format":"md"});
    let (s, headers, bytes) = a.send_bytes("POST", "/api/export", body).await;
    assert_eq!(s, StatusCode::OK, "{}", String::from_utf8_lossy(&bytes));
    assert_eq!(headers[header::CONTENT_TYPE], "application/zip");
    assert!(headers[header::CONTENT_DISPOSITION].to_str().unwrap().contains("agent-sessions-"));
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    assert_eq!(zip.len(), 2);
    let mut text = String::new();
    std::io::Read::read_to_string(&mut zip.by_index(0).unwrap(), &mut text).unwrap();
    assert!(text.contains("排查支付回调超时的问题"));
}

#[tokio::test]
async fn export_batch_rejects_empty_too_many_and_unknown_format() {
    let a = app();
    assert_eq!(a.send("POST", "/api/export", json!({"items": []})).await.0, StatusCode::BAD_REQUEST);
    let many: Vec<Value> = (0..1001).map(|i| json!({"agent":"claude","native_id":format!("x{i}")})).collect();
    assert_eq!(a.send("POST", "/api/export", json!({"items": many})).await.0, StatusCode::BAD_REQUEST);
    let one = json!({"items": [{"agent":"claude","native_id":"c-111"}], "format":"pdf"});
    assert_eq!(a.send("POST", "/api/export", one).await.0, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn export_batch_includes_trashed_session() {
    let a = app();
    a.import("claude").await;
    let (_, d) = a.get("/api/sessions/claude/c-111").await;
    a.send("POST", "/api/sessions/claude/c-111/trash", json!({"fingerprint": d["fingerprint"]})).await;
    let (s, _, bytes) =
        a.send_bytes("POST", "/api/export", json!({"items": [{"agent":"claude","native_id":"c-111"}], "format":"json"})).await;
    assert_eq!(s, StatusCode::OK, "{}", String::from_utf8_lossy(&bytes));
    assert_eq!(zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap().len(), 1);
}

#[tokio::test]
async fn search_sort_param_and_match_field() {
    let a = app();
    a.import("claude").await;
    let hits = "/api/sessions?q=%E5%9B%9E%E8%B0%83"; // 回调
    let (_, page) = a.get(hits).await;
    let matched = page["items"][0]["match"].as_str().unwrap().to_string();
    assert!(["title", "first_prompt", "user", "assistant", "other"].contains(&matched.as_str()), "{matched}");
    let (s, by_time) = a.get(&format!("{hits}&sort=updated")).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(by_time["total"], page["total"]);
    let (s, _) = a.get(&format!("{hits}&sort=bogus")).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (_, all) = a.get("/api/sessions").await;
    assert!(all["items"][0]["match"].is_null());
}

#[tokio::test]
async fn detail_includes_fingerprint_and_deletable() {
    let a = app();
    a.import("claude").await;
    let (s, d) = a.get("/api/sessions/claude/c-111").await;
    assert_eq!(s, StatusCode::OK);
    assert!(!d["fingerprint"].as_str().unwrap().is_empty());
    assert_eq!(d["deletable"], true);
    assert_eq!(d["completeness"], "full");
    assert_eq!(d["messages"][0]["blocks"][0]["text"], "排查支付回调超时的问题");
    assert_eq!(a.get("/api/sessions/claude/nope").await.0, StatusCode::NOT_FOUND);
    assert_eq!(a.get("/api/sessions/cursor/x").await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn launch_dry_run_returns_one_shot_command() {
    let a = app();
    a.import("claude").await;
    let (s, r) = a.send("POST", "/api/sessions/claude/c-111/launch", json!({"dry_run": true})).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["launched"], false);
    let cmd = r["command"].as_str().unwrap();
    let script = PathBuf::from(cmd.strip_prefix("/bin/sh ").unwrap());
    let body = std::fs::read_to_string(&script).unwrap();
    assert!(body.contains("'/usr/bin/false' '--resume' 'c-111'"), "{body}");
    assert!(body.contains(&format!("cd -- '{}'", a.root.join("work").display())));
}

#[tokio::test]
async fn launch_fork_dry_run_appends_fork_args_after_launch_prefix() {
    let a = app();
    a.import("claude").await;
    let (s, _) = a.send("PUT", "/api/settings", json!({"launch": {"claude": "/usr/bin/true --x"}})).await;
    assert_eq!(s, StatusCode::OK);
    let (s, r) = a.send("POST", "/api/sessions/claude/c-111/launch", json!({"dry_run": true, "fork": true})).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let body = std::fs::read_to_string(r["command"].as_str().unwrap().strip_prefix("/bin/sh ").unwrap()).unwrap();
    assert!(body.contains("'/usr/bin/true' '--x' '--resume' 'c-111' '--fork-session'"), "{body}");
    assert!(body.contains(&format!("cd -- '{}'", a.root.join("work").display())));
}

#[tokio::test]
async fn fork_rejected_when_original_session_gone() {
    let a = app();
    a.import("claude").await;
    std::fs::remove_file(a.root.join("claude/projects/-work/c-111.jsonl")).unwrap();
    let (s, r) = a.send("POST", "/api/sessions/claude/c-111/launch", json!({"dry_run": true, "fork": true})).await;
    assert_eq!(s, StatusCode::CONFLICT, "{r}");
    assert!(r.get("command").is_none());
}

#[tokio::test]
async fn gemini_fork_still_requires_cleanup_off() {
    let a = app();
    a.import("gemini").await;
    let (s, body) = a.send("POST", "/api/sessions/gemini/44444444-4444-4444-8444-444444444444/launch", json!({"dry_run": true, "fork": true})).await;
    assert_eq!(s, StatusCode::CONFLICT, "{body}");
    assert!(body["error"].as_str().unwrap().starts_with("Gemini 启动时会按保留期自动清理"));
    assert!(body.get("command").is_none());
}

#[tokio::test]
async fn settings_sync_editable_and_validated() {
    let a = app();
    let (_, settings) = a.get("/api/settings").await;
    assert_eq!(settings["sync_on_start"], true);
    assert_eq!(settings["sync_interval_minutes"], 10);
    let (s, r) = a.send("PUT", "/api/settings", json!({"sync_on_start": false, "sync_interval_minutes": 30})).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["sync_on_start"], false);
    assert_eq!(r["sync_interval_minutes"], 30);
    let saved = std::fs::read_to_string(a.root.join("config.toml")).unwrap();
    assert!(saved.contains("sync_on_start = false") && saved.contains("sync_interval_minutes = 30"), "{saved}");
    // 超出范围时返回 400，且不保存任何改动。
    let (s, r) = a.send("PUT", "/api/settings", json!({"terminal": "cmux", "sync_interval_minutes": 1441})).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{r}");
    let (_, settings) = a.get("/api/settings").await;
    assert_eq!(settings["sync_interval_minutes"], 30);
    assert_ne!(settings["terminal"], "cmux");
    let (s, _) = a.send("PUT", "/api/settings", json!({"sync_interval_minutes": 0})).await;
    assert_eq!(s, StatusCode::OK, "0 表示关闭定时同步");
}

/// Raycast 等本机非浏览器客户端不带 Origin，只带令牌，写请求应放行。
#[tokio::test]
async fn post_with_token_without_origin_allowed() {
    let a = app();
    let req = Request::post("/api/sync")
        .header(header::HOST, HOST)
        .header("x-agent-session-index-token", TOKEN)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from("{}"))
        .unwrap();
    assert_eq!(a.call(req).await.0, StatusCode::OK);
}

#[tokio::test]
async fn startup_sync_follows_setting() {
    let a = app();
    a.import("claude").await;
    // 服务停止期间新增一个会话。
    let added = a.root.join("claude/projects/-work/c-222.jsonl");
    let line = json!({"type":"user","cwd":a.root.join("work"),"timestamp":"2026-11-28T01:00:00Z","origin":{"kind":"human"},
                      "message":{"content":"灰度发布回滚演练"}});
    std::fs::write(&added, format!("{line}\n")).unwrap();
    for (on, expect) in [(false, 0), (true, 1)] {
        let restarted = a.restart(|c| c.sync_on_start = on).await;
        let (_, r) = restarted.get("/api/sessions?q=%E7%81%B0%E5%BA%A6%E5%8F%91%E5%B8%83").await;
        assert_eq!(r["total"], expect, "sync_on_start = {on}: {r}");
    }
}

#[tokio::test]
async fn settings_terminal_editable_file_only_fields_rejected() {
    let a = app();
    for body in [
        json!({"terminal": "cmux", "port": 1}),
        json!({"agents": {"claude": {"bin": "/bin/sh"}}}),
        json!({"launch": {"claude": "/usr/bin/true"}, "home": "/tmp"}),
    ] {
        let (s, r) = a.send("PUT", "/api/settings", body.clone()).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{body} -> {r}");
    }
    // 终端(Terminal.app)始终可用；iTerm2、Ghostty、cmux 是否可用取决于本机安装，不在这里断言。
    let (s, _) = a.send("PUT", "/api/settings", json!({"terminal": "terminal"})).await;
    assert_eq!(s, StatusCode::OK);
    let (_, settings) = a.get("/api/settings").await;
    assert_eq!(settings["terminal"], "terminal");
    let saved = std::fs::read_to_string(a.root.join("config.toml")).unwrap();
    assert!(saved.contains("terminal = \"terminal\""));
}

#[tokio::test]
async fn settings_lists_terminal_availability() {
    let a = app();
    let (_, settings) = a.get("/api/settings").await;
    let terminals = settings["terminals"].as_array().unwrap();
    let ids: Vec<&str> = terminals.iter().map(|t| t["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["terminal", "iterm2", "ghostty", "cmux"]);
    assert!(terminals[0]["error"].is_null());
}

/// 读取 dry-run 生成的启动脚本正文。
async fn dry_run_script(a: &App) -> String {
    let (s, r) = a.send("POST", "/api/sessions/claude/c-111/launch", json!({"dry_run": true})).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let cmd = r["command"].as_str().unwrap();
    std::fs::read_to_string(cmd.strip_prefix("/bin/sh ").unwrap()).unwrap()
}

#[tokio::test]
async fn launch_command_editable_and_applied_without_restart() {
    let a = app();
    a.import("claude").await;
    let (s, r) = a.send("PUT", "/api/settings", json!({"launch": {"claude": "/usr/bin/true --dangerously-skip-permissions"}})).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let (_, settings) = a.get("/api/settings").await;
    let claude = settings["agents"].as_array().unwrap().iter().find(|x| x["agent"] == "claude").unwrap();
    assert_eq!(claude["launch"], "/usr/bin/true --dangerously-skip-permissions");
    assert_eq!(claude["launch_program"], "/usr/bin/true");
    assert!(claude["launch_error"].is_null());
    let saved = std::fs::read_to_string(a.root.join("config.toml")).unwrap();
    assert!(saved.contains("launch = \"/usr/bin/true --dangerously-skip-permissions\""), "{saved}");
    let body = dry_run_script(&a).await;
    assert!(body.contains("'/usr/bin/true' '--dangerously-skip-permissions' '--resume' 'c-111'"), "{body}");

    // 清空即恢复使用配置文件中的命令行程序。
    let (s, _) = a.send("PUT", "/api/settings", json!({"launch": {"claude": ""}})).await;
    assert_eq!(s, StatusCode::OK);
    let body = dry_run_script(&a).await;
    assert!(body.contains("'/usr/bin/false' '--resume' 'c-111'"), "{body}");
}

#[tokio::test]
async fn invalid_launch_command_rejected_and_not_saved() {
    let a = app();
    for (cmd, msg) in [("as-no-such-agent --x", "找不到 Claude Code 的命令行程序"), ("/usr/bin/true 'oops", "启动命令格式错误")] {
        let (s, r) = a.send("PUT", "/api/settings", json!({"launch": {"claude": cmd}})).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{cmd} -> {r}");
        assert!(r["error"].as_str().unwrap().contains(msg), "{r}");
    }
    let (_, settings) = a.get("/api/settings").await;
    let claude = settings["agents"].as_array().unwrap().iter().find(|x| x["agent"] == "claude").unwrap();
    assert_eq!(claude["launch"], "");
    assert_eq!(claude["launch_program"], "/usr/bin/false");
    assert!(!a.root.join("config.toml").exists());
}

#[tokio::test]
async fn clearing_launch_allowed_when_bin_not_installed() {
    let a = app();
    let (s, r) = a.send("PUT", "/api/settings", json!({"launch": {"grok": "  "}})).await;
    assert_eq!(s, StatusCode::OK, "恢复默认不应因 bin 未安装而失败：{r}");
    let grok = r["agents"].as_array().unwrap().iter().find(|x| x["agent"] == "grok").unwrap();
    assert_eq!(grok["launch"], "");
    assert_eq!(grok["launch_error"], "找不到 Grok Build 的命令行程序：as-no-such-grok");
}

#[tokio::test]
async fn opencode_trash_409_and_cleanup_400() {
    let a = app();
    let (s, body) = a.send("POST", "/api/sessions/opencode/oc1/trash", json!({"fingerprint": "x"})).await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert!(body["error"].as_str().unwrap().contains("OpenCode 会话请在 OpenCode 中删除"));
    let (s, _) = a.send("POST", "/api/cleanup/preview", json!({"agents": ["opencode"]})).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert!(!a.root.join("data/trash").exists() || std::fs::read_dir(a.root.join("data/trash")).unwrap().next().is_none());
}

#[tokio::test]
async fn gemini_launch_409_without_command() {
    let a = app();
    a.import("gemini").await;
    // 自定义启动命令不绕过清理检查。
    let (s, _) = a.send("PUT", "/api/settings", json!({"launch": {"gemini": "/usr/bin/true"}})).await;
    assert_eq!(s, StatusCode::OK);
    let (s, body) = a.send("POST", "/api/sessions/gemini/44444444-4444-4444-8444-444444444444/launch", json!({"dry_run": true})).await;
    assert_eq!(s, StatusCode::CONFLICT, "{body}");
    assert!(body["error"].as_str().unwrap().starts_with("Gemini 启动时会按保留期自动清理"));
    assert!(body.get("command").is_none());
    assert!(!a.root.join("data/launch").exists() || std::fs::read_dir(a.root.join("data/launch")).unwrap().next().is_none());
}

#[tokio::test]
async fn trash_restore_via_api() {
    let a = app();
    a.import("claude").await;
    let (_, d) = a.get("/api/sessions/claude/c-111").await;
    let (s, r) = a.send("POST", "/api/sessions/claude/c-111/trash", json!({"fingerprint": d["fingerprint"]})).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let (_, list) = a.get("/api/trash").await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    let entry = list[0]["id"].as_str().unwrap().to_string();
    assert_eq!(a.get("/api/sessions?q=%E5%9B%9E%E8%B0%83").await.1["total"], 0);
    let (s, _) = a.send("POST", &format!("/api/trash/{entry}/restore"), json!({})).await;
    assert_eq!(s, StatusCode::OK);
    assert!(Path::new(&a.root.join("claude/projects/-work/c-111.jsonl")).exists());
}

#[tokio::test]
async fn trash_batch_reports_per_entry_results() {
    let a = app();
    a.import("claude").await;
    let (_, d) = a.get("/api/sessions/claude/c-111").await;
    a.send("POST", "/api/sessions/claude/c-111/trash", json!({"fingerprint": d["fingerprint"]})).await;
    let (_, list) = a.get("/api/trash").await;
    assert_eq!(list[0]["message_count"], 1);
    let entry = list[0]["id"].as_str().unwrap().to_string();
    let (s, r) = a.send("POST", "/api/trash/batch", json!({"action":"restore","entries":[entry, "no-such-entry"]})).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert!(r[0]["error"].is_null(), "{r}");
    assert!(r[1]["error"].is_string(), "{r}");
    assert!(a.root.join("claude/projects/-work/c-111.jsonl").exists());
    assert_eq!(a.send("POST", "/api/trash/batch", json!({"action":"purge","entries":[]})).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(a.send("POST", "/api/trash/batch", json!({"action":"burn","entries":["x"]})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn cleanup_apply_reports_stale_fingerprint_per_item() {
    let a = app();
    a.import("claude").await;
    a.import("gemini").await;
    let (_, d) = a.get("/api/sessions/claude/c-111").await;
    let items = json!({"items": [
        {"agent":"claude","native_id":"c-111","fingerprint": d["fingerprint"]},
        {"agent":"gemini","native_id":"44444444-4444-4444-8444-444444444444","fingerprint":"stale"}]});
    let (s, r) = a.send("POST", "/api/cleanup/apply", items).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert!(r[0]["error"].is_null(), "{r}");
    assert!(r[1]["error"].is_string(), "{r}");
}

#[tokio::test]
async fn trashed_session_detail_uses_indexed_text_without_error() {
    let a = app();
    a.import("claude").await;
    let (_, d) = a.get("/api/sessions/claude/c-111").await;
    a.send("POST", "/api/sessions/claude/c-111/trash", json!({"fingerprint": d["fingerprint"]})).await;
    let (s, d) = a.get("/api/sessions/claude/c-111").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(d["status"], "trashed");
    assert!(d["load_error"].is_null(), "{}", d["load_error"]);
    assert_eq!(d["completeness_label"], "仅索引正文", "回收区中的会话只显示索引正文，不能标为完整");
    assert!(d["messages"][0]["blocks"][0]["text"].as_str().unwrap().contains("排查支付回调超时的问题"));
}

#[tokio::test]
async fn cleanup_preview_filters_by_keyword() {
    let a = app();
    a.import("claude").await;
    assert_eq!(a.send("POST", "/api/cleanup/preview", json!({"q": "回调"})).await.1["total"], 1);
    assert_eq!(a.send("POST", "/api/cleanup/preview", json!({"q": "不存在的词"})).await.1["total"], 0);
}

#[tokio::test]
async fn purge_keeps_text_then_second_level_removes_record() {
    let a = app();
    a.import("claude").await;
    let hits = "/api/sessions?q=%E5%9B%9E%E8%B0%83"; // 回调
    let (_, d) = a.get("/api/sessions/claude/c-111").await;
    a.send("POST", "/api/sessions/claude/c-111/trash", json!({"fingerprint": d["fingerprint"]})).await;
    let (_, list) = a.get("/api/trash").await;
    let entry = list[0]["id"].as_str().unwrap().to_string();
    let (s, r) = a.send("DELETE", &format!("/api/trash/{entry}"), json!({})).await;
    assert_eq!(s, StatusCode::OK, "{r}");

    // 第一级：原始会话已删除，本工具保留文字记录，仍能搜到并查看。
    assert!(!a.root.join("claude/projects/-work/c-111.jsonl").exists());
    let (_, found) = a.get(hits).await;
    assert_eq!(found["total"], 1);
    assert_eq!(found["items"][0]["status"], "missing");
    let (s, d) = a.get("/api/sessions/claude/c-111").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(d["status"], "missing");

    // 批量清理默认只清理原始会话仍存在的；missing_only 只列出本工具中保留的记录。
    assert_eq!(a.send("POST", "/api/cleanup/preview", json!({})).await.1["total"], 0);
    assert_eq!(a.send("POST", "/api/cleanup/preview", json!({"missing_only": true})).await.1["total"], 1);

    // 第二级：再次移入回收区并彻底删除，本工具中的记录也删除。
    a.send("POST", "/api/sessions/claude/c-111/trash", json!({"fingerprint": d["fingerprint"]})).await;
    let (_, list) = a.get("/api/trash").await;
    assert_eq!(list[0]["steps"].as_array().unwrap().len(), 0, "只含索引的条目没有源步骤");
    let entry = list[0]["id"].as_str().unwrap().to_string();
    let (s, _) = a.send("DELETE", &format!("/api/trash/{entry}"), json!({})).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(a.get(hits).await.1["total"], 0);
    assert_eq!(a.get("/api/sessions/claude/c-111").await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn theme_editable_and_rendered_before_first_paint() {
    let a = app();
    let (_, settings) = a.get("/api/settings").await;
    assert_eq!(settings["theme"], "system");
    assert_eq!(settings["language"], "system");
    let (s, r) = a.send("PUT", "/api/settings", json!({"theme": "dark"})).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["theme"], "dark");
    let saved = std::fs::read_to_string(a.root.join("config.toml")).unwrap();
    assert!(saved.contains("theme = \"dark\""), "{saved}");
    // 首页由服务端写入外观设置，页面不用等脚本加载就能用对颜色；令牌 meta 行保持原样。
    let (_, page) = a.get("/").await;
    let page = page.as_str().unwrap();
    assert!(page.contains("data-theme-setting=\"dark\""), "{page}");
    assert!(page.contains(&format!("<meta name=\"agent-session-index-token\" content=\"{TOKEN}\">")));
    for body in [json!({"theme": "purple"}), json!({"language": "fr"})] {
        let (s, r) = a.send("PUT", "/api/settings", body.clone()).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{body} -> {r}");
    }
}
