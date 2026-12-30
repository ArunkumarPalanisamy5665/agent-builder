use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppConfig {
    pub schema_version: u32,
    pub discovery_cache_ttl_seconds: u64,
    pub strict_free_only: bool,
    pub request_timeout_seconds: u64,
    pub max_retries_per_model: u32,
    pub default_cooldown_seconds: u64,
    pub quota_exhausted_cooldown_seconds: u64,
    pub max_agent_steps: usize,
    #[serde(default = "default_max_task_tokens")]
    pub max_task_tokens: usize,
    #[serde(default = "default_compaction_threshold_tokens")]
    pub compaction_threshold_tokens: usize,
    #[serde(default = "default_max_tool_output_chars")]
    pub max_tool_output_chars: usize,
    #[serde(default = "default_compaction_trigger_ratio")]
    pub compaction_trigger_ratio: f64,
    #[serde(default = "default_keep_recent_messages")]
    pub keep_recent_messages: usize,
    pub providers: Vec<ProviderConfig>,
    pub routing: HashMap<String, RouteRule>,
}

fn default_max_task_tokens() -> usize {
    24_000
}
fn default_compaction_threshold_tokens() -> usize {
    0
}
fn default_max_tool_output_chars() -> usize {
    8_000
}
fn default_compaction_trigger_ratio() -> f64 {
    0.75
}
fn default_keep_recent_messages() -> usize {
    6
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderConfig {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    #[serde(default)]
    pub optional: bool,
    pub base_url: String,
    pub models_url: String,
    pub api_key_env: String,
    pub keychain_service: String,
    pub pricing_verification: PricingVerificationConfig,
    #[serde(default)]
    pub default_headers: HashMap<String, String>,
    #[serde(default)]
    pub preferred_families: Vec<String>,
    #[serde(default)]
    pub blocked_model_patterns: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PricingVerificationConfig {
    pub mode: VerificationMode,
    #[serde(default)]
    pub verified_free_models: Vec<String>,
    #[serde(default)]
    pub notes: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationMode {
    /// Requires explicit numeric pricing fields from provider /models API to all equal 0.
    ApiPricing,
    /// Blocks all models unless explicitly listed in `verifiedFreeModels`.
    VerifiedAllowlist,
    /// Localhost-only inference (e.g. Ollama, disabled by default).
    LocalFree,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteRule {
    pub provider_priority: Vec<String>,
    pub min_context_tokens: usize,
    pub require_tools: bool,
}

impl AppConfig {
    pub fn load(config_path: Option<&Path>) -> Result<Self> {
        let path = match config_path {
            Some(p) => p.to_path_buf(),
            None => default_config_path()?,
        };
        let content = fs::read_to_string(&path)
            .with_context(|| format!("Failed to read config file at {}", path.display()))?;
        let mut cfg: AppConfig = serde_json::from_str(&content)
            .with_context(|| format!("Failed to parse JSON config at {}", path.display()))?;

        // Enforce strict free-tier invariant in Phase 1 regardless of accidental edits.
        cfg.strict_free_only = true;
        Ok(cfg)
    }

    pub fn provider(&self, id: &str) -> Option<&ProviderConfig> {
        self.providers.iter().find(|p| p.id == id)
    }
}

pub fn default_config_path() -> Result<PathBuf> {
    let cwd_candidate = PathBuf::from("config/providers.json");
    if cwd_candidate.exists() {
        return Ok(cwd_candidate);
    }
    let exe_candidate = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("config/providers.json")));
    if let Some(c) = exe_candidate {
        if c.exists() {
            return Ok(c);
        }
    }
    anyhow::bail!(
        "Could not locate config/providers.json. Pass --config <path> or run from the master-agent directory."
    )
}

pub fn state_dir(project_root: &Path) -> PathBuf {
    project_root.join(".master-agent")
}

/// Creates `.master-agent/` and writes a `.gitignore` containing `*` inside it
/// so state files (SQLite index, snapshots, cache, chat history, cooldowns)
/// are never accidentally committed in any target project.
pub fn ensure_state_dir(project_root: &Path) -> Result<PathBuf> {
    let dir = state_dir(project_root);
    fs::create_dir_all(&dir)?;
    let gitignore = dir.join(".gitignore");
    if !gitignore.exists() {
        fs::write(&gitignore, "*\n")?;
    }
    Ok(dir)
}
