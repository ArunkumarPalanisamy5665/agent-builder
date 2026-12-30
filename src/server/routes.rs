use anyhow::Result;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::{broadcast, oneshot, Mutex};
use tower_http::services::{ServeDir, ServeFile};
use uuid::Uuid;

use crate::agent::context::{compact_history, compact_history_at_threshold, trim_tool_output};
use crate::agent::prompt::system_prompt;
use crate::config::{ensure_state_dir, state_dir, AppConfig};
use crate::index::SymbolIndex;
use crate::providers::discovery::discover_models;
use crate::providers::router::ModelRouter;
use crate::providers::types::{ChatMessage, RouteCategory, TokenUsage};
use crate::secrets;
use crate::security::policy::{evaluate_file_edit, evaluate_shell_command, Decision};
use crate::security::AgentMode;
use crate::server::mock::run_mock_turn;
use crate::server::security::validate_request;
use crate::storage::snapshots::SnapshotStore;
use crate::tools::{fs as fs_tools, search as search_tools, shell as shell_tools, tool_definitions};

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerEvent {
    Status {
        mode: String,
        running: bool,
        model: String,
        message: Option<String>,
    },
    TokenDelta {
        text: String,
    },
    ToolStart {
        name: String,
        summary: String,
    },
    ToolEnd {
        name: String,
        output: String,
    },
    Diff {
        path: String,
        diff: String,
    },
    ApprovalRequired {
        id: String,
        reason: String,
        category: String,
        diff: Option<String>,
    },
    SubTaskUpdate {
        id: String,
        title: String,
        status: String,
        detail: String,
    },
    Usage {
        provider: String,
        model: String,
        steps: usize,
        elapsed_secs: f64,
        prompt_tokens: usize,
        completion_tokens: usize,
        total_tokens: usize,
        estimated: bool,
        compacted: usize,
    },
    AssistantDone {
        content: String,
    },
    Error {
        message: String,
    },
}

pub struct AppState {
    pub project_root: std::sync::RwLock<PathBuf>,
    pub allowed_roots: Vec<PathBuf>,
    pub cfg: AppConfig,
    pub port: u16,
    pub auth_token: String,
    pub mock_mode: bool,
    pub mode: Mutex<AgentMode>,
    pub running: AtomicBool,
    pub current_cancel: Mutex<Option<Arc<AtomicBool>>>,
    pub pending_approvals: Mutex<HashMap<String, oneshot::Sender<bool>>>,
    pub symbol_index: std::sync::RwLock<Option<Arc<std::sync::Mutex<SymbolIndex>>>>,
    pub events: broadcast::Sender<ServerEvent>,
    pub history: Mutex<Vec<Value>>,
}

impl AppState {
    pub fn current_root(&self) -> PathBuf {
        self.project_root.read().unwrap().clone()
    }

    pub fn current_symbol_index(&self) -> Option<Arc<std::sync::Mutex<SymbolIndex>>> {
        self.symbol_index.read().unwrap().clone()
    }

    pub fn history_file(&self) -> PathBuf {
        state_dir(&self.current_root()).join("chat_history.json")
    }

    pub fn load_history_from_disk(project_root: &Path) -> Vec<Value> {
        let path = state_dir(project_root).join("chat_history.json");
        std::fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Vec<Value>>(&raw).ok())
            .unwrap_or_default()
    }

    pub async fn append_history(&self, item: Value) {
        let mut hist = self.history.lock().await;
        hist.push(item);
        if hist.len() > 200 {
            let drain = hist.len() - 200;
            hist.drain(..drain);
        }
        let _ = ensure_state_dir(&self.current_root());
        let path = self.history_file();
        if let Ok(s) = serde_json::to_string_pretty(&*hist) {
            let _ = std::fs::write(path, s);
        }
    }

    pub async fn clear_history(&self) {
        let mut hist = self.history.lock().await;
        hist.clear();
        let path = self.history_file();
        if path.exists() {
            let _ = std::fs::remove_file(path);
        }
    }

    pub async fn request_approval(
        &self,
        reason: String,
        category: String,
        diff: Option<String>,
    ) -> bool {
        let id = Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        {
            let mut map = self.pending_approvals.lock().await;
            map.insert(id.clone(), tx);
        }
        let _ = self.events.send(ServerEvent::ApprovalRequired {
            id: id.clone(),
            reason,
            category,
            diff,
        });
        let approved = rx.await.unwrap_or(false);
        let mut map = self.pending_approvals.lock().await;
        map.remove(&id);
        approved
    }

    pub async fn resolve_approval(&self, id: &str, approved: bool) -> bool {
        let tx = {
            let mut map = self.pending_approvals.lock().await;
            map.remove(id)
        };
        if let Some(sender) = tx {
            let _ = sender.send(approved);
            true
        } else {
            false
        }
    }
}

#[derive(Deserialize)]
struct TokenQuery {
    token: Option<String>,
}

#[derive(Deserialize)]
struct ModeRequest {
    mode: AgentMode,
}

#[derive(Deserialize)]
struct ChatRequest {
    prompt: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    category: Option<String>,
}

#[derive(Deserialize)]
struct ApproveRequest {
    id: String,
    approved: bool,
}

#[derive(Deserialize)]
struct RollbackRequest {
    #[serde(default)]
    id: Option<String>,
}

#[derive(Deserialize)]
struct OrchestrateRequest {
    task: String,
    #[serde(default)]
    model: Option<String>,
}

#[derive(Deserialize)]
struct SelectProjectRequest {
    path: String,
}

#[derive(Deserialize)]
struct PathQuery {
    #[serde(default)]
    path: String,
}

#[derive(Deserialize)]
struct SearchQuery {
    #[serde(default)]
    q: String,
}

#[derive(Deserialize)]
struct SaveFileRequest {
    path: String,
    content: String,
}

#[derive(Deserialize)]
struct CreateFsRequest {
    path: String,
    kind: String,
}

#[derive(Deserialize)]
struct SaveSessionRequest {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    turns: Vec<Value>,
}

#[derive(Deserialize)]
struct SessionIdQuery {
    #[serde(default)]
    id: String,
}

