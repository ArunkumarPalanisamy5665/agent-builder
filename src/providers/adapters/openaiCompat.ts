import type { ProviderConfig } from "../../config/loadConfig.js";
import { redactSecrets, resolveApiKey } from "../../security/secrets.js";
import {
  extractReasoningTags,
  parseRetryAfterMs,
  ProviderApiError,
  type ChatMessage,
  type ChatRequest,
  type ChatResponse,
  type DiscoveredModel,
  type ProviderAdapter,
  type ToolCall,
} from "../types.js";

function toOpenAiMessages(messages: ChatMessage[]): Array<Record<string, unknown>> {
  return messages.map((m) => {
    if (m.role === "tool") {
      return {
        role: "tool",
        tool_call_id: m.toolCallId ?? "tool_call",
        content: m.content,
      };
    }
    if (m.role === "assistant" && m.toolCalls && m.toolCalls.length > 0) {
      return {
        role: "assistant",
        content: m.content || null,
        tool_calls: m.toolCalls.map((tc) => ({
          id: tc.id,
          type: "function",
          function: {
            name: tc.name,
            arguments: tc.argumentsJson,
          },
        })),
      };
    }
    if (m.images && m.images.length > 0 && m.role === "user") {
      return {
        role: "user",
        content: [
          { type: "text", text: m.content },
          ...m.images.map((url) => ({ type: "image_url", image_url: { url } })),
        ],
      };
    }
    return {
      role: m.role,
      content: m.content,
    };
  });
}

export function scoreModelHeuristics(
  id: string,
  contextLength: number,
  supportsTools: boolean,
  supportsReasoning: boolean,
  preferredFamilies: string[]
): { codingScore: number; speedScore: number; contextScore: number } {
  const low = id.toLowerCase();
  let coding = 50;
  let speed = 50;

  if (supportsTools) coding += 12;
  if (supportsReasoning) coding += 8;
  if (/coder|code|devstral|swe/.test(low)) coding += 18;
  if (/qwen|glm|flint|particle|nemotron|deepseek|gpt-oss/.test(low)) coding += 12;
  if (/27b|32b|70b|120b|550b|ultra|super/.test(low)) coding += 10;
  if (/mini|lite|flash|lightning|20b|8b|7b|4b/.test(low)) speed += 22;
  if (/groq/.test(low)) speed += 15;
  if (/openrouter\/free/.test(low)) coding += 5;

  const familyIdx = preferredFamilies.findIndex((f) => low.includes(f.toLowerCase()));
  if (familyIdx >= 0) {
    coding += Math.max(0, 12 - familyIdx);
  }

  const contextScore = Math.min(100, Math.round((Math.log2(Math.max(contextLength, 4096)) / Math.log2(1_048_576)) * 100));

  return {
    codingScore: Math.min(100, coding),
    speedScore: Math.min(100, speed),
    contextScore,
  };
}

export function isBlockedModel(id: string, blockedPatterns: string[]): boolean {
  const low = id.toLowerCase();
  return blockedPatterns.some((pat) => low.includes(pat.toLowerCase()));
}

export class OpenAiCompatAdapter implements ProviderAdapter {
  readonly id: string;

  constructor(public readonly config: ProviderConfig) {
    this.id = config.id;
  }

  isConfigured(projectRoot?: string): boolean {
    if (this.config.apiKeyEnv === "NONE") return true;
    return Boolean(resolveApiKey(this.config, projectRoot).key);
  }

  protected buildHeaders(apiKey?: string): Record<string, string> {
    const headers: Record<string, string> = {
      "Content-Type": "application/json",
      ...(this.config.defaultHeaders ?? {}),
    };
    if (apiKey) headers.Authorization = `Bearer ${apiKey}`;
    return headers;
  }

  protected customizeRequestBody(body: Record<string, unknown>, _request: ChatRequest): Record<string, unknown> {
    return body;
  }

