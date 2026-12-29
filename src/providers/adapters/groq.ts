import { resolveApiKey } from "../../security/secrets.js";
import { ProviderApiError, type DiscoveredModel } from "../types.js";
import {
  isBlockedModel,
  OpenAiCompatAdapter,
  scoreModelHeuristics,
} from "./openaiCompat.js";

interface GroqModel {
  id: string;
  active?: boolean;
  owned_by?: string;
  context_window?: number;
}

/**
 * Groq LPU adapter:
 * - Queries GET /openai/v1/models for live active text/coding models.
 * - Filters out audio/whisper/TTS/guard models.
 * - Boosts speedScore to reflect LPU inference latency.
 */
export class GroqAdapter extends OpenAiCompatAdapter {
  override async discoverFreeModels(
    fetchImpl: typeof fetch = fetch,
    projectRoot?: string
  ): Promise<DiscoveredModel[]> {
    const { key } = resolveApiKey(this.config, projectRoot);
    if (!key) {
      throw new ProviderApiError(
        `Missing API key for Groq (${this.config.apiKeyEnv}).`,
        this.id,
        "discovery",
        401
      );
    }

    const url = this.config.modelsUrl ?? "https://api.groq.com/openai/v1/models";
    const res = await fetchImpl(url, {
      headers: this.buildHeaders(key),
      signal: AbortSignal.timeout(15_000),
    });
    if (!res.ok) {
      throw new ProviderApiError(
        `Groq model discovery failed (${res.status})`,
        this.id,
        "discovery",
        res.status
      );
    }

    const json = (await res.json()) as { data?: GroqModel[] };
    const now = new Date().toISOString();

    return (json.data ?? [])
      .filter((m) => {
        if (m.active === false) return false;
        return !isBlockedModel(m.id, this.config.blockedModelPatterns);
      })
      .map((m) => {
        const contextLength = m.context_window ?? 131_072;
        const supportsReasoning = /qwen3|gpt-oss|r1|deepseek|think/i.test(m.id);
        const supportsTools = !/compound-beta-mini|allam/i.test(m.id);
        const scores = scoreModelHeuristics(
          m.id,
          contextLength,
          supportsTools,
          supportsReasoning,
          this.config.preferredFamilies
        );
        return {
          providerId: this.id,
          id: m.id,
          name: m.id,
          contextLength,
          isFree: true,
          supportsTools,
          supportsVision: /vl|vision|scout|maverick/i.test(m.id),
          supportsReasoning,
          supportsStructuredOutput: true,
          codingScore: scores.codingScore,
          speedScore: Math.min(100, scores.speedScore + 20), // LPU boost
          contextScore: scores.contextScore,
          source: "live" as const,
          discoveredAt: now,
        };
      })
      .sort((a, b) => b.speedScore - a.speedScore || b.codingScore - a.codingScore);
  }
}