fn guard(
    state: &AppState,
    headers: &HeaderMap,
    query_token: Option<&str>,
    is_ws: bool,
) -> std::result::Result<(), Response> {
    validate_request(headers, query_token, &state.auth_token, state.port, is_ws)
        .map_err(|(code, msg)| (code, Json(json!({ "error": msg }))).into_response())
}

async fn api_status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(resp) = guard(&state, &headers, q.token.as_deref(), false) {
        return resp;
    }

    let root = state.current_root();
    let mode = *state.mode.lock().await;
    let running = state.running.load(Ordering::SeqCst);
    let snapshots = SnapshotStore::new(&root)
        .list()
        .map(|v| v.len())
        .unwrap_or(0);
    let index_stats = state.current_symbol_index().and_then(|arc| {
        let idx = arc.lock().ok()?;
        let s = idx.stats().ok()?;
        Some(json!({
            "total_files": s.total_files,
            "total_symbols": s.total_symbols,
            "by_language": s.by_language
        }))
    });

    let providers: Vec<Value> = state
        .cfg
        .providers
        .iter()
        .map(|p| {
            let configured = p.enabled
                && secrets::get_api_key(&p.api_key_env, &p.keychain_service).is_some();
            json!({
                "id": p.id,
                "name": p.name,
                "enabled": p.enabled,
                "configured": configured,
                "verification_mode": p.pricing_verification.mode,
            })
        })
        .collect();

    let cooldowns = ModelRouter::load_active_cooldowns(&state_dir(&root).join("cooldowns.json"));

    let models = if state.mock_mode {
        vec![json!({
            "provider_id": "mock",
            "model_id": "local-demo",
            "free_status": "local_free",
            "cooldown_until": null
        })]
    } else {
        discover_models(&root, &state.cfg, false)
            .await
            .map(|(m, _)| {
                m.into_iter()
                    .map(|item| {
                        let key = format!("{}:{}", item.provider_id, item.model_id);
                        let cd = cooldowns.get(&key).map(|t| t.to_rfc3339());
                        json!({
                            "provider_id": item.provider_id,
                            "model_id": item.model_id,
                            "context_length": item.context_length,
                            "free_status": item.free_status,
                            "cooldown_until": cd
                        })
                    })
                    .collect()
            })
            .unwrap_or_default()
    };

    Json(json!({
        "project_root": root,
        "mode": format!("{:?}", mode).to_lowercase(),
        "running": running,
        "mock_mode": state.mock_mode,
        "strict_free_only": true,
        "snapshots_count": snapshots,
        "index_stats": index_stats,
        "providers": providers,
        "models": models,
    }))
    .into_response()
}

async fn api_set_mode(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<ModeRequest>,
) -> Response {
    if let Err(resp) = guard(&state, &headers, q.token.as_deref(), false) {
        return resp;
    }
    *state.mode.lock().await = body.mode;
    let mode_str = format!("{:?}", body.mode).to_lowercase();
    let _ = state.events.send(ServerEvent::Status {
        mode: mode_str.clone(),
        running: state.running.load(Ordering::SeqCst),
        model: if state.mock_mode {
            "mock/local-demo".into()
        } else {
            "router/free".into()
        },
        message: None,
    });
    Json(json!({ "ok": true, "mode": mode_str })).into_response()
}

async fn api_chat(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<ChatRequest>,
) -> Response {
    if let Err(resp) = guard(&state, &headers, q.token.as_deref(), false) {
        return resp;
    }
    if body.prompt.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "prompt cannot be empty" })),
        )
            .into_response();
    }
    if state
        .running
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": "A turn is already running. Click Stop first." })),
        )
            .into_response();
    }

    let cancel = Arc::new(AtomicBool::new(false));
    *state.current_cancel.lock().await = Some(Arc::clone(&cancel));
    let mode = *state.mode.lock().await;
    let state_clone = Arc::clone(&state);
    let prompt = body.prompt;
    state
        .append_history(json!({
            "id": Uuid::new_v4().to_string(),
            "kind": "user",
            "text": prompt.clone()
        }))
        .await;
    let model = body.model;
    let category = match body.category.as_deref().map(|s| s.to_uppercase()) {
        Some(ref s) if s == "FAST" => RouteCategory::Fast,
        Some(ref s) if s == "REASONING" => RouteCategory::Reasoning,
        Some(ref s) if s == "LARGE_CONTEXT" => RouteCategory::LargeContext,
        _ => RouteCategory::Code,
    };

    tokio::spawn(async move {
        if state_clone.mock_mode {
            run_mock_turn(Arc::clone(&state_clone), prompt, mode, Arc::clone(&cancel)).await;
        } else {
            run_live_turn(
                Arc::clone(&state_clone),
                prompt,
                mode,
                category,
                model,
                Arc::clone(&cancel),
            )
            .await;
        }
        state_clone.running.store(false, Ordering::SeqCst);
        *state_clone.current_cancel.lock().await = None;
    });

    Json(json!({ "ok": true, "started": true })).into_response()
}

async fn api_stop(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(resp) = guard(&state, &headers, q.token.as_deref(), false) {
        return resp;
    }
    if let Some(ref flag) = *state.current_cancel.lock().await {
        flag.store(true, Ordering::SeqCst);
    }
    // Also deny any pending approvals so a blocked turn unblocks immediately.
    let mut pending = state.pending_approvals.lock().await;
    for (_, tx) in pending.drain() {
        let _ = tx.send(false);
    }
    Json(json!({ "ok": true, "stopping": true })).into_response()
}

async fn api_approve(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<ApproveRequest>,
) -> Response {
    if let Err(resp) = guard(&state, &headers, q.token.as_deref(), false) {
        return resp;
    }
    let resolved = state.resolve_approval(&body.id, body.approved).await;
    if !resolved {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "approval request not found or expired" })),
        )
            .into_response();
    }
    Json(json!({ "ok": true, "approved": body.approved })).into_response()
}

