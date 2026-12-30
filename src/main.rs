use anyhow::Result;
use clap::Parser;
use std::io::{self, Write};
use std::sync::{Arc, Mutex};

use master_agent::agent::agent_loop::{AgentConfig, AgentSession};
use master_agent::cli::{AuthCommands, Cli, Commands};
use master_agent::config::{state_dir, AppConfig};
use master_agent::index::{start_watcher, SymbolIndex};
use master_agent::providers::discovery::discover_models;
use master_agent::providers::router::ModelRouter;
use master_agent::providers::types::RouteCategory;
use master_agent::secrets;
use master_agent::security::AgentMode;
use master_agent::storage::snapshots::SnapshotStore;

fn parse_category(s: &str) -> RouteCategory {
    match s.to_uppercase().as_str() {
        "FAST" => RouteCategory::Fast,
        "REASONING" => RouteCategory::Reasoning,
        "LARGE_CONTEXT" => RouteCategory::LargeContext,
        _ => RouteCategory::Code,
    }
}

fn format_orchestrator_summary(res: &master_agent::orchestrator::OrchestratorResult) -> String {
    if res.fallback_to_single {
        return "Plan has <= 1 subtask; falling back to single-agent mode.".into();
    }
    let mut out = format!(
        "Run {} | user_branch={} | merged_to_user_branch={}",
        res.run_id, res.user_branch, res.merged_to_user_branch
    );
    if let Some(ref reason) = res.stopped_reason {
        out.push_str(&format!("\nSTOPPED: {}", reason));
    }
    for o in &res.task_outcomes {
        out.push_str(&format!(
            "\n  - {} [{:?}] merged={} cleaned={} {}",
            o.id, o.status, o.merged_to_integration, o.cleaned_up, o.detail
        ));
    }
    if let Some(ref int_wt) = res.integration_worktree {
        out.push_str(&format!(
            "\nPreserved integration worktree: {}",
            int_wt.display()
        ));
    }
    out
}

