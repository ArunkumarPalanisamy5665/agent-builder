use anyhow::{bail, Context, Result};
use similar::TextDiff;
use std::fs;
use std::path::Path;

use crate::security::policy::resolve_confined_path;
use crate::storage::snapshots::SnapshotStore;

pub fn read_file(
    project_root: &Path,
    path: &str,
    start_line: Option<usize>,
    end_line: Option<usize>,
) -> Result<String> {
    let resolved = resolve_confined_path(project_root, path)?;
    let content = fs::read_to_string(&resolved)
        .with_context(|| format!("Failed to read {}", resolved.display()))?;
    let lines: Vec<&str> = content.lines().collect();
    let total = lines.len();
    let start = start_line.unwrap_or(1).max(1);
    let end = end_line.unwrap_or(total.min(start + 299)).min(total);
    if start > total && total > 0 {
        bail!("start_line {} exceeds total lines ({})", start, total);
    }

    let mut out = format!("File: {} (lines {}-{} of {})\n", path, start, end, total);
    if total > 0 {
        for (idx, line) in lines[start - 1..end].iter().enumerate() {
            out.push_str(&format!("{:>5}: {}\n", start + idx, line));
        }
    }
    Ok(out)
}

pub fn list_dir(project_root: &Path, path: &str) -> Result<String> {
    let resolved = resolve_confined_path(project_root, path)?;
    let mut entries = Vec::new();
    for entry in fs::read_dir(&resolved)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if name == ".git" || name == "target" || name == "node_modules" {
            continue;
        }
        let kind = if entry.file_type()?.is_dir() { "/" } else { "" };
        entries.push(format!("{}{}", name, kind));
    }
    entries.sort();
    Ok(entries.join("\n"))
}

pub fn preview_edit_diff(project_root: &Path, path: &str, target: &str, replacement: &str) -> Result<String> {
    let resolved = resolve_confined_path(project_root, path)?;
    let old = fs::read_to_string(&resolved)
        .with_context(|| format!("Failed to read {}", resolved.display()))?;
    let matches = old.matches(target).count();
    if matches == 0 {
        bail!("Target text not found in `{}`", path);
    }
    if matches > 1 {
        bail!(
            "Target text matched {} times in `{}`; include more surrounding context to make it unique.",
            matches,
            path
        );
    }
    let new = old.replacen(target, replacement, 1);
    let diff = TextDiff::from_lines(&old, &new)
        .unified_diff()
        .context_radius(3)
        .header(&format!("a/{}", path), &format!("b/{}", path))
        .to_string();
    Ok(diff)
}

pub fn edit_file(
    project_root: &Path,
    path: &str,
    target: &str,
    replacement: &str,
) -> Result<(String, String)> {
    let resolved = resolve_confined_path(project_root, path)?;
    let old = fs::read_to_string(&resolved)
        .with_context(|| format!("Failed to read {}", resolved.display()))?;
    let matches = old.matches(target).count();
    if matches == 0 {
        bail!("Target text not found in `{}`", path);
    }
    if matches > 1 {
        bail!(
            "Target text matched {} times in `{}`; include more context.",
            matches,
            path
        );
    }
    let new = old.replacen(target, replacement, 1);

    let snapshots = SnapshotStore::new(project_root);
    let snap = snapshots.capture(&resolved, &format!("edit_file {}", path))?;

    fs::write(&resolved, &new)?;
    let diff = TextDiff::from_lines(&old, &new)
        .unified_diff()
        .context_radius(3)
        .header(&format!("a/{}", path), &format!("b/{}", path))
        .to_string();
    Ok((snap.id, diff))
}

pub fn write_file(project_root: &Path, path: &str, content: &str) -> Result<String> {
    let resolved = resolve_confined_path(project_root, path)?;
    if let Some(parent) = resolved.parent() {
        fs::create_dir_all(parent)?;
    }
    let snapshots = SnapshotStore::new(project_root);
    let snap = snapshots.capture(&resolved, &format!("write_file {}", path))?;
    fs::write(&resolved, content)?;
    Ok(snap.id)
}