async fn api_snapshots(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(resp) = guard(&state, &headers, q.token.as_deref(), false) {
        return resp;
    }
    match SnapshotStore::new(&state.current_root()).list() {
        Ok(list) => Json(json!({ "snapshots": list })).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_rollback(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<RollbackRequest>,
) -> Response {
    if let Err(resp) = guard(&state, &headers, q.token.as_deref(), false) {
        return resp;
    }
    match SnapshotStore::new(&state.current_root()).rollback(body.id.as_deref()) {
        Ok(rec) => {
            let _ = state.events.send(ServerEvent::Status {
                mode: format!("{:?}", *state.mode.lock().await).to_lowercase(),
                running: state.running.load(Ordering::SeqCst),
                model: if state.mock_mode {
                    "mock/local-demo".into()
                } else {
                    "router/free".into()
                },
                message: Some(format!("Rolled back {} ({})", rec.target_path.display(), &rec.id[..8])),
            });
            Json(json!({ "ok": true, "rolled_back": rec })).into_response()
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn ws_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    if let Err(resp) = guard(&state, &headers, q.token.as_deref(), true) {
        return resp;
    }
    ws.on_upgrade(move |socket| handle_ws(state, socket))
}

async fn api_orchestrate(
    State(state): State<Arc<AppState>>,
    Json(body): Json<OrchestrateRequest>,
) -> Response {
    if body.task.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "task cannot be empty" })),
        )
            .into_response();
    }
    if state
        .running
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": "A turn is already running. Click Stop first." })),
        )
            .into_response();
    }

    let cancel = Arc::new(AtomicBool::new(false));
    *state.current_cancel.lock().await = Some(Arc::clone(&cancel));
    let mode = *state.mode.lock().await;
    let state_clone = Arc::clone(&state);
    let task = body.task;
    let model = body.model;

    tokio::spawn(async move {
        let active_root = state_clone.current_root();
        let decision = if state_clone.mock_mode {
            crate::orchestrator::mock_plan_for_task(&task)
        } else {
            match discover_models(&active_root, &state_clone.cfg, false).await {
                Ok((models, _)) => match ModelRouter::new(state_clone.cfg.clone(), models) {
                    Ok(router) => {
                        let mut r = router.with_cooldown_file(
                            state_dir(&active_root).join("cooldowns.json"),
                        );
                        crate::orchestrator::plan_with_model(
                            &mut r,
                            &task,
                            "",
                            model.as_deref(),
                        )
                        .await
                    }
                    Err(e) => crate::orchestrator::PlanDecision::FallbackToSingle {
                        reason: e.to_string(),
                    },
                },
                Err(e) => crate::orchestrator::PlanDecision::FallbackToSingle {
                    reason: e.to_string(),
                },
            }
        };

        match decision {
            crate::orchestrator::PlanDecision::QuotaExhausted { reason } => {
                let _ = state_clone.events.send(ServerEvent::Error {
                    message: format!(
                        "Daily free quota exhausted during planning — stopped without fallback retry: {}",
                        reason
                    ),
                });
            }
            crate::orchestrator::PlanDecision::FallbackToSingle { reason } => {
                let _ = state_clone.events.send(ServerEvent::TokenDelta {
                    text: format!("Falling back to single agent: {}\n", reason),
                });
                if state_clone.mock_mode {
                    run_mock_turn(Arc::clone(&state_clone), task, mode, Arc::clone(&cancel)).await;
                } else {
                    run_live_turn(
                        Arc::clone(&state_clone),
                        task,
                        mode,
                        RouteCategory::Code,
                        model,
                        Arc::clone(&cancel),
                    )
                    .await;
                }
            }
            crate::orchestrator::PlanDecision::Ready(plan) => {
                let preview = crate::orchestrator::format_plan_preview(&plan);
                let approved = state_clone
                    .request_approval(preview.clone(), "plan".into(), None)
                    .await;

                if !approved {
                    let _ = state_clone.events.send(ServerEvent::TokenDelta {
                        text: "Plan denied by user. No subtasks executed.\n".into(),
                    });
                    let _ = state_clone.events.send(ServerEvent::AssistantDone {
                        content: "Plan denied by user. No subtasks executed.".into(),
                    });
                } else if state_clone.mock_mode {
                    for t in &plan.subtasks {
                        let _ = state_clone.events.send(ServerEvent::SubTaskUpdate {
                            id: t.id.clone(),
                            title: t.title.clone(),
                            status: "queued".into(),
                            detail: format!("files: {}", t.target_files.join(", ")),
                        });
                    }
                    let lower = task.to_lowercase();
                    for t in &plan.subtasks {
                        if cancel.load(Ordering::SeqCst) {
                            let _ = state_clone.events.send(ServerEvent::SubTaskUpdate {
                                id: t.id.clone(),
                                title: t.title.clone(),
                                status: "failed".into(),
                                detail: "Stopped by user".into(),
                            });
                            break;
                        }
                        let _ = state_clone.events.send(ServerEvent::SubTaskUpdate {
                            id: t.id.clone(),
                            title: t.title.clone(),
                            status: "running".into(),
                            detail: t.instructions.clone(),
                        });
                        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
                        let (status, detail) = if lower.contains("conflict") && t.id == "t2" {
                            ("conflict", "Simulated merge conflict".to_string())
                        } else if lower.contains("fail") && t.id == "t2" {
                            ("failed", "Simulated verification failure".to_string())
                        } else {
                            ("passed", "Mock completed".to_string())
                        };
                        let _ = state_clone.events.send(ServerEvent::SubTaskUpdate {
                            id: t.id.clone(),
                            title: t.title.clone(),
                            status: status.into(),
                            detail,
                        });
                        if status == "conflict" || status == "failed" {
                            break;
                        }
                    }
                    let _ = state_clone.events.send(ServerEvent::AssistantDone {
                        content: format!("Mock plan `{}` finished.", plan.summary),
                    });
                } else {
                    // REAL execution path — identical to CLI `orchestrate`!
                    let ocfg = crate::orchestrator::OrchestratorConfig {
                        max_parallel: 1,
                        mode,
                        full_test_cmd: None,
                    };
                    let exec = crate::orchestrator::make_real_subagent_fn(
                        state_clone.cfg.clone(),
                        active_root.clone(),
                        model.clone(),
                        None,
                    );
                    let st_ap = Arc::clone(&state_clone);
                    let approve: crate::orchestrator::runner::ApprovalFn =
                        Arc::new(move |kind, reason| {
                            let st = Arc::clone(&st_ap);
                            Box::pin(async move {
                                st.request_approval(reason, format!("{:?}", kind), None).await
                            })
                        });
                    let tx_ev = state_clone.events.clone();
                    let on_event: crate::orchestrator::SubTaskEventFn =
                        Arc::new(move |id, title, status, detail| {
                            let _ = tx_ev.send(ServerEvent::SubTaskUpdate {
                                id,
                                title,
                                status,
                                detail,
                            });
                        });
                    match crate::orchestrator::run_orchestrated_with_events(
                        &active_root,
                        &plan,
                        &ocfg,
                        exec,
                        approve,
                        Some(on_event),
                    )
                    .await
                    {
                        Ok(res) => {
                            let msg = match res.stopped_reason {
                                Some(r) => format!("Orchestration stopped: {}", r),
                                None if res.merged_to_user_branch => {
                                    format!("Plan `{}` merged to `{}`.", plan.summary, res.user_branch)
                                }
                                None => format!("Plan `{}` finished.", plan.summary),
                            };
                            let _ = state_clone.events.send(ServerEvent::AssistantDone { content: msg });
                        }
                        Err(e) => {
                            let _ = state_clone.events.send(ServerEvent::Error {
                                message: e.to_string(),
                            });
                        }
                    }
                }
            }
        }

        let _ = state_clone.events.send(ServerEvent::Status {
            mode: format!("{:?}", mode).to_lowercase(),
            running: false,
            model: if state_clone.mock_mode {
                "mock/planner".into()
            } else {
                "router/free".into()
            },
            message: None,
        });
        state_clone.running.store(false, Ordering::SeqCst);
        *state_clone.current_cancel.lock().await = None;
    });

    Json(json!({ "ok": true, "started": true })).into_response()
}

