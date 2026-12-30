use anyhow::{bail, Context, Result};
use clap::ValueEnum;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentMode {
    /// Read-only planning mode. No edits, no mutating commands.
    Plan,
    /// Confirms every edit and shell command with the user.
    Ask,
    /// Autonomous for safe inside-root edits (snapshotted) & safe local commands.
    /// STILL asks before deletes, git push, installs, network commands, and outside-root access.
    Auto,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DangerCategory {
    OutsideProjectRoot,
    Delete,
    GitPush,
    Install,
    Network,
    MutatingCommand,
    FileEdit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Ask {
        reason: String,
        category: DangerCategory,
    },
    Deny {
        reason: String,
    },
}

/// Resolve a user/tool-supplied path relative to `project_root` and verify it stays
/// strictly inside `project_root`, defending against `..` traversal and symlinks.
pub fn resolve_confined_path(project_root: &Path, input: &str) -> Result<PathBuf> {
    let canonical_root = project_root
        .canonicalize()
        .with_context(|| format!("Cannot canonicalize project root {}", project_root.display()))?;

    let raw = Path::new(input);
    let candidate = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        canonical_root.join(raw)
    };

    // Normalize lexical `.` / `..` components first.
    let mut normalized = PathBuf::new();
    for comp in candidate.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }

    // Canonicalize the nearest existing ancestor so symlink escapes are caught even for new files.
    let mut existing = normalized.clone();
    let mut missing_suffix: Vec<std::ffi::OsString> = Vec::new();
    while !existing.exists() {
        match existing.file_name() {
            Some(name) => {
                missing_suffix.push(name.to_os_string());
                if !existing.pop() {
                    break;
                }
            }
            None => break,
        }
    }

    let mut resolved = existing
        .canonicalize()
        .with_context(|| format!("Cannot resolve path {}", input))?;
    for part in missing_suffix.into_iter().rev() {
        resolved.push(part);
    }

    if !resolved.starts_with(&canonical_root) {
        bail!(
            "Path '{}' resolves to '{}', which is outside project root '{}'",
            input,
            resolved.display(),
            canonical_root.display()
        );
    }

    Ok(resolved)
}

pub fn evaluate_file_edit(mode: AgentMode, project_root: &Path, target: &str) -> Decision {
    if resolve_confined_path(project_root, target).is_err() {
        return match mode {
            AgentMode::Plan => Decision::Deny {
                reason: format!("Plan mode forbids editing files outside project root: {}", target),
            },
            AgentMode::Ask | AgentMode::Auto => Decision::Ask {
                reason: format!("File path is outside project root: {}", target),
                category: DangerCategory::OutsideProjectRoot,
            },
        };
    }

    match mode {
        AgentMode::Plan => Decision::Deny {
            reason: "Plan mode is read-only. Switch to `ask` or `auto` to apply edits.".into(),
        },
        AgentMode::Ask => Decision::Ask {
            reason: format!("Approve edit to `{}`?", target),
            category: DangerCategory::FileEdit,
        },
        AgentMode::Auto => Decision::Allow,
    }
}

pub fn evaluate_shell_command(mode: AgentMode, command: &str, cwd: &Path, project_root: &Path) -> Decision {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return Decision::Deny {
            reason: "Empty command is not allowed.".into(),
        };
    }

    // Check working directory confinement.
    if let (Ok(canon_root), Ok(canon_cwd)) = (project_root.canonicalize(), cwd.canonicalize()) {
        if !canon_cwd.starts_with(&canon_root) {
            return Decision::Ask {
                reason: format!("Command working directory is outside project root: {}", cwd.display()),
                category: DangerCategory::OutsideProjectRoot,
            };
        }
    }

    // Always detect high-risk commands that snapshots cannot undo — even in Auto mode.
    if let Some((cat, reason)) = classify_dangerous_command(trimmed, project_root) {
        return match mode {
            AgentMode::Plan => Decision::Deny {
                reason: format!("Plan mode blocks dangerous command ({:?}): {}", cat, reason),
            },
            AgentMode::Ask | AgentMode::Auto => Decision::Ask {
                reason,
                category: cat,
            },
        };
    }

    match mode {
        AgentMode::Plan => {
            if is_readonly_command(trimmed) {
                Decision::Allow
            } else {
                Decision::Deny {
                    reason: format!("Plan mode only allows read-only commands. Blocked: `{}`", trimmed),
                }
            }
        }
        AgentMode::Ask => Decision::Ask {
            reason: format!("Approve shell command: `{}`?", trimmed),
            category: DangerCategory::MutatingCommand,
        },
        AgentMode::Auto => Decision::Allow,
    }
}

