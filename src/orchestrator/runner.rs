use anyhow::{bail, Result};
use futures_util::future::BoxFuture;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::Semaphore;
use uuid::Uuid;

use crate::agent::agent_loop::{AgentConfig, AgentSession};
use crate::config::{state_dir, AppConfig};
use crate::orchestrator::plan::{build_waves, ExecutionPlan, SubTask};
use crate::orchestrator::worktree::{
    commit_worktree, create_worktree, current_branch, ensure_clean_repo,
    merge_branch_into_worktree, remove_worktree_if_merged, MergeOutcome,
};
use crate::providers::discovery::discover_models;
use crate::providers::router::ModelRouter;
use crate::providers::types::{DiscoveredModel, RouteCategory};
use crate::security::policy::{evaluate_shell_command, Decision};
use crate::security::AgentMode;
use crate::tools::shell as shell_tools;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubTaskStatus {
    Passed,
    Failed,
    Conflict,
    DeniedByPolicy,
    Preserved,
}

#[derive(Debug, Clone)]
pub struct SubTaskOutcome {
    pub id: String,
    pub status: SubTaskStatus,
    pub branch: String,
    pub worktree_path: PathBuf,
    pub merged_to_integration: bool,
    pub cleaned_up: bool,
    pub detail: String,
}

#[derive(Debug, Clone)]
pub struct OrchestratorConfig {
    /// Default is 1 (safe for free-tier RPM/daily limits).
    pub max_parallel: usize,
    pub mode: AgentMode,
    /// Full test suite command executed after EVERY merge into the integration branch.
    pub full_test_cmd: Option<String>,
}

