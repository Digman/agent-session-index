//! 界面语言切换测试。语言是整个进程共用的值，切换会影响同一进程里并行运行的其他测试，
//! 所以单独放在这个测试文件(独立进程)中，并且只有一个测试函数。

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

use agent_session_index::config::{Config, Paths};
use agent_session_index::model::Agent;
use agent_session_index::web::{AppState, router};

const TOKEN: &str = "test-token";
const HOST: &str = "127.0.0.1:7788";

async fn call(router: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, String) {
    let mut req = Request::builder().method(method).uri(uri).header(header::HOST, HOST).header("x-agent-session-index-token", TOKEN);
    if body.is_some() {
        req = req.header(header::CONTENT_TYPE, "application/json");
    }
    let req = req.body(body.map_or_else(Body::empty, |b| Body::from(b.to_string()))).unwrap();
    let resp = router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

fn error_of(body: &str) -> String {
    serde_json::from_str::<Value>(body).unwrap()["error"].as_str().unwrap_or_default().to_string()
}

#[tokio::test]
async fn language_switches_page_and_backend_text() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut config = Config::default();
    for agent in Agent::ALL {
        let a = config.agents.get_mut(&agent).unwrap();
        a.home = root.join(agent.as_str());
        a.bin = "/usr/bin/false".into();
    }
    let session = root.join("claude/projects/-work/c-111.jsonl");
    std::fs::create_dir_all(session.parent().unwrap()).unwrap();
    let line = json!({"type":"user","cwd":root,"timestamp":"2026-11-27T01:00:00Z","origin":{"kind":"human"},"message":{"content":"排查支付回调超时"}});
    std::fs::write(&session, format!("{line}\n")).unwrap();
    let paths = Paths { config_file: root.join("config.toml"), data_dir: root.join("data") };
    let state = AppState::new(paths, config, 7788, TOKEN.to_string(), false).unwrap();
    let app = router(state.clone());
    let worker = state.worker();
    tokio::task::spawn_blocking(move || worker.run(|ctx| ctx.index.set_imported(Agent::Claude, true)).unwrap().unwrap()).await.unwrap();
    call(&app, "POST", "/api/sync", Some(json!({"agent": "claude"}))).await;
    for _ in 0..100 {
        let (_, s) = call(&app, "GET", "/api/sync/status", None).await;
        if serde_json::from_str::<Value>(&s).unwrap()["running"] == false {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    // 切换到英文：页面语言、错误说明、导出文件都变成英文，并写入配置文件。
    let (s, r) = call(&app, "PUT", "/api/settings", Some(json!({"language": "en"}))).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert!(std::fs::read_to_string(root.join("config.toml")).unwrap().contains("language = \"en\""));
    let (_, page) = call(&app, "GET", "/", None).await;
    assert!(page.contains("<html lang=\"en\""), "{page}");
    assert_eq!(error_of(&call(&app, "GET", "/api/sessions/claude/no-such", None).await.1), "Session not found");
    assert_eq!(error_of(&call(&app, "PUT", "/api/settings", Some(json!({"port": 1}))).await.1),
        "Only the default terminal, launch commands, sync settings, appearance and language can be changed");
    let (s, md) = call(&app, "GET", "/api/sessions/claude/c-111/export", None).await;
    assert_eq!(s, StatusCode::OK);
    assert!(md.contains("| Field | Value |") && md.contains("| Session ID | c-111 |") && md.contains("## User"), "{md}");
    let (_, detail) = call(&app, "GET", "/api/sessions/claude/c-111", None).await;
    assert_eq!(serde_json::from_str::<Value>(&detail).unwrap()["completeness_label"], "Complete");

    // 切回中文。
    call(&app, "PUT", "/api/settings", Some(json!({"language": "zh"}))).await;
    let (_, page) = call(&app, "GET", "/", None).await;
    assert!(page.contains("<html lang=\"zh-CN\""));
    assert_eq!(error_of(&call(&app, "GET", "/api/sessions/claude/no-such", None).await.1), "会话不存在");
}
