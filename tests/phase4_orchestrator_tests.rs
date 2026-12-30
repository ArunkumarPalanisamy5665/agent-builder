use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tempfile::tempdir;

use master_agent::index::SymbolIndex;
use master_agent::orchestrator::{
    build_waves, parse_and_validate_plan, run_orchestrated, ApprovalKind, ExecutionPlan,
    OrchestratorConfig, SubTask, SubTaskStatus,
};
use master_agent::security::AgentMode;
use master_agent::tools::search::search_text;

fn init_git_repo(root: &Path) {
    Command::new("git").args(["init", "-q", "-b", "main"]).current_dir(root).status().unwrap();
    Command::new("git").args(["config", "user.email", "test@example.com"]).current_dir(root).status().unwrap();
    Command::new("git").args(["config", "user.name", "Tester"]).current_dir(root).status().unwrap();
    fs::write(root.join("a.txt"), "alpha\n").unwrap();
    fs::write(root.join("b.txt"), "beta\n").unwrap();
    Command::new("git").args(["add", "-A"]).current_dir(root).status().unwrap();
    Command::new("git").args(["commit", "-qm", "init"]).current_dir(root).status().unwrap();
}

#[tokio::test]
async fn refuses_dirty_repo_without_stashing_or_discarding() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    init_git_repo(root);
    fs::write(root.join("a.txt"), "user dirty edit\n").unwrap();

    let plan = ExecutionPlan {
        summary: "test".into(),
        subtasks: vec![
            SubTask { id: "t1".into(), title: "T1".into(), instructions: "".into(), target_files: vec!["a.txt".into()], depends_on: vec![], verification_cmd: None },
            SubTask { id: "t2".into(), title: "T2".into(), instructions: "".into(), target_files: vec!["b.txt".into()], depends_on: vec![], verification_cmd: None },
        ],
    };
    let exec = Arc::new(|_, _, _| Box::pin(async { Ok("ok".into()) }) as _);
    let approve = Arc::new(|_, _| Box::pin(async { true }) as _);
    let err = run_orchestrated(root, &plan, &OrchestratorConfig::default(), exec, approve)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("uncommitted changes"));
    // Verify user's dirty edit was NEVER stashed/reset/discarded.
    assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "user dirty edit\n");
}

#[tokio::test]
async fn disjoint_tasks_merge_into_integration_and_always_ask_before_user_branch_merge() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    init_git_repo(root);

    let plan = ExecutionPlan {
        summary: "two independent files".into(),
        subtasks: vec![
            SubTask { id: "t1".into(), title: "Edit A".into(), instructions: "".into(), target_files: vec!["a.txt".into()], depends_on: vec![], verification_cmd: Some("true".into()) },
            SubTask { id: "t2".into(), title: "Edit B".into(), instructions: "".into(), target_files: vec!["b.txt".into()], depends_on: vec![], verification_cmd: Some("true".into()) },
        ],
    };

    let merge_prompt_count = Arc::new(AtomicUsize::new(0));
    let mp_clone = Arc::clone(&merge_prompt_count);

    let exec = Arc::new(|task: SubTask, wt: std::path::PathBuf, _| {
        Box::pin(async move {
            let file = &task.target_files[0];
            fs::write(wt.join(file), format!("updated {}\n", task.id)).unwrap();
            Ok("done".into())
        }) as _
    });
    // Deny the final merge into user's branch even in Auto mode!
    let approve = Arc::new(move |kind: ApprovalKind, _| {
        let mp = Arc::clone(&mp_clone);
        Box::pin(async move {
            if kind == ApprovalKind::MergeToUserBranch {
                mp.fetch_add(1, Ordering::SeqCst);
                return false;
            }
            true
        }) as _
    });

    let cfg = OrchestratorConfig {
        max_parallel: 1, // default safe cap
        mode: AgentMode::Auto,
        full_test_cmd: Some("true".into()),
    };
    let res = run_orchestrated(root, &plan, &cfg, exec, approve).await.unwrap();
    assert_eq!(merge_prompt_count.load(Ordering::SeqCst), 1, "Must ask before merging even in Auto mode");
    assert!(!res.merged_to_user_branch);
    assert!(res.integration_worktree.as_ref().unwrap().exists(), "Unmerged integration worktree must be preserved");
    assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "alpha\n");
}

