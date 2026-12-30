use anyhow::Result;
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use thiserror::Error;

use crate::agent::context::{estimate_messages_tokens, estimate_tokens};
use crate::config::{AppConfig, ProviderConfig};
use crate::providers::types::{
    ChatMessage, DiscoveredModel, RouteCategory, StreamResponse, TokenUsage, ToolCall,
    ToolCallFunction, ToolDefinition,
};
use crate::secrets::get_api_key;

#[derive(Debug, Error)]
pub enum RouterError {
    #[error("No verified free-tier models are currently available for category {0}. Paid and unknown-price models are strictly blocked. Set OPENROUTER_API_KEY (or verify allowlist models) and run `master-agent models --refresh`.")]
    NoFreeModelAvailable(String),
    #[error("All verified free-tier models failed or are on cooldown: {0}")]
    FreeQuotaExhausted(String),
}

pub fn is_daily_quota_error(msg: &str) -> bool {
    let lower = msg.to_lowercase();
    lower.contains("free-models-per-day") || lower.contains("free_daily_limit")
}

pub struct ModelRouter {
    cfg: AppConfig,
    client: reqwest::Client,
    models: Vec<DiscoveredModel>,
    cooldowns: HashMap<String, Instant>,
    persisted_cooldowns: HashMap<String, DateTime<Utc>>,
    cooldown_file: Option<PathBuf>,
}

