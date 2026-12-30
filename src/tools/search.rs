use anyhow::{Context, Result};
use regex::Regex;
use std::fs;
use std::path::Path;
use walkdir::WalkDir;

use crate::security::policy::resolve_confined_path;

pub fn search_text(
    project_root: &Path,
    query: &str,
    subpath: &str,
    max_results: usize,
) -> Result<String> {
    let search_root = resolve_confined_path(project_root, subpath)?;
    let canon_root = project_root.canonicalize()?;
    let re = Regex::new(query)
        .with_context(|| format!("Invalid regex pattern: `{}`", query))?;

    let mut hits = Vec::new();
    let cap = max_results.clamp(1, 200);

    for entry in WalkDir::new(&search_root)
        .into_iter()
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            !matches!(
                name.as_ref(),
                ".git" | "target" | "node_modules" | ".dart_tool" | "build" | ".master-agent"
            )
        })
        .filter_map(|e| e.ok())
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.len() > 2 * 1024 * 1024 {
            continue;
        }
        let Ok(text) = fs::read_to_string(entry.path()) else {
            continue;
        };
        let rel = entry
            .path()
            .strip_prefix(&canon_root)
            .unwrap_or(entry.path())
            .display()
            .to_string();

        for (idx, line) in text.lines().enumerate() {
            if re.is_match(line) {
                hits.push(format!("{}:{}: {}", rel, idx + 1, line.trim()));
                if hits.len() >= cap {
                    return Ok(format!("{}\n... (truncated at {} matches)", hits.join("\n"), cap));
                }
            }
        }
    }

    if hits.is_empty() {
        Ok("No matches found.".into())
    } else {
        Ok(hits.join("\n"))
    }
}
