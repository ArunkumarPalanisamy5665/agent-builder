import fs from "node:fs";
import path from "node:path";
import type { AppConfig, TaskCategory } from "../config/loadConfig.js";
import { getProjectStateDir } from "../config/loadConfig.js";
import { resolveApiKey } from "../security/secrets.js";
import type { ExecutionLogger } from "../storage/logger.js";
import { createProviderAdapter } from "./adapters/index.js";
import { ModelDiscoveryService } from "./discovery.js";
import { ProviderHealthTracker } from "./health.js";
import {
  FreeQuotaExhaustedError,
  ProviderApiError,
  type ChatRequest,
  type ChatResponse,
  type DiscoveredModel,
  type ProviderAdapter,
  type ProviderHealthStatus,
} from "./types.js";

export interface BenchmarkScoreEntry {
  providerId: string;
  model: string;
  passRate: number; // 0..100
  avgLatencyMs: number;
  testedAt: string;
}

export function classifyTaskCategory(prompt: string, approxContextChars = 0): TaskCategory {
  if (approxContextChars > 100_000 || /entire repo|whole repo|all files|architecture audit|codebase review/i.test(prompt)) {
    return "LARGE_CONTEXT";
  }
  if (/architect|design system|root cause|complex|trade-?off|plan|multi-step|algorithm|security audit/i.test(prompt)) {
    return "REASONING";
  }
  if (/fix|bug|error|refactor|implement|build|create|module|test|debug|typecheck|patch|\brun\b|launch|deploy|install|device|flutter|emulator|simulator/i.test(prompt)) {
    return "CODE";
  }
  return "FAST";
}

export class ModelRouter {
  readonly adapters: ProviderAdapter[];
  readonly health = new ProviderHealthTracker();
  readonly discovery: ModelDiscoveryService;

  constructor(
    private readonly config: AppConfig,
    private readonly projectRoot: string,
    private readonly logger?: ExecutionLogger,
    private readonly fetchImpl: typeof fetch = fetch,
    customAdapters?: ProviderAdapter[]
  ) {
    this.adapters =
      customAdapters ??
      config.providers.filter((p) => p.enabled).map((p) => createProviderAdapter(p));
    this.discovery = new ModelDiscoveryService(
      projectRoot,
      config.discoveryCacheTtlMs,
      fetchImpl
    );
  }

  private loadBenchmarkScores(): Map<string, BenchmarkScoreEntry> {
    const file = path.join(getProjectStateDir(this.projectRoot), "benchmarks.json");
    const map = new Map<string, BenchmarkScoreEntry>();
    if (!fs.existsSync(file)) return map;
    try {
      const data = JSON.parse(fs.readFileSync(file, "utf8")) as {
        scores?: BenchmarkScoreEntry[];
      };
      for (const s of data.scores ?? []) {
        map.set(`${s.providerId}::${s.model}`, s);
      }
    } catch {
      // ignore corrupted cache
    }
    return map;
  }

  async rankCandidates(
    category: TaskCategory,
    options: { requireTools?: boolean; forceRefresh?: boolean } = {}
  ): Promise<DiscoveredModel[]> {
    const rule = this.config.routing[category];
    const requireTools = options.requireTools ?? rule.requireTools;
    const { models } = await this.discovery.discoverAll(this.adapters, {
      forceRefresh: options.forceRefresh,
    });
    const benchScores = this.loadBenchmarkScores();

    const configuredIds = new Set(
      this.adapters.filter((a) => a.isConfigured(this.projectRoot)).map((a) => a.id)
    );

    const eligible = models.filter((m) => {
      if (this.config.strictFreeOnly && !m.isFree) return false;
      if (!configuredIds.has(m.providerId)) return false;
      if (requireTools && !m.supportsTools) return false;
      if (this.health.isCoolingDown(m.providerId, m.id)) return false;
      return true;
    });

    const priorityIndex = (providerId: string): number => {
      const idx = rule.providerPriority.indexOf(providerId);
      return idx === -1 ? rule.providerPriority.length : idx;
    };

    const scoreModel = (m: DiscoveredModel): number => {
      const bench = benchScores.get(`${m.providerId}::${m.id}`);
      const benchScore = bench ? bench.passRate : 50;
      const meetsCtx = m.contextLength >= rule.minContextTokens ? 10 : -15;
      const providerBonus = Math.max(0, 6 - priorityIndex(m.providerId) * 2);
      const w = rule.weights;
      return (
        m.speedScore * w.speed +
        m.codingScore * w.coding +
        m.contextScore * w.context +
        benchScore * w.benchmark +
        meetsCtx +
        providerBonus
      );
    };

    return eligible.sort((a, b) => scoreModel(b) - scoreModel(a));
  }

