use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::providers::types::TokenUsage;
use crate::security::AgentMode;
use crate::server::routes::{AppState, ServerEvent};

/// Runs a deterministic, zero-quota simulated agent turn so every v1 dashboard feature
/// (streaming, tool activity, diff view, approve/deny, stop button, rollback, token usage)
/// can be tested end to end without calling any live LLM API.
pub async fn run_mock_turn(
    state: Arc<AppState>,
    prompt: String,
    mode: AgentMode,
    cancel: Arc<AtomicBool>,
) {
    let started = Instant::now();
    let _ = state.events.send(ServerEvent::Status {
        mode: format!("{:?}", mode).to_lowercase(),
        running: true,
        model: "mock/local-demo".into(),
        message: None,
    });

    let chunks = [
        "Mock mode active (0 API quota used).\n",
        "Analyzing request: ",
        &format!("\"{}\"\n\n", prompt),
        "I inspected the workspace and prepared a preview step.\n",
    ];
    for piece in chunks {
        if cancel.load(Ordering::SeqCst) {
            finish_stopped(&state, started, 1);
            return;
        }
        let _ = state.events.send(ServerEvent::TokenDelta {
            text: piece.to_string(),
        });
        tokio::time::sleep(Duration::from_millis(80)).await;
    }

    let _ = state.events.send(ServerEvent::ToolStart {
        name: "list_dir".into(),
        summary: ".".into(),
    });
    let dir_out = crate::tools::fs::list_dir(&state.project_root, ".").unwrap_or_else(|e| e.to_string());
    let _ = state.events.send(ServerEvent::ToolEnd {
        name: "list_dir".into(),
        output: dir_out,
    });

    if cancel.load(Ordering::SeqCst) {
        finish_stopped(&state, started, 1);
        return;
    }

    let lower = prompt.to_lowercase();
    let demo_diff = "--- a/DEMO_NOTE.md\n+++ b/DEMO_NOTE.md\n@@ -1 +1,2 @@\n # Demo\n+Updated by master-agent mock mode\n".to_string();
    let mut final_msg = String::from("Mock run complete. Try mentioning `edit` or `delete` in your prompt to test Approve/Deny + Diff preview.");

    if lower.contains("delete") || lower.contains("rm ") {
        let approved = state
            .request_approval(
                "Delete operation requires user approval even in Auto mode: `rm DEMO_NOTE.md`".into(),
                "delete".into(),
                None,
            )
            .await;
        final_msg = if approved {
            "User APPROVED the simulated delete (no real file was deleted in mock mode).".into()
        } else {
            "User DENIED the simulated delete. Nothing was modified.".into()
        };
    } else if lower.contains("edit") || lower.contains("fix") || lower.contains("create") {
        let _ = state.events.send(ServerEvent::Diff {
            path: "DEMO_NOTE.md".into(),
            diff: demo_diff.clone(),
        });
        let approved = if matches!(mode, AgentMode::Plan) {
            final_msg = "Plan mode is read-only — edit was blocked without writing.".into();
            false
        } else if matches!(mode, AgentMode::Ask) {
            state
                .request_approval(
                    "Approve edit to `DEMO_NOTE.md`?".into(),
                    "file_edit".into(),
                    Some(demo_diff),
                )
                .await
        } else {
            true
        };

        if !matches!(mode, AgentMode::Plan) {
            if approved {
                let target = state.project_root.join("DEMO_NOTE.md");
                if write_demo_file(&state.project_root, &target).is_ok() {
                    final_msg = "Approved & wrote `DEMO_NOTE.md` (with pre-edit snapshot — click Rollback to undo).".into();
                } else {
                    final_msg = "Failed to write `DEMO_NOTE.md`.".into();
                }
            } else {
                final_msg = "User DENIED the edit to `DEMO_NOTE.md`. Nothing was written.".into();
            }
        }
    }

    if cancel.load(Ordering::SeqCst) {
        finish_stopped(&state, started, 2);
        return;
    }

    let _ = state.events.send(ServerEvent::TokenDelta {
        text: format!("\n{}\n", final_msg),
    });

    let usage = TokenUsage {
        prompt_tokens: 180 + prompt.len() / 4,
        completion_tokens: 64 + final_msg.len() / 4,
        total_tokens: 244 + (prompt.len() + final_msg.len()) / 4,
        estimated: true,
    };
    let _ = state.events.send(ServerEvent::Usage {
        provider: "mock".into(),
        model: "local-demo".into(),
        steps: 2,
        elapsed_secs: started.elapsed().as_secs_f64(),
        prompt_tokens: usage.prompt_tokens,
        completion_tokens: usage.completion_tokens,
        total_tokens: usage.total_tokens,
        estimated: true,
        compacted: 0,
    });
    let _ = state.events.send(ServerEvent::AssistantDone {
        content: final_msg,
    });
    let _ = state.events.send(ServerEvent::Status {
        mode: format!("{:?}", mode).to_lowercase(),
        running: false,
        model: "mock/local-demo".into(),
        message: None,
    });
}

fn write_demo_file(root: &Path, _target: &Path) -> anyhow::Result<()> {
    let content = "# Demo\nUpdated by master-agent mock mode\n";
    let _ = crate::tools::fs::write_file(root, "DEMO_NOTE.md", content)?;
    Ok(())
}

fn finish_stopped(state: &Arc<AppState>, started: Instant, steps: usize) {
    let _ = state.events.send(ServerEvent::Usage {
        provider: "mock".into(),
        model: "local-demo".into(),
        steps,
        elapsed_secs: started.elapsed().as_secs_f64(),
        prompt_tokens: 60,
        completion_tokens: 12,
        total_tokens: 72,
        estimated: true,
        compacted: 0,
    });
    let _ = state.events.send(ServerEvent::Status {
        mode: "stopped".into(),
        running: false,
        model: "mock/local-demo".into(),
        message: Some("Turn stopped by user".into()),
    });
}