#[tokio::test]
async fn untrusted_verification_cmd_requires_approval_and_preserves_worktree_on_deny() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    init_git_repo(root);

    let plan = ExecutionPlan {
        summary: "dangerous planner cmd".into(),
        subtasks: vec![
            SubTask {
                id: "t1".into(),
                title: "Bad verify".into(),
                instructions: "".into(),
                target_files: vec!["a.txt".into()],
                depends_on: vec![],
                verification_cmd: Some("rm -rf a.txt".into()),
            },
            SubTask {
                id: "t2".into(),
                title: "Other".into(),
                instructions: "".into(),
                target_files: vec!["b.txt".into()],
                depends_on: vec![],
                verification_cmd: None,
            },
        ],
    };

    let cmd_prompts = Arc::new(AtomicUsize::new(0));
    let cp_clone = Arc::clone(&cmd_prompts);
    let exec = Arc::new(|task: SubTask, wt: std::path::PathBuf, _| {
        Box::pin(async move {
            fs::write(wt.join(&task.target_files[0]), "edited\n").unwrap();
            Ok("edited".into())
        }) as _
    });
    let approve = Arc::new(move |kind: ApprovalKind, _| {
        let cp = Arc::clone(&cp_clone);
        Box::pin(async move {
            if kind == ApprovalKind::Command {
                cp.fetch_add(1, Ordering::SeqCst);
            }
            false
        }) as _
    });

    let cfg = OrchestratorConfig {
        max_parallel: 1,
        mode: AgentMode::Auto,
        full_test_cmd: None,
    };
    let res = run_orchestrated(root, &plan, &cfg, exec, approve).await.unwrap();
    assert!(cmd_prompts.load(Ordering::SeqCst) >= 1, "Untrusted verification_cmd must trigger approval");
    assert!(!res.merged_to_user_branch);
    let t1 = res.task_outcomes.iter().find(|o| o.id == "t1").unwrap();
    assert_eq!(t1.status, SubTaskStatus::DeniedByPolicy);
    assert!(!t1.cleaned_up && t1.worktree_path.exists(), "Failed/denied worktree must NOT be deleted");
}

#[tokio::test]
async fn overlapping_target_files_are_scheduled_sequentially() {
    let plan = ExecutionPlan {
        summary: "overlap".into(),
        subtasks: vec![
            SubTask { id: "t1".into(), title: "1".into(), instructions: "".into(), target_files: vec!["shared.dart".into()], depends_on: vec![], verification_cmd: None },
            SubTask { id: "t2".into(), title: "2".into(), instructions: "".into(), target_files: vec!["shared.dart".into()], depends_on: vec![], verification_cmd: None },
            SubTask { id: "t3".into(), title: "3".into(), instructions: "".into(), target_files: vec!["other.dart".into()], depends_on: vec![], verification_cmd: None },
        ],
    };
    let waves = build_waves(&plan).unwrap();
    assert_eq!(waves.len(), 2, "t1 and t2 overlap on shared.dart so they must not share a wave");
    assert_eq!(waves[0].len(), 2); // t1 + t3
    assert_eq!(waves[1].len(), 1); // t2
}

