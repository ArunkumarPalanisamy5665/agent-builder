#!/usr/bin/env node
import readline from "node:readline/promises";
import { stdin, stdout } from "node:process";
import { runAgentTask } from "./agent/loop.js";
import { createTaskPlan } from "./agent/planner.js";
import { runBenchmarks } from "./bench/runner.js";
import { loadConfig, TaskCategorySchema, type TaskCategory } from "./config/loadConfig.js";
import { analyzeRepository } from "./context/repoIndex.js";
import { startMcpServer } from "./mcp/server.js";
import { ModelRouter } from "./providers/router.js";
import { createCliApprovalHandler } from "./security/policy.js";
import {
  deleteFromKeychain,
  resolveApiKey,
  saveToEnvFile,
  saveToKeychain,
} from "./security/secrets.js";
import { ExecutionLogger } from "./storage/logger.js";
import { SnapshotManager } from "./storage/snapshots.js";
import { createDefaultToolRegistry } from "./tools/index.js";
import { createUiServer } from "./ui/server.js";

function printHelp(): void {
  console.log(`free-code-agent (fca) — Lightweight free-tier CLI + MCP coding agent

Usage:
  fca auth status                         Show configured providers (keys never printed)
  fca auth set <provider> [--env]         Store API key securely (macOS Keychain or 0600 .env)
  fca auth remove <provider>              Remove stored Keychain key
  fca health                              Refresh & check all free providers + cooldowns
  fca models [--refresh] [--cat <CAT>]    List discovered free models (FAST|CODE|REASONING|LARGE_CONTEXT)
  fca plan "<task>"                       Generate a structured multi-step plan
  fca run "<task>" [--cat <CAT>] [--yes]  Run an autonomous coding task
  fca chat                                Interactive multi-turn coding session
  fca rollback [snapshotId]               Rollback the last (or specified) file snapshot
  fca snapshots                           List recent rollback snapshots
  fca bench [--max <N>]                   Benchmark top discovered free coding models
  fca mcp [--root <path>]                 Start stdio MCP server (for Antigravity / Claude)
  fca ui [--port 4317] [--root <path>]    Start local Antigravity-style web chat UI
`);
}

function getFlag(args: string[], flag: string): string | undefined {
  const idx = args.indexOf(flag);
  if (idx >= 0 && idx + 1 < args.length) return args[idx + 1];
  return undefined;
}

