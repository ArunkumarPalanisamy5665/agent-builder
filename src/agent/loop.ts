import crypto from "node:crypto";
import type { TaskCategory } from "../config/loadConfig.js";
import { ProjectContextStore } from "../context/store.js";
import { classifyTaskCategory, type ModelRouter } from "../providers/router.js";
import type { ChatMessage } from "../providers/types.js";
import type { ApprovalHandler } from "../security/policy.js";
import { redactSecrets } from "../security/secrets.js";
import type { ExecutionLogger } from "../storage/logger.js";
import type { SnapshotManager } from "../storage/snapshots.js";
import type { ToolRegistry } from "../tools/registry.js";

export interface ConversationTurn {
  role: "user" | "assistant";
  content: string;
}

export interface AgentRunResult {
  sessionId: string;
  category: TaskCategory;
  finalAnswer: string;
  providerUsed: string;
  modelUsed: string;
  stepsExecuted: number;
  aborted?: boolean;
  toolCallsExecuted: Array<{ name: string; ok: boolean }>;
}

const SYSTEM_PROMPT = `You are free-code-agent, a senior software engineer CLI & IDE coding assistant.
Rules:
1. ALWAYS use built-in read/search tools (analyze_repo, list_files, search_repo, read_file) instead of run_command for exploring folders, listing files (never run ls/find/cat/grep via run_command!).
2. Reserve run_command strictly for builds, tests, git operations, or commands that have no built-in tool.
3. Always inspect relevant files before editing them. Make minimal, surgical edits with edit_file or create_file.
4. Never expose secrets, API keys, or credentials.
5. Respect user approvals: if a tool returns APPROVAL_REQUIRED or denied, explain clearly and do not retry the same denied command.
6. Verify your work accurately; never claim tests passed unless run_command actually ran them and succeeded.
7. Long-running interactive commands (like \`flutter run\`, \`npm run dev\`, servers) time out inside run_command after 30s. For Flutter/mobile apps: run \`flutter devices\` first, check exact project path via \`list_files\`, and if a real device is attached either launch detached (\`nohup ... > /tmp/app.log 2>&1 &\`) or run a build check and give the exact command to run in the integrated terminal.
8. For Android screen testing & screenshots, use the built-in \`device_list\`, \`device_ui_dump\`, \`device_tap\`, \`device_input_text\`, \`device_key\`, and \`device_screenshot\` tools. ALWAYS include the returned markdown image snippet \`![name](/api/raw-file?path=...)\` directly in your final response so screenshots render inline in the chat!
9. Keep final answers concise, structured, and list exact file paths changed.`;

export async function runAgentTask(params: {
  task: string;
  projectRoot: string;
  router: ModelRouter;
  tools: ToolRegistry;
  snapshots: SnapshotManager;
  logger: ExecutionLogger;
  approve: ApprovalHandler;
  history?: ConversationTurn[];
  images?: string[];
  signal?: AbortSignal;
  category?: TaskCategory;
  maxSteps?: number;
  preferredProvider?: string;
  preferredModel?: string;
  onEvent?: (msg: string) => void;
  onToken?: (token: string) => void;
}): Promise<AgentRunResult> {
  const sessionId = crypto.randomBytes(4).toString("hex");
  const contextStore = new ProjectContextStore(params.projectRoot);
  const contextSummary = contextStore.toPromptSummary();
  const category = params.category ?? classifyTaskCategory(params.task, contextSummary.length);
  const maxSteps = params.maxSteps ?? 14;

  const historyMsgs: ChatMessage[] = (params.history ?? []).slice(-12).map((h) => ({
    role: h.role,
    content: h.content,
  }));

  const messages: ChatMessage[] = [
    { role: "system", content: SYSTEM_PROMPT },
    ...(contextSummary ? [{ role: "system" as const, content: contextSummary }] : []),
    ...historyMsgs,
    { role: "user", content: params.task, images: params.images },
  ];

  const toolCallsExecuted: Array<{ name: string; ok: boolean }> = [];
  let providerUsed = "";
  let modelUsed = "";
  let finalAnswer = "";
  let aborted = false;

  for (let step = 1; step <= maxSteps; step++) {
    if (params.signal?.aborted) {
      aborted = true;
      finalAnswer = "Generation stopped by user.";
      break;
    }

    const response = await params.router.chat(
      category,
      {
        messages,
        tools: params.tools.getDefinitions(),
        toolChoice: "auto",
        temperature: 0.15,
        signal: params.signal,
        stream: Boolean(params.onToken),
        onToken: params.onToken,
      },
      {
        preferredProvider: params.preferredProvider,
        preferredModel: params.preferredModel,
      }
    );

    if (params.signal?.aborted) {
      aborted = true;
      finalAnswer = "Generation stopped by user.";
      break;
    }

    providerUsed = response.providerId;
    modelUsed = response.model;
    params.onEvent?.(
      `[step ${step}/${maxSteps}] ${providerUsed}/${modelUsed} (${response.latencyMs}ms, tools=${response.toolCalls.length})`
    );

    if (response.toolCalls.length === 0) {
      finalAnswer = redactSecrets(response.content || "(No response content)");
      break;
    }

    messages.push({
      role: "assistant",
      content: response.content,
      toolCalls: response.toolCalls,
    });

    for (const call of response.toolCalls) {
      if (params.signal?.aborted) {
        aborted = true;
        finalAnswer = "Generation stopped by user.";
        break;
      }
      params.onEvent?.(`  -> tool: ${call.name}`);
      const output = await params.tools.execute(call.name, call.argumentsJson, {
        projectRoot: params.projectRoot,
        snapshots: params.snapshots,
        logger: params.logger,
        approve: params.approve,
      });
      const ok = !/"error"\s*:/.test(output);
      toolCallsExecuted.push({ name: call.name, ok });
      messages.push({
        role: "tool",
        toolCallId: call.id,
        name: call.name,
        content: output.slice(0, 16_000),
      });
    }
    if (aborted) break;
  }

  if (!finalAnswer) {
    finalAnswer = `Reached max steps (${maxSteps}) using ${providerUsed}/${modelUsed}. Review logs at ${params.logger.path}.`;
  }

  contextStore.recordSession({
    id: sessionId,
    startedAt: new Date().toISOString(),
    task: params.task,
    providerUsed,
    modelUsed,
    summary: finalAnswer.slice(0, 220),
  });

  return {
    sessionId,
    category,
    finalAnswer,
    providerUsed,
    modelUsed,
    stepsExecuted: Math.min(maxSteps, toolCallsExecuted.length + 1),
    aborted,
    toolCallsExecuted,
  };
}
