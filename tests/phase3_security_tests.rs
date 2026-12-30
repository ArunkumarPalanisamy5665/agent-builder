use reqwest::StatusCode;
use serde_json::json;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use tempfile::tempdir;
use tokio::sync::{broadcast, Mutex};

use master_agent::config::AppConfig;
use master_agent::security::AgentMode;
use master_agent::server::{build_app, AppState};

async fn spawn_test_server(token: &str) -> (u16, Arc<AppState>) {
    let dir = tempdir().unwrap();
    let root = dir.keep();
    let cfg = AppConfig::load(Some(std::path::Path::new("config/providers.json"))).unwrap();
    let listener = tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    let (events, _) = broadcast::channel(64);
    let state = Arc::new(AppState {
        project_root: root,
        cfg,
        port,
        auth_token: token.to_string(),
        mock_mode: true,
        mode: Mutex::new(AgentMode::Ask),
        running: AtomicBool::new(false),
        current_cancel: Mutex::new(None),
        pending_approvals: Mutex::new(HashMap::new()),
        symbol_index: None,
        events,
    });
    let app = build_app(Arc::clone(&state), None);
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (port, state)
}

#[tokio::test]
async fn rejects_missing_and_wrong_auth_tokens() {
    let token = "secret-test-token-123";
    let (port, _) = spawn_test_server(token).await;
    let client = reqwest::Client::new();
    let base = format!("http://127.0.0.1:{}", port);

    // Missing token -> 401
    let r1 = client.get(format!("{}/api/status", base)).send().await.unwrap();
    assert_eq!(r1.status(), StatusCode::UNAUTHORIZED);

    // Wrong token -> 401
    let r2 = client
        .get(format!("{}/api/status", base))
        .bearer_auth("wrong-token")
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::UNAUTHORIZED);

    // Missing token on WebSocket endpoint -> 401
    let r3 = client.get(format!("{}/ws", base)).send().await.unwrap();
    assert_eq!(r3.status(), StatusCode::UNAUTHORIZED);

    // Wrong token on POST /api/mode -> 401
    let r4 = client
        .post(format!("{}/api/mode", base))
        .bearer_auth("bad")
        .json(&json!({ "mode": "auto" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r4.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn rejects_bad_host_and_origin_headers() {
    let token = "secret-test-token-456";
    let (port, _) = spawn_test_server(token).await;
    let client = reqwest::Client::new();
    let base = format!("http://127.0.0.1:{}", port);

    // Bad Host header (DNS rebinding) -> 403
    let bad_host = client
        .get(format!("{}/api/status", base))
        .header("Host", "evil.example.com:8080")
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_host.status(), StatusCode::FORBIDDEN);

    // Bad Origin header (CSRF) on REST -> 403
    let bad_origin = client
        .post(format!("{}/api/mode", base))
        .header("Origin", "https://evil.example.com")
        .bearer_auth(token)
        .json(&json!({ "mode": "auto" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_origin.status(), StatusCode::FORBIDDEN);

    // Bad Origin header on WebSocket endpoint -> 403
    let bad_ws_origin = client
        .get(format!("{}/ws?token={}", base, token))
        .header("Origin", "https://evil.example.com")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_ws_origin.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn accepts_valid_localhost_requests_and_mode_approval_flow() {
    let token = "secret-test-token-789";
    let (port, state) = spawn_test_server(token).await;
    let client = reqwest::Client::new();
    let base = format!("http://127.0.0.1:{}", port);

    // Valid status request
    let ok = client
        .get(format!("{}/api/status", base))
        .header("Origin", &base)
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), StatusCode::OK);
    let body: serde_json::Value = ok.json().await.unwrap();
    assert_eq!(body["strict_free_only"], true);
    assert_eq!(body["mock_mode"], true);

    // Valid mode switch
    let m = client
        .post(format!("{}/api/mode", base))
        .header("Origin", &base)
        .bearer_auth(token)
        .json(&json!({ "mode": "plan" }))
        .send()
        .await
        .unwrap();
    assert_eq!(m.status(), StatusCode::OK);
    assert_eq!(*state.mode.lock().await, AgentMode::Plan);

    // Approval flow: server waits for user decision via /api/approve
    let st_clone = Arc::clone(&state);
    let approval_task = tokio::spawn(async move {
        st_clone
            .request_approval("Test delete".into(), "delete".into(), None)
            .await
    });
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let pending_id = {
        let map = state.pending_approvals.lock().await;
        map.keys().next().cloned().unwrap()
    };
    let ap = client
        .post(format!("{}/api/approve", base))
        .header("Origin", &base)
        .bearer_auth(token)
        .json(&json!({ "id": pending_id, "approved": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(ap.status(), StatusCode::OK);
    assert!(!approval_task.await.unwrap());
}
