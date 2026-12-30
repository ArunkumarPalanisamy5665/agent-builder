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
        project_root: std::sync::RwLock::new(root.clone()),
        allowed_roots: vec![root],
        cfg,
        port,
        auth_token: token.to_string(),
        mock_mode: true,
        mode: Mutex::new(AgentMode::Ask),
        running: AtomicBool::new(false),
        current_cancel: Mutex::new(None),
        pending_approvals: Mutex::new(HashMap::new()),
        symbol_index: std::sync::RwLock::new(None),
        events,
        history: Mutex::new(Vec::new()),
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

#[tokio::test]
async fn history_persistence_and_clear_are_auth_protected() {
    let token = "secret-hist-token";
    let (port, state) = spawn_test_server(token).await;
    let client = reqwest::Client::new();
    let base = format!("http://127.0.0.1:{}", port);

    // Unauthenticated history request -> 401
    let unauth = client.get(format!("{}/api/history", base)).send().await.unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    state
        .append_history(json!({ "id": "1", "kind": "user", "text": "hello persisted" }))
        .await;
    let reloaded = AppState::load_history_from_disk(&state.current_root());
    assert_eq!(reloaded.len(), 1);
    assert_eq!(reloaded[0]["text"], "hello persisted");

    let hist = client
        .get(format!("{}/api/history", base))
        .header("Origin", &base)
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(hist.status(), StatusCode::OK);
    let body: serde_json::Value = hist.json().await.unwrap();
    assert_eq!(body["history"].as_array().unwrap().len(), 1);

    let cleared = client
        .post(format!("{}/api/clear", base))
        .header("Origin", &base)
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(cleared.status(), StatusCode::OK);
    assert!(AppState::load_history_from_disk(&state.current_root()).is_empty());
}

#[test]
fn cooldowns_persist_across_router_restarts() {
    use master_agent::providers::router::ModelRouter;
    let dir = tempdir().unwrap();
    let cd_path = dir.path().join("cooldowns.json");
    let cfg = AppConfig::load(Some(std::path::Path::new("config/providers.json"))).unwrap();

    let mut router1 = ModelRouter::new(cfg.clone(), vec![]).unwrap().with_cooldown_file(cd_path.clone());
    router1.record_cooldown("openrouter:demo:free".into(), std::time::Duration::from_secs(300));
    assert!(cd_path.exists());

    let router2 = ModelRouter::new(cfg, vec![]).unwrap().with_cooldown_file(cd_path);
    let active = router2.active_cooldowns();
    assert!(active.contains_key("openrouter:demo:free"));
}

#[test]
fn state_dir_writes_gitignore_so_target_repo_stays_clean() {
    use master_agent::config::ensure_state_dir;
    use std::process::Command;

    let dir = tempdir().unwrap();
    let root = dir.path();
    let init = Command::new("git").args(["init", "-q"]).current_dir(root).status().unwrap();
    assert!(init.success());

    let sdir = ensure_state_dir(root).unwrap();
    assert_eq!(std::fs::read_to_string(sdir.join(".gitignore")).unwrap(), "*\n");
    std::fs::write(sdir.join("symbols.db"), b"dummy").unwrap();
    std::fs::write(sdir.join("chat_history.json"), b"[]").unwrap();

    let status = Command::new("git")
        .args(["status", "--short"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&status.stdout).trim().is_empty(),
        "Expected .master-agent/ to be ignored by git, got: {}",
        String::from_utf8_lossy(&status.stdout)
    );
}