impl ModelRouter {
    pub fn new(cfg: AppConfig, models: Vec<DiscoveredModel>) -> Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(cfg.request_timeout_seconds))
            .build()?;
        Ok(Self {
            cfg,
            client,
            models,
            cooldowns: HashMap::new(),
            persisted_cooldowns: HashMap::new(),
            cooldown_file: None,
        })
    }

    pub fn with_cooldown_file(mut self, path: PathBuf) -> Self {
        self.cooldown_file = Some(path.clone());
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(map) = serde_json::from_str::<HashMap<String, DateTime<Utc>>>(&raw) {
                let now = Utc::now();
                for (k, until) in map {
                    if until > now {
                        let secs = (until - now).num_seconds().max(0) as u64;
                        self.persisted_cooldowns.insert(k.clone(), until);
                        self.cooldowns.insert(k, Instant::now() + Duration::from_secs(secs));
                    }
                }
            }
        }
        self
    }

    pub fn record_cooldown(&mut self, key: String, dur: Duration) {
        self.cooldowns.insert(key.clone(), Instant::now() + dur);
        let until = Utc::now() + chrono::Duration::seconds(dur.as_secs() as i64);
        self.persisted_cooldowns.insert(key, until);
        self.save_cooldowns();
    }

    pub fn active_cooldowns(&self) -> HashMap<String, DateTime<Utc>> {
        let now = Utc::now();
        self.persisted_cooldowns
            .iter()
            .filter(|(_, until)| **until > now)
            .map(|(k, v)| (k.clone(), *v))
            .collect()
    }

    fn save_cooldowns(&self) {
        let Some(ref path) = self.cooldown_file else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let active = self.active_cooldowns();
        if let Ok(json_str) = serde_json::to_string_pretty(&active) {
            let _ = fs::write(path, json_str);
        }
    }

    pub fn load_active_cooldowns(path: &Path) -> HashMap<String, DateTime<Utc>> {
        let Ok(raw) = fs::read_to_string(path) else {
            return HashMap::new();
        };
        let Ok(map) = serde_json::from_str::<HashMap<String, DateTime<Utc>>>(&raw) else {
            return HashMap::new();
        };
        let now = Utc::now();
        map.into_iter().filter(|(_, until)| *until > now).collect()
    }

    pub fn candidates_for(&self, category: RouteCategory) -> Vec<DiscoveredModel> {
        let rule = self.cfg.routing.get(category.as_key());
        let mut eligible: Vec<DiscoveredModel> = self
            .models
            .iter()
            .filter(|m| m.free_status.is_allowed_in_strict_free())
            .filter(|m| {
                let key = format!("{}:{}", m.provider_id, m.model_id);
                self.cooldowns
                    .get(&key)
                    .map(|until| Instant::now() >= *until)
                    .unwrap_or(true)
            })
            .filter(|m| match rule {
                Some(r) => {
                    (!r.require_tools || m.supports_tools)
                        && m.context_length >= r.min_context_tokens
                }
                None => true,
            })
            .cloned()
            .collect();

        // If min_context filter was too strict, relax only context length while keeping strict free + tools.
        if eligible.is_empty() {
            eligible = self
                .models
                .iter()
                .filter(|m| m.free_status.is_allowed_in_strict_free())
                .filter(|m| {
                    let key = format!("{}:{}", m.provider_id, m.model_id);
                    self.cooldowns
                        .get(&key)
                        .map(|until| Instant::now() >= *until)
                        .unwrap_or(true)
                })
                .filter(|m| rule.map(|r| !r.require_tools || m.supports_tools).unwrap_or(true))
                .cloned()
                .collect();
        }

        eligible.sort_by_key(|m| {
            let prov_rank = rule
                .and_then(|r| r.provider_priority.iter().position(|p| p == &m.provider_id))
                .unwrap_or(99);
            let fam_rank = self
                .cfg
                .provider(&m.provider_id)
                .and_then(|p| {
                    let lower = m.model_id.to_lowercase();
                    p.preferred_families
                        .iter()
                        .position(|f| lower.contains(&f.to_lowercase()))
                })
                .unwrap_or(99);
            (prov_rank, fam_rank)
        });

        eligible
    }

    pub async fn chat_stream<F>(
        &mut self,
        category: RouteCategory,
        messages: &[ChatMessage],
        tools: &[ToolDefinition],
        override_model: Option<&str>,
        mut on_text_delta: F,
    ) -> Result<StreamResponse>
    where
        F: FnMut(&str),
    {
        let mut candidates = self.candidates_for(category);
        if let Some(requested) = override_model {
            let exact: Vec<DiscoveredModel> = self
                .models
                .iter()
                .filter(|m| {
                    m.free_status.is_allowed_in_strict_free()
                        && (m.model_id == requested
                            || format!("{}:{}", m.provider_id, m.model_id) == requested)
                })
                .cloned()
                .collect();
            if exact.is_empty() {
                anyhow::bail!(
                    "Requested model '{}' is NOT a verified free-tier model (missing, disabled, or unknown price). Strictly blocked.",
                    requested
                );
            }
            candidates = exact;
        }

        if candidates.is_empty() {
            return Err(RouterError::NoFreeModelAvailable(category.as_key().to_string()).into());
        }

        let mut errors = Vec::new();
        let mut exhausted_providers: std::collections::HashSet<String> = std::collections::HashSet::new();
        for model in candidates {
            if exhausted_providers.contains(&model.provider_id) {
                continue;
            }
            let Some(provider) = self.cfg.provider(&model.provider_id).cloned() else {
                continue;
            };
            let Some(api_key) = get_api_key(&provider.api_key_env, &provider.keychain_service) else {
                errors.push(format!("{}:{}: missing API key", provider.id, model.model_id));
                continue;
            };

            let attempts = self.cfg.max_retries_per_model + 1;
            let mut retries_429 = 0u32;
            const MAX_429_RETRIES: u32 = 2;
            let mut attempt = 0u32;
            while attempt < attempts {
                match self
                    .stream_once(&provider, &api_key, &model.model_id, messages, tools, &mut on_text_delta)
                    .await
                {
                    Ok(resp) => return Ok(resp),
                    Err((status_opt, msg, retry_after)) => {
                        let key = format!("{}:{}", provider.id, model.model_id);
                        if status_opt == Some(429) {
                            if is_daily_quota_error(&msg) {
                                let cd = Duration::from_secs(self.cfg.quota_exhausted_cooldown_seconds);
                                self.record_cooldown(key, cd);
                                exhausted_providers.insert(provider.id.clone());
                                eprintln!(
                                    "[router] daily quota exhausted on provider `{}` ({}:{}) — skipping remaining models on this provider",
                                    provider.id, provider.id, model.model_id
                                );
                                errors.push(format!("{}:{} -> 429 daily-quota-exhausted ({})", provider.id, model.model_id, msg));
                                break;
                            }
                            if retries_429 < MAX_429_RETRIES {
                                let wait_secs = retry_after.unwrap_or(5).clamp(1, 30);
                                eprintln!(
                                    "[router] 429 from {}:{} — retrying after {}s ({}/{})",
                                    provider.id,
                                    model.model_id,
                                    wait_secs,
                                    retries_429 + 1,
                                    MAX_429_RETRIES
                                );
                                tokio::time::sleep(Duration::from_secs(wait_secs)).await;
                                retries_429 += 1;
                                continue;
                            }
                            let cd = Duration::from_secs(self.cfg.quota_exhausted_cooldown_seconds.min(600));
                            self.record_cooldown(key, cd);
                            errors.push(format!("{}:{} -> 429 rate-limited ({})", provider.id, model.model_id, msg));
                            break;
                        }
                        if attempt + 1 >= attempts {
                            let cd = Duration::from_secs(self.cfg.default_cooldown_seconds);
                            self.record_cooldown(key, cd);
                            errors.push(format!("{}:{} -> {}", provider.id, model.model_id, msg));
                        }
                        attempt += 1;
                    }
                }
            }
        }

        Err(RouterError::FreeQuotaExhausted(errors.join(" | ")).into())
    }

    async fn stream_once<F>(
        &self,
        provider: &ProviderConfig,
        api_key: &str,
        model_id: &str,
        messages: &[ChatMessage],
        tools: &[ToolDefinition],
        on_text_delta: &mut F,
    ) -> std::result::Result<StreamResponse, (Option<u16>, String, Option<u64>)>
    where
        F: FnMut(&str),
    {
        let url = format!("{}/chat/completions", provider.base_url.trim_end_matches('/'));
        let mut payload = json!({
            "model": model_id,
            "messages": messages,
            "stream": true,
            "stream_options": { "include_usage": true },
            "temperature": 0.2
        });
        if !tools.is_empty() {
            payload["tools"] = serde_json::to_value(tools).map_err(|e| (None, e.to_string(), None))?;
            payload["tool_choice"] = json!("auto");
        }

        let mut req = self
            .client
            .post(&url)
            .header("Content-Type", "application/json")
            .header("Accept", "text/event-stream")
            .json(&payload);
        if !api_key.is_empty() {
            req = req.bearer_auth(api_key);
        }
        for (k, v) in &provider.default_headers {
            req = req.header(k, v);
        }

        let resp = req.send().await.map_err(|e| (None, e.to_string(), None))?;
        let status = resp.status().as_u16();
        let retry_after = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok());
        if !resp.status().is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err((
                Some(status),
                format!("HTTP {}: {}", status, text.chars().take(240).collect::<String>()),
                retry_after,
            ));
        }

        let mut stream = resp.bytes_stream();
        let mut buffer = String::new();
        let mut full_content = String::new();
        let mut tool_acc: HashMap<usize, (String, String, String)> = HashMap::new();
        let mut api_usage: Option<TokenUsage> = None;

        while let Some(chunk) = stream.next().await {
            let bytes = chunk.map_err(|e| (None, e.to_string(), None))?;
            let text = String::from_utf8_lossy(&bytes);
            buffer.push_str(&text);

            while let Some(pos) = buffer.find('\n') {
                let line = buffer[..pos].trim_end_matches('\r').to_string();
                buffer.drain(..=pos);

                let Some(data) = line.strip_prefix("data:") else {
                    continue;
                };
                let data = data.trim();
                if data.is_empty() || data == "[DONE]" {
                    continue;
                }

                let Ok(val) = serde_json::from_str::<Value>(data) else {
                    continue;
                };

                if let Some(u) = val.get("usage").and_then(|v| v.as_object()) {
                    let pt = u.get("prompt_tokens").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                    let ct = u.get("completion_tokens").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                    let tt = u.get("total_tokens").and_then(|v| v.as_u64()).unwrap_or((pt + ct) as u64) as usize;
                    if tt > 0 {
                        api_usage = Some(TokenUsage {
                            prompt_tokens: pt,
                            completion_tokens: ct,
                            total_tokens: tt,
                            estimated: false,
                        });
                    }
                }

                let Some(delta) = val
                    .get("choices")
                    .and_then(|c| c.as_array())
                    .and_then(|a| a.first())
                    .and_then(|c| c.get("delta"))
                else {
                    continue;
                };

                if let Some(piece) = delta.get("content").and_then(|c| c.as_str()) {
                    if !piece.is_empty() {
                        full_content.push_str(piece);
                        on_text_delta(piece);
                    }
                }

                if let Some(calls) = delta.get("tool_calls").and_then(|t| t.as_array()) {
                    for tc in calls {
                        let idx = tc.get("index").and_then(|i| i.as_u64()).unwrap_or(0) as usize;
                        let entry = tool_acc
                            .entry(idx)
                            .or_insert_with(|| (String::new(), String::new(), String::new()));
                        if let Some(id) = tc.get("id").and_then(|v| v.as_str()) {
                            entry.0 = id.to_string();
                        }
                        if let Some(func) = tc.get("function") {
                            if let Some(name) = func.get("name").and_then(|v| v.as_str()) {
                                entry.1.push_str(name);
                            }
                            if let Some(args) = func.get("arguments").and_then(|v| v.as_str()) {
                                entry.2.push_str(args);
                            }
                        }
                    }
                }
            }
        }

        let mut indices: Vec<usize> = tool_acc.keys().copied().collect();
        indices.sort();
        let tool_calls: Vec<ToolCall> = indices
            .into_iter()
            .filter_map(|i| {
                let (id, name, arguments) = tool_acc.remove(&i)?;
                if name.is_empty() {
                    return None;
                }
                Some(ToolCall {
                    id: if id.is_empty() {
                        format!("call_{}", i)
                    } else {
                        id
                    },
                    kind: "function".into(),
                    function: ToolCallFunction { name, arguments },
                })
            })
            .collect();

        let usage = api_usage.unwrap_or_else(|| {
            let prompt_tokens = estimate_messages_tokens(messages);
            let tc_tokens: usize = tool_calls
                .iter()
                .map(|t| estimate_tokens(&t.function.name) + estimate_tokens(&t.function.arguments))
                .sum();
            let completion_tokens = estimate_tokens(&full_content) + tc_tokens;
            TokenUsage {
                prompt_tokens,
                completion_tokens,
                total_tokens: prompt_tokens + completion_tokens,
                estimated: true,
            }
        });

        Ok(StreamResponse {
            provider_id: provider.id.clone(),
            model_id: model_id.to_string(),
            content: full_content,
            tool_calls,
            usage,
        })
    }
}