async fn api_history(State(state): State<Arc<AppState>>) -> Response {
    let hist = state.history.lock().await;
    Json(json!({ "history": *hist })).into_response()
}

async fn api_clear_history(State(state): State<Arc<AppState>>) -> Response {
    state.clear_history().await;
    Json(json!({ "ok": true })).into_response()
}

fn sessions_file(root: &Path) -> PathBuf {
    state_dir(root).join("ui-sessions.json")
}

fn read_sessions_from_disk(root: &Path) -> Vec<Value> {
    std::fs::read_to_string(sessions_file(root))
        .ok()
        .and_then(|s| serde_json::from_str::<Vec<Value>>(&s).ok())
        .unwrap_or_default()
}

fn write_sessions_to_disk(root: &Path, list: &[Value]) {
    let _ = ensure_state_dir(root);
    let capped: Vec<&Value> = list.iter().take(30).collect();
    if let Ok(s) = serde_json::to_string_pretty(&capped) {
        let _ = std::fs::write(sessions_file(root), s);
    }
}

async fn api_list_sessions(State(state): State<Arc<AppState>>) -> Response {
    let root = state.current_root();
    Json(json!({ "sessions": read_sessions_from_disk(&root) })).into_response()
}

async fn api_save_session(
    State(state): State<Arc<AppState>>,
    Json(body): Json<SaveSessionRequest>,
) -> Response {
    let root = state.current_root();
    let id = body
        .id
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| Uuid::new_v4().simple().to_string()[..10].to_string());
    let title: String = body
        .title
        .unwrap_or_else(|| "Untitled chat".into())
        .chars()
        .take(80)
        .collect();
    let turns: Vec<Value> = if body.turns.len() > 60 {
        body.turns[body.turns.len() - 60..].to_vec()
    } else {
        body.turns
    };

    let mut list: Vec<Value> = read_sessions_from_disk(&root)
        .into_iter()
        .filter(|s| s.get("id").and_then(|v| v.as_str()) != Some(&id))
        .collect();
    list.insert(
        0,
        json!({
            "id": id,
            "title": title,
            "updatedAt": chrono::Utc::now().to_rfc3339(),
            "turns": turns
        }),
    );
    write_sessions_to_disk(&root, &list);
    Json(json!({ "ok": true, "id": id, "sessions": list.iter().take(30).cloned().collect::<Vec<_>>() }))
        .into_response()
}

async fn api_delete_session(
    State(state): State<Arc<AppState>>,
    Query(q): Query<SessionIdQuery>,
) -> Response {
    let root = state.current_root();
    let list: Vec<Value> = read_sessions_from_disk(&root)
        .into_iter()
        .filter(|s| s.get("id").and_then(|v| v.as_str()) != Some(q.id.as_str()))
        .collect();
    write_sessions_to_disk(&root, &list);
    Json(json!({ "ok": true, "sessions": list })).into_response()
}

fn is_project_dir(path: &Path) -> bool {
    ["pubspec.yaml", "package.json", "Cargo.toml", ".git"]
        .iter()
        .any(|marker| path.join(marker).exists())
}

fn discover_projects(allowed_roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for base in allowed_roots {
        if !base.exists() {
            continue;
        }
        if is_project_dir(base) {
            if let Ok(c) = base.canonicalize() {
                found.push(c);
            }
        }
        if let Ok(entries) = std::fs::read_dir(base) {
            for e in entries.filter_map(|x| x.ok()) {
                let p = e.path();
                if !p.is_dir() {
                    continue;
                }
                let name = e.file_name().to_string_lossy().to_string();
                if matches!(name.as_str(), ".git" | "target" | "node_modules" | ".dart_tool" | "build" | ".master-agent") {
                    continue;
                }
                if is_project_dir(&p) {
                    if let Ok(c) = p.canonicalize() {
                        found.push(c);
                    }
                } else if let Ok(sub_entries) = std::fs::read_dir(&p) {
                    for se in sub_entries.filter_map(|x| x.ok()) {
                        let sp = se.path();
                        if sp.is_dir() && is_project_dir(&sp) {
                            if let Ok(c) = sp.canonicalize() {
                                found.push(c);
                            }
                        }
                    }
                }
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

async fn api_list_projects(State(state): State<Arc<AppState>>) -> Response {
    let current = state.current_root();
    let projects: Vec<Value> = discover_projects(&state.allowed_roots)
        .into_iter()
        .map(|p| {
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| p.display().to_string());
            json!({
                "name": name,
                "path": p,
                "active": p == current
            })
        })
        .collect();
    Json(json!({ "current": current, "projects": projects })).into_response()
}

async fn api_select_project(
    State(state): State<Arc<AppState>>,
    Json(body): Json<SelectProjectRequest>,
) -> Response {
    if state.running.load(Ordering::SeqCst) {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": "Cannot switch project while a turn is running. Click Stop first." })),
        )
            .into_response();
    }
    let candidate = match PathBuf::from(body.path.trim()).canonicalize() {
        Ok(p) if p.is_dir() => p,
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "Project path does not exist or is not a directory." })),
            )
                .into_response();
        }
    };
    let allowed = state.allowed_roots.iter().any(|r| {
        r.canonicalize()
            .map(|cr| candidate.starts_with(cr))
            .unwrap_or(false)
    });
    if !allowed {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "Project path is outside allowed project roots." })),
        )
            .into_response();
    }

    *state.project_root.write().unwrap() = candidate.clone();
    let new_idx = SymbolIndex::open(&candidate).ok().map(|mut idx| {
        let _ = idx.sync();
        Arc::new(std::sync::Mutex::new(idx))
    });
    *state.symbol_index.write().unwrap() = new_idx;
    let new_history = AppState::load_history_from_disk(&candidate);
    *state.history.lock().await = new_history;

    let _ = state.events.send(ServerEvent::Status {
        mode: format!("{:?}", *state.mode.lock().await).to_lowercase(),
        running: false,
        model: if state.mock_mode {
            "mock/local-demo".into()
        } else {
            "router/free".into()
        },
        message: Some(format!("Switched project to {}", candidate.display())),
    });

    Json(json!({ "ok": true, "project_root": candidate })).into_response()
}

