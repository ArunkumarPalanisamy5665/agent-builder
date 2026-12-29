import type { ProviderConfig, TaskCategory } from "../config/loadConfig.js";

export type MessageRole = "system" | "user" | "assistant" | "tool";

export interface ToolCall {
  id: string;
  name: string;
  argumentsJson: string;
}

export interface ChatMessage {
  role: MessageRole;
  content: string;
  images?: string[]; // optional data:image/... base64 URLs for vision-capable models
  name?: string;
  toolCallId?: string;
  toolCalls?: ToolCall[];
}

export interface ToolDefinition {
  name: string;
  description: string;
  parameters: Record<string, unknown>;
}

export interface ChatRequest {
  model: string;
  messages: ChatMessage[];
  tools?: ToolDefinition[];
  toolChoice?: "auto" | "none";
  temperature?: number;
  maxTokens?: number;
  jsonMode?: boolean;
  timeoutMs?: number;
  signal?: AbortSignal;
  stream?: boolean;
  onToken?: (token: string) => void;
}

export interface TokenUsage {
  promptTokens?: number;
  completionTokens?: number;
  totalTokens?: number;
}

export interface ChatResponse {
  providerId: string;
  model: string;
  content: string;
  reasoning?: string;
  toolCalls: ToolCall[];
  finishReason?: string;
  usage?: TokenUsage;
  latencyMs: number;
}

export interface DiscoveredModel {
  providerId: string;
  id: string;
  name: string;
  contextLength: number;
  isFree: boolean;
  supportsTools: boolean;
  supportsVision: boolean;
  supportsReasoning: boolean;
  supportsStructuredOutput: boolean;
  codingScore: number;
  speedScore: number;
  contextScore: number;
  source: "live" | "cache" | "config";
  discoveredAt: string;
}

export interface ProviderHealthStatus {
  providerId: string;
  name: string;
  configured: boolean;
  keySource: string;
  reachable: boolean;
  freeModelCount: number;
  toolCapableCount: number;
  cooldownModels: Array<{ model: string; until: string; reason: string }>;
  error?: string;
  checkedAt: string;
}

export interface ProviderAdapter {
  readonly id: string;
  readonly config: ProviderConfig;
  isConfigured(projectRoot?: string): boolean;
  discoverFreeModels(fetchImpl?: typeof fetch, projectRoot?: string): Promise<DiscoveredModel[]>;
  chat(request: ChatRequest, fetchImpl?: typeof fetch, projectRoot?: string): Promise<ChatResponse>;
}

export class ProviderApiError extends Error {
  constructor(
    message: string,
    public readonly providerId: string,
    public readonly model: string,
    public readonly status?: number,
    public readonly retryAfterMs?: number,
    public readonly isQuotaExhausted = false
  ) {
    super(message);
    this.name = "ProviderApiError";
  }
}

export class FreeQuotaExhaustedError extends Error {
  constructor(
    public readonly category: TaskCategory,
    public readonly attempts: Array<{
      providerId: string;
      model: string;
      reason: string;
    }>
  ) {
    const details = attempts
      .map((a) => `  - ${a.providerId}/${a.model}: ${a.reason}`)
      .join("\n");
    super(
      `All free-tier models for category '${category}' are unavailable or exhausted. No paid models were used.\n${details}`
    );
    this.name = "FreeQuotaExhaustedError";
  }
}

export function extractReasoningTags(rawContent: string): {
  content: string;
  reasoning?: string;
} {
  const thinkMatch = rawContent.match(/<think>([\s\S]*?)<\/think>/i);
  if (!thinkMatch) {
    return { content: rawContent.trim() };
  }
  const reasoning = thinkMatch[1].trim();
  const content = rawContent.replace(/<think>[\s\S]*?<\/think>/gi, "").trim();
  return { content, reasoning: reasoning || undefined };
}

export function parseRetryAfterMs(headerVal: string | null): number | undefined {
  if (!headerVal) return undefined;
  const seconds = Number(headerVal);
  if (Number.isFinite(seconds) && seconds >= 0) {
    return Math.min(seconds * 1000, 60 * 60 * 1000);
  }
  const dateMs = Date.parse(headerVal);
  if (Number.isFinite(dateMs)) {
    const delta = dateMs - Date.now();
    return delta > 0 ? Math.min(delta, 60 * 60 * 1000) : 0;
  }
  return undefined;
}
