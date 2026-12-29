import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { z } from "zod";

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);

export const TaskCategorySchema = z.enum(["FAST", "CODE", "REASONING", "LARGE_CONTEXT"]);
export type TaskCategory = z.infer<typeof TaskCategorySchema>;

export const ProviderConfigSchema = z.object({
  id: z.string().min(1),
  adapter: z.string().min(1), // "openrouter" | "google" | "groq" | "openai-compat" (extensible)
  name: z.string().min(1),
  enabled: z.boolean().default(true),
  baseUrl: z.string().url(),
  modelsUrl: z.string().url().optional(),
  apiKeyEnv: z.string().min(1),
  keychainService: z.string().min(1).optional(),
  strictFreeOnly: z.boolean().default(true),
  requiresCreditsForHigherQuota: z.boolean().optional(),
  signupUrl: z.string().url().optional(),
  freeTierNotes: z.string().optional(),
  defaultHeaders: z.record(z.string()).optional(),
  preferredFamilies: z.array(z.string()).default([]),
  allowedFreePatterns: z.array(z.string()).optional(),
  blockedModelPatterns: z.array(z.string()).default([]),
  staticFreeModels: z
    .array(
      z.object({
        id: z.string().min(1),
        contextLength: z.number().int().positive().default(32000),
        supportsTools: z.boolean().default(true),
        supportsVision: z.boolean().default(false),
        supportsReasoning: z.boolean().default(false),
      })
    )
    .optional(),
});
export type ProviderConfig = z.infer<typeof ProviderConfigSchema>;

export const RoutingRuleSchema = z.object({
  providerPriority: z.array(z.string()).min(1),
  minContextTokens: z.number().int().positive().default(16000),
  requireTools: z.boolean().default(false),
  weights: z.object({
    speed: z.number().nonnegative(),
    coding: z.number().nonnegative(),
    context: z.number().nonnegative(),
    benchmark: z.number().nonnegative(),
  }),
});
export type RoutingRule = z.infer<typeof RoutingRuleSchema>;

export const AppConfigSchema = z.object({
  schemaVersion: z.number().int().positive().default(1),
  discoveryCacheTtlMs: z.number().int().positive().default(6 * 60 * 60 * 1000),
  strictFreeOnly: z.boolean().default(true),
  requestTimeoutMs: z.number().int().positive().default(60_000),
  maxRetriesPerModel: z.number().int().min(0).max(5).default(1),
  defaultCooldownMs: z.number().int().positive().default(60_000),
  quotaExhaustedCooldownMs: z.number().int().positive().default(60 * 60 * 1000),
  maxAgentSteps: z.number().int().positive().default(14),
  providers: z.array(ProviderConfigSchema).min(1),
  routing: z.object({
    FAST: RoutingRuleSchema,
    CODE: RoutingRuleSchema,
    REASONING: RoutingRuleSchema,
    LARGE_CONTEXT: RoutingRuleSchema,
  }),
});
export type AppConfig = z.infer<typeof AppConfigSchema>;

export function getAgentHomeDir(): string {
  return path.resolve(__dirname, "..", "..");
}

export function getDefaultConfigPath(): string {
  return path.join(getAgentHomeDir(), "config", "providers.json");
}

export function loadConfig(configPath?: string): AppConfig {
  const target = configPath ?? process.env.FCA_CONFIG_PATH ?? getDefaultConfigPath();
  const raw = fs.readFileSync(target, "utf8");
  const parsed = JSON.parse(raw);
  return AppConfigSchema.parse(parsed);
}

export function getProjectStateDir(projectRoot: string): string {
  return path.join(projectRoot, ".free-agent");
}
