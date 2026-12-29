import type { ProviderConfig } from "../../config/loadConfig.js";
import type { ProviderAdapter } from "../types.js";
import { GoogleAdapter } from "./google.js";
import { GroqAdapter } from "./groq.js";
import { OpenAiCompatAdapter } from "./openaiCompat.js";
import { OpenRouterAdapter } from "./openrouter.js";

/**
 * Factory creating the right adapter for any provider declared in config/providers.json.
 * Adding a new OpenAI-compatible free provider requires ZERO core code changes.
 */
export function createProviderAdapter(config: ProviderConfig): ProviderAdapter {
  switch (config.adapter.toLowerCase()) {
    case "openrouter":
      return new OpenRouterAdapter(config);
    case "google":
      return new GoogleAdapter(config);
    case "groq":
      return new GroqAdapter(config);
    case "openai-compat":
    default:
      return new OpenAiCompatAdapter(config);
  }
}