fn open_and_sync_index(root: &std::path::Path) -> Result<Arc<Mutex<SymbolIndex>>> {
    let mut idx = SymbolIndex::open(root)?;
    let _ = idx.sync()?;
    Ok(Arc::new(Mutex::new(idx)))
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let cfg = AppConfig::load(cli.config.as_deref())?;
    let root = cli.root.canonicalize().unwrap_or(cli.root);

    match cli.command {
        Commands::Serve {
            port,
            token,
            mock,
            no_index,
            dashboard_dir,
        } => {
            let sym_idx = if no_index {
                None
            } else {
                open_and_sync_index(&root).ok()
            };
            let _watcher = sym_idx
                .as_ref()
                .and_then(|arc| start_watcher(&root, Arc::clone(arc)).ok());
            let dist = dashboard_dir.or_else(|| {
                let p = std::path::PathBuf::from("dashboard/dist");
                if p.exists() {
                    Some(p)
                } else {
                    None
                }
            });
            master_agent::server::serve(root, cfg, port, token, mock, sym_idx, dist).await?;
        }
        Commands::Orchestrate {
            task,
            plan_file,
            model,
            mock,
            mode,
            max_parallel,
            test_cmd,
        } => {
            let plan = if let Some(path) = plan_file {
                let raw = std::fs::read_to_string(&path)?;
                master_agent::orchestrator::parse_and_validate_plan(&raw)?
            } else if let Some(task_prompt) = task {
                let decision = if mock {
                    master_agent::orchestrator::mock_plan_for_task(&task_prompt)
                } else {
                    let (models, _) = discover_models(&root, &cfg, false).await?;
                    let mut router = ModelRouter::new(cfg.clone(), models)?
                        .with_cooldown_file(state_dir(&root).join("cooldowns.json"));
                    master_agent::orchestrator::plan_with_model(
                        &mut router,
                        &task_prompt,
                        "",
                        model.as_deref(),
                    )
                    .await
                };
                match decision {
                    master_agent::orchestrator::PlanDecision::FallbackToSingle { reason } => {
                        println!("Falling back to single agent: {}", reason);
                        let sym_idx = open_and_sync_index(&root).ok();
                        let (models, _) = discover_models(&root, &cfg, false).await?;
                        let mut router = ModelRouter::new(cfg.clone(), models)?
                            .with_cooldown_file(state_dir(&root).join("cooldowns.json"));
                        let agent_cfg = AgentConfig {
                            mode,
                            category: RouteCategory::Code,
                            override_model: model,
                            max_steps: cfg.max_agent_steps,
                            max_task_tokens: cfg.max_task_tokens,
                            compaction_threshold_tokens: cfg.compaction_threshold_tokens,
                            max_tool_output_chars: cfg.max_tool_output_chars,
                            compaction_trigger_ratio: cfg.compaction_trigger_ratio,
                            keep_recent_messages: cfg.keep_recent_messages,
                        };
                        let mut session = AgentSession::new(&root, agent_cfg, sym_idx);
                        session.run_turn(&mut router, &task_prompt).await?;
                        return Ok(());
                    }
                    master_agent::orchestrator::PlanDecision::Ready(p) => p,
                }
            } else {
                anyhow::bail!("Provide either --task \"...\" or --plan-file <path>");
            };

            println!("{}", master_agent::orchestrator::format_plan_preview(&plan));
            eprint!("\n[APPROVAL REQUIRED] Run this plan? [y/N]: ");
            io::stderr().flush()?;
            let mut confirm = String::new();
            io::stdin().read_line(&mut confirm)?;
            if !matches!(confirm.trim().to_lowercase().as_str(), "y" | "yes") {
                println!("Plan cancelled by user. No worktrees created.");
                return Ok(());
            }

            let ocfg = master_agent::orchestrator::OrchestratorConfig {
                max_parallel,
                mode,
                full_test_cmd: test_cmd,
            };
            let approve: master_agent::orchestrator::runner::ApprovalFn =
                std::sync::Arc::new(|kind, reason| {
                    Box::pin(async move {
                        eprint!("\n[APPROVAL REQUIRED ({:?})] {} [y/N]: ", kind, reason);
                        let _ = io::stderr().flush();
                        let mut input = String::new();
                        if io::stdin().read_line(&mut input).is_err() {
                            return false;
                        }
                        matches!(input.trim().to_lowercase().as_str(), "y" | "yes")
                    })
                });
            let exec: master_agent::orchestrator::runner::SubAgentFn = if mock {
                std::sync::Arc::new(|task, wt_path, mode| {
                    Box::pin(async move {
                        Ok(format!(
                            "Mock subtask `{}` ({}) executed in {} (mode={:?})",
                            task.id,
                            task.title,
                            wt_path.display(),
                            mode
                        ))
                    })
                })
            } else {
                let cfg_c = cfg.clone();
                let root_c = root.clone();
                let model_c = model.clone();
                std::sync::Arc::new(move |task, wt_path, sub_mode| {
                    let cfg_inner = cfg_c.clone();
                    let root_inner = root_c.clone();
                    let model_inner = model_c.clone();
                    Box::pin(async move {
                        let (models, _) = discover_models(&root_inner, &cfg_inner, false).await?;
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
            };
            let res =
                master_agent::orchestrator::run_orchestrated(&root, &plan, &ocfg, exec, approve)
                    .await?;
            println!("{}", format_orchestrator_summary(&res));
        }
        Commands::Index { watch } => {
            let mut idx = SymbolIndex::open(&root)?;
            let report = idx.sync()?;
            let stats = idx.stats()?;
            println!(
                "Indexed {} file(s), skipped {} unchanged, removed {} ({} symbols across {} files) in {} ms",
                report.indexed_files,
                report.skipped_unchanged,
                report.removed_files,
                stats.total_symbols,
                stats.total_files,
                report.elapsed_ms
            );
            println!("Database: {}", idx.db_path().display());
            if !stats.by_language.is_empty() {
                println!("Symbols by language:");
                for (lang, count) in stats.by_language {
                    println!("  - {:<12}: {}", lang, count);
                }
            }
            if watch {
                let shared = Arc::new(Mutex::new(idx));
                let _watcher = start_watcher(&root, shared)?;
                println!("Watching {} for changes... (Ctrl+C to stop)", root.display());
                tokio::signal::ctrl_c().await?;
            }
        }
        Commands::Auth { action } => match action {
            AuthCommands::Set { provider, key } => {
                let p = cfg
                    .provider(&provider)
                    .ok_or_else(|| anyhow::anyhow!("Unknown provider `{}`", provider))?;
                let secret = match key {
                    Some(k) => k,
                    None => {
                        eprint!("Enter API key for {} ({}): ", p.id, p.api_key_env);
                        io::stderr().flush()?;
                        let mut buf = String::new();
                        io::stdin().read_line(&mut buf)?;
                        buf.trim().to_string()
                    }
                };
                let where_saved = secrets::set_api_key(&p.api_key_env, &p.keychain_service, &secret)?;
                println!("Saved {} key to {}.", p.id, where_saved);
            }
            AuthCommands::Status => {
                for p in &cfg.providers {
                    let status = if !p.enabled {
                        "disabled (off by default)".to_string()
                    } else if secrets::get_api_key(&p.api_key_env, &p.keychain_service).is_some() {
                        "configured".to_string()
                    } else {
                        format!("missing ({})", p.api_key_env)
                    };
                    println!("{:<12} | {:<26} | {:?}", p.id, status, p.pricing_verification.mode);
                }
            }
            AuthCommands::Delete { provider } => {
                let p = cfg
                    .provider(&provider)
                    .ok_or_else(|| anyhow::anyhow!("Unknown provider `{}`", provider))?;
                secrets::delete_api_key(&p.api_key_env, &p.keychain_service)?;
                println!("Removed key for {}.", p.id);
            }
        },
        Commands::Models { refresh } => {
            let (models, reports) = discover_models(&root, &cfg, refresh).await?;
            if !reports.is_empty() {
                println!("Discovery summary:");
                for r in reports {
                    match r.skipped_reason {
                        Some(reason) => println!("  - {:<12}: skipped ({})", r.provider_id, reason),
                        None => println!(
                            "  - {:<12}: seen={}, allowed_free={}, blocked_unknown_or_paid={}",
                            r.provider_id, r.total_seen, r.allowed_free, r.blocked_unknown_or_paid
                        ),
                    }
                }
                println!();
            }
            if models.is_empty() {
                println!("No verified free-tier models available.");
            } else {
                println!("Verified free-tier models ({}):", models.len());
                for m in models {
                    println!(
                        "  - {:<10} {:<42} ctx={:<7} tools={:<5} ({:?})",
                        m.provider_id, m.model_id, m.context_length, m.supports_tools, m.free_status
                    );
                }
            }
        }
        Commands::Snapshots => {
            let store = SnapshotStore::new(&root);
            let list = store.list()?;
            if list.is_empty() {
                println!("No snapshots yet.");
            } else {
                for s in list {
                    println!(
                        "{}  {}  existed={}  {}",
                        &s.id[..8],
                        s.created_at.format("%Y-%m-%d %H:%M:%S"),
                        s.existed_before,
                        s.target_path.display()
                    );
                }
            }
        }
        Commands::Rollback { id } => {
            let store = SnapshotStore::new(&root);
            let rec = store.rollback(id.as_deref())?;
            println!("Rolled back {} to snapshot {}.", rec.target_path.display(), &rec.id[..8]);
        }
        Commands::Run {
            prompt,
            mode,
            category,
            model,
            max_tokens,
            compact_at,
            max_steps,
            no_index,
        } => {
            let sym_idx = if no_index {
                None
            } else {
                open_and_sync_index(&root).ok()
            };
            let (models, _) = discover_models(&root, &cfg, false).await?;
            let mut router = ModelRouter::new(cfg.clone(), models)?
                .with_cooldown_file(state_dir(&root).join("cooldowns.json"));
            let agent_cfg = AgentConfig {
                mode,
                category: parse_category(&category),
                override_model: model,
                max_steps: max_steps.unwrap_or(cfg.max_agent_steps),
                max_task_tokens: max_tokens.unwrap_or(cfg.max_task_tokens),
                compaction_threshold_tokens: compact_at.unwrap_or(cfg.compaction_threshold_tokens),
                max_tool_output_chars: cfg.max_tool_output_chars,
                compaction_trigger_ratio: cfg.compaction_trigger_ratio,
                keep_recent_messages: cfg.keep_recent_messages,
            };
            let mut session = AgentSession::new(&root, agent_cfg, sym_idx);
            session.run_turn(&mut router, &prompt).await?;
        }
        Commands::Chat {
            mode,
            category,
            model,
            max_tokens,
            compact_at,
            max_steps,
            no_index,
        } => {
            let sym_idx = if no_index {
                None
            } else {
                open_and_sync_index(&root).ok()
            };
            let _watcher = sym_idx
                .as_ref()
                .and_then(|arc| start_watcher(&root, Arc::clone(arc)).ok());
            let (models, _) = discover_models(&root, &cfg, false).await?;
            let mut router = ModelRouter::new(cfg.clone(), models)?
                .with_cooldown_file(state_dir(&root).join("cooldowns.json"));
            let agent_cfg = AgentConfig {
                mode,
                category: parse_category(&category),
                override_model: model,
                max_steps: max_steps.unwrap_or(cfg.max_agent_steps),
                max_task_tokens: max_tokens.unwrap_or(cfg.max_task_tokens),
                compaction_threshold_tokens: compact_at.unwrap_or(cfg.compaction_threshold_tokens),
                max_tool_output_chars: cfg.max_tool_output_chars,
                compaction_trigger_ratio: cfg.compaction_trigger_ratio,
                keep_recent_messages: cfg.keep_recent_messages,
            };
            let mut session = AgentSession::new(&root, agent_cfg, sym_idx);
            println!(
                "master-agent Phase 2 | root={} | mode={:?} | strict_free=ON | watcher=ON",
                root.display(),
                mode
            );
            println!("Commands: /mode plan|ask|auto | /snapshots | /rollback | /exit\n");

            loop {
                print!("you> ");
                io::stdout().flush()?;
                let mut line = String::new();
                if io::stdin().read_line(&mut line)? == 0 {
                    break;
                }
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                match trimmed {
                    "/exit" | "/quit" => break,
                    "/mode plan" => {
                        session.set_mode(AgentMode::Plan);
                        println!("Switched to PLAN mode (read-only).");
                    }
                    "/mode ask" => {
                        session.set_mode(AgentMode::Ask);
                        println!("Switched to ASK mode.");
                    }
                    "/mode auto" => {
                        session.set_mode(AgentMode::Auto);
                        println!("Switched to AUTO mode (still asks before deletes, git push, installs, network, outside-root).");
                    }
                    "/snapshots" => {
                        let list = SnapshotStore::new(&root).list()?;
                        for s in list.iter().take(10) {
                            println!("  {}  {}", &s.id[..8], s.target_path.display());
                        }
                    }
                    "/rollback" => match SnapshotStore::new(&root).rollback(None) {
                        Ok(r) => println!("Rolled back {} ({})", r.target_path.display(), &r.id[..8]),
                        Err(e) => eprintln!("Rollback error: {}", e),
                    },
                    _ => {
                        if let Err(e) = session.run_turn(&mut router, trimmed).await {
                            eprintln!("Error: {}", e);
                        }
                    }
                }
            }
        }
    }

    Ok(())
}
