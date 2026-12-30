use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::config::{ensure_state_dir, state_dir, AppConfig, ProviderConfig, VerificationMode};
use crate::providers::types::{DiscoveredModel, FreeStatus};
use crate::secrets::get_api_key;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveryCache {
    pub fetched_at: DateTime<Utc>,
    pub models: Vec<DiscoveredModel>,
}

#[derive(Debug, Clone)]
pub struct DiscoveryReport {
    pub provider_id: String,
    pub total_seen: usize,
    pub allowed_free: usize,
    pub blocked_unknown_or_paid: usize,
    pub skipped_reason: Option<String>,
}

/// Strict price verifier for OpenRouter-style pricing objects.
/// Returns `VerifiedApiZeroPrice` ONLY if `prompt` and `completion` are both present,
/// parse as finite numbers equal to 0.0, and optional `request`/`image` fields (if present) are also 0.0.
pub fn verify_api_pricing(pricing: Option<&Value>) -> (FreeStatus, String) {
    let Some(obj) = pricing.and_then(|v| v.as_object()) else {
        return (
            FreeStatus::UnknownPrice,
            "Blocked: missing pricing object from provider API".into(),
        );
    };

    let parse_price = |key: &str| -> Option<f64> {
        let v = obj.get(key)?;
        if let Some(n) = v.as_f64() {
            return if n.is_finite() { Some(n) } else { None };
        }
        if let Some(s) = v.as_str() {
            let n = s.trim().parse::<f64>().ok()?;
            return if n.is_finite() { Some(n) } else { None };
        }
        None
    };

    let Some(prompt_price) = parse_price("prompt") else {
        return (
            FreeStatus::UnknownPrice,
            "Blocked: missing or invalid pricing.prompt".into(),
        );
    };
    let Some(completion_price) = parse_price("completion") else {
        return (
            FreeStatus::UnknownPrice,
            "Blocked: missing or invalid pricing.completion".into(),
        );
    };

    if prompt_price != 0.0 || completion_price != 0.0 {
        return (
            FreeStatus::Paid,
            format!(
                "Blocked: non-zero pricing (prompt={}, completion={})",
                prompt_price, completion_price
            ),
        );
    }

    for extra in ["request", "image"] {
        if obj.contains_key(extra) {
            match parse_price(extra) {
                Some(0.0) => {}
                Some(p) => {
                    return (
                        FreeStatus::Paid,
                        format!("Blocked: non-zero pricing.{}={}", extra, p),
                    );
                }
                None => {
                    return (
                        FreeStatus::UnknownPrice,
                        format!("Blocked: invalid pricing.{}", extra),
                    );
                }
            }
        }
    }

    (
        FreeStatus::VerifiedApiZeroPrice,
        "Verified free via live API pricing (prompt=0, completion=0)".into(),
    )
}

/// Evaluate any model entry against the provider's strict verification mode.
pub fn evaluate_model_free_status(provider: &ProviderConfig, model_id: &str, pricing: Option<&Value>) -> (FreeStatus, String) {
    match provider.pricing_verification.mode {
        VerificationMode::ApiPricing => verify_api_pricing(pricing),
        VerificationMode::VerifiedAllowlist => {
            if provider
                .pricing_verification
                .verified_free_models
                .iter()
                .any(|m| m == model_id)
            {
                (
                    FreeStatus::VerifiedAllowlist,
                    "Allowed via explicit user-verified free allowlist".into(),
                )
            } else {
                (
                    FreeStatus::UnknownPrice,
                    "Blocked: provider API does not expose pricing and model is not in verifiedFreeModels"
                        .into(),
                )
            }
        }
        VerificationMode::LocalFree => {
            if provider.enabled {
                (
                    FreeStatus::LocalFree,
                    "Local inference (enabled explicitly)".into(),
                )
            } else {
                (
                    FreeStatus::UnknownPrice,
                    "Blocked: optional local provider is disabled by default".into(),
                )
            }
        }
    }
}

pub fn cache_path(project_root: &Path) -> PathBuf {
    state_dir(project_root).join("models_cache.json")
}

pub fn load_cached_models(project_root: &Path, cfg: &AppConfig) -> Option<Vec<DiscoveredModel>> {
    let path = cache_path(project_root);
    let raw = fs::read_to_string(path).ok()?;
    let cache: DiscoveryCache = serde_json::from_str(&raw).ok()?;
    let age = Utc::now().signed_duration_since(cache.fetched_at);
    if age.num_seconds() < 0 || age.num_seconds() as u64 > cfg.discovery_cache_ttl_seconds {
        return None;
    }
    Some(cache.models)
}

