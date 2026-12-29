import fs from "node:fs";
import path from "node:path";
import { getProjectStateDir } from "../config/loadConfig.js";
import type { DiscoveredModel, ProviderAdapter } from "./types.js";

interface DiscoveryCacheFile {
  updatedAt: string;
  providers: Record<string, { fetchedAt: number; models: DiscoveredModel[]; error?: string }>;
}

export class ModelDiscoveryService {
  private readonly cachePath: string;

  constructor(
    private readonly projectRoot: string,
    private readonly ttlMs: number,
    private readonly fetchImpl: typeof fetch = fetch
  ) {
    this.cachePath = path.join(getProjectStateDir(projectRoot), "models-cache.json");
  }

  private readCache(): DiscoveryCacheFile {
    if (!fs.existsSync(this.cachePath)) {
      return { updatedAt: new Date(0).toISOString(), providers: {} };
    }
    try {
      return JSON.parse(fs.readFileSync(this.cachePath, "utf8")) as DiscoveryCacheFile;
    } catch {
      return { updatedAt: new Date(0).toISOString(), providers: {} };
    }
  }

  private writeCache(cache: DiscoveryCacheFile): void {
    fs.mkdirSync(path.dirname(this.cachePath), { recursive: true });
    cache.updatedAt = new Date().toISOString();
    fs.writeFileSync(this.cachePath, JSON.stringify(cache, null, 2), "utf8");
  }

  async discoverAll(
    adapters: ProviderAdapter[],
    options: { forceRefresh?: boolean } = {}
  ): Promise<{
    models: DiscoveredModel[];
    errors: Record<string, string>;
  }> {
    const cache = this.readCache();
    const now = Date.now();
    const allModels: DiscoveredModel[] = [];
    const errors: Record<string, string> = {};

    await Promise.all(
      adapters.map(async (adapter) => {
        if (!adapter.config.enabled) return;

        const cached = cache.providers[adapter.id];
        const fresh =
          !options.forceRefresh &&
          cached &&
          cached.models.length > 0 &&
          now - cached.fetchedAt < this.ttlMs;

        if (fresh) {
          allModels.push(...cached.models.map((m) => ({ ...m, source: "cache" as const })));
          return;
        }

        try {
          const live = await adapter.discoverFreeModels(this.fetchImpl, this.projectRoot);
          // Strict free-only enforcement!
          const strictlyFree = live.filter((m) => m.isFree);
          cache.providers[adapter.id] = { fetchedAt: now, models: strictlyFree };
          allModels.push(...strictlyFree);
        } catch (err) {
          const message = err instanceof Error ? err.message : String(err);
          errors[adapter.id] = message;
          if (cached && cached.models.length > 0) {
            allModels.push(...cached.models.map((m) => ({ ...m, source: "cache" as const })));
          }
        }
      })
    );

    this.writeCache(cache);
    return { models: allModels, errors };
  }
}
