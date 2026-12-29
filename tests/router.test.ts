import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { loadConfig } from "../src/config/loadConfig.js";
import { GoogleAdapter } from "../src/providers/adapters/google.js";
import { GroqAdapter } from "../src/providers/adapters/groq.js";
import { OpenRouterAdapter } from "../src/providers/adapters/openrouter.js";
import { classifyTaskCategory, ModelRouter } from "../src/providers/router.js";
import {
  extractReasoningTags,
  FreeQuotaExhaustedError,
  ProviderApiError,
  type ChatRequest,
  type ChatResponse,
  type DiscoveredModel,
  type ProviderAdapter,
} from "../src/providers/types.js";

function makeTempDir(): string {
  return fs.mkdtempSync(path.join(os.tmpdir(), "fca-router-"));
}

test("classifyTaskCategory maps prompts to FAST, CODE, REASONING, LARGE_CONTEXT", () => {
  assert.equal(classifyTaskCategory("what is a closure?"), "FAST");
  assert.equal(classifyTaskCategory("fix this bug in auth.ts"), "CODE");
  assert.equal(classifyTaskCategory("design system architecture for multi-step planner"), "REASONING");
  assert.equal(classifyTaskCategory("review the whole repo"), "LARGE_CONTEXT");
  assert.equal(classifyTaskCategory("summarize", 150_000), "LARGE_CONTEXT");
});

test("extractReasoningTags strips <think> blocks cleanly", () => {
  const out = extractReasoningTags("<think>step 1\nstep 2</think>\nconst x = 42;");
  assert.equal(out.content, "const x = 42;");
  assert.equal(out.reasoning, "step 1\nstep 2");
});

test("OpenRouterAdapter filters strictly to free models and detects tools/vision/reasoning", async () => {
  const config = loadConfig();
  const orCfg = config.providers.find((p) => p.id === "openrouter")!;
  const adapter = new OpenRouterAdapter(orCfg);

  const mockFetch: typeof fetch = async () =>
    new Response(
      JSON.stringify({
        data: [
          {
            id: "qwen/qwen3.8-27b:free",
            name: "Qwen 3.8 27B Free",
            context_length: 262144,
            pricing: { prompt: "0", completion: "0" },
            supported_parameters: ["tools", "reasoning", "response_format"],
          },
          {
            id: "anthropic/claude-opus-paid",
            name: "Paid Opus",
            context_length: 200000,
            pricing: { prompt: "0.000015", completion: "0.000075" },
            supported_parameters: ["tools"],
          },
          {
            id: "nvidia/nemotron-3.5-super-vl:free",
            name: "Nemotron Super VL Free",
            context_length: 1000000,
            pricing: { prompt: "0", completion: "0" },
            supported_parameters: ["tools"],
            architecture: { modality: "text+image->text" },
          },
        ],
      }),
      { status: 200 }
    );

  const models = await adapter.discoverFreeModels(mockFetch);
  assert.equal(models.length, 2);
  assert.ok(models.every((m) => m.isFree));
  assert.ok(!models.some((m) => m.id.includes("paid")));
  const nem = models.find((m) => m.id.includes("nemotron"));
  assert.equal(nem?.supportsVision, true);
  assert.equal(nem?.supportsTools, true);
});

test("GoogleAdapter excludes non-free/blocked models and GroqAdapter boosts speed", async () => {
  const config = loadConfig();
  const gCfg = config.providers.find((p) => p.id === "google")!;
  const qCfg = config.providers.find((p) => p.id === "groq")!;
  process.env.GEMINI_API_KEY = "AIzaTESTKEY12345678901234567890";
  process.env.GROQ_API_KEY = "gsk_TESTKEY12345678901234567890";

  try {
    const gAdapter = new GoogleAdapter(gCfg);
    const gModels = await gAdapter.discoverFreeModels(async () =>
      new Response(
        JSON.stringify({
          models: [
            {
              name: "models/gemini-2.5-flash",
              inputTokenLimit: 1048576,
              supportedGenerationMethods: ["generateContent"],
            },
            {
              name: "models/imagen-3.0-generate",
              inputTokenLimit: 1024,
              supportedGenerationMethods: ["generateContent"],
            },
          ],
        }),
        { status: 200 }
      )
    );
    assert.equal(gModels.length, 1);
    assert.equal(gModels[0].id, "gemini-2.5-flash");

    const qAdapter = new GroqAdapter(qCfg);
    const qModels = await qAdapter.discoverFreeModels(async () =>
      new Response(
        JSON.stringify({
          data: [
            { id: "openai/gpt-oss-20b", active: true, context_window: 131072 },
            { id: "whisper-large-v3", active: true, context_window: 448 },
          ],
        }),
        { status: 200 }
      )
    );
    assert.equal(qModels.length, 1);
    assert.equal(qModels[0].id, "openai/gpt-oss-20b");
    assert.ok(qModels[0].speedScore >= 80);
  } finally {
    delete process.env.GEMINI_API_KEY;
    delete process.env.GROQ_API_KEY;
  }
});

test("ModelRouter falls back automatically on 429 and throws FreeQuotaExhaustedError when all fail", async () => {
  const dir = makeTempDir();
  const config = loadConfig();

  const makeMockAdapter = (
    id: string,
    models: DiscoveredModel[],
    handler: (req: ChatRequest) => Promise<ChatResponse>
  ): ProviderAdapter => ({
    id,
    config: config.providers.find((p) => p.id === id)!,
    isConfigured: () => true,
    discoverFreeModels: async () => models,
    chat: async (req) => handler(req),
  });

  const modelA: DiscoveredModel = {
    providerId: "openrouter",
    id: "model-a:free",
    name: "Model A",
    contextLength: 262144,
    isFree: true,
    supportsTools: true,
    supportsVision: false,
    supportsReasoning: true,
    supportsStructuredOutput: true,
    codingScore: 95,
    speedScore: 60,
    contextScore: 90,
    source: "live",
    discoveredAt: new Date().toISOString(),
  };

  const modelB: DiscoveredModel = {
    ...modelA,
    providerId: "groq",
    id: "model-b",
    name: "Model B",
    codingScore: 80,
    speedScore: 95,
  };

  const adapterA = makeMockAdapter("openrouter", [modelA], async () => {
    throw new ProviderApiError("HTTP 429: rate limit", "openrouter", "model-a:free", 429, 5000);
  });

  const adapterB = makeMockAdapter("groq", [modelB], async (req) => ({
    providerId: "groq",
    model: req.model,
    content: "fixed by fallback",
    toolCalls: [],
    latencyMs: 42,
  }));

  const router = new ModelRouter(config, dir, undefined, fetch, [adapterA, adapterB]);
  const res = await router.chat("CODE", { messages: [{ role: "user", content: "fix bug" }] });
  assert.equal(res.providerId, "groq");
  assert.equal(res.content, "fixed by fallback");
  assert.equal(router.health.isCoolingDown("openrouter", "model-a:free"), true);

  // Now fail both providers -> must throw FreeQuotaExhaustedError clearly
  const failB = makeMockAdapter("groq", [modelB], async () => {
    throw new ProviderApiError("HTTP 429: daily quota exceeded", "groq", "model-b", 429, undefined, true);
  });
  const router2 = new ModelRouter(config, dir, undefined, fetch, [adapterA, failB]);
  await assert.rejects(
    () => router2.chat("CODE", { messages: [{ role: "user", content: "fix bug" }] }),
    (err: unknown) => err instanceof FreeQuotaExhaustedError && err.message.includes("No paid models were used")
  );

  fs.rmSync(dir, { recursive: true, force: true });
});