  async discoverFreeModels(
    fetchImpl: typeof fetch = fetch,
    projectRoot?: string
  ): Promise<DiscoveredModel[]> {
    // Generic OpenAI-compatible providers can supply staticFreeModels in providers.json
    // or expose /models. Never assume non-free models are free without config opt-in.
    if (this.config.staticFreeModels && this.config.staticFreeModels.length > 0) {
      return this.config.staticFreeModels.map((m) => {
        const scores = scoreModelHeuristics(
          m.id,
          m.contextLength,
          m.supportsTools,
          m.supportsReasoning,
          this.config.preferredFamilies
        );
        return {
          providerId: this.id,
          id: m.id,
          name: m.id,
          contextLength: m.contextLength,
          isFree: true,
          supportsTools: m.supportsTools,
          supportsVision: m.supportsVision,
          supportsReasoning: m.supportsReasoning,
          supportsStructuredOutput: true,
          ...scores,
          source: "config",
          discoveredAt: new Date().toISOString(),
        };
      });
    }

    const { key } = resolveApiKey(this.config, projectRoot);
    const url = this.config.modelsUrl ?? `${this.config.baseUrl.replace(/\/$/, "")}/models`;
    const headers: Record<string, string> = key ? this.buildHeaders(key) : { "Content-Type": "application/json" };
    const res = await fetchImpl(url, { headers, signal: AbortSignal.timeout(15_000) });
    if (!res.ok) {
      throw new ProviderApiError(
        `Model discovery failed (${res.status})`,
        this.id,
        "discovery",
        res.status
      );
    }
    const json = (await res.json()) as { data?: Array<{ id: string; context_window?: number; context_length?: number }> };
    const models = json.data ?? [];
    return models
      .filter((m) => !isBlockedModel(m.id, this.config.blockedModelPatterns))
      .map((m) => {
        const contextLength = m.context_length ?? m.context_window ?? 32_768;
        const supportsReasoning = /think|reason|r1|gpt-oss|nemotron|glm|flint/i.test(m.id);
        const scores = scoreModelHeuristics(
          m.id,
          contextLength,
          true,
          supportsReasoning,
          this.config.preferredFamilies
        );
        return {
          providerId: this.id,
          id: m.id,
          name: m.id,
          contextLength,
          isFree: !this.config.strictFreeOnly || /:free$/i.test(m.id),
          supportsTools: true,
          supportsVision: /vl|vision|multimodal|gemini/i.test(m.id),
          supportsReasoning,
          supportsStructuredOutput: true,
          ...scores,
          source: "live" as const,
          discoveredAt: new Date().toISOString(),
        };
      })
      .filter((m) => m.isFree);
  }

  async chat(
    request: ChatRequest,
    fetchImpl: typeof fetch = fetch,
    projectRoot?: string
  ): Promise<ChatResponse> {
    const keyless = this.config.apiKeyEnv === "NONE";
    const { key } = keyless ? { key: undefined } : resolveApiKey(this.config, projectRoot);
    if (!keyless && !key) {
      throw new ProviderApiError(
        `Missing API key for provider '${this.id}' (${this.config.apiKeyEnv}). Run 'fca auth set ${this.id}'.`,
        this.id,
        request.model,
        401
      );
    }

    const endpoint = `${this.config.baseUrl.replace(/\/$/, "")}/chat/completions`;
    let body: Record<string, unknown> = {
      model: request.model,
      messages: toOpenAiMessages(request.messages),
      temperature: request.temperature ?? 0.2,
    };

    if (request.maxTokens) body.max_tokens = request.maxTokens;
    if (request.tools && request.tools.length > 0) {
      body.tools = request.tools.map((t) => ({
        type: "function",
        function: {
          name: t.name,
          description: t.description,
          parameters: t.parameters,
        },
      }));
      body.tool_choice = request.toolChoice ?? "auto";
    }
    if (request.jsonMode) {
      body.response_format = { type: "json_object" };
    }
    if (request.stream && request.onToken) {
      body.stream = true;
    }

    body = this.customizeRequestBody(body, request);

    const started = Date.now();
    let res: Response;
    try {
      const defaultTimeout = this.config.apiKeyEnv === "NONE" ? 180_000 : 60_000;
      const timeoutSignal = AbortSignal.timeout(
        this.config.apiKeyEnv === "NONE"
          ? Math.max(request.timeoutMs ?? defaultTimeout, defaultTimeout)
          : (request.timeoutMs ?? defaultTimeout)
      );
      const signal = request.signal
        ? AbortSignal.any([timeoutSignal, request.signal])
        : timeoutSignal;
      res = await fetchImpl(endpoint, {
        method: "POST",
        headers: this.buildHeaders(key),
        body: JSON.stringify(body),
        signal,
      });
    } catch (err) {
      const msg = redactSecrets(err instanceof Error ? err.message : String(err));
      throw new ProviderApiError(`Network/timeout error: ${msg}`, this.id, request.model);
    }

    if (!res.ok) {
      const errText = redactSecrets((await res.text().catch(() => "")).slice(0, 400));
      let retryAfterMs = parseRetryAfterMs(res.headers.get("retry-after"));
      const resetHeader = res.headers.get("x-ratelimit-reset");
      if (!retryAfterMs && resetHeader) {
        const resetNum = Number(resetHeader);
        if (Number.isFinite(resetNum) && resetNum > 1_000_000_000_000) {
          retryAfterMs = Math.max(0, resetNum - Date.now());
        }
      }
      // Also extract reset ms from OpenRouter JSON metadata if header wasn't forwarded.
      if (!retryAfterMs) {
        const m = errText.match(/"X-RateLimit-Reset"\s*:\s*"?(\d{13})"?/);
        if (m) retryAfterMs = Math.max(0, Number(m[1]) - Date.now());
      }
      // Extract Groq "Please try again in 11.8125s" hint.
      if (!retryAfterMs) {
        const gm = errText.match(/try again in\s+(\d+(?:\.\d+)?)\s*s/i);
        if (gm) retryAfterMs = Math.ceil(Number(gm[1]) * 1000);
      }
      const isQuota =
        res.status === 429 &&
        /quota|daily|limit.*day|exceeded|free-models-per-day|insufficient/i.test(errText);
      throw new ProviderApiError(
        `HTTP ${res.status}: ${errText || res.statusText}`,
        this.id,
        request.model,
        res.status,
        retryAfterMs,
        isQuota
      );
    }

    if (request.stream && request.onToken && res.body) {
      return this.readSseStream(res, request, started);
    }

    const json = (await res.json()) as {
      choices?: Array<{
        finish_reason?: string;
        message?: {
          content?: string | null;
          reasoning?: string | null;
          reasoning_content?: string | null;
          tool_calls?: Array<{
            id?: string;
            function?: { name?: string; arguments?: string };
          }>;
        };
      }>;
      usage?: {
        prompt_tokens?: number;
        completion_tokens?: number;
        total_tokens?: number;
      };
    };

    const choice = json.choices?.[0];
    const msg = choice?.message;
    const rawContent = msg?.content ?? "";
    const extracted = extractReasoningTags(rawContent);
    const reasoning = msg?.reasoning ?? msg?.reasoning_content ?? extracted.reasoning;

    const toolCalls: ToolCall[] = (msg?.tool_calls ?? [])
      .filter((tc) => Boolean(tc.function?.name))
      .map((tc, idx) => ({
        id: tc.id ?? `call_${Date.now()}_${idx}`,
        name: tc.function?.name ?? "",
        argumentsJson: tc.function?.arguments ?? "{}",
      }));

    return {
      providerId: this.id,
      model: request.model,
      content: extracted.content,
      reasoning: reasoning ?? undefined,
      toolCalls,
      finishReason: choice?.finish_reason,
      usage: json.usage
        ? {
            promptTokens: json.usage.prompt_tokens,
            completionTokens: json.usage.completion_tokens,
            totalTokens: json.usage.total_tokens,
          }
        : undefined,
      latencyMs: Date.now() - started,
    };
  }

