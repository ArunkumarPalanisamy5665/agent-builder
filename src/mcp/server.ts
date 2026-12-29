import { Server } from "@modelcontextprotocol/sdk/server/index.js";
import { StdioServerTransport } from "@modelcontextprotocol/sdk/server/stdio.js";
import {
  CallToolRequestSchema,
  ListToolsRequestSchema,
} from "@modelcontextprotocol/sdk/types.js";
import { runAgentTask } from "../agent/loop.js";
import { loadConfig, TaskCategorySchema } from "../config/loadConfig.js";
import { ModelRouter } from "../providers/router.js";
import { createMcpApprovalHandler } from "../security/policy.js";
import { ExecutionLogger } from "../storage/logger.js";
import { SnapshotManager } from "../storage/snapshots.js";
import { createDefaultToolRegistry } from "../tools/index.js";

export async function startMcpServer(projectRoot = process.cwd()): Promise<void> {
  const config = loadConfig();
  const logger = new ExecutionLogger(projectRoot, "mcp");
  const snapshots = new SnapshotManager(projectRoot);
  const router = new ModelRouter(config, projectRoot, logger);
  const tools = createDefaultToolRegistry();

  const server = new Server(
    { name: "free-code-agent", version: "0.1.0" },
    { capabilities: { tools: {} } }
  );

  server.setRequestHandler(ListToolsRequestSchema, async () => {
    const toolEntries = tools.getDefinitions().map((t) => ({
      name: t.name,
      description: t.description,
      inputSchema: {
        ...t.parameters,
        properties: {
          ...((t.parameters.properties as Record<string, unknown>) ?? {}),
          approved: {
            type: "boolean",
            description:
              "Explicit user approval flag required for shell commands, deletions, overwrites, dependency installs, and git push.",
          },
        },
      },
    }));

    return {
      tools: [
        ...toolEntries,
        {
          name: "ask_free_agent",
          description:
            "Delegate a coding, review, debugging, or repo-analysis task to free-code-agent using dynamic free-tier routing (OpenRouter, Google AI Studio, Groq).",
          inputSchema: {
            type: "object",
            properties: {
              task: { type: "string", description: "Coding or analysis task." },
              category: {
                type: "string",
                enum: ["FAST", "CODE", "REASONING", "LARGE_CONTEXT"],
                description: "Optional routing category override.",
              },
              approved: {
                type: "boolean",
                description: "Explicit user approval for risky actions inside the task.",
              },
            },
            required: ["task"],
          },
        },
        {
          name: "agent_health",
          description: "Check configured free-tier LLM providers, available free model counts, and cooldown status.",
          inputSchema: { type: "object", properties: {} },
        },
        {
          name: "rollback_last_change",
          description: "Rollback the most recent file edit/create/delete snapshot in the project.",
          inputSchema: {
            type: "object",
            properties: {
              snapshotId: { type: "string", description: "Optional snapshot ID." },
            },
          },
        },
      ],
    };
  });

  server.setRequestHandler(CallToolRequestSchema, async (req) => {
    const name = req.params.name;
    const args = (req.params.arguments ?? {}) as Record<string, unknown>;
    const explicitlyApproved = args.approved === true;
    const approve = createMcpApprovalHandler(explicitlyApproved);

    try {
      if (name === "agent_health") {
        const status = await router.checkHealth();
        return { content: [{ type: "text", text: JSON.stringify(status, null, 2) }] };
      }

      if (name === "rollback_last_change") {
        const res = snapshots.rollback(
          typeof args.snapshotId === "string" ? args.snapshotId : undefined
        );
        return { content: [{ type: "text", text: JSON.stringify(res, null, 2) }] };
      }

      if (name === "ask_free_agent") {
        const task = String(args.task ?? "").trim();
        if (!task) {
          return {
            content: [{ type: "text", text: JSON.stringify({ error: "Missing required 'task'." }) }],
            isError: true,
          };
        }
        const parsedCat = TaskCategorySchema.safeParse(args.category);
        const result = await runAgentTask({
          task,
          projectRoot,
          router,
          tools,
          snapshots,
          logger,
          approve,
          category: parsedCat.success ? parsedCat.data : undefined,
          maxSteps: config.maxAgentSteps,
        });
        return { content: [{ type: "text", text: JSON.stringify(result, null, 2) }] };
      }

      if (tools.has(name)) {
        const cleanArgs = { ...args };
        delete cleanArgs.approved;
        const output = await tools.execute(name, JSON.stringify(cleanArgs), {
          projectRoot,
          snapshots,
          logger,
          approve,
        });
        return { content: [{ type: "text", text: output }] };
      }

      return {
        content: [{ type: "text", text: JSON.stringify({ error: `Unknown tool: ${name}` }) }],
        isError: true,
      };
    } catch (err) {
      return {
        content: [
          {
            type: "text",
            text: JSON.stringify({ error: err instanceof Error ? err.message : String(err) }),
          },
        ],
        isError: true,
      };
    }
  });

  const transport = new StdioServerTransport();
  await server.connect(transport);
}