pub async fn discover_models(
    project_root: &Path,
    cfg: &AppConfig,
    force_refresh: bool,
) -> Result<(Vec<DiscoveredModel>, Vec<DiscoveryReport>)> {
    if !force_refresh {
        if let Some(cached) = load_cached_models(project_root, cfg) {
            return Ok((cached, Vec::new()));
        }
    }

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(cfg.request_timeout_seconds))
        .build()?;

    let mut all_models = Vec::new();
    let mut reports = Vec::new();

    for provider in &cfg.providers {
        if !provider.enabled {
            reports.push(DiscoveryReport {
                provider_id: provider.id.clone(),
                total_seen: 0,
                allowed_free: 0,
                blocked_unknown_or_paid: 0,
                skipped_reason: Some(if provider.optional {
                    "disabled (optional, off by default)".into()
                } else {
                    "disabled".into()
                }),
            });
            continue;
        }

        let Some(api_key) = get_api_key(&provider.api_key_env, &provider.keychain_service) else {
            reports.push(DiscoveryReport {
                provider_id: provider.id.clone(),
                total_seen: 0,
                allowed_free: 0,
                blocked_unknown_or_paid: 0,
                skipped_reason: Some(format!("missing API key ({})", provider.api_key_env)),
            });
            continue;
        };

        let mut req = client.get(&provider.models_url);
        if !api_key.is_empty() {
            req = req.bearer_auth(&api_key);
        }
        for (k, v) in &provider.default_headers {
            req = req.header(k, v);
        }

        let resp = match req.send().await {
            Ok(r) => r,
            Err(e) => {
                reports.push(DiscoveryReport {
                    provider_id: provider.id.clone(),
                    total_seen: 0,
                    allowed_free: 0,
                    blocked_unknown_or_paid: 0,
                    skipped_reason: Some(format!("request failed: {}", e)),
                });
                continue;
            }
        };

        if !resp.status().is_success() {
            reports.push(DiscoveryReport {
                provider_id: provider.id.clone(),
                total_seen: 0,
                allowed_free: 0,
                blocked_unknown_or_paid: 0,
                skipped_reason: Some(format!("HTTP {}", resp.status())),
            });
            continue;
        }

        let body: Value = resp
            .json()
            .await
            .with_context(|| format!("Invalid JSON from {}", provider.models_url))?;

        let items = body
            .get("data")
            .and_then(|v| v.as_array())
            .or_else(|| body.get("models").and_then(|v| v.as_array()))
            .cloned()
            .unwrap_or_default();

        let mut total_seen = 0usize;
        let mut allowed_free = 0usize;
        let mut blocked = 0usize;

        for item in items {
            let model_id = item
                .get("id")
                .or_else(|| item.get("name"))
                .and_then(|v| v.as_str())
                .map(|s| s.strip_prefix("models/").unwrap_or(s).to_string());
            let Some(model_id) = model_id else {
                continue;
            };
            total_seen += 1;

            let lower_id = model_id.to_lowercase();
            if provider
                .blocked_model_patterns
                .iter()
                .any(|p| lower_id.contains(&p.to_lowercase()))
            {
                blocked += 1;
                continue;
            }

            let pricing = item.get("pricing");
            let (free_status, verification_note) =
                evaluate_model_free_status(provider, &model_id, pricing);

            if !free_status.is_allowed_in_strict_free() {
                blocked += 1;
                continue;
            }

            let context_length = item
                .get("context_length")
                .or_else(|| item.get("inputTokenLimit"))
                .and_then(|v| v.as_u64())
                .unwrap_or(32_768) as usize;

            let supports_tools = item
                .get("supported_parameters")
                .and_then(|v| v.as_array())
                .map(|arr| arr.iter().any(|p| p.as_str() == Some("tools")))
                .unwrap_or(true);

            allowed_free += 1;
            all_models.push(DiscoveredModel {
                provider_id: provider.id.clone(),
                model_id,
                context_length,
                supports_tools,
                free_status,
                verification_note,
            });
        }

        reports.push(DiscoveryReport {
            provider_id: provider.id.clone(),
            total_seen,
            allowed_free,
            blocked_unknown_or_paid: blocked,
            skipped_reason: None,
        });
    }

    if !all_models.is_empty() {
        let _ = ensure_state_dir(project_root);
        let path = cache_path(project_root);
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let cache = DiscoveryCache {
            fetched_at: Utc::now(),
            models: all_models.clone(),
        };
        let _ = fs::write(&path, serde_json::to_string_pretty(&cache)?);
    }

    Ok((all_models, reports))
}
