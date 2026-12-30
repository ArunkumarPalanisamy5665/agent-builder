use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::config::ensure_state_dir;

pub enum MergeOutcome {
    Merged,
    Conflict { files: Vec<String> },
}

pub fn is_path_ignored_worktree(path: &Path) -> bool {
    path.components()
        .any(|c| c.as_os_str() == ".master-agent")
}

/// Checks if the user's repository has uncommitted changes.
/// Stops cleanly and reports them — NEVER stashes, resets, or discards user edits.
pub fn ensure_clean_repo(repo_root: &Path) -> Result<()> {
    let out = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(repo_root)
        .output()
        .context("Failed to run `git status --porcelain`")?;
    if !out.status.success() {
        bail!(
            "Not a valid git repository at {}: {}",
            repo_root.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let dirty = String::from_utf8_lossy(&out.stdout);
    let dirty = dirty.trim();
    if !dirty.is_empty() {
        bail!(
            "Repository has uncommitted changes. Worktrees will NOT contain them. Please commit or handle them yourself (master-agent never stashes, resets, or discards your changes):\n{}",
            dirty
        );
    }
    Ok(())
}

pub fn current_branch(repo_root: &Path) -> Result<String> {
    let out = Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(repo_root)
        .output()
        .context("Failed to read current git branch")?;
    if !out.status.success() {
        bail!(
            "Cannot determine current branch: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub fn worktrees_root(repo_root: &Path, run_id: &str) -> Result<PathBuf> {
    let sdir = ensure_state_dir(repo_root)?;
    let dir = sdir.join("worktrees").join(run_id);
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

pub fn create_worktree(
    repo_root: &Path,
    run_id: &str,
    task_id: &str,
    base_ref: &str,
) -> Result<(PathBuf, String)> {
    let base = worktrees_root(repo_root, run_id)?;
    let wt_path = base.join(task_id);
    let branch = format!("ma/{}/{}", run_id, task_id);

    let out = Command::new("git")
        .args([
            "worktree",
            "add",
            "-b",
            &branch,
            &wt_path.to_string_lossy(),
            base_ref,
        ])
        .current_dir(repo_root)
        .output()
        .context("Failed to execute `git worktree add`")?;
    if !out.status.success() {
        bail!(
            "git worktree add failed for `{}`: {}",
            task_id,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok((wt_path, branch))
}

pub fn commit_worktree(wt_path: &Path, message: &str) -> Result<bool> {
    let status = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(wt_path)
        .output()?;
    if String::from_utf8_lossy(&status.stdout).trim().is_empty() {
        return Ok(false);
    }
    let add = Command::new("git")
        .args(["add", "-A"])
        .current_dir(wt_path)
        .output()?;
    if !add.status.success() {
        bail!("git add failed: {}", String::from_utf8_lossy(&add.stderr));
    }
    let commit = Command::new("git")
        .args(["commit", "-m", message])
        .current_dir(wt_path)
        .output()?;
    if !commit.status.success() {
        bail!(
            "git commit failed: {}",
            String::from_utf8_lossy(&commit.stderr)
        );
    }
    Ok(true)
}

pub fn merge_branch_into_worktree(wt_path: &Path, branch: &str, msg: &str) -> Result<MergeOutcome> {
    let out = Command::new("git")
        .args(["merge", "--no-ff", "-m", msg, branch])
        .current_dir(wt_path)
        .output()
        .context("Failed to execute `git merge`")?;

    if out.status.success() {
        return Ok(MergeOutcome::Merged);
    }

    let unmerged = Command::new("git")
        .args(["diff", "--name-only", "--diff-filter=U"])
        .current_dir(wt_path)
        .output()
        .ok()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    // Always abort conflicting merge cleanly so the worktree stays uncorrupted.
    let _ = Command::new("git")
        .args(["merge", "--abort"])
        .current_dir(wt_path)
        .output();

    Ok(MergeOutcome::Conflict { files: unmerged })
}

/// Removes a worktree and its branch ONLY when `cleanly_merged == true`.
/// Never deletes unmerged, conflicted, or failed worktrees automatically.
pub fn remove_worktree_if_merged(
    repo_root: &Path,
    wt_path: &Path,
    branch: &str,
    cleanly_merged: bool,
) -> Result<bool> {
    if !cleanly_merged {
        return Ok(false);
    }
    let rm = Command::new("git")
        .args(["worktree", "remove", &wt_path.to_string_lossy()])
        .current_dir(repo_root)
        .output()?;
    if !rm.status.success() {
        return Ok(false);
    }
    let _ = Command::new("git")
        .args(["branch", "-d", branch])
        .current_dir(repo_root)
        .output();
    Ok(true)
}
