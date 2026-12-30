use anyhow::{Context, Result};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Instant, UNIX_EPOCH};
use walkdir::WalkDir;

use crate::config::state_dir;
use crate::index::parser::{extract_symbols, SupportedLang};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SymbolRecord {
    pub file_path: String,
    pub name: String,
    pub kind: String,
    pub language: String,
    pub start_line: usize,
    pub end_line: usize,
    pub signature: String,
}

#[derive(Debug, Clone)]
pub struct SyncReport {
    pub indexed_files: usize,
    pub skipped_unchanged: usize,
    pub removed_files: usize,
    pub total_symbols: usize,
    pub elapsed_ms: u128,
}

#[derive(Debug, Clone)]
pub struct IndexStats {
    pub total_files: usize,
    pub total_symbols: usize,
    pub by_language: BTreeMap<String, usize>,
}

pub struct SymbolIndex {
    root: PathBuf,
    db_path: PathBuf,
    conn: Connection,
}

pub fn should_ignore_dir(name: &str) -> bool {
    matches!(
        name,
        ".git" | "target" | "node_modules" | ".dart_tool" | "build" | ".master-agent" | ".gradle"
    )
}

impl SymbolIndex {
    pub fn open(project_root: &Path) -> Result<Self> {
        let canon_root = project_root
            .canonicalize()
            .unwrap_or_else(|_| project_root.to_path_buf());
        let sdir = state_dir(&canon_root);
        fs::create_dir_all(&sdir)?;
        let db_path = sdir.join("symbols.db");
        let conn = Connection::open(&db_path)
            .with_context(|| format!("Failed to open symbol index DB at {}", db_path.display()))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             CREATE TABLE IF NOT EXISTS files (
                 path TEXT PRIMARY KEY,
                 mtime_secs INTEGER NOT NULL,
                 size_bytes INTEGER NOT NULL,
                 language TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS symbols (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 file_path TEXT NOT NULL,
                 name TEXT NOT NULL,
                 kind TEXT NOT NULL,
                 language TEXT NOT NULL,
                 start_line INTEGER NOT NULL,
                 end_line INTEGER NOT NULL,
                 signature TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_symbols_name ON symbols(name);
             CREATE INDEX IF NOT EXISTS idx_symbols_file ON symbols(file_path);",
        )?;

        Ok(Self {
            root: canon_root,
            db_path,
            conn,
        })
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn sync(&mut self) -> Result<SyncReport> {
        let started = Instant::now();
        let mut existing: HashMap<String, (i64, u64)> = HashMap::new();
        {
            let mut stmt = self
                .conn
                .prepare("SELECT path, mtime_secs, size_bytes FROM files")?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    (row.get::<_, i64>(1)?, row.get::<_, u64>(2)?),
                ))
            })?;
            for r in rows {
                let (p, meta) = r?;
                existing.insert(p, meta);
            }
        }

        let mut seen = HashSet::new();
        let mut indexed_files = 0usize;
        let mut skipped_unchanged = 0usize;

        for entry in WalkDir::new(&self.root)
            .into_iter()
            .filter_entry(|e| {
                if e.depth() == 0 {
                    return true;
                }
                if e.file_type().is_dir() {
                    let name = e.file_name().to_string_lossy();
                    return !should_ignore_dir(&name);
                }
                true
            })
            .filter_map(|e| e.ok())
        {
            if !entry.file_type().is_file() {
                continue;
            }
            let Some(lang) = SupportedLang::from_path(entry.path()) else {
                continue;
            };
            let rel = entry
                .path()
                .strip_prefix(&self.root)
                .unwrap_or(entry.path())
                .to_string_lossy()
                .to_string();
            seen.insert(rel.clone());

            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            let size = meta.len();

            if existing.get(&rel) == Some(&(mtime, size)) {
                skipped_unchanged += 1;
                continue;
            }

            if self.index_file_internal(entry.path(), &rel, lang.as_str(), mtime, size)? {
                indexed_files += 1;
            }
        }

        let mut removed_files = 0usize;
        for old_path in existing.keys() {
            if !seen.contains(old_path) {
                self.remove_rel_path(old_path)?;
                removed_files += 1;
            }
        }

        let stats = self.stats()?;
        Ok(SyncReport {
            indexed_files,
            skipped_unchanged,
            removed_files,
            total_symbols: stats.total_symbols,
            elapsed_ms: started.elapsed().as_millis(),
        })
    }

    pub fn update_file(&mut self, abs_path: &Path) -> Result<bool> {
        let Ok(rel_path) = abs_path.strip_prefix(&self.root) else {
            return Ok(false);
        };
        let rel = rel_path.to_string_lossy().to_string();
        if !abs_path.exists() {
            self.remove_rel_path(&rel)?;
            return Ok(true);
        }
        let Some(lang) = SupportedLang::from_path(abs_path) else {
            return Ok(false);
        };
        let meta = fs::metadata(abs_path)?;
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let size = meta.len();
        self.index_file_internal(abs_path, &rel, lang.as_str(), mtime, size)
    }

    fn index_file_internal(
        &mut self,
        abs_path: &Path,
        rel: &str,
        lang: &str,
        mtime: i64,
        size: u64,
    ) -> Result<bool> {
        if size > 2 * 1024 * 1024 {
            return Ok(false);
        }
        let Ok(content) = fs::read_to_string(abs_path) else {
            return Ok(false);
        };
        let syms = extract_symbols(abs_path, &content);
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM symbols WHERE file_path = ?1", params![rel])?;
        tx.execute(
            "INSERT OR REPLACE INTO files (path, mtime_secs, size_bytes, language) VALUES (?1, ?2, ?3, ?4)",
            params![rel, mtime, size, lang],
        )?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO symbols (file_path, name, kind, language, start_line, end_line, signature)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )?;
            for s in syms {
                stmt.execute(params![
                    rel,
                    s.name,
                    s.kind,
                    s.language,
                    s.start_line as i64,
                    s.end_line as i64,
                    s.signature
                ])?;
            }
        }
        tx.commit()?;
        Ok(true)
    }

    fn remove_rel_path(&mut self, rel: &str) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM symbols WHERE file_path = ?1", params![rel])?;
        tx.execute("DELETE FROM files WHERE path = ?1", params![rel])?;
        tx.commit()?;
        Ok(())
    }

    pub fn search(
        &self,
        query: &str,
        kind: Option<&str>,
        language: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SymbolRecord>> {
        let like = format!("%{}%", query.to_lowercase());
        let cap = limit.clamp(1, 100) as i64;
        let kind_val = kind.map(|k| k.to_lowercase());
        let lang_val = language.map(|l| l.to_lowercase());

        let mut stmt = self.conn.prepare(
            "SELECT file_path, name, kind, language, start_line, end_line, signature
             FROM symbols
             WHERE lower(name) LIKE ?1
               AND (?2 IS NULL OR lower(kind) = ?2)
               AND (?3 IS NULL OR lower(language) = ?3)
             ORDER BY
               CASE WHEN lower(name) = lower(?4) THEN 0 ELSE 1 END,
               file_path, start_line
             LIMIT ?5",
        )?;

        let rows = stmt.query_map(params![like, kind_val, lang_val, query, cap], |row| {
            Ok(SymbolRecord {
                file_path: row.get(0)?,
                name: row.get(1)?,
                kind: row.get(2)?,
                language: row.get(3)?,
                start_line: row.get::<_, i64>(4)? as usize,
                end_line: row.get::<_, i64>(5)? as usize,
                signature: row.get(6)?,
            })
        })?;

        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn stats(&self) -> Result<IndexStats> {
        let total_files: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM files", [], |r| r.get(0))?;
        let total_symbols: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM symbols", [], |r| r.get(0))?;
        let mut by_language = BTreeMap::new();
        let mut stmt = self
            .conn
            .prepare("SELECT language, COUNT(*) FROM symbols GROUP BY language ORDER BY language")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        for r in rows {
            let (lang, count) = r?;
            by_language.insert(lang, count as usize);
        }
        Ok(IndexStats {
            total_files: total_files as usize,
            total_symbols: total_symbols as usize,
            by_language,
        })
    }
}