#[tokio::test]
async fn project_selector_lists_switches_and_rejects_outside_roots() {
    let token = "secret-proj-token";
    let (port, state) = spawn_test_server(token).await;
    let client = reqwest::Client::new();
    let base = format!("http://127.0.0.1:{}", port);

    // Reject path outside allowed roots -> 403
    let bad = client
        .post(format!("{}/api/project", base))
        .header("Origin", &base)
        .bearer_auth(token)
        .json(&json!({ "path": "/etc" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::FORBIDDEN);

    // Create a valid sub-project inside allowed root and switch to it.
    let sub = state.current_root().join("flutter_demo");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(sub.join("pubspec.yaml"), "name: demo\n").unwrap();

    let list = client
        .get(format!("{}/api/projects", base))
        .header("Origin", &base)
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(list.status(), StatusCode::OK);
    let body: serde_json::Value = list.json().await.unwrap();
    assert!(body["projects"].as_array().unwrap().iter().any(|p| p["name"] == "flutter_demo"));

    let sw = client
        .post(format!("{}/api/project", base))
        .header("Origin", &base)
        .bearer_auth(token)
        .json(&json!({ "path": sub.to_string_lossy() }))
        .send()
        .await
        .unwrap();
    assert_eq!(sw.status(), StatusCode::OK);
    assert_eq!(state.current_root(), sub.canonicalize().unwrap());
}

#[tokio::test]
async fn ide_endpoints_enforce_auth_and_path_confinement() {
    let token = "secret-ide-token";
    let (port, state) = spawn_test_server(token).await;
    let client = reqwest::Client::new();
    let base = format!("http://127.0.0.1:{}", port);

    std::fs::write(state.current_root().join("hello.dart"), "class Hello {}\n").unwrap();

    // Unauthenticated /api/tree -> 401
    let unauth = client.get(format!("{}/api/tree", base)).send().await.unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // Path traversal on /api/file -> 403
    let escape = client
        .get(format!("{}/api/file?path=../etc/passwd", base))
        .header("Origin", &base)
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(escape.status(), StatusCode::FORBIDDEN);

    // Valid /api/tree & /api/file -> 200
    let tree = client
        .get(format!("{}/api/tree", base))
        .header("Origin", &base)
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(tree.status(), StatusCode::OK);
    let tree_json: serde_json::Value = tree.json().await.unwrap();
    assert!(tree_json["tree"].as_array().unwrap().iter().any(|n| n["name"] == "hello.dart"));

    let file = client
        .get(format!("{}/api/file?path=hello.dart", base))
        .header("Origin", &base)
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(file.status(), StatusCode::OK);
    let fjson: serde_json::Value = file.json().await.unwrap();
    assert!(fjson["content"].as_str().unwrap().contains("class Hello"));

    // Save file outside root -> 403
    let bad_save = client
        .post(format!("{}/api/file", base))
        .header("Origin", &base)
        .bearer_auth(token)
        .json(&json!({ "path": "../pwned.txt", "content": "nope" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_save.status(), StatusCode::FORBIDDEN);

    // Save valid file -> creates snapshot and persists edit
    let good_save = client
        .post(format!("{}/api/file", base))
        .header("Origin", &base)
        .bearer_auth(token)
        .json(&json!({ "path": "hello.dart", "content": "class HelloUpdated {}\n" }))
        .send()
        .await
        .unwrap();
    assert_eq!(good_save.status(), StatusCode::OK);
    assert_eq!(
        std::fs::read_to_string(state.current_root().join("hello.dart")).unwrap(),
        "class HelloUpdated {}\n"
    );

    // Create new file via /api/fs/create
    let created = client
        .post(format!("{}/api/fs/create", base))
        .header("Origin", &base)
        .bearer_auth(token)
        .json(&json!({ "path": "new_note.md", "kind": "file" }))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), StatusCode::OK);
    assert!(state.current_root().join("new_note.md").exists());
}

#[tokio::test]
async fn sessions_endpoints_persist_delete_and_require_auth() {
    let token = "secret-sess-token";
    let (port, _) = spawn_test_server(token).await;
    let client = reqwest::Client::new();
    let base = format!("http://127.0.0.1:{}", port);

    // Unauth -> 401
    let unauth = client.get(format!("{}/api/sessions", base)).send().await.unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // Create session
    let saved = client
        .post(format!("{}/api/sessions", base))
        .header("Origin", &base)
        .bearer_auth(token)
        .json(&json!({
            "id": "s1",
            "title": "Fix auth bug",
            "turns": [{ "id": "m1", "kind": "user", "text": "Fix login" }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(saved.status(), StatusCode::OK);

    // List session
    let list = client
        .get(format!("{}/api/sessions", base))
        .header("Origin", &base)
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(list.status(), StatusCode::OK);
    let body: serde_json::Value = list.json().await.unwrap();
    assert_eq!(body["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(body["sessions"][0]["title"], "Fix auth bug");

    // Delete session
    let del = client
        .delete(format!("{}/api/sessions?id=s1", base))
        .header("Origin", &base)
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), StatusCode::OK);
    let dbody: serde_json::Value = del.json().await.unwrap();
    assert!(dbody["sessions"].as_array().unwrap().is_empty());
}
