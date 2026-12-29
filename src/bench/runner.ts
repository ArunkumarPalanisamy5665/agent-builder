import fs from "node:fs";
import path from "node:path";
import { getProjectStateDir } from "../config/loadConfig.js";
import type { BenchmarkScoreEntry, ModelRouter } from "../providers/router.js";
import { BENCHMARK_TASKS } from "./tasks.js";

export interface BenchmarkReportItem extends BenchmarkScoreEntry {
  passed: number;
  total: number;
  errors: string[];
}

export async function runBenchmarks(
  router: ModelRouter,
  projectRoot: string,
  options: { maxModels?: number } = {}
): Promise<BenchmarkReportItem[]> {
  const candidates = await router.rankCandidates("CODE", { requireTools: false });
  const targets = candidates.slice(0, options.maxModels ?? 5);
  const report: BenchmarkReportItem[] = [];

  for (const candidate of targets) {
    const adapter = router.adapters.find((a) => a.id === candidate.providerId);
    if (!adapter) continue;

    let passed = 0;
    let totalLatency = 0;
    const errors: string[] = [];

    for (const task of BENCHMARK_TASKS) {
      try {
        const res = await adapter.chat(
          {
            model: candidate.id,
            messages: [{ role: "user", content: task.prompt }],
            temperature: 0,
            maxTokens: 500,
          },
          fetch,
          projectRoot
        );
        totalLatency += res.latencyMs;
        if (task.validate(res.content)) {
          passed++;
        }
      } catch (err) {
        errors.push(`${task.id}: ${err instanceof Error ? err.message : String(err)}`);
      }
    }

    const total = BENCHMARK_TASKS.length;
    const passRate = Math.round((passed / total) * 100);
    const avgLatencyMs = Math.round(totalLatency / Math.max(1, total));
    report.push({
      providerId: candidate.providerId,
      model: candidate.id,
      passed,
      total,
      passRate,
      avgLatencyMs,
      testedAt: new Date().toISOString(),
      errors,
    });
  }

  // Save results so future routing incorporates real measured pass rates.
  const outFile = path.join(getProjectStateDir(projectRoot), "benchmarks.json");
  fs.mkdirSync(path.dirname(outFile), { recursive: true });
  const scores: BenchmarkScoreEntry[] = report.map((r) => ({
    providerId: r.providerId,
    model: r.model,
    passRate: r.passRate,
    avgLatencyMs: r.avgLatencyMs,
    testedAt: r.testedAt,
  }));
  fs.writeFileSync(outFile, JSON.stringify({ updatedAt: new Date().toISOString(), scores }, null, 2), "utf8");

  return report.sort((a, b) => b.passRate - a.passRate || a.avgLatencyMs - b.avgLatencyMs);
}
