# free-code-agent (`fca`)

Lightweight **CLI + MCP AI coding agent** built in **TypeScript + Node.js (`>=22`)** that routes strictly across **free-tier cloud LLM providers** (**OpenRouter**, **Google AI Studio**, **Groq**) with:

- **Zero local LLM downloads** (tiny footprint for 8 GB Macs).
- **Dynamic live model discovery** (`GET /models` cached with TTL, strict free-pricing & tool-calling filters).
- **Pluggable provider adapters** behind a unified `ProviderAdapter` interface (`config/providers.json`).
- **4-category intelligent routing:** `FAST`, `CODE`, `REASONING`, `LARGE_CONTEXT`.
- **Automatic fallback, cooldowns, and retry** on `429` / `5xx` / timeouts — throws a clear `FreeQuotaExhaustedError` instead of ever falling back to paid models.
- **Safety & rollback:** autonomous read/search/create/edit inside project root with automatic pre-edit snapshots (`fca rollback`); explicit approval required for shell commands, deletions, overwrites, dependency installs, `git push`, and outside-root access.
- **Built-in coding benchmark runner** (`fca bench`) that writes real pass rates into `.free-agent/benchmarks.json` to guide routing.
- **MCP stdio server** (`fca mcp`) usable inside **Antigravity** and **Claude**.

## 1. Honest Limitations & Disclaimers

- Free tiers are **not guaranteed unlimited lifetime-free uptime** — providers rotate models, enforce RPM/RPD caps, and may change policies.
- Free-tier models are **not claimed equal to frontier paid models** without measured results from `fca bench`.
- Prompts sent to Google AI Studio's free tier or some free OpenRouter endpoints may be logged/used by providers — never send production secrets or confidential client code.
- No accounts are created automatically; register directly using the links below.

## 2. Quick Setup

### Step 1: Create free API keys (no credit card required)
1. **OpenRouter:** https://openrouter.ai/keys
2. **Google AI Studio (Gemini):** https://aistudio.google.com/apikey
3. **Groq:** https://console.groq.com/keys

### Step 2: Store keys securely (macOS Keychain primary, `0600` `.env` fallback)
```bash
cd /Users/dreamstechnologies/.gemini/antigravity/scratch/free-code-agent
npm run dev -- auth set openrouter
npm run dev -- auth set google
npm run dev -- auth set groq
npm run dev -- auth status
```

### Step 3: Verify health, discover live free models & benchmark
```bash
npm run dev -- health
npm run dev -- models --refresh
npm run dev -- models --cat CODE
npm run dev -- bench --max 3
```

## 3. Daily Usage (CLI)

```bash
npm run dev -- plan "Add input validation to src/auth.ts"
npm run dev -- run "Find and fix any bug in src/utils.ts"
npm run dev -- chat
npm run dev -- snapshots
npm run dev -- rollback
```

## 4. Connect to Antigravity / Claude via MCP

Build first:
```bash
npm run build
```

Add this MCP server entry to your Antigravity / Claude MCP config (replace `--root` with your target project):

```json
{
  "mcpServers": {
    "free-code-agent": {
      "command": "node",
      "args": [
        "/Users/dreamstechnologies/.gemini/antigravity/scratch/free-code-agent/dist/cli.js",
        "mcp",
        "--root",
        "/path/to/your/project"
      ]
    }
  }
}
```

Risky MCP tools (`run_command`, `delete_file`, `git_push`, overwriting existing files) **fail closed** returning `APPROVAL_REQUIRED` unless `approved: true` is passed after confirming with the user.

## 5. Adding a New Free Provider (Zero Core Changes)

Add an entry to `config/providers.json` with `"adapter": "openai-compat"`, `"baseUrl"`, `"modelsUrl"`, `"apiKeyEnv"`, and `"strictFreeOnly": true`.

## 6. Automated Tests

```bash
npm run build
npm test
```
