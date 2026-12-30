use crate::orchestrator::plan::{parse_and_validate_plan, ExecutionPlan, SubTask};
use crate::providers::router::{is_daily_quota_error, ModelRouter};
use crate::providers::types::{ChatMessage, RouteCategory};

pub enum PlanDecision {
    Ready(ExecutionPlan),
    FallbackToSingle { reason: String },
    /// Daily quota is exhausted — caller must stop immediately without retrying via single agent.
    QuotaExhausted { reason: String },
}

/// Builds a strict JSON planning prompt instructing the LLM to split a task into disjoint subtasks.
pub fn build_planner_prompt(task: &str, symbol_hint: &str) -> Vec<ChatMessage> {
    let sys = "You are the master planner for master-agent. \
        Output ONLY valid JSON matching: \
        {\"summary\":\"...\",\"subtasks\":[{\"id\":\"t1\",\"title\":\"...\",\"instructions\":\"...\",\"target_files\":[\"rel/path\"],\"depends_on\":[],\"verification_cmd\":null}]}. \
        Rules: Only use relative file paths inside the repo. Do not overlap target_files unless ordered by depends_on. \
        If the task is small or touches 1 file, emit a single subtask.";
    let user = if symbol_hint.is_empty() {
        format!("Task:\n{}", task)
    } else {
        format!("Relevant symbols:\n{}\n\nTask:\n{}", symbol_hint, task)
    };
    vec![ChatMessage::system(sys), ChatMessage::user(user)]
}

/// Converts raw planner output into either a validated multi-subtask plan or a safe fallback to single agent.
pub fn classify_planner_output(raw: &str) -> PlanDecision {
    match parse_and_validate_plan(raw) {
        Ok(plan) if plan.subtasks.len() <= 1 => PlanDecision::FallbackToSingle {
            reason: "Planner produced <= 1 subtask (small task)".into(),
        },
        Ok(plan) => PlanDecision::Ready(plan),
        Err(e) => PlanDecision::FallbackToSingle {
            reason: format!("Invalid planner output ({}); falling back to single agent", e),
        },
    }
}

/// Uses a verified free-tier model via `ModelRouter` to draft an `ExecutionPlan`.
/// Any API error, invalid JSON, cycle, bad path, or small task falls back safely to single agent.
pub async fn plan_with_model(
    router: &mut ModelRouter,
    task: &str,
    symbol_hint: &str,
    override_model: Option<&str>,
) -> PlanDecision {
    let messages = build_planner_prompt(task, symbol_hint);
    match router
        .chat_stream(RouteCategory::Reasoning, &messages, &[], override_model, |_| {})
        .await
    {
        Ok(resp) => classify_planner_output(&resp.content),
        Err(e) => {
            let msg = e.to_string();
            if is_daily_quota_error(&msg) || msg.contains("daily-quota-exhausted") {
                PlanDecision::QuotaExhausted { reason: msg }
            } else {
                PlanDecision::FallbackToSingle {
                    reason: format!("Planner model call failed ({}); falling back to single agent", msg),
                }
            }
        }
    }
}

/// Deterministic mock planner for zero-quota testing of plan preview, approval, and status updates.
pub fn mock_plan_for_task(task: &str) -> PlanDecision {
    let lower = task.to_lowercase();
    if lower.contains("invalid") {
        return classify_planner_output("not valid json {{{");
    }
    if lower.contains("small") || lower.contains("typo") {
        return classify_planner_output(
            r#"{"summary":"small single-file task","subtasks":[{"id":"t1","title":"Single edit","target_files":["README.md"]}]}"#,
        );
    }
    let plan = ExecutionPlan {
        summary: format!("Mock plan for: {}", task),
        subtasks: vec![
            SubTask {
                id: "t1".into(),
                title: "Update core module".into(),
                instructions: "Simulated independent edit 1".into(),
                target_files: vec!["DEMO_A.md".into()],
                depends_on: vec![],
                verification_cmd: None,
            },
            SubTask {
                id: "t2".into(),
                title: "Update companion module".into(),
                instructions: "Simulated independent edit 2".into(),
                target_files: vec!["DEMO_B.md".into()],
                depends_on: vec![],
                verification_cmd: None,
            },
        ],
    };
    PlanDecision::Ready(plan)
}

pub fn format_plan_preview(plan: &ExecutionPlan) -> String {
    let mut lines = vec![format!("Plan: {}", plan.summary)];
    for t in &plan.subtasks {
        let deps = if t.depends_on.is_empty() {
            "none".into()
        } else {
            t.depends_on.join(", ")
        };
        lines.push(format!(
            "  - [{}] {} | files={} | deps={} | verify={}",
            t.id,
            t.title,
            t.target_files.join(", "),
            deps,
            t.verification_cmd.as_deref().unwrap_or("none")
        ));
    }
    lines.join("\n")
}