fn build_tree_entries(dir: &Path, canon_root: &Path, depth: usize) -> Vec<Value> {
    if depth > 4 {
        return Vec::new();
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut items: Vec<(bool, String, PathBuf)> = rd
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            if matches!(
                name.as_str(),
                ".git" | "target" | "node_modules" | ".dart_tool" | "build" | ".master-agent" | ".gradle"
            ) {
                return None;
            }
            let p = e.path();
            let is_dir = p.is_dir();
            Some((!is_dir, name, p))
        })
        .collect();
    items.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase())));

    items
        .into_iter()
        .take(200)
        .map(|(is_file, name, p)| {
            let rel = p
                .strip_prefix(canon_root)
                .unwrap_or(&p)
                .to_string_lossy()
                .to_string();
            if is_file {
                json!({ "name": name, "path": rel, "kind": "file" })
            } else {
                let children = build_tree_entries(&p, canon_root, depth + 1);
                json!({ "name": name, "path": rel, "kind": "dir", "children": children })
            }
        })
        .collect()
}

async fn api_tree(State(state): State<Arc<AppState>>) -> Response {
    let root = state.current_root();
    let canon = root.canonicalize().unwrap_or(root);
    let tree = build_tree_entries(&canon, &canon, 0);
    Json(json!({ "root": canon, "tree": tree })).into_response()
}

async fn api_read_file_view(
    State(state): State<Arc<AppState>>,
    Query(q): Query<PathQuery>,
) -> Response {
    let root = state.current_root();
    let path = q.path.trim();
    if path.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "missing path parameter" })),
        )
            .into_response();
    }
    let resolved = match crate::security::policy::resolve_confined_path(&root, path) {
        Ok(p) => p,
        Err(e) => {
            return (StatusCode::FORBIDDEN, Json(json!({ "error": e.to_string() }))).into_response();
        }
    };
    let meta = match std::fs::metadata(&resolved) {
        Ok(m) if m.is_file() => m,
        _ => {
            return (StatusCode::NOT_FOUND, Json(json!({ "error": "file not found" }))).into_response();
        }
    };
    if meta.len() > 512 * 1024 {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({ "error": "file too large for viewer (>512 KB)" })),
        )
            .into_response();
    }
    match std::fs::read_to_string(&resolved) {
        Ok(content) => Json(json!({ "path": path, "content": content })).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("cannot read text file: {}", e) })),
        )
            .into_response(),
    }
}

async fn api_save_file(
    State(state): State<Arc<AppState>>,
    Json(body): Json<SaveFileRequest>,
) -> Response {
    let root = state.current_root();
    let path = body.path.trim();
    if path.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "missing path" })),
        )
            .into_response();
    }
    if crate::security::policy::resolve_confined_path(&root, path).is_err() {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "path outside project root" })),
        )
            .into_response();
    }
    match fs_tools::write_file(&root, path, &body.content) {
        Ok(snap_id) => {
            if let Some(arc) = state.current_symbol_index() {
                if let Ok(mut idx) = arc.lock() {
                    let _ = idx.update_file(&root.join(path));
                }
            }
            Json(json!({ "ok": true, "path": path, "snapshot_id": snap_id })).into_response()
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_fs_create(
    State(state): State<Arc<AppState>>,
    Json(body): Json<CreateFsRequest>,
) -> Response {
    let root = state.current_root();
    let path = body.path.trim();
    if path.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "missing path" })),
        )
            .into_response();
    }
    let resolved = match crate::security::policy::resolve_confined_path(&root, path) {
        Ok(p) => p,
        Err(e) => {
            return (StatusCode::FORBIDDEN, Json(json!({ "error": e.to_string() }))).into_response();
        }
    };
    if resolved.exists() {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": "path already exists" })),
        )
            .into_response();
    }
    if body.kind == "dir" {
        match std::fs::create_dir_all(&resolved) {
            Ok(_) => Json(json!({ "ok": true, "path": path, "kind": "dir" })).into_response(),
            Err(e) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": e.to_string() })),
            )
                .into_response(),
        }
    } else {
        match fs_tools::write_file(&root, path, "") {
            Ok(snap_id) => Json(json!({ "ok": true, "path": path, "kind": "file", "snapshot_id": snap_id })).into_response(),
            Err(e) => (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": e.to_string() })),
            )
                .into_response(),
        }
    }
}

async fn api_search_symbols_and_text(
    State(state): State<Arc<AppState>>,
    Query(q): Query<SearchQuery>,
) -> Response {
    let root = state.current_root();
    let query = q.q.trim();
    if query.is_empty() {
        return Json(json!({ "symbols": [], "files": [] })).into_response();
    }
    let symbols = state
        .current_symbol_index()
        .and_then(|arc| {
            let idx = arc.lock().ok()?;
            idx.search(query, None, None, 25).ok()
        })
        .unwrap_or_default();
    let text_hits = search_tools::search_text(&root, &regex::escape(query), ".", 30)
        .unwrap_or_default();
    Json(json!({ "query": query, "symbols": symbols, "text": text_hits })).into_response()
}