  private async readSseStream(
    res: Response,
    request: ChatRequest,
    started: number
  ): Promise<ChatResponse> {
    const reader = res.body!.getReader();
    const decoder = new TextDecoder();
    let buffer = "";
    let fullContent = "";
    const toolMap = new Map<number, ToolCall>();

    while (true) {
      const { value, done } = await reader.read();
      if (done) break;
      buffer += decoder.decode(value, { stream: true });
      const lines = buffer.split(/\r?\n/);
      buffer = lines.pop() ?? "";
      for (const line of lines) {
        const trimmed = line.trim();
        if (!trimmed.startsWith("data:")) continue;
        const payload = trimmed.slice(5).trim();
        if (!payload || payload === "[DONE]") continue;
        try {
          const parsed = JSON.parse(payload) as {
            choices?: Array<{
              delta?: {
                content?: string;
                tool_calls?: Array<{
                  index?: number;
                  id?: string;
                  function?: { name?: string; arguments?: string };
                }>;
              };
            }>;
          };
          const delta = parsed.choices?.[0]?.delta;
          if (delta?.content) {
            fullContent += delta.content;
            request.onToken?.(delta.content);
          }
          for (const tc of delta?.tool_calls ?? []) {
            const idx = tc.index ?? 0;
            const prev = toolMap.get(idx) ?? {
              id: tc.id ?? `call_${Date.now()}_${idx}`,
              name: "",
              argumentsJson: "",
            };
            if (tc.id) prev.id = tc.id;
            if (tc.function?.name) prev.name += tc.function.name;
            if (tc.function?.arguments) prev.argumentsJson += tc.function.arguments;
            toolMap.set(idx, prev);
          }
        } catch {
          // ignore malformed SSE chunk
        }
      }
    }

    const extracted = extractReasoningTags(fullContent);
    return {
      providerId: this.id,
      model: request.model,
      content: extracted.content,
      reasoning: extracted.reasoning,
      toolCalls: Array.from(toolMap.values()).filter((t) => Boolean(t.name)),
      latencyMs: Date.now() - started,
    };
  }
}
