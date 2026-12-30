use axum::routing::post;
use axum::{Json, Router};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::net::SocketAddr;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use tempfile::tempdir;

use master_agent::config::{
    AppConfig, PricingVerificationConfig, ProviderConfig, RouteRule, VerificationMode,
};
use master_agent::orchestrator::{
    make_real_subagent_fn, run_orchestrated_with_events, ExecutionPlan, OrchestratorConfig,
    SubTask, SubTaskEventFn, SubTaskStatus,
};
use master_agent::providers::types::{DiscoveredModel, FreeStatus};
use master_agent::security::AgentMode;

fn init_git_repo(root: &Path) {
    Command::new("git").args(["init", "-q", "-b", "main"]).current_dir(root).status().unwrap();
    Command::new("git").args(["config", "user.email", "test@example.com"]).current_dir(root).status().unwrap();
    Command::new("git").args(["config", "user.name", "Tester"]).current_dir(root).status().unwrap();
    fs::write(root.join("a.txt"), "old a\n").unwrap();
    fs::write(root.join("b.txt"), "old b\n").unwrap();
    Command::new("git").args(["add", "-A"]).current_dir(root).status().unwrap();
    Command::new("git").args(["commit", "-qm", "init"]).current_dir(root).status().unwrap();
}

/// Spawns a local OpenAI-compatible SSE chat/completions server that emits a real
/// `edit_file` tool call on step 1 and a completion text message on step 2.
async fn spawn_fake_openai_sse_server() -> u16 {
    let app = Router::new().route(
        "/v1/chat/completions",
        post(|Json(body): Json<Value>| async move {
            let messages = body["messages"].as_array().cloned().unwrap_or_default();
            let has_tool_result = messages.iter().any(|m| m["role"] == "tool");

            if has_tool_result {
                let done_chunk = json!({
                    "choices": [{ "delta": { "content": "Edit applied in worktree." } }],
                    "usage": { "prompt_tokens": 50, "completion_tokens": 10, "total_tokens": 60 }
                });
                let sse = format!("data: {}\n\ndata: [DONE]\n\n", done_chunk);
                return (
                    [("content-type", "text/event-stream")],
                    sse,
                );
            }

            let user_text = messages
                .iter()
                .find(|m| m["role"] == "user")
                .and_then(|m| m["content"].as_str())
                .unwrap_or("");
            let (file, old_val, new_val) = if user_text.contains("a.txt") {
                ("a.txt", "old a", "REAL_EDIT_A")
            } else {
                ("b.txt", "old b", "REAL_EDIT_B")
            };
            let args = json!({
                "path": file,
                "target": old_val,
                "replacement": new_val
            })
            .to_string();

            let tc_chunk = json!({
                "choices": [{
                    "delta": {
                        "tool_calls": [{
                            "index": 0,
                            "id": format!("call_{}", file),
                            "type": "function",
                            "function": { "name": "edit_file", "arguments": args }
                        }]
                    }
                }],
                "usage": { "prompt_tokens": 80, "completion_tokens": 25, "total_tokens": 105 }
            });
            let sse = format!("data: {}\n\ndata: [DONE]\n\n", tc_chunk);
            ([("content-type", "text/event-stream")], sse)
        }),
    );

    let listener = tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    port
}

fn fake_config(port: u16) -> (AppConfig, Vec<DiscoveredModel>) {
    let mut routing = HashMap::new();
    routing.insert(
        "CODE".into(),
        RouteRule {
            provider_priority: vec!["fake".into()],
            min_context_tokens: 1000,
            require_tools: true,
        },
    );
    let cfg = AppConfig {
        schema_version: 1,
        discovery_cache_ttl_seconds: 60,
        strict_free_only: true,
        request_timeout_seconds: 15,
        max_retries_per_model: 0,
        default_cooldown_seconds: 10,
        quota_exhausted_cooldown_seconds: 10,
        max_agent_steps: 5,
        max_task_tokens: 10_000,
        compaction_threshold_tokens: 0,
        max_tool_output_chars: 4_000,
        compaction_trigger_ratio: 0.75,
        keep_recent_messages: 4,
        providers: vec![ProviderConfig {
            id: "fake".into(),
            name: "Fake Local SSE".into(),
            enabled: true,
            optional: false,
            base_url: format!("http://127.0.0.1:{}/v1", port),
            models_url: format!("http://127.0.0.1:{}/v1/models", port),
            api_key_env: "NONE".into(),
            keychain_service: "test.fake".into(),
            pricing_verification: PricingVerificationConfig {
                mode: VerificationMode::LocalFree,
                verified_free_models: vec![],
                notes: String::new(),
            },
            default_headers: HashMap::new(),
            preferred_families: vec![],
            blocked_model_patterns: vec![],
        }],
        routing,
    };
    let models = vec![DiscoveredModel {
        provider_id: "fake".into(),
        model_id: "fake-coder".into(),
        context_length: 32_000,
        supports_tools: true,
        free_status: FreeStatus::LocalFree,
        verification_note: "test".into(),
    }];
    (cfg, models)
}

