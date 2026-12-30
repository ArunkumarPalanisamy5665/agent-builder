use anyhow::Result;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::path::Path;
use std::sync::{Arc, Mutex};

use crate::index::store::{should_ignore_dir, SymbolIndex};

/// Starts a background filesystem watcher that incrementally updates the SQLite symbol index
/// when source files are created, modified, or removed inside `project_root`.
pub fn start_watcher(project_root: &Path, index: Arc<Mutex<SymbolIndex>>) -> Result<RecommendedWatcher> {
    let root = project_root.canonicalize().unwrap_or_else(|_| project_root.to_path_buf());
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
        let Ok(event) = res else {
            return;
        };
        if !matches!(
            event.kind,
            EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
        ) {
            return;
        }
        for path in event.paths {
            let ignored = path.components().any(|c| {
                let s = c.as_os_str().to_string_lossy();
                should_ignore_dir(&s)
            });
            if ignored {
                continue;
            }
            if let Ok(mut idx) = index.lock() {
                let _ = idx.update_file(&path);
            }
        }
    })?;

    watcher.watch(&root, RecursiveMode::Recursive)?;
    Ok(watcher)
}
