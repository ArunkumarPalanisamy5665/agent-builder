use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SubTask {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub instructions: String,
    #[serde(default)]
    pub target_files: Vec<String>,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub verification_cmd: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExecutionPlan {
    #[serde(default)]
    pub summary: String,
    pub subtasks: Vec<SubTask>,
}

fn strip_code_fence(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("```json") {
        return rest.trim().strip_suffix("```").unwrap_or(rest).trim();
    }
    if let Some(rest) = trimmed.strip_prefix("```") {
        return rest.trim().strip_suffix("```").unwrap_or(rest).trim();
    }
    trimmed
}

fn is_safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 40
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

pub fn parse_and_validate_plan(raw: &str) -> Result<ExecutionPlan> {
    let clean = strip_code_fence(raw);
    let plan: ExecutionPlan = serde_json::from_str(clean)
        .with_context(|| "Planner output is not valid ExecutionPlan JSON")?;

    let mut seen_ids = HashSet::new();
    for t in &plan.subtasks {
        if !is_safe_id(&t.id) {
            bail!("Invalid subtask id `{}` (must be [a-zA-Z0-9_-]{{1,40}})", t.id);
        }
        if !seen_ids.insert(t.id.clone()) {
            bail!("Duplicate subtask id `{}` in plan", t.id);
        }
        for f in &t.target_files {
            if f.contains("..") || f.starts_with('/') {
                bail!(
                    "Untrusted planner output: subtask `{}` references disallowed path `{}`",
                    t.id,
                    f
                );
            }
        }
    }

    for t in &plan.subtasks {
        for dep in &t.depends_on {
            if dep == &t.id {
                bail!("Subtask `{}` cannot depend on itself", t.id);
            }
            if !seen_ids.contains(dep) {
                bail!("Subtask `{}` depends on unknown id `{}`", t.id, dep);
            }
        }
    }

    // Verify DAG is acyclic by building waves.
    let _ = build_waves(&plan)?;
    Ok(plan)
}

fn files_overlap(a: &[String], b: &[String]) -> bool {
    if a.is_empty() || b.is_empty() {
        // Conservative: unknown target files cannot run in parallel safely.
        return true;
    }
    let set_a: HashSet<&str> = a.iter().map(|s| s.as_str()).collect();
    b.iter().any(|s| set_a.contains(s.as_str()))
}

/// Groups subtasks into execution waves.
/// Within a single wave, subtasks have NO dependency edges AND NO overlapping `target_files`.
pub fn build_waves(plan: &ExecutionPlan) -> Result<Vec<Vec<SubTask>>> {
    let mut remaining: HashMap<String, SubTask> = plan
        .subtasks
        .iter()
        .cloned()
        .map(|t| (t.id.clone(), t))
        .collect();
    let mut done: HashSet<String> = HashSet::new();
    let mut waves: Vec<Vec<SubTask>> = Vec::new();

    while !remaining.is_empty() {
        let mut ready: Vec<SubTask> = remaining
            .values()
            .filter(|t| t.depends_on.iter().all(|d| done.contains(d)))
            .cloned()
            .collect();
        if ready.is_empty() {
            bail!("Cycle detected in planner subtask dependencies");
        }
        ready.sort_by(|a, b| a.id.cmp(&b.id));

        let mut wave: Vec<SubTask> = Vec::new();
        for cand in ready {
            let conflicts = wave
                .iter()
                .any(|picked| files_overlap(&picked.target_files, &cand.target_files));
            if !conflicts {
                wave.push(cand);
            }
        }

        if wave.is_empty() {
            bail!("Unable to schedule wave for remaining subtasks");
        }

        for t in &wave {
            remaining.remove(&t.id);
            done.insert(t.id.clone());
        }
        waves.push(wave);
    }

    Ok(waves)
}
