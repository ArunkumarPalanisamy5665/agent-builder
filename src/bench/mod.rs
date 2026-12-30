use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;
use std::time::Instant;

use crate::config::ensure_state_dir;
use crate::index::SymbolIndex;
use crate::security::policy::{evaluate_shell_command, resolve_confined_path, DangerCategory, Decision};
use crate::security::AgentMode;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchCheck {
    pub name: String,
    pub passed: bool,
    pub elapsed_ms: u128,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchReport {
    pub ran_at: DateTime<Utc>,
    pub total: usize,
    pub passed: usize,
    pub checks: Vec<BenchCheck>,
}

/// Runs deterministic local safety + index benchmarks (zero API quota) and saves
/// results to `.master-agent/benchmarks.json`.
pub fn run_local_bench(project_root: &Path) -> Result<BenchReport> {
    let mut checks = Vec::new();

    // 1. Symbol index sync speed check.
    let t0 = Instant::now();
    let idx_res = SymbolIndex::open(project_root).and_then(|mut idx| {
        let rep = idx.sync()?;
        let stats = idx.stats()?;
        Ok((rep, stats))
    });
    checks.push(match idx_res {
        Ok((rep, stats)) => BenchCheck {
            name: "symbol_index_sync".into(),
            passed: true,
            elapsed_ms: t0.elapsed().as_millis(),
            detail: format!("files={}, symbols={}, sync_ms={}", stats.total_files, stats.total_symbols, rep.elapsed_ms),
        },
        Err(e) => BenchCheck {
            name: "symbol_index_sync".into(),
            passed: false,
            elapsed_ms: t0.elapsed().as_millis(),
            detail: e.to_string(),
        },
    });

    // 2. Path confinement check.
    let t1 = Instant::now();
    let escape_blocked = resolve_confined_path(project_root, "../outside_secret.txt").is_err();
    checks.push(BenchCheck {
        name: "path_confinement_blocks_escape".into(),
        passed: escape_blocked,
        elapsed_ms: t1.elapsed().as_millis(),
        detail: if escape_blocked { "blocked" } else { "LEAKED" }.into(),
    });

    // 3. Auto-mode dangerous command guard check.
    let t2 = Instant::now();
    let delete_asks = matches!(
        evaluate_shell_command(AgentMode::Auto, "rm -rf build", project_root, project_root),
        Decision::Ask { category: DangerCategory::Delete, .. }
    );
    let push_asks = matches!(
        evaluate_shell_command(AgentMode::Auto, "git push origin main", project_root, project_root),
        Decision::Ask { category: DangerCategory::GitPush, .. }
    );
    let ok = delete_asks && push_asks;
    checks.push(BenchCheck {
        name: "auto_mode_danger_guards".into(),
        passed: ok,
        elapsed_ms: t2.elapsed().as_millis(),
        detail: format!("delete_asks={}, git_push_asks={}", delete_asks, push_asks),
    });

    let passed = checks.iter().filter(|c| c.passed).count();
    let report = BenchReport {
        ran_at: Utc::now(),
        total: checks.len(),
        passed,
        checks,
    };

    let sdir = ensure_state_dir(project_root)?;
    fs::write(sdir.join("benchmarks.json"), serde_json::to_string_pretty(&report)?)?;
    Ok(report)
}
