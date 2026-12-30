use anyhow::Result;
use serde_json::Value;
use std::io::{self, Write};
use std::path::Path;

use crate::agent::prompt::system_prompt;
use crate::providers::router::ModelRouter;
use crate::providers::types::{ChatMessage, RouteCategory, ToolCall};
use crate::security::policy::{evaluate_file_edit, evaluate_shell_command, Decision};
use crate::security::AgentMode;
use crate::tools::{fs as fs_tools, search as search_tools, shell as shell_tools, tool_definitions};

pub struct AgentSession {
    project_root: std::path::PathBuf,
    mode: AgentMode,
    category: RouteCategory,
    override_model: Option<String>,
    max_steps: usize,
    messages: Vec<ChatMessage>,
}

impl AgentSession {
    pub fn new(
        project_root: &Path,
        mode: AgentMode,
        category: RouteCategory,
        override_model: Option<String>,
        max_steps: usize,
    ) -> Self {
        let sys = system_prompt(project_root, mode);
        Self {
            project_root: project_root.to_path_buf(),
            mode,
            category,
            override_model,
            max_steps,
            messages: vec![ChatMessage::system(sys)],
        }
    }

    pub fn set_mode(&mut self, mode: AgentMode) {
        self.mode = mode;
        if let Some(first) = self.messages.first_mut() {
            if first.role == "system" {
                first.content = Some(system_prompt(&self.project_root, mode));
            }
        }
    }

    pub async fn run_turn(&mut self, router: &mut ModelRouter, user_input: &str) -> Result<()> {
        self.messages.push(ChatMessage::user(user_input));
        let tools = tool_definitions();

        for step in 1..=self.max_steps {
            let mut printed_any = false;
            let resp = router
                .chat_stream(
                    self.category,
                    &self.messages,
                    &tools,
                    self.override_model.as_deref(),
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

            if resp.tool_calls.is_empty() {
                self.messages.push(ChatMessage {
                    role: "assistant".into(),
                    content: Some(resp.content),
                    tool_calls: None,
                    tool_call_id: None,
                    name: None,
                });
                eprintln!("[{}:{} | step {}]", resp.provider_id, resp.model_id, step);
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
                let output = self.execute_tool(&tc).await;
                self.messages
                    .push(ChatMessage::tool_result(&tc.id, &tc.function.name, output));
            }
        }

        eprintln!("Reached max agent steps ({}). Stopping turn.", self.max_steps);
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

                match evaluate_file_edit(self.mode, &self.project_root, path) {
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
                                format!("OK (snapshot {}):\n{}", &snap_id[..8], diff)
                            }
                            Err(e) => format!("error: {}", e),
                        }
                    }
                    Decision::Allow => {
                        match fs_tools::edit_file(&self.project_root, path, target, replacement) {
                            Ok((snap_id, diff)) => {
                                eprintln!("{}", diff);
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

                match evaluate_file_edit(self.mode, &self.project_root, path) {
                    Decision::Deny { reason } => format!("DENIED: {}", reason),
                    Decision::Ask { reason, .. } => {
                        if !prompt_user_approval(&reason) {
                            return "USER_DECLINED: Write was rejected by the user.".into();
                        }
                        match fs_tools::write_file(&self.project_root, path, content) {
                            Ok(snap_id) => format!("OK (wrote {}, snapshot {})", path, &snap_id[..8]),
                            Err(e) => format!("error: {}", e),
                        }
                    }
                    Decision::Allow => match fs_tools::write_file(&self.project_root, path, content) {
                        Ok(snap_id) => format!("OK (wrote {}, snapshot {})", path, &snap_id[..8]),
                        Err(e) => format!("error: {}", e),
                    },
                }
            }
            "run_command" => {
                let Some(command) = args.get("command").and_then(|v| v.as_str()) else {
                    return "error: missing `command`".into();
                };
                let timeout = args.get("timeout_seconds").and_then(|v| v.as_u64()).unwrap_or(60);
                match evaluate_shell_command(self.mode, command, &self.project_root, &self.project_root) {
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