async function main(): Promise<void> {
  const args = process.argv.slice(2);
  const cmd = args[0] ?? "help";
  const projectRoot = getFlag(args, "--root") ?? process.cwd();
  const config = loadConfig();

  if (cmd === "help" || cmd === "--help" || cmd === "-h") {
    printHelp();
    return;
  }

  if (cmd === "mcp") {
    await startMcpServer(projectRoot);
    return;
  }

  if (cmd === "ui") {
    const port = Number(getFlag(args, "--port") ?? "4317");
    const handle = await createUiServer({ initialProjectRoot: projectRoot, port });
    console.log(`\nfree-code-agent UI running at ${handle.url}`);
    console.log(`Authorized project root: ${projectRoot}`);
    console.log("Press Ctrl+C to stop.\n");
    process.on("SIGINT", async () => {
      await handle.close();
      process.exit(0);
    });
    return;
  }

  if (cmd === "auth") {
    const sub = args[1] ?? "status";
    if (sub === "status") {
      console.log("\nProvider API Key Status (values are never displayed):");
      for (const p of config.providers) {
        const info = resolveApiKey(p, projectRoot);
        console.log(
          `  - ${p.id.padEnd(11)} : ${info.key ? "configured" : "missing   "} (source: ${info.source})  signup: ${p.signupUrl ?? "n/a"}`
        );
      }
      return;
    }

    if (sub === "set") {
      const providerId = args[2];
      const prov = config.providers.find((p) => p.id === providerId);
      if (!prov) {
        console.error(`Unknown provider '${providerId}'. Valid: ${config.providers.map((p) => p.id).join(", ")}`);
        process.exit(1);
      }
      const rl = readline.createInterface({ input: stdin, output: stdout });
      const key = (await rl.question(`Enter ${prov.name} API key (${prov.apiKeyEnv}): `)).trim();
      rl.close();
      if (!key) {
        console.error("Empty key; nothing saved.");
        process.exit(1);
      }
      const forceEnv = args.includes("--env");
      if (!forceEnv && prov.keychainService && saveToKeychain(prov.keychainService, key)) {
        console.log(`Saved ${prov.id} key securely to macOS Keychain (${prov.keychainService}).`);
      } else {
        const envFile = saveToEnvFile(prov.apiKeyEnv, key);
        console.log(`Saved ${prov.id} key to ${envFile} (chmod 600).`);
      }
      return;
    }

    if (sub === "remove") {
      const providerId = args[2];
      const prov = config.providers.find((p) => p.id === providerId);
      if (!prov?.keychainService) {
        console.error(`Unknown provider '${providerId}'.`);
        process.exit(1);
      }
      const ok = deleteFromKeychain(prov.keychainService);
      console.log(ok ? `Removed ${providerId} from macOS Keychain.` : `No Keychain entry found for ${providerId}.`);
      return;
    }
  }

  const logger = new ExecutionLogger(projectRoot);
  const snapshots = new SnapshotManager(projectRoot);
  const router = new ModelRouter(config, projectRoot, logger);
  const tools = createDefaultToolRegistry();

  if (cmd === "health") {
    const statuses = await router.checkHealth();
    console.log("\nFree-Tier Provider Health:");
    for (const s of statuses) {
      console.log(
        `  - ${s.providerId.padEnd(11)} | key=${s.configured ? s.keySource : "MISSING"} | reachable=${s.reachable} | freeModels=${s.freeModelCount} | tools=${s.toolCapableCount}${s.error ? ` | error=${s.error}` : ""}`
      );
      for (const cd of s.cooldownModels) {
        console.log(`      cooldown: ${cd.model} until ${cd.until} (${cd.reason})`);
      }
    }
    return;
  }

  if (cmd === "models") {
    const refresh = args.includes("--refresh");
    const catFlag = getFlag(args, "--cat");
    if (catFlag) {
      const cat = TaskCategorySchema.parse(catFlag.toUpperCase()) as TaskCategory;
      const ranked = await router.rankCandidates(cat, { forceRefresh: refresh });
      console.log(`\nRanked free models for ${cat} (${ranked.length}):`);
      for (const m of ranked.slice(0, 20)) {
        console.log(
          `  - ${m.providerId}/${m.id} | ctx=${m.contextLength} | tools=${m.supportsTools} | reason=${m.supportsReasoning} | score=${m.codingScore}`
        );
      }
      return;
    }
    const { models, errors } = await router.discovery.discoverAll(router.adapters, {
      forceRefresh: refresh,
    });
    console.log(`\nDiscovered free models (${models.length}):`);
    for (const m of models.slice(0, 30)) {
      console.log(
        `  - ${m.providerId}/${m.id} | ctx=${m.contextLength} | tools=${m.supportsTools} | vision=${m.supportsVision} | src=${m.source}`
      );
    }
    if (Object.keys(errors).length > 0) {
      console.log("\nDiscovery warnings:");
      for (const [p, e] of Object.entries(errors)) {
        console.log(`  - ${p}: ${e}`);
      }
    }
    return;
  }

  if (cmd === "snapshots") {
    const list = snapshots.list(20);
    if (list.length === 0) {
      console.log("No snapshots yet.");
      return;
    }
    for (const s of list) {
      console.log(`  - ${s.id} | ${s.ts} | ${s.reason} | ${s.relativePath} (existed=${s.existed})`);
    }
    return;
  }

  if (cmd === "rollback") {
    const res = snapshots.rollback(args[1]);
    console.log(`Rollback complete: ${res.action} '${res.restored.relativePath}' (${res.restored.id}).`);
    return;
  }

  if (cmd === "bench") {
    const maxModels = Number(getFlag(args, "--max") ?? "5");
    console.log(`Running coding benchmarks (up to ${maxModels} top free models)...`);
    const results = await runBenchmarks(router, projectRoot, { maxModels });
    if (results.length === 0) {
      console.log("No configured free models available. Run 'fca auth set <provider>' first.");
      return;
    }
    console.log("\nBenchmark Results (saved to .free-agent/benchmarks.json):");
    for (const r of results) {
      console.log(
        `  - ${r.providerId}/${r.model} | ${r.passed}/${r.total} (${r.passRate}%) | avg=${r.avgLatencyMs}ms${r.errors.length ? ` | errors=${r.errors.length}` : ""}`
      );
    }
    return;
  }

  if (cmd === "plan") {
    const task = args.slice(1).filter((a) => !a.startsWith("--")).join(" ").trim();
    if (!task) {
      console.error('Usage: fca plan "<task>"');
      process.exit(1);
    }
    const summary = JSON.stringify(analyzeRepository(projectRoot, 100));
    const plan = await createTaskPlan(router, task, summary);
    console.log(`\nPlan via ${plan.providerId}/${plan.model}:`);
    for (const step of plan.steps) {
      console.log(`  ${step.id}. ${step.title} — ${step.description}`);
    }
    return;
  }

  if (cmd === "run") {
    const catFlag = getFlag(args, "--cat");
    const category = catFlag ? (TaskCategorySchema.parse(catFlag.toUpperCase()) as TaskCategory) : undefined;
    const autoApprove = args.includes("--yes");
    const task = args
      .slice(1)
      .filter((a, i, arr) => !a.startsWith("--") && arr[i - 1] !== "--cat" && arr[i - 1] !== "--root")
      .join(" ")
      .trim();
    if (!task) {
      console.error('Usage: fca run "<task>" [--cat FAST|CODE|REASONING|LARGE_CONTEXT] [--yes]');
      process.exit(1);
    }
    const result = await runAgentTask({
      task,
      projectRoot,
      router,
      tools,
      snapshots,
      logger,
      approve: createCliApprovalHandler(autoApprove),
      category,
      maxSteps: config.maxAgentSteps,
      onEvent: (msg) => console.log(msg),
    });
    console.log(`\n--- Final Answer (${result.providerUsed}/${result.modelUsed}, ${result.category}) ---\n`);
    console.log(result.finalAnswer);
    return;
  }

  if (cmd === "chat") {
    const rl = readline.createInterface({ input: stdin, output: stdout });
    console.log("free-code-agent interactive chat (type 'exit' to quit).");
    const approve = createCliApprovalHandler(false);
    while (true) {
      const task = (await rl.question("\nfca> ")).trim();
      if (!task || task.toLowerCase() === "exit" || task.toLowerCase() === "quit") break;
      try {
        const res = await runAgentTask({
          task,
          projectRoot,
          router,
          tools,
          snapshots,
          logger,
          approve,
          maxSteps: config.maxAgentSteps,
          onEvent: (msg) => console.log(msg),
        });
        console.log(`\n[${res.providerUsed}/${res.modelUsed}]\n${res.finalAnswer}`);
      } catch (err) {
        console.error(`Error: ${err instanceof Error ? err.message : String(err)}`);
      }
    }
    rl.close();
    return;
  }

  console.error(`Unknown command '${cmd}'.`);
  printHelp();
  process.exit(1);
}

main().catch((err) => {
  console.error(err instanceof Error ? err.message : String(err));
  process.exit(1);
});
