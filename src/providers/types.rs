use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RouteCategory {
    Fast,
    Code,
    Reasoning,
    LargeContext,
}

impl RouteCategory {
    pub fn as_key(&self) -> &'static str {
        match self {
            RouteCategory::Fast => "FAST",
            RouteCategory::Code => "CODE",
            RouteCategory::Reasoning => "REASONING",
            RouteCategory::LargeContext => "LARGE_CONTEXT",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FreeStatus {
    /// Pricing fields explicitly returned by the provider API and all == 0.
    VerifiedApiZeroPrice,
    /// Explicitly listed by the user in `verifiedFreeModels` allowlist.
    VerifiedAllowlist,
    /// Localhost inference (e.g. Ollama). Disabled by default.
    LocalFree,
    /// Price could not be verified — ALWAYS BLOCKED.
    UnknownPrice,
    /// Non-zero price returned — ALWAYS BLOCKED.
    Paid,
}

impl FreeStatus {
    pub fn is_allowed_in_strict_free(&self) -> bool {
        matches!(
            self,
            FreeStatus::VerifiedApiZeroPrice
                | FreeStatus::VerifiedAllowlist
                | FreeStatus::LocalFree
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredModel {
    pub provider_id: String,
    pub model_id: String,
    pub context_length: usize,
    pub supports_tools: bool,
    pub free_status: FreeStatus,
    pub verification_note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

impl ChatMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: "system".into(),
            content: Some(content.into()),
            tool_calls: None,
            tool_call_id: None,
            name: None,
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: "user".into(),
            content: Some(content.into()),
            tool_calls: None,
            tool_call_id: None,
            name: None,
        }
    }

    pub fn tool_result(tool_call_id: impl Into<String>, name: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: "tool".into(),
            content: Some(content.into()),
            tool_calls: None,
            tool_call_id: Some(tool_call_id.into()),
            name: Some(name.into()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub function: ToolCallFunction,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCallFunction {
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDefinition {
    #[serde(rename = "type")]
    pub kind: String,
    pub function: ToolDefinitionFunction,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDefinitionFunction {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TokenUsage {
    pub prompt_tokens: usize,
    pub completion_tokens: usize,
    pub total_tokens: usize,
    /// `true` if estimated from character count because the provider omitted `usage`.
    pub estimated: bool,
}

impl TokenUsage {
    pub fn add(&mut self, other: &TokenUsage) {
        self.prompt_tokens += other.prompt_tokens;
        self.completion_tokens += other.completion_tokens;
        self.total_tokens += other.total_tokens;
        self.estimated = self.estimated || other.estimated;
    }
}

#[derive(Debug, Clone)]
pub struct StreamResponse {
    pub provider_id: String,
    pub model_id: String,
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
    pub usage: TokenUsage,
}