#[tokio::test]
async fn real_subagents_edit_worktrees_via_fake_sse_provider_and_pass_only_when_verified() {
    let port = spawn_fake_openai_sse_server().await;
    let (cfg, models) = fake_config(port);

    // 1. Passing verification: both subtasks edit real files in worktrees and merge into main.
    let dir_ok = tempdir().unwrap();
    init_git_repo(dir_ok.path());
    let plan_ok = ExecutionPlan {
        summary: "real edits".into(),
        subtasks: vec![
            SubTask {
                id: "t1".into(),
                title: "Edit a.txt".into(),
                instructions: "Change old a to REAL_EDIT_A".into(),
                target_files: vec!["a.txt".into()],
                depends_on: vec![],
                verification_cmd: Some("grep -q REAL_EDIT_A a.txt".into()),
            },
            SubTask {
                id: "t2".into(),
                title: "Edit b.txt".into(),
                instructions: "Change old b to REAL_EDIT_B".into(),
                target_files: vec!["b.txt".into()],
                depends_on: vec![],
                verification_cmd: Some("grep -q REAL_EDIT_B b.txt".into()),
            },
        ],
    };

    let events: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let ev_clone = Arc::clone(&events);
    let on_event: SubTaskEventFn = Arc::new(move |id, _title, status, _detail| {
        ev_clone.lock().unwrap().push((id, status));
    });

    let exec = make_real_subagent_fn(cfg.clone(), dir_ok.path().to_path_buf(), None, Some(models.clone()));
    let approve = Arc::new(|_, _| Box::pin(async { true }) as _);
    let ocfg = OrchestratorConfig {
        max_parallel: 1,
        mode: AgentMode::Auto,
        full_test_cmd: Some("grep -q REAL_EDIT_A a.txt".into()),
    };

    let res = run_orchestrated_with_events(dir_ok.path(), &plan_ok, &ocfg, exec, approve, Some(on_event))
        .await
        .unwrap();

    assert!(res.merged_to_user_branch, "stopped: {:?}", res.stopped_reason);
    assert_eq!(fs::read_to_string(dir_ok.path().join("a.txt")).unwrap(), "REAL_EDIT_A\n");
    assert_eq!(fs::read_to_string(dir_ok.path().join("b.txt")).unwrap(), "REAL_EDIT_B\n");
    let seen = events.lock().unwrap().clone();
    assert!(seen.iter().any(|(id, st)| id == "t1" && st == "queued"));
    assert!(seen.iter().any(|(id, st)| id == "t1" && st == "running"));
    assert!(seen.iter().any(|(id, st)| id == "t1" && st == "passed"));

    // 2. Failing verification: subtask edits file in worktree, verification fails -> MUST NOT be Passed or merged!
    let dir_fail = tempdir().unwrap();
    init_git_repo(dir_fail.path());
    let plan_fail = ExecutionPlan {
        summary: "failing verify".into(),
        subtasks: vec![
            SubTask {
                id: "t1".into(),
                title: "Edit a.txt".into(),
                instructions: "Change old a to REAL_EDIT_A".into(),
                target_files: vec!["a.txt".into()],
                depends_on: vec![],
                verification_cmd: Some("false".into()),
            },
            SubTask {
                id: "t2".into(),
                title: "Edit b.txt".into(),
                instructions: "Change old b to REAL_EDIT_B".into(),
                target_files: vec!["b.txt".into()],
                depends_on: vec![],
                verification_cmd: None,
            },
        ],
    };

    let exec_fail = make_real_subagent_fn(cfg, dir_fail.path().to_path_buf(), None, Some(models));
    let approve_fail = Arc::new(|_, _| Box::pin(async { true }) as _);
    let res_fail = run_orchestrated_with_events(
        dir_fail.path(),
        &plan_fail,
        &OrchestratorConfig { max_parallel: 1, mode: AgentMode::Auto, full_test_cmd: None },
        exec_fail,
        approve_fail,
        None,
    )
    .await
    .unwrap();

    assert!(!res_fail.merged_to_user_branch);
    let t1 = res_fail.task_outcomes.iter().find(|o| o.id == "t1").unwrap();
    assert_eq!(t1.status, SubTaskStatus::Failed);
    assert!(t1.worktree_path.exists(), "Failed worktree must be preserved");
    assert_eq!(fs::read_to_string(dir_fail.path().join("a.txt")).unwrap(), "old a\n");
}