async fn api_git_status(State(state): State<Arc<AppState>>) -> Response {
    let root = state.current_root();
    let out = std::process::Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(&root)
        .output();
    match out {
        Ok(o) if o.status.success() => {
            let files: Vec<Value> = String::from_utf8_lossy(&o.stdout)
                .lines()
                .filter(|l| l.len() >= 4)
                .map(|l| {
                    let status = l[..2].trim().to_string();
                    let path = l[3..].trim().to_string();
                    json!({ "status": status, "path": path })
                })
                .collect();
            let branch = crate::orchestrator::worktree::current_branch(&root).unwrap_or_default();
            Json(json!({ "branch": branch, "files": files })).into_response()
        }
        _ => Json(json!({ "branch": "", "files": [] })).into_response(),
    }
}

async fn api_git_diff(
    State(state): State<Arc<AppState>>,
    Query(q): Query<PathQuery>,
) -> Response {
    let root = state.current_root();
    let mut cmd = std::process::Command::new("git");
    cmd.arg("diff");
    let path = q.path.trim();
    if !path.is_empty() {
        if crate::security::policy::resolve_confined_path(&root, path).is_err() {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "error": "path outside project root" })),
            )
                .into_response();
        }
        cmd.args(["--", path]);
    }
    match cmd.current_dir(&root).output() {
        Ok(o) => Json(json!({
            "path": path,
            "diff": String::from_utf8_lossy(&o.stdout).to_string()
        }))
        .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn handle_ws(state: Arc<AppState>, mut socket: WebSocket) {
    let mut rx = state.events.subscribe();
    while let Ok(evt) = rx.recv().await {
        match &evt {
            ServerEvent::AssistantDone { content } => {
                if !content.is_empty() {
                    state
                        .append_history(json!({
                            "id": Uuid::new_v4().to_string(),
                            "kind": "assistant",
                            "text": content
                        }))
                        .await;
                }
            }
            ServerEvent::Diff { path, diff } => {
                state
                    .append_history(json!({
                        "id": Uuid::new_v4().to_string(),
                        "kind": "diff",
                        "title": path,
                        "text": diff
                    }))
                    .await;
            }
            ServerEvent::Error { message } => {
                state
                    .append_history(json!({
                        "id": Uuid::new_v4().to_string(),
                        "kind": "error",
                        "text": message
                    }))
                    .await;
            }
            _ => {}
        }
        if let Ok(payload) = serde_json::to_string(&evt) {
            if socket.send(Message::Text(payload.into())).await.is_err() {
                break;
            }
        }
    }
}

async fn run_live_turn(
    state: Arc<AppState>,
    prompt: String,
    mode: AgentMode,
    category: RouteCategory,
    override_model: Option<String>,
    cancel: Arc<AtomicBool>,
) {
    let started = Instant::now();
    let mut task_usage = TokenUsage::default();
    let mut compacted = 0usize;
    let mut last_provider = String::from("none");
    let mut last_model = String::from("none");
    let mut steps_used = 0usize;

    let root = state.current_root();
    let models = match discover_models(&root, &state.cfg, false).await {
        Ok((m, _)) => m,
        Err(e) => {
            let _ = state.events.send(ServerEvent::Error {
                message: e.to_string(),
            });
            return;
        }
    };
    let mut router = match ModelRouter::new(state.cfg.clone(), models) {
        Ok(r) => r.with_cooldown_file(state_dir(&root).join("cooldowns.json")),
        Err(e) => {
            let _ = state.events.send(ServerEvent::Error {
                message: e.to_string(),
            });
            return;
        }
    };

    let has_idx = state.current_symbol_index().is_some();
    let mut messages = vec![ChatMessage::system(system_prompt(&root, mode, has_idx))];
    // Include recent user/assistant turns from persistent history for real multi-turn chat!
    {
        let hist = state.history.lock().await;
        let recent_start = hist.len().saturating_sub(12);
        for item in &hist[recent_start..] {
            let role = item.get("kind").and_then(|v| v.as_str()).unwrap_or("");
            let text = item.get("text").and_then(|v| v.as_str()).unwrap_or("");
            if text.is_empty() {
                continue;
            }
            if role == "user" {
                messages.push(ChatMessage::user(text));
            } else if role == "assistant" {
                messages.push(ChatMessage {
                    role: "assistant".into(),
                    content: Some(text.to_string()),
                    tool_calls: None,
                    tool_call_id: None,
                    name: None,
                });
            }
        }
    }
    let last_is_same_user = messages
        .last()
        .map(|m| m.role == "user" && m.content.as_deref() == Some(prompt.as_str()))
        .unwrap_or(false);
    if !last_is_same_user {
        messages.push(ChatMessage::user(prompt));
    }
    let tools = tool_definitions(has_idx);

    for step in 1..=state.cfg.max_agent_steps {
        if cancel.load(Ordering::SeqCst) {
            let _ = state.events.send(ServerEvent::Status {
                mode: format!("{:?}", mode).to_lowercase(),
                running: false,
                model: last_model,
                message: Some("Turn stopped by user".into()),
            });
            return;
        }
        steps_used = step;
        compacted += if state.cfg.compaction_threshold_tokens > 0 {
            compact_history_at_threshold(
                &mut messages,
                state.cfg.compaction_threshold_tokens,
                state.cfg.keep_recent_messages,
            )
        } else {
            compact_history(
                &mut messages,
                state.cfg.max_task_tokens,
                state.cfg.compaction_trigger_ratio,
                state.cfg.keep_recent_messages,
            )
        };

        let tx = state.events.clone();
        let resp = match router
            .chat_stream(category, &messages, &tools, override_model.as_deref(), |delta| {
                let _ = tx.send(ServerEvent::TokenDelta {
                    text: delta.to_string(),
                });
            })
            .await
        {
            Ok(r) => r,
            Err(e) => {
                let _ = state.events.send(ServerEvent::Error {
                    message: e.to_string(),
                });
                let _ = state.events.send(ServerEvent::Status {
                    mode: format!("{:?}", mode).to_lowercase(),
                    running: false,
                    model: last_model,
                    message: Some(e.to_string()),
                });
                return;
            }
        };

        last_provider = resp.provider_id.clone();
        last_model = resp.model_id.clone();
        task_usage.add(&resp.usage);

        if resp.tool_calls.is_empty() {
            let _ = state.events.send(ServerEvent::Usage {
                provider: last_provider,
                model: last_model.clone(),
                steps: steps_used,
                elapsed_secs: started.elapsed().as_secs_f64(),
                prompt_tokens: task_usage.prompt_tokens,
                completion_tokens: task_usage.completion_tokens,
                total_tokens: task_usage.total_tokens,
                estimated: task_usage.estimated,
                compacted,
            });
            let _ = state.events.send(ServerEvent::AssistantDone {
                content: resp.content,
            });
            let _ = state.events.send(ServerEvent::Status {
                mode: format!("{:?}", mode).to_lowercase(),
                running: false,
                model: last_model,
                message: None,
            });
            return;
        }

        messages.push(ChatMessage {
            role: "assistant".into(),
            content: if resp.content.is_empty() {
                None
            } else {
                Some(resp.content)
            },
            tool_calls: Some(resp.tool_calls.clone()),
            tool_call_id: None,
            name: None,
        });

        for tc in resp.tool_calls {
            if cancel.load(Ordering::SeqCst) {
                break;
            }
            let _ = state.events.send(ServerEvent::ToolStart {
                name: tc.function.name.clone(),
                summary: tc.function.arguments.chars().take(120).collect(),
            });
            let out = exec_dashboard_tool(&state, mode, &tc.function.name, &tc.function.arguments).await;
            let trimmed = trim_tool_output(&out, state.cfg.max_tool_output_chars);
            let _ = state.events.send(ServerEvent::ToolEnd {
                name: tc.function.name.clone(),
                output: trimmed.chars().take(1200).collect(),
            });
            messages.push(ChatMessage::tool_result(&tc.id, &tc.function.name, trimmed));
        }

        if state.cfg.max_task_tokens > 0 && task_usage.total_tokens >= state.cfg.max_task_tokens {
            let _ = state.events.send(ServerEvent::Error {
                message: format!(
                    "Token budget reached ({}/{})",
                    task_usage.total_tokens, state.cfg.max_task_tokens
                ),
            });
            break;
        }
    }

    let _ = state.events.send(ServerEvent::Usage {
        provider: last_provider,
        model: last_model.clone(),
        steps: steps_used,
        elapsed_secs: started.elapsed().as_secs_f64(),
        prompt_tokens: task_usage.prompt_tokens,
        completion_tokens: task_usage.completion_tokens,
        total_tokens: task_usage.total_tokens,
        estimated: task_usage.estimated,
        compacted,
    });
    let _ = state.events.send(ServerEvent::Status {
        mode: format!("{:?}", mode).to_lowercase(),
        running: false,
        model: last_model,
        message: None,
    });
}

async fn exec_dashboard_tool(
    state: &Arc<AppState>,
    mode: AgentMode,
    name: &str,
    raw_args: &str,
) -> String {
    let root = state.current_root();
    let Ok(args) = serde_json::from_str::<Value>(raw_args) else {
        return "error: invalid JSON arguments".into();
    };
    match name {
        "find_symbols" => {
            let Some(q) = args.get("query").and_then(|v| v.as_str()) else {
                return "error: missing query".into();
            };
            let kind = args.get("kind").and_then(|v| v.as_str());
            let lang = args.get("language").and_then(|v| v.as_str());
            let max = args.get("max_results").and_then(|v| v.as_u64()).unwrap_or(20) as usize;
            let Some(arc) = state.current_symbol_index() else {
                return "error: symbol index unavailable".into();
            };
            let Ok(idx) = arc.lock() else {
                return "error: lock poisoned".into();
            };
            match idx.search(q, kind, lang, max) {
                Ok(hits) if hits.is_empty() => format!("No symbols matching `{}`.", q),
                Ok(hits) => hits
                    .into_iter()
                    .map(|h| format!("{}:{}-{} {} {}", h.file_path, h.start_line, h.end_line, h.kind, h.name))
                    .collect::<Vec<_>>()
                    .join("\n"),
                Err(e) => format!("error: {}", e),
            }
        }
        "read_file" => {
            let Some(path) = args.get("path").and_then(|v| v.as_str()) else {
                return "error: missing path".into();
            };
            let s = args.get("start_line").and_then(|v| v.as_u64()).map(|n| n as usize);
            let e = args.get("end_line").and_then(|v| v.as_u64()).map(|n| n as usize);
            fs_tools::read_file(&root, path, s, e)
                .unwrap_or_else(|err| format!("error: {}", err))
        }
        "list_dir" => {
            let path = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
            fs_tools::list_dir(&root, path)
                .unwrap_or_else(|err| format!("error: {}", err))
        }
        "search_text" => {
            let Some(q) = args.get("query").and_then(|v| v.as_str()) else {
                return "error: missing query".into();
            };
            let path = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
            let max = args.get("max_results").and_then(|v| v.as_u64()).unwrap_or(40) as usize;
            search_tools::search_text(&root, q, path, max)
                .unwrap_or_else(|err| format!("error: {}", err))
        }
        "edit_file" => {
            let (Some(path), Some(target), Some(replacement)) = (
                args.get("path").and_then(|v| v.as_str()),
                args.get("target").and_then(|v| v.as_str()),
                args.get("replacement").and_then(|v| v.as_str()),
            ) else {
                return "error: missing path/target/replacement".into();
            };
            let diff_opt = fs_tools::preview_edit_diff(&root, path, target, replacement).ok();
            if let Some(ref d) = diff_opt {
                let _ = state.events.send(ServerEvent::Diff {
                    path: path.into(),
                    diff: d.clone(),
                });
            }
            match evaluate_file_edit(mode, &root, path) {
                Decision::Deny { reason } => format!("DENIED: {}", reason),
                Decision::Ask { reason, category } => {
                    if !state
                        .request_approval(reason, format!("{:?}", category), diff_opt)
                        .await
                    {
                        return "USER_DECLINED: Edit rejected.".into();
                    }
                    match fs_tools::edit_file(&root, path, target, replacement) {
                        Ok((snap, diff)) => format!("OK (snapshot {}):\n{}", &snap[..8], diff),
                        Err(e) => format!("error: {}", e),
                    }
                }
                Decision::Allow => match fs_tools::edit_file(&root, path, target, replacement) {
                    Ok((snap, diff)) => format!("OK (snapshot {}):\n{}", &snap[..8], diff),
                    Err(e) => format!("error: {}", e),
                },
            }
        }
        "write_file" => {
            let (Some(path), Some(content)) = (
                args.get("path").and_then(|v| v.as_str()),
                args.get("content").and_then(|v| v.as_str()),
            ) else {
                return "error: missing path/content".into();
            };
            match evaluate_file_edit(mode, &root, path) {
                Decision::Deny { reason } => format!("DENIED: {}", reason),
                Decision::Ask { reason, category } => {
                    if !state
                        .request_approval(reason, format!("{:?}", category), None)
                        .await
                    {
                        return "USER_DECLINED: Write rejected.".into();
                    }
                    match fs_tools::write_file(&root, path, content) {
                        Ok(snap) => format!("OK (wrote {}, snapshot {})", path, &snap[..8]),
                        Err(e) => format!("error: {}", e),
                    }
                }
                Decision::Allow => match fs_tools::write_file(&root, path, content) {
                    Ok(snap) => format!("OK (wrote {}, snapshot {})", path, &snap[..8]),
                    Err(e) => format!("error: {}", e),
                },
            }
        }
        "run_command" => {
            let Some(command) = args.get("command").and_then(|v| v.as_str()) else {
                return "error: missing command".into();
            };
            let timeout = args.get("timeout_seconds").and_then(|v| v.as_u64()).unwrap_or(60);
            match evaluate_shell_command(mode, command, &root, &root) {
                Decision::Deny { reason } => format!("DENIED: {}", reason),
                Decision::Ask { reason, category } => {
                    if !state
                        .request_approval(reason, format!("{:?}", category), None)
                        .await
                    {
                        return "USER_DECLINED: Command rejected.".into();
                    }
                    shell_tools::run_command(&root, command, timeout)
                        .await
                        .unwrap_or_else(|e| format!("error: {}", e))
                }
                Decision::Allow => shell_tools::run_command(&root, command, timeout)
                    .await
                    .unwrap_or_else(|e| format!("error: {}", e)),
            }
        }
        other => format!("error: unknown tool `{}`", other),
    }
}

async fn security_middleware(
    State(state): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Response {
    let query_token = req.uri().query().and_then(|q| {
        q.split('&')
            .filter_map(|pair| pair.split_once('='))
            .find(|(k, _)| *k == "token")
            .map(|(_, v)| v.to_string())
    });
    let is_ws = req.uri().path() == "/ws";
    if let Err(resp) = guard(&state, req.headers(), query_token.as_deref(), is_ws) {
        return resp;
    }
    next.run(req).await
}

pub fn build_app(state: Arc<AppState>, dashboard_dist: Option<&Path>) -> Router {
    let api = Router::new()
        .route("/api/status", get(api_status))
        .route("/api/mode", post(api_set_mode))
        .route("/api/chat", post(api_chat))
        .route("/api/stop", post(api_stop))
        .route("/api/approve", post(api_approve))
        .route("/api/snapshots", get(api_snapshots))
        .route("/api/rollback", post(api_rollback))
        .route("/api/history", get(api_history))
        .route("/api/clear", post(api_clear_history))
        .route("/api/sessions", get(api_list_sessions).post(api_save_session).delete(api_delete_session))
        .route("/api/projects", get(api_list_projects))
        .route("/api/project", post(api_select_project))
        .route("/api/tree", get(api_tree))
        .route("/api/file", get(api_read_file_view).post(api_save_file))
        .route("/api/fs/create", post(api_fs_create))
        .route("/api/search", get(api_search_symbols_and_text))
        .route("/api/git/status", get(api_git_status))
        .route("/api/git/diff", get(api_git_diff))
        .route("/api/orchestrate", post(api_orchestrate))
        .route("/ws", get(ws_handler))
        .route_layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            security_middleware,
        ))
        .with_state(state);

    if let Some(dist) = dashboard_dist {
        if dist.join("index.html").exists() {
            let index = dist.join("index.html");
            return api.fallback_service(ServeDir::new(dist).not_found_service(ServeFile::new(index)));
        }
    }

    api.fallback(|| async {
        Html("<h1>master-agent v1</h1><p>Dashboard not built yet. Run <code>cd dashboard && npm install && npm run build</code>.</p>")
    })
}

