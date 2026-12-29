import { ProviderApiError, type DiscoveredModel } from "../types.js";
import {
  isBlockedModel,
  OpenAiCompatAdapter,
  scoreModelHeuristics,
} from "./openaiCompat.js";

interface OpenRouterModel {
  id: string;
  name?: string;
  context_length?: number;
  pricing?: { prompt?: string; completion?: string };
  supported_parameters?: string[];
  architecture?: { modality?: string };
}

/**
 * OpenRouter adapter:
 * - Queries public GET /api/v1/models (works even without an API key).
 * - Strictly filters to models where prompt == 0 AND completion == 0 (never paid!).
 * - Detects native tool-calling, structured output, reasoning, and vision support.
 */
export class OpenRouterAdapter extends OpenAiCompatAdapter {
  override async discoverFreeModels(
    fetchImpl: typeof fetch = fetch
  ): Promise<DiscoveredModel[]> {
    const url = this.config.modelsUrl ?? "https://openrouter.ai/api/v1/models";
    const res = await fetchImpl(url, {
      headers: { "Content-Type": "application/json" },
      signal: AbortSignal.timeout(15_000),
    });
    if (!res.ok) {
      throw new ProviderApiError(
        `OpenRouter model discovery failed (${res.status})`,
        this.id,
        "discovery",
        res.status
      );
    }

    const json = (await res.json()) as { data?: OpenRouterModel[] };
    const now = new Date().toISOString();

    return (json.data ?? [])
      .filter((m) => {
        if (isBlockedModel(m.id, this.config.blockedModelPatterns)) return false;
        const promptCost = Number(m.pricing?.prompt ?? "NaN");
        const completionCost = Number(m.pricing?.completion ?? "NaN");
        return promptCost === 0 && completionCost === 0;
      })
      .map((m) => {
        const params = m.supported_parameters ?? [];
        const supportsTools = params.includes("tools") || m.id === "openrouter/free";
        const supportsStructuredOutput =
          params.includes("response_format") || params.includes("structured_outputs");
        const supportsReasoning =
          params.includes("reasoning") ||
          params.includes("include_reasoning") ||
          /think|reason|r1|glm|flint|particle|nemotron/i.test(m.id);
        const supportsVision =
          Boolean(m.architecture?.modality?.includes("image")) ||
          /-vl|vision|multimodal/i.test(m.id);
        const contextLength = m.context_length ?? 32_768;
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
          name: m.name ?? m.id,
          contextLength,
          isFree: true,
          supportsTools,
          supportsVision,
          supportsReasoning,
          supportsStructuredOutput,
          ...scores,
          source: "live" as const,
          discoveredAt: now,
        };
      })
      .sort((a, b) => b.codingScore - a.codingScore || b.contextLength - a.contextLength);
  }
}
