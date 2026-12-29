import { resolveApiKey } from "../../security/secrets.js";
import { ProviderApiError, type DiscoveredModel } from "../types.js";
import {
  isBlockedModel,
  OpenAiCompatAdapter,
  scoreModelHeuristics,
} from "./openaiCompat.js";

interface GoogleModel {
  name?: string;
  displayName?: string;
  inputTokenLimit?: number;
  supportedGenerationMethods?: string[];
}

/**
 * Google AI Studio (Gemini free tier) adapter:
 * - Queries GET /v1beta/models to discover live Flash/Gemma models.
 * - Uses strict allowedFreePatterns so paid-only models are excluded.
 * - Calls the official OpenAI-compatible Gemini endpoint for unified tool calling.
 */
export class GoogleAdapter extends OpenAiCompatAdapter {
  override async discoverFreeModels(
    fetchImpl: typeof fetch = fetch,
    projectRoot?: string
  ): Promise<DiscoveredModel[]> {
    const { key } = resolveApiKey(this.config, projectRoot);
    if (!key) {
      throw new ProviderApiError(
        `Missing API key for Google AI Studio (${this.config.apiKeyEnv}).`,
        this.id,
        "discovery",
        401
      );
    }

    const base = this.config.modelsUrl ?? "https://generativelanguage.googleapis.com/v1beta/models";
    const url = `${base}?key=${encodeURIComponent(key)}`;
    const res = await fetchImpl(url, { signal: AbortSignal.timeout(15_000) });
    if (!res.ok) {
      throw new ProviderApiError(
        `Google AI Studio model discovery failed (${res.status})`,
        this.id,
        "discovery",
        res.status
      );
    }

    const json = (await res.json()) as { models?: GoogleModel[] };
    const allowed = this.config.allowedFreePatterns ?? ["flash", "gemma"];
    const now = new Date().toISOString();

    return (json.models ?? [])
      .filter((m) => {
        const methods = m.supportedGenerationMethods ?? [];
        if (!methods.includes("generateContent")) return false;
        const id = (m.name ?? "").replace(/^models\//, "");
        if (!id || isBlockedModel(id, this.config.blockedModelPatterns)) return false;
        const low = id.toLowerCase();
        return allowed.some((p) => low.includes(p.toLowerCase()));
      })
      .map((m) => {
        const id = (m.name ?? "").replace(/^models\//, "");
        const contextLength = m.inputTokenLimit ?? 1_048_576;
        const supportsTools = !/gemma/i.test(id);
        const supportsReasoning = /2\.5|3|thinking/i.test(id);
        const scores = scoreModelHeuristics(
          id,
          contextLength,
          supportsTools,
          supportsReasoning,
          this.config.preferredFamilies
        );
        return {
          providerId: this.id,
          id,
          name: m.displayName ?? id,
          contextLength,
          isFree: true,
          supportsTools,
          supportsVision: /gemini/i.test(id),
          supportsReasoning,
          supportsStructuredOutput: true,
          ...scores,
          source: "live" as const,
          discoveredAt: now,
        };
      })
      .sort((a, b) => b.contextLength - a.contextLength || b.codingScore - a.codingScore);
  }
}
