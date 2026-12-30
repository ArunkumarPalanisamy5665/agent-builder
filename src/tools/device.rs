use anyhow::Result;
use std::path::Path;

use crate::security::policy::{evaluate_shell_command, Decision};
use crate::security::AgentMode;
use crate::tools::shell::run_command;

/// Lists connected Flutter devices (read-only helper, policy-checked).
pub async fn flutter_devices(project_root: &Path) -> Result<String> {
    let cmd = "flutter devices";
    match evaluate_shell_command(AgentMode::Auto, cmd, project_root, project_root) {
        Decision::Allow => run_command(project_root, cmd, 30).await,
        Decision::Ask { reason, .. } | Decision::Deny { reason } => {
            Ok(format!("BLOCKED: {}", reason))
        }
    }
}

/// Runs `flutter analyze` inside the project root (read-only helper, policy-checked).
pub async fn flutter_analyze(project_root: &Path) -> Result<String> {
    let cmd = "flutter analyze";
    match evaluate_shell_command(AgentMode::Auto, cmd, project_root, project_root) {
        Decision::Allow => run_command(project_root, cmd, 120).await,
        Decision::Ask { reason, .. } | Decision::Deny { reason } => {
            Ok(format!("BLOCKED: {}", reason))
        }
    }
}
