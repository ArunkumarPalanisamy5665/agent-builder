use anyhow::Result;
use serde_json::Value;
use std::io::{self, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::agent::context::{compact_history, compact_history_at_threshold, trim_tool_output};
use crate::agent::prompt::system_prompt;
use crate::index::SymbolIndex;
use crate::providers::router::ModelRouter;
use crate::providers::types::{ChatMessage, RouteCategory, TokenUsage, ToolCall};
use crate::security::policy::{evaluate_file_edit, evaluate_shell_command, Decision};
use crate::security::AgentMode;
use crate::tools::{fs as fs_tools, search as search_tools, shell as shell_tools, tool_definitions};

pub struct AgentConfig {
    pub mode: AgentMode,
    pub category: RouteCategory,
    pub override_model: Option<String>,
    pub max_steps: usize,
    pub max_task_tokens: usize,
    /// Optional explicit compaction threshold independent of `max_task_tokens` (0 = use ratio).
    pub compaction_threshold_tokens: usize,
    pub max_tool_output_chars: usize,
    pub compaction_trigger_ratio: f64,
    pub keep_recent_messages: usize,
}

pub struct AgentSession {
    project_root: std::path::PathBuf,
    cfg: AgentConfig,
    messages: Vec<ChatMessage>,
    symbol_index: Option<Arc<Mutex<SymbolIndex>>>,
}

impl AgentSession {
    pub fn new(
        project_root: &Path,
        cfg: AgentConfig,
        symbol_index: Option<Arc<Mutex<SymbolIndex>>>,
    ) -> Self {
        let sys = system_prompt(project_root, cfg.mode, symbol_index.is_some());
        Self {
            project_root: project_root.to_path_buf(),
            cfg,
            messages: vec![ChatMessage::system(sys)],
            symbol_index,
        }
    }

    pub fn set_mode(&mut self, mode: AgentMode) {
        self.cfg.mode = mode;
        if let Some(first) = self.messages.first_mut() {
            if first.role == "system" {
                first.content = Some(system_prompt(&self.project_root, mode, self.symbol_index.is_some()));
            }
        }
    }

    pub async fn run_turn(&mut self, router: &mut ModelRouter, user_input: &str) -> Result<()> {
        let started = Instant::now();
        let mut task_usage = TokenUsage::default();
        let mut compacted_total = 0usize;
        let mut last_provider = String::from("none");
        let mut last_model = String::from("none");
        let mut steps_used = 0usize;

        self.messages.push(ChatMessage::user(user_input));
        let tools = tool_definitions(self.symbol_index.is_some());

        for step in 1..=self.cfg.max_steps {
            steps_used = step;
            compacted_total += if self.cfg.compaction_threshold_tokens > 0 {
                compact_history_at_threshold(
                    &mut self.messages,
                    self.cfg.compaction_threshold_tokens,
                    self.cfg.keep_recent_messages,
                )
            } else {
                compact_history(
                    &mut self.messages,
                    self.cfg.max_task_tokens,
                    self.cfg.compaction_trigger_ratio,
                    self.cfg.keep_recent_messages,
                )
            };

            let mut printed_any = false;
            let resp = router
                .chat_stream(
                    self.cfg.category,
                    &self.messages,
                    &tools,
                    self.cfg.override_model.as_deref(),
                    |delta| {
                        print!("{}", delta);
                        let _ = io::stdout().flush();
                        printed_any = true;
                    },
                )
                .await?;

            if printed_any {
                println!();
            }

            last_provider = resp.provider_id.clone();
            last_model = resp.model_id.clone();
            task_usage.add(&resp.usage);

            if resp.tool_calls.is_empty() {
                self.messages.push(ChatMessage {
                    role: "assistant".into(),
                    content: Some(resp.content),
                    tool_calls: None,
                    tool_call_id: None,
                    name: None,
                });
                print_task_summary(
                    &last_provider,
                    &last_model,
                    steps_used,
                    started.elapsed().as_secs_f64(),
                    &task_usage,
                    compacted_total,
                    None,
                );
                return Ok(());
            }

            if self.cfg.max_task_tokens > 0 && task_usage.total_tokens >= self.cfg.max_task_tokens {
                print_task_summary(
                    &last_provider,
                    &last_model,
                    steps_used,
                    started.elapsed().as_secs_f64(),
                    &task_usage,
                    compacted_total,
                    Some(&format!(
                        "stopped: token limit reached ({} / {})",
                        task_usage.total_tokens, self.cfg.max_task_tokens
                    )),
                );
                return Ok(());
            }

            self.messages.push(ChatMessage {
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
                let raw_output = self.execute_tool(&tc).await;
                let trimmed = trim_tool_output(&raw_output, self.cfg.max_tool_output_chars);
                self.messages
                    .push(ChatMessage::tool_result(&tc.id, &tc.function.name, trimmed));
            }
        }

        print_task_summary(
            &last_provider,
            &last_model,
            steps_used,
            started.elapsed().as_secs_f64(),
            &task_usage,
            compacted_total,
            Some(&format!("stopped: max step limit reached ({})", self.cfg.max_steps)),
        );
        Ok(())
    }

    async fn execute_tool(&self, tc: &ToolCall) -> String {
        let args: Value = match serde_json::from_str(&tc.function.arguments) {
            Ok(v) => v,
            Err(e) => return format!("error: invalid JSON arguments: {}", e),
        };

        let name = tc.function.name.as_str();
        eprintln!("\n[tool: {}]", name);

        match name {
            "find_symbols" => {
                let Some(query) = args.get("query").and_then(|v| v.as_str()) else {
                    return "error: missing `query`".into();
                };
                let kind = args.get("kind").and_then(|v| v.as_str());
                let language = args.get("language").and_then(|v| v.as_str());
                let max_results = args.get("max_results").and_then(|v| v.as_u64()).unwrap_or(20) as usize;
                let Some(ref idx_arc) = self.symbol_index else {
                    return "error: symbol index is unavailable".into();
                };
                let Ok(idx) = idx_arc.lock() else {
                    return "error: symbol index lock poisoned".into();
                };
                match idx.search(query, kind, language, max_results) {
                    Ok(hits) if hits.is_empty() => format!("No symbols matching `{}`.", query),
                    Ok(hits) => hits
                        .into_iter()
                        .map(|h| {
                            format!("{}:{}-{} {} {}", h.file_path, h.start_line, h.end_line, h.kind, h.name)
                        })
                        .collect::<Vec<_>>()
                        .join("\n"),
                    Err(e) => format!("error: {}", e),
                }
            }
            "read_file" => {
                let Some(path) = args.get("path").and_then(|v| v.as_str()) else {
                    return "error: missing `path`".into();
                };
                let start = args.get("start_line").and_then(|v| v.as_u64()).map(|n| n as usize);
                let end = args.get("end_line").and_then(|v| v.as_u64()).map(|n| n as usize);
                match fs_tools::read_file(&self.project_root, path, start, end) {
                    Ok(s) => s,
                    Err(e) => format!("error: {}", e),
                }
            }
            "list_dir" => {
                let path = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
                match fs_tools::list_dir(&self.project_root, path) {
                    Ok(s) => s,
                    Err(e) => format!("error: {}", e),
                }
            }
            "search_text" => {
                let Some(query) = args.get("query").and_then(|v| v.as_str()) else {
                    return "error: missing `query`".into();
                };
                let path = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
                let max = args.get("max_results").and_then(|v| v.as_u64()).unwrap_or(40) as usize;
                match search_tools::search_text(&self.project_root, query, path, max) {
                    Ok(s) => s,
                    Err(e) => format!("error: {}", e),
                }
            }
            "edit_file" => {
                let Some(path) = args.get("path").and_then(|v| v.as_str()) else {
                    return "error: missing `path`".into();
                };
                let Some(target) = args.get("target").and_then(|v| v.as_str()) else {
                    return "error: missing `target`".into();
                };
                let Some(replacement) = args.get("replacement").and_then(|v| v.as_str()) else {
                    return "error: missing `replacement`".into();
                };

                match evaluate_file_edit(self.cfg.mode, &self.project_root, path) {
                    Decision::Deny { reason } => format!("DENIED: {}", reason),
                    Decision::Ask { reason, .. } => {
                        if let Ok(diff) =
                            fs_tools::preview_edit_diff(&self.project_root, path, target, replacement)
                        {
                            eprintln!("{}", diff);
                        }
                        if !prompt_user_approval(&reason) {
                            return "USER_DECLINED: Edit was rejected by the user.".into();
                        }
                        match fs_tools::edit_file(&self.project_root, path, target, replacement) {
                            Ok((snap_id, diff)) => {
                                self.refresh_symbol_for(path);
                                format!("OK (snapshot {}):\n{}", &snap_id[..8], diff)
                            }
                            Err(e) => format!("error: {}", e),
                        }
                    }
                    Decision::Allow => {
                        match fs_tools::edit_file(&self.project_root, path, target, replacement) {
                            Ok((snap_id, diff)) => {
                                eprintln!("{}", diff);
                                self.refresh_symbol_for(path);
                                format!("OK (snapshot {}):\n{}", &snap_id[..8], diff)
                            }
                            Err(e) => format!("error: {}", e),
                        }
                    }
                }
            }
            "write_file" => {
                let Some(path) = args.get("path").and_then(|v| v.as_str()) else {
                    return "error: missing `path`".into();
                };
                let Some(content) = args.get("content").and_then(|v| v.as_str()) else {
                    return "error: missing `content`".into();
                };

                match evaluate_file_edit(self.cfg.mode, &self.project_root, path) {
                    Decision::Deny { reason } => format!("DENIED: {}", reason),
                    Decision::Ask { reason, .. } => {
                        if !prompt_user_approval(&reason) {
                            return "USER_DECLINED: Write was rejected by the user.".into();
                        }
                        match fs_tools::write_file(&self.project_root, path, content) {
                            Ok(snap_id) => {
                                self.refresh_symbol_for(path);
                                format!("OK (wrote {}, snapshot {})", path, &snap_id[..8])
                            }
                            Err(e) => format!("error: {}", e),
                        }
                    }
                    Decision::Allow => match fs_tools::write_file(&self.project_root, path, content) {
                        Ok(snap_id) => {
                            self.refresh_symbol_for(path);
                            format!("OK (wrote {}, snapshot {})", path, &snap_id[..8])
                        }
                        Err(e) => format!("error: {}", e),
                    },
                }
            }
            "run_command" => {
                let Some(command) = args.get("command").and_then(|v| v.as_str()) else {
                    return "error: missing `command`".into();
                };
                let timeout = args.get("timeout_seconds").and_then(|v| v.as_u64()).unwrap_or(60);
                match evaluate_shell_command(self.cfg.mode, command, &self.project_root, &self.project_root) {
                    Decision::Deny { reason } => format!("DENIED: {}", reason),
                    Decision::Ask { reason, .. } => {
                        if !prompt_user_approval(&reason) {
                            return "USER_DECLINED: Command was rejected by the user.".into();
                        }
                        match shell_tools::run_command(&self.project_root, command, timeout).await {
                            Ok(out) => out,
                            Err(e) => format!("error: {}", e),
                        }
                    }
                    Decision::Allow => {
                        eprintln!("$ {}", command);
                        match shell_tools::run_command(&self.project_root, command, timeout).await {
                            Ok(out) => out,
                            Err(e) => format!("error: {}", e),
                        }
                    }
                }
            }
            other => format!("error: unknown tool `{}`", other),
        }
    }

    fn refresh_symbol_for(&self, rel_path: &str) {
        if let Some(ref idx_arc) = self.symbol_index {
            if let Ok(mut idx) = idx_arc.lock() {
                let _ = idx.update_file(&self.project_root.join(rel_path));
            }
        }
    }
}

fn print_task_summary(
    provider: &str,
    model: &str,
    steps: usize,
    elapsed_secs: f64,
    usage: &TokenUsage,
    compacted: usize,
    note: Option<&str>,
) {
    let source = if usage.estimated { "est" } else { "api" };
    match note {
        Some(n) => eprintln!(
            "[{}:{} | steps: {} | {:.2}s | tokens: {} (in: {}, out: {}, {}) | compacted: {} | {}]",
            provider,
            model,
            steps,
            elapsed_secs,
            usage.total_tokens,
            usage.prompt_tokens,
            usage.completion_tokens,
            source,
            compacted,
            n
        ),
        None => eprintln!(
            "[{}:{} | steps: {} | {:.2}s | tokens: {} (in: {}, out: {}, {}) | compacted: {}]",
            provider,
            model,
            steps,
            elapsed_secs,
            usage.total_tokens,
            usage.prompt_tokens,
            usage.completion_tokens,
            source,
            compacted
        ),
    }
}

fn prompt_user_approval(reason: &str) -> bool {
    eprint!("\n[APPROVAL REQUIRED] {} [y/N]: ", reason);
    let _ = io::stderr().flush();
    let mut input = String::new();
    if io::stdin().read_line(&mut input).is_err() {
        return false;
    }
    matches!(input.trim().to_lowercase().as_str(), "y" | "yes")
}