  async chat(
    category: TaskCategory,
    request: Omit<ChatRequest, "model">,
    options: { preferredProvider?: string; preferredModel?: string } = {}
  ): Promise<ChatResponse> {
    const requireTools = Boolean(request.tools && request.tools.length > 0);
    const ranked = await this.rankCandidates(category, { requireTools });

    let candidates = ranked;
    if (options.preferredProvider || options.preferredModel) {
      const promoted = ranked.filter(
        (m) =>
          (!options.preferredProvider || m.providerId === options.preferredProvider) &&
          (!options.preferredModel || m.id === options.preferredModel)
      );
      const rest = ranked.filter((m) => !promoted.includes(m));
      candidates = [...promoted, ...rest];
    }

    if (candidates.length === 0) {
      throw new FreeQuotaExhaustedError(category, [
        {
          providerId: "all",
          model: "none",
          reason:
            "No configured & healthy free models matched. Check API keys with 'fca health' or refresh models with 'fca models --refresh'.",
        },
      ]);
    }

    const attempts: Array<{ providerId: string; model: string; reason: string }> = [];

    for (const candidate of candidates) {
      const adapter = this.adapters.find((a) => a.id === candidate.providerId);
      if (!adapter) continue;

      for (let attempt = 0; attempt <= this.config.maxRetriesPerModel; attempt++) {
        try {
          const response = await adapter.chat(
            {
              ...request,
              model: candidate.id,
              timeoutMs: request.timeoutMs ?? this.config.requestTimeoutMs,
            },
            this.fetchImpl,
            this.projectRoot
          );
          this.health.recordSuccess(candidate.providerId, candidate.id);
          this.logger?.info("llm_success", {
            category,
            provider: candidate.providerId,
            model: candidate.id,
            latencyMs: response.latencyMs,
            tokens: response.usage?.totalTokens,
            toolCalls: response.toolCalls.length,
          });
          return response;
        } catch (err) {
          const apiErr =
            err instanceof ProviderApiError
              ? err
              : new ProviderApiError(
                  err instanceof Error ? err.message : String(err),
                  candidate.providerId,
                  candidate.id
                );

          attempts.push({
            providerId: candidate.providerId,
            model: candidate.id,
            reason: apiErr.message,
          });

          this.logger?.warn("llm_attempt_failed", {
            category,
            provider: candidate.providerId,
            model: candidate.id,
            status: apiErr.status,
            attempt,
            reason: apiErr.message,
          });

          const isRetryableTransient =
            apiErr.status === 500 || apiErr.status === 502 || apiErr.status === 503 || apiErr.status === 504;

          if (isRetryableTransient && attempt < this.config.maxRetriesPerModel) {
            continue;
          }

          const cooldownMs = apiErr.isQuotaExhausted
            ? this.config.quotaExhaustedCooldownMs
            : apiErr.retryAfterMs ?? this.config.defaultCooldownMs;
          this.health.recordFailure(candidate.providerId, candidate.id, apiErr.message, cooldownMs);
          break;
        }
      }
    }

    throw new FreeQuotaExhaustedError(category, attempts);
  }

  async checkHealth(): Promise<ProviderHealthStatus[]> {
    const now = new Date().toISOString();
    const { models, errors } = await this.discovery.discoverAll(this.adapters, {
      forceRefresh: true,
    });

    return this.adapters.map((adapter) => {
      const keyInfo = resolveApiKey(adapter.config, this.projectRoot);
      const isKeyless = adapter.config.apiKeyEnv === "NONE";
      const provModels = models.filter((m) => m.providerId === adapter.id);
      return {
        providerId: adapter.id,
        name: adapter.config.name,
        configured: isKeyless || Boolean(keyInfo.key),
        keySource: isKeyless ? "local" : keyInfo.source,
        reachable: !errors[adapter.id],
        freeModelCount: provModels.length,
        toolCapableCount: provModels.filter((m) => m.supportsTools).length,
        cooldownModels: this.health.getCooldownsForProvider(adapter.id),
        error: errors[adapter.id],
        checkedAt: now,
      };
    });
  }
}