impl Default for OrchestratorConfig {
    fn default() -> Self {
        Self {
            max_parallel: 1,
            mode: AgentMode::Ask,
            full_test_cmd: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalKind {
    Command,
    MergeToUserBranch,
}

#[derive(Debug, Clone)]
pub struct OrchestratorResult {
    pub run_id: String,
    pub user_branch: String,
    pub fallback_to_single: bool,
    pub integration_branch: Option<String>,
    pub integration_worktree: Option<PathBuf>,
    pub task_outcomes: Vec<SubTaskOutcome>,
    pub merged_to_user_branch: bool,
    pub stopped_reason: Option<String>,
}

impl OrchestratorResult {
    pub fn preserved_worktrees(&self) -> Vec<&SubTaskOutcome> {
        self.task_outcomes.iter().filter(|o| !o.cleaned_up).collect()
    }
}

pub type SubAgentFn =
    Arc<dyn Fn(SubTask, PathBuf, AgentMode) -> BoxFuture<'static, Result<String>> + Send + Sync>;

pub type ApprovalFn =
    Arc<dyn Fn(ApprovalKind, String) -> BoxFuture<'static, bool> + Send + Sync>;

pub type SubTaskEventFn = Arc<dyn Fn(String, String, String, String) + Send + Sync>;

/// Shared real sub-agent factory used by BOTH the CLI `orchestrate` command and the
/// dashboard `POST /api/orchestrate` endpoint (non-mock mode).
/// Each subtask executes a real `AgentSession::run_turn` rooted strictly inside its isolated worktree.
pub fn make_real_subagent_fn(
    cfg: AppConfig,
    project_root: PathBuf,
    override_model: Option<String>,
    preloaded_models: Option<Vec<DiscoveredModel>>,
) -> SubAgentFn {
    Arc::new(move |task, wt_path, sub_mode| {
        let cfg_inner = cfg.clone();
        let root_inner = project_root.clone();
        let model_inner = override_model.clone();
        let models_opt = preloaded_models.clone();
        Box::pin(async move {
            let models = match models_opt {
                Some(m) => m,
                None => discover_models(&root_inner, &cfg_inner, false).await?.0,
            };
            let mut router = ModelRouter::new(cfg_inner.clone(), models)?
                .with_cooldown_file(state_dir(&root_inner).join("cooldowns.json"));
            let agent_cfg = AgentConfig {
                mode: sub_mode,
                category: RouteCategory::Code,
                override_model: model_inner,
                max_steps: cfg_inner.max_agent_steps,
                max_task_tokens: cfg_inner.max_task_tokens,
                compaction_threshold_tokens: cfg_inner.compaction_threshold_tokens,
                max_tool_output_chars: cfg_inner.max_tool_output_chars,
                compaction_trigger_ratio: cfg_inner.compaction_trigger_ratio,
                keep_recent_messages: cfg_inner.keep_recent_messages,
            };
            let mut session = AgentSession::new(&wt_path, agent_cfg, None);
            let sub_prompt = format!(
                "Subtask `{}`: {}\nTarget files: {}\nInstructions:\n{}\nMake only the changes required for this subtask inside the worktree.",
                task.id,
                task.title,
                task.target_files.join(", "),
                task.instructions
            );
            session.run_turn(&mut router, &sub_prompt).await?;
            Ok(format!("Subtask `{}` completed in {}", task.id, wt_path.display()))
        })
    })
}

async fn run_policy_checked_cmd(
    mode: AgentMode,
    cmd: &str,
    wt_path: &Path,
    approve: &ApprovalFn,
) -> Result<(bool, String)> {
    match evaluate_shell_command(mode, cmd, wt_path, wt_path) {
        Decision::Deny { reason } => Ok((false, format!("DENIED: {}", reason))),
        Decision::Ask { reason, .. } => {
            if !approve(ApprovalKind::Command, reason.clone()).await {
                return Ok((false, format!("USER_DECLINED: {}", reason)));
            }
            let out = shell_tools::run_command(wt_path, cmd, 120).await?;
            let ok = out.starts_with("exit_code: 0");
            Ok((ok, out))
        }
        Decision::Allow => {
            let out = shell_tools::run_command(wt_path, cmd, 120).await?;
            let ok = out.starts_with("exit_code: 0");
            Ok((ok, out))
        }
    }
}

/// Runs an orchestrated multi-agent plan across isolated Git worktrees while enforcing:
/// 1. Clean repo required (never stashes, resets, or discards user changes).
/// 2. Small plans (<= 1 subtask) fall back to single-agent execution.
/// 3. Untrusted planner `verification_cmd` and full test commands pass the same safety policy.
/// 4. Disjoint wave concurrency bounded by `Semaphore::new(max_parallel)` (default 1).
/// 5. Full test suite runs after every merge into `_integration`; stops immediately on failure.
/// 6. Never deletes unmerged, conflicted, or failed worktrees/branches without asking.
/// 7. Always asks the user before merging into the user's branch — even in `Auto` mode.
pub async fn run_orchestrated(
    repo_root: &Path,
    plan: &ExecutionPlan,
    cfg: &OrchestratorConfig,
    exec_subagent: SubAgentFn,
    approve: ApprovalFn,
) -> Result<OrchestratorResult> {
    run_orchestrated_with_events(repo_root, plan, cfg, exec_subagent, approve, None).await
}

pub async fn run_orchestrated_with_events(
    repo_root: &Path,
    plan: &ExecutionPlan,
    cfg: &OrchestratorConfig,
    exec_subagent: SubAgentFn,
    approve: ApprovalFn,
    on_event: Option<SubTaskEventFn>,
) -> Result<OrchestratorResult> {
    // Rule 1: refuse dirty working tree (never stash, reset, or discard).
    ensure_clean_repo(repo_root)?;
    let user_branch = current_branch(repo_root)?;
    let run_id = Uuid::new_v4().simple().to_string()[..8].to_string();

    // Rule 6: small task falls back to single agent.
    if plan.subtasks.len() <= 1 {
        return Ok(OrchestratorResult {
            run_id,
            user_branch,
            fallback_to_single: true,
            integration_branch: None,
            integration_worktree: None,
            task_outcomes: Vec::new(),
            merged_to_user_branch: false,
            stopped_reason: None,
        });
    }

    let waves = build_waves(plan)?;
    let (int_wt, int_branch) = create_worktree(repo_root, &run_id, "_integration", "HEAD")?;
    let sem = Arc::new(Semaphore::new(cfg.max_parallel.max(1)));
    let mut outcomes: Vec<SubTaskOutcome> = Vec::new();
    let mut stopped_reason: Option<String> = None;

    if let Some(ref emit) = on_event {
        for t in &plan.subtasks {
            emit(
                t.id.clone(),
                t.title.clone(),
                "queued".into(),
                format!("files: {}", t.target_files.join(", ")),
            );
        }
    }

    for wave in waves {
        let mut handles = Vec::new();
        for task in wave {
            let (wt_path, branch) = create_worktree(repo_root, &run_id, &task.id, &int_branch)?;
            let sem_c = Arc::clone(&sem);
            let exec_c = Arc::clone(&exec_subagent);
            let approve_c = Arc::clone(&approve);
            let event_c = on_event.clone();
            let mode = cfg.mode;
            handles.push(tokio::spawn(async move {
                let _permit = sem_c.acquire_owned().await.expect("semaphore open");
                if let Some(ref emit) = event_c {
                    emit(
                        task.id.clone(),
                        task.title.clone(),
                        "running".into(),
                        task.instructions.clone(),
                    );
                }
                let agent_res = exec_c(task.clone(), wt_path.clone(), mode).await;
                let mut outcome = SubTaskOutcome {
                    id: task.id.clone(),
                    status: SubTaskStatus::Passed,
                    branch: branch.clone(),
                    worktree_path: wt_path.clone(),
                    merged_to_integration: false,
                    cleaned_up: false,
                    detail: String::new(),
                };

                match agent_res {
                    Err(e) => {
                        outcome.status = SubTaskStatus::Failed;
                        outcome.detail = format!("sub-agent error: {}", e);
                        return outcome;
                    }
                    Ok(msg) => outcome.detail = msg,
                }

                // Rule 2: planner's verification_cmd is untrusted — must pass safety policy.
                if let Some(ref vcmd) = task.verification_cmd {
                    match run_policy_checked_cmd(mode, vcmd, &wt_path, &approve_c).await {
                        Ok((true, _)) => {}
                        Ok((false, why)) => {
                            outcome.status = if why.starts_with("DENIED") || why.starts_with("USER_DECLINED") {
                                SubTaskStatus::DeniedByPolicy
                            } else {
                                SubTaskStatus::Failed
                            };
                            outcome.detail = why;
                            return outcome;
                        }
                        Err(e) => {
                            outcome.status = SubTaskStatus::Failed;
                            outcome.detail = e.to_string();
                            return outcome;
                        }
                    }
                }

                if let Err(e) = commit_worktree(&wt_path, &format!("ma({}): {}", task.id, task.title)) {
                    outcome.status = SubTaskStatus::Failed;
                    outcome.detail = format!("commit failed: {}", e);
                }
                outcome
            }));
        }

        let mut wave_results = Vec::new();
        for h in handles {
            wave_results.push(h.await?);
        }

        for mut out in wave_results {
            if out.status != SubTaskStatus::Passed {
                if let Some(ref emit) = on_event {
                    let st = if out.status == SubTaskStatus::Conflict {
                        "conflict"
                    } else {
                        "failed"
                    };
                    emit(out.id.clone(), out.id.clone(), st.into(), out.detail.clone());
                }
                stopped_reason = Some(format!("Subtask `{}` failed ({:?}): {}", out.id, out.status, out.detail));
                outcomes.push(out);
                break;
            }

            // Merge sequentially into the isolated integration worktree.
            match merge_branch_into_worktree(&int_wt, &out.branch, &format!("merge subtask {}", out.id))? {
                MergeOutcome::Conflict { files } => {
                    out.status = SubTaskStatus::Conflict;
                    out.detail = format!("Merge conflict on files: {:?}", files);
                    if let Some(ref emit) = on_event {
                        emit(out.id.clone(), out.id.clone(), "conflict".into(), out.detail.clone());
                    }
                    stopped_reason = Some(format!("Conflict merging `{}` into integration: {:?}", out.id, files));
                    outcomes.push(out);
                    break;
                }
                MergeOutcome::Merged => {
                    out.merged_to_integration = true;
                    // Rule 4: run full test suite after EACH merge into integration.
                    if let Some(ref test_cmd) = cfg.full_test_cmd {
                        let (ok, detail) =
                            run_policy_checked_cmd(cfg.mode, test_cmd, &int_wt, &approve).await?;
                        if !ok {
                            out.status = SubTaskStatus::Failed;
                            out.detail = format!("Full tests failed after merging `{}`: {}", out.id, detail);
                            if let Some(ref emit) = on_event {
                                emit(out.id.clone(), out.id.clone(), "failed".into(), out.detail.clone());
                            }
                            stopped_reason = Some(out.detail.clone());
                            // Keep task worktree & integration worktree intact (Rule 5).
                            outcomes.push(out);
                            break;
                        }
                    }
                    // Rule 5: only clean up cleanly merged & verified task worktrees.
                    out.cleaned_up = remove_worktree_if_merged(repo_root, &out.worktree_path, &out.branch, true)?;
                    if let Some(ref emit) = on_event {
                        emit(out.id.clone(), out.id.clone(), "passed".into(), out.detail.clone());
                    }
                    outcomes.push(out);
                }
            }
        }

        if stopped_reason.is_some() {
            break;
        }
    }

    if stopped_reason.is_some() {
        return Ok(OrchestratorResult {
            run_id,
            user_branch,
            fallback_to_single: false,
            integration_branch: Some(int_branch),
            integration_worktree: Some(int_wt),
            task_outcomes: outcomes,
            merged_to_user_branch: false,
            stopped_reason,
        });
    }

    // Rule 3: ALWAYS ask the user before merging into their branch — even in Auto mode!
    let approved = approve(
        ApprovalKind::MergeToUserBranch,
        format!(
            "Merge verified integration branch `{}` into your branch `{}`?",
            int_branch, user_branch
        ),
    )
    .await;

    if !approved {
        return Ok(OrchestratorResult {
            run_id,
            user_branch,
            fallback_to_single: false,
            integration_branch: Some(int_branch),
            integration_worktree: Some(int_wt),
            task_outcomes: outcomes,
            merged_to_user_branch: false,
            stopped_reason: Some("User declined merge into target branch; integration worktree preserved.".into()),
        });
    }

    match merge_branch_into_worktree(repo_root, &int_branch, &format!("merge master-agent run {}", run_id))? {
        MergeOutcome::Merged => {
            let _ = remove_worktree_if_merged(repo_root, &int_wt, &int_branch, true);
            Ok(OrchestratorResult {
                run_id,
                user_branch,
                fallback_to_single: false,
                integration_branch: None,
                integration_worktree: None,
                task_outcomes: outcomes,
                merged_to_user_branch: true,
                stopped_reason: None,
            })
        }
        MergeOutcome::Conflict { files } => bail!(
            "Conflict merging integration branch `{}` into `{}`: {:?}. Integration worktree preserved at {}",
            int_branch,
            user_branch,
            files,
            int_wt.display()
        ),
    }
}
