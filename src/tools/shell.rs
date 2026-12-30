use anyhow::Result;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;

pub async fn run_command(cwd: &Path, command: &str, timeout_seconds: u64) -> Result<String> {
    let mut cmd = Command::new("sh");
    cmd.args(["-c", command])
        .current_dir(cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let dur = Duration::from_secs(timeout_seconds.clamp(1, 300));
    let output = tokio::time::timeout(dur, cmd.output()).await;

    match output {
        Ok(Ok(out)) => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            let code = out.status.code().unwrap_or(-1);
            let mut result = format!("exit_code: {}\n", code);
            if !stdout.is_empty() {
                result.push_str("--- stdout ---\n");
                result.push_str(&truncate_chars(&stdout, 12_000));
                result.push('\n');
            }
            if !stderr.is_empty() {
                result.push_str("--- stderr ---\n");
                result.push_str(&truncate_chars(&stderr, 6_000));
                result.push('\n');
            }
            Ok(result)
        }
        Ok(Err(e)) => Ok(format!("error: failed to spawn command: {}", e)),
        Err(_) => Ok(format!("error: command timed out after {}s", dur.as_secs())),
    }
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let head: String = s.chars().take(max).collect();
        format!("{}\n... (truncated)", head)
    }
}