pub async fn serve(
    project_root: PathBuf,
    cfg: AppConfig,
    port: u16,
    token: Option<String>,
    mock_mode: bool,
    symbol_index: Option<Arc<std::sync::Mutex<SymbolIndex>>>,
    dashboard_dist: Option<PathBuf>,
) -> Result<()> {
    let auth_token = token.unwrap_or_else(|| format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple()));
    let (events, _) = broadcast::channel(256);
    let mut allowed_roots = vec![project_root.clone()];
    if let Some(parent) = project_root.parent() {
        allowed_roots.push(parent.to_path_buf());
    }
    if let Some(studio) = dirs::home_dir().map(|h| h.join("StudioProjects")) {
        if studio.exists() {
            allowed_roots.push(studio);
        }
    }
    let initial_history = AppState::load_history_from_disk(&project_root);
    let state = Arc::new(AppState {
        project_root: std::sync::RwLock::new(project_root),
        allowed_roots,
        cfg,
        port,
        auth_token: auth_token.clone(),
        mock_mode,
        mode: Mutex::new(AgentMode::Ask),
        running: AtomicBool::new(false),
        current_cancel: Mutex::new(None),
        pending_approvals: Mutex::new(HashMap::new()),
        symbol_index: std::sync::RwLock::new(symbol_index),
        events,
        history: Mutex::new(initial_history),
    });

    let app = build_app(state, dashboard_dist.as_deref());
    // STRICT: bind to localhost (127.0.0.1) ONLY.
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = tokio::net::TcpListener::bind(addr).await?;
    println!("master-agent v1 dashboard listening on http://127.0.0.1:{}/?token={}", port, auth_token);
    println!("Security: bound to 127.0.0.1 only | auth token required | Host & Origin enforced | mock_mode={}", mock_mode);
    axum::serve(listener, app).await?;
    Ok(())
}