#[tokio::test]
async fn single_subtask_falls_back_to_single_agent() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    init_git_repo(root);

    let plan = parse_and_validate_plan(
        r#"```json
        {"summary":"small","subtasks":[{"id":"only","title":"Single","target_files":["a.txt"]}]}
        ```"#,
    )
    .unwrap();
    let exec = Arc::new(|_, _, _| Box::pin(async { Ok("unused".into()) }) as _);
    let approve = Arc::new(|_, _| Box::pin(async { true }) as _);
    let res = run_orchestrated(root, &plan, &OrchestratorConfig::default(), exec, approve)
        .await
        .unwrap();
    assert!(res.fallback_to_single);
}

#[tokio::test]
async fn full_test_failure_after_merge_stops_and_preserves_worktree() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    init_git_repo(root);

    let plan = ExecutionPlan {
        summary: "failing full test".into(),
        subtasks: vec![
            SubTask { id: "t1".into(), title: "A".into(), instructions: "".into(), target_files: vec!["a.txt".into()], depends_on: vec![], verification_cmd: None },
            SubTask { id: "t2".into(), title: "B".into(), instructions: "".into(), target_files: vec!["b.txt".into()], depends_on: vec![], verification_cmd: None },
        ],
    };
    let exec = Arc::new(|task: SubTask, wt: std::path::PathBuf, _| {
        Box::pin(async move {
            fs::write(wt.join(&task.target_files[0]), "changed\n").unwrap();
            Ok("ok".into())
        }) as _
    });
    let approve = Arc::new(|_, _| Box::pin(async { true }) as _);
    let cfg = OrchestratorConfig {
        max_parallel: 1,
        mode: AgentMode::Auto,
        full_test_cmd: Some("false".into()),
    };
    let res = run_orchestrated(root, &plan, &cfg, exec, approve).await.unwrap();
    assert!(!res.merged_to_user_branch);
    assert!(res.stopped_reason.unwrap().contains("Full tests failed"));
    assert!(res.integration_worktree.as_ref().unwrap().exists());
}

#[test]
fn indexer_and_search_ignore_master_agent_worktrees() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let wt_file = root.join(".master-agent/worktrees/run1/t1");
    fs::create_dir_all(&wt_file).unwrap();
    fs::write(wt_file.join("ghost.dart"), "class GhostWorktreeClass {}").unwrap();
    fs::write(root.join("real.dart"), "class RealClass {}").unwrap();

    let mut idx = SymbolIndex::open(root).unwrap();
    idx.sync().unwrap();
    assert!(idx.search("GhostWorktreeClass", None, None, 10).unwrap().is_empty());
    assert_eq!(idx.search("RealClass", None, None, 10).unwrap().len(), 1);

    let grep_out = search_text(root, "GhostWorktreeClass", ".", 10).unwrap();
    assert_eq!(grep_out, "No matches found.");
}

#[test]
fn mock_planner_falls_back_on_invalid_or_small_tasks_and_plans_big_tasks() {
    use master_agent::orchestrator::{mock_plan_for_task, PlanDecision};

    match mock_plan_for_task("invalid planner response") {
        PlanDecision::FallbackToSingle { reason } => {
            assert!(reason.contains("Invalid planner output"));
        }
        other => panic!("Expected fallback for invalid planner JSON, got {:?}", std::mem::discriminant(&other)),
    }

    match mock_plan_for_task("fix small typo in readme") {
        PlanDecision::FallbackToSingle { reason } => {
            assert!(reason.contains("small task") || reason.contains("<= 1"));
        }
        other => panic!("Expected fallback for small single-file task, got {:?}", std::mem::discriminant(&other)),
    }

    match mock_plan_for_task("add auth and billing screens") {
        PlanDecision::Ready(plan) => {
            assert_eq!(plan.subtasks.len(), 2);
            let preview = master_agent::orchestrator::format_plan_preview(&plan);
            assert!(preview.contains("t1"));
            assert!(preview.contains("t2"));
        }
        PlanDecision::FallbackToSingle { reason } => {
            panic!("Expected Ready plan, got fallback: {}", reason);
        }
        PlanDecision::QuotaExhausted { reason } => {
            panic!("Unexpected QuotaExhausted: {}", reason);
        }
    }
}

#[test]
fn classify_planner_output_rejects_cycles_and_traversal() {
    use master_agent::orchestrator::{classify_planner_output, PlanDecision};

    let bad_path = r#"{"summary":"escape","subtasks":[{"id":"t1","title":"A","target_files":["../secret"]},{"id":"t2","title":"B","target_files":["b.txt"]}]}"#;
    assert!(matches!(classify_planner_output(bad_path), PlanDecision::FallbackToSingle { .. }));

    let cycle = r#"{"summary":"cycle","subtasks":[{"id":"t1","title":"A","depends_on":["t2"],"target_files":["a.txt"]},{"id":"t2","title":"B","depends_on":["t1"],"target_files":["b.txt"]}]}"#;
    assert!(matches!(classify_planner_output(cycle), PlanDecision::FallbackToSingle { .. }));
}

#[tokio::test]
async fn planner_stops_without_fallback_on_daily_quota_error() {
    use axum::{http::StatusCode, routing::post, Json, Router};
    use master_agent::config::{AppConfig, PricingVerificationConfig, ProviderConfig, RouteRule, VerificationMode};
    use master_agent::orchestrator::{plan_with_model, PlanDecision};
    use master_agent::providers::router::ModelRouter;
    use master_agent::providers::types::{DiscoveredModel, FreeStatus};
    use serde_json::json;
    use std::collections::HashMap;
    use std::net::SocketAddr;

    let app = Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({ "error": { "message": "Rate limit exceeded: free-models-per-day." } })),
            )
        }),
    );
    let listener = tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let mut routing = HashMap::new();
    routing.insert(
        "REASONING".into(),
        RouteRule {
            provider_priority: vec!["qtest".into()],
            min_context_tokens: 1000,
            require_tools: false,
        },
    );
    let cfg = AppConfig {
        schema_version: 1,
        discovery_cache_ttl_seconds: 60,
        strict_free_only: true,
        request_timeout_seconds: 10,
        max_retries_per_model: 0,
        default_cooldown_seconds: 10,
        quota_exhausted_cooldown_seconds: 60,
        max_agent_steps: 3,
        max_task_tokens: 5000,
        compaction_threshold_tokens: 0,
        max_tool_output_chars: 2000,
        compaction_trigger_ratio: 0.75,
        keep_recent_messages: 2,
        providers: vec![ProviderConfig {
            id: "qtest".into(),
            name: "Quota Test".into(),
            enabled: true,
            optional: false,
            base_url: format!("http://127.0.0.1:{}/v1", port),
            models_url: format!("http://127.0.0.1:{}/v1/models", port),
            api_key_env: "NONE".into(),
            keychain_service: "test.qtest".into(),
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
        provider_id: "qtest".into(),
        model_id: "m1".into(),
        context_length: 32_000,
        supports_tools: true,
        free_status: FreeStatus::LocalFree,
        verification_note: "test".into(),
    }];
    let mut router = ModelRouter::new(cfg, models).unwrap();
    let decision = plan_with_model(&mut router, "big task", "", None).await;
    assert!(
        matches!(decision, PlanDecision::QuotaExhausted { .. }),
        "Expected QuotaExhausted, not FallbackToSingle"
    );
}