pub fn classify_dangerous_command(cmd: &str, project_root: &Path) -> Option<(DangerCategory, String)> {
    let lower = cmd.to_lowercase();

    // 1. Deletes (snapshots cannot safely undo arbitrary rm / git clean / find -delete).
    let delete_patterns = [
        r"(^|[;&|]\s*)rm\b",
        r"(^|[;&|]\s*)rmdir\b",
        r"(^|[;&|]\s*)unlink\b",
        r"(^|[;&|]\s*)shred\b",
        r"(^|[;&|]\s*)trash\b",
        r"\bgit\s+(clean|rm)\b",
        r"\bfind\b.*\s-delete\b",
    ];
    for pat in delete_patterns {
        if Regex::new(pat).unwrap().is_match(&lower) {
            return Some((
                DangerCategory::Delete,
                format!("Delete operation requires user approval even in Auto mode: `{}`", cmd),
            ));
        }
    }

    // 2. git push / remote-mutating git operations.
    let push_patterns = [
        r"\bgit\s+push\b",
        r"\bgh\s+pr\s+merge\b",
    ];
    for pat in push_patterns {
        if Regex::new(pat).unwrap().is_match(&lower) {
            return Some((
                DangerCategory::GitPush,
                format!("`git push` / remote merge requires user approval even in Auto mode: `{}`", cmd),
            ));
        }
    }

    // 3. Package / toolchain installs.
    let install_patterns = [
        r"\bnpm\s+(install|i|ci|add|update)\b",
        r"\bpnpm\s+(install|i|add|update)\b",
        r"\byarn\s+(install|add|upgrade)\b",
        r"\bbun\s+(install|i|add)\b",
        r"\bpip3?\s+install\b",
        r"\buv\s+(pip\s+install|add|sync)\b",
        r"\bcargo\s+(add|install|update)\b",
        r"\bbrew\s+(install|upgrade|reinstall)\b",
        r"\b(flutter|dart)\s+pub\s+(add|get|upgrade)\b",
        r"\bgo\s+(get|install)\b",
        r"\b(apt|apt-get|yum|dnf|apk)\s+install\b",
        r"\bpod\s+install\b",
    ];
    for pat in install_patterns {
        if Regex::new(pat).unwrap().is_match(&lower) {
            return Some((
                DangerCategory::Install,
                format!("Package install requires user approval even in Auto mode: `{}`", cmd),
            ));
        }
    }

    // 4. Network commands.
    let network_patterns = [
        r"(^|[;&|]\s*)curl\b",
        r"(^|[;&|]\s*)wget\b",
        r"(^|[;&|]\s*)ssh\b",
        r"(^|[;&|]\s*)scp\b",
        r"(^|[;&|]\s*)rsync\b",
        r"(^|[;&|]\s*)nc\b",
        r"(^|[;&|]\s*)netcat\b",
        r"(^|[;&|]\s*)telnet\b",
        r"(^|[;&|]\s*)ftp\b",
        r"(^|[;&|]\s*)sftp\b",
        r"(^|[;&|]\s*)nmap\b",
        r"(^|[;&|]\s*)ping\b",
        r"(^|[;&|]\s*)dig\b",
        r"(^|[;&|]\s*)nslookup\b",
        r"\bgit\s+(clone|fetch|pull)\b",
    ];
    for pat in network_patterns {
        if Regex::new(pat).unwrap().is_match(&lower) {
            return Some((
                DangerCategory::Network,
                format!("Network command requires user approval even in Auto mode: `{}`", cmd),
            ));
        }
    }

    // 5. Obvious outside-root references (`../`, `~/`, or absolute paths outside project_root).
    if lower.contains("../") || lower.contains("..\\") || lower.contains(" ~/") || lower.starts_with("~/") {
        return Some((
            DangerCategory::OutsideProjectRoot,
            format!("Command references path outside project root (requires approval): `{}`", cmd),
        ));
    }

    let abs_path_re = Regex::new(r#"(?:^|[\s"'=])(/[A-Za-z0-9_.\-/]+)"#).unwrap();
    let canon_root = project_root.canonicalize().ok();
    for cap in abs_path_re.captures_iter(cmd) {
        let p = &cap[1];
        // Allow standard benign device sinks like /dev/null.
        if p == "/dev/null" {
            continue;
        }
        if let Some(ref root) = canon_root {
            if !Path::new(p).starts_with(root) {
                return Some((
                    DangerCategory::OutsideProjectRoot,
                    format!("Command references absolute path `{}` outside project root: `{}`", p, cmd),
                ));
            }
        }
    }

    None
}

fn is_readonly_command(cmd: &str) -> bool {
    let lower = cmd.trim().to_lowercase();
    let allowed_prefixes = [
        "ls", "pwd", "cat ", "head ", "tail ", "wc ", "rg ", "grep ", "find ",
        "git status", "git diff", "git log", "git branch", "git show",
        "cargo check", "cargo test", "flutter analyze", "dart analyze",
        "node --version", "rustc --version", "cargo --version", "which ",
    ];
    // Reject shell chaining/redirection in read-only mode.
    if lower.contains('>') || lower.contains(';') || lower.contains("&&") || lower.contains("||") || lower.contains('`') || lower.contains("$(") {
        return false;
    }
    allowed_prefixes.iter().any(|p| lower == p.trim() || lower.starts_with(p))
}
