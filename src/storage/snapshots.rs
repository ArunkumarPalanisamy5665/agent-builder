use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

use crate::config::{ensure_state_dir, state_dir};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotRecord {
    pub id: String,
    pub created_at: DateTime<Utc>,
    pub target_path: PathBuf,
    pub existed_before: bool,
    pub backup_file: Option<PathBuf>,
    pub reason: String,
}

pub struct SnapshotStore {
    root: PathBuf,
    dir: PathBuf,
}

impl SnapshotStore {
    pub fn new(project_root: &Path) -> Self {
        let dir = state_dir(project_root).join("snapshots");
        Self {
            root: project_root.to_path_buf(),
            dir,
        }
    }

    pub fn capture(&self, target_path: &Path, reason: &str) -> Result<SnapshotRecord> {
        let _ = ensure_state_dir(&self.root)?;
        fs::create_dir_all(&self.dir)?;
        let id = Uuid::new_v4().to_string();
        let existed_before = target_path.exists();
        let backup_file = if existed_before {
            let backup_path = self.dir.join(format!("{}.bak", id));
            fs::copy(target_path, &backup_path).with_context(|| {
                format!(
                    "Failed to snapshot {} to {}",
                    target_path.display(),
                    backup_path.display()
                )
            })?;
            Some(backup_path)
        } else {
            None
        };

        let record = SnapshotRecord {
            id: id.clone(),
            created_at: Utc::now(),
            target_path: target_path.to_path_buf(),
            existed_before,
            backup_file,
            reason: reason.to_string(),
        };

        let meta_path = self.dir.join(format!("{}.json", id));
        fs::write(&meta_path, serde_json::to_string_pretty(&record)?)?;
        Ok(record)
    }

    pub fn list(&self) -> Result<Vec<SnapshotRecord>> {
        if !self.dir.exists() {
            return Ok(Vec::new());
        }
        let mut records = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("json") {
                let raw = fs::read_to_string(&path)?;
                if let Ok(rec) = serde_json::from_str::<SnapshotRecord>(&raw) {
                    records.push(rec);
                }
            }
        }
        records.sort_by_key(|a| std::cmp::Reverse(a.created_at));
        Ok(records)
    }

    pub fn rollback(&self, snapshot_id: Option<&str>) -> Result<SnapshotRecord> {
        let records = self.list()?;
        let rec = match snapshot_id {
            Some(id) => records
                .into_iter()
                .find(|r| r.id == id || r.id.starts_with(id))
                .with_context(|| format!("Snapshot '{}' not found", id))?,
            None => records
                .into_iter()
                .next()
                .context("No snapshots available to rollback")?,
        };

        let canon_root = self.root.canonicalize()?;
        if !rec.target_path.starts_with(&canon_root) {
            bail!(
                "Refusing to rollback path outside project root: {}",
                rec.target_path.display()
            );
        }

        if rec.existed_before {
            let bak = rec
                .backup_file
                .as_ref()
                .context("Snapshot metadata missing backup_file")?;
            if let Some(parent) = rec.target_path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(bak, &rec.target_path)?;
        } else if rec.target_path.exists() {
            fs::remove_file(&rec.target_path)?;
        }

        Ok(rec)
    }
}
