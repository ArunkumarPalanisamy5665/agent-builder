import type { ToolDefinition } from "../providers/types.js";
import type { ApprovalHandler } from "../security/policy.js";
import type { ExecutionLogger } from "../storage/logger.js";
import type { SnapshotManager } from "../storage/snapshots.js";

export interface ToolContext {
  projectRoot: string;
  snapshots: SnapshotManager;
  logger: ExecutionLogger;
  approve: ApprovalHandler;
}

export interface RegisteredTool {
  definition: ToolDefinition;
  execute(args: Record<string, unknown>, ctx: ToolContext): Promise<string>;
}

export class ToolRegistry {
  private readonly tools = new Map<string, RegisteredTool>();

  register(tool: RegisteredTool): void {
    this.tools.set(tool.definition.name, tool);
  }

  getDefinitions(): ToolDefinition[] {
    return Array.from(this.tools.values()).map((t) => t.definition);
  }

  has(name: string): boolean {
    return this.tools.has(name);
  }

  async execute(name: string, argsJson: string, ctx: ToolContext): Promise<string> {
    const tool = this.tools.get(name);
    if (!tool) {
      return JSON.stringify({ error: `Unknown tool '${name}'` });
    }
    let parsed: Record<string, unknown>;
    try {
      parsed = argsJson.trim() ? (JSON.parse(argsJson) as Record<string, unknown>) : {};
    } catch (err) {
      return JSON.stringify({
        error: `Invalid JSON arguments for '${name}': ${err instanceof Error ? err.message : String(err)}`,
      });
    }
    ctx.logger.audit("tool_call", { tool: name, argsKeys: Object.keys(parsed) });
    try {
      const output = await tool.execute(parsed, ctx);
      return output;
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      ctx.logger.error("tool_error", { tool: name, message });
      return JSON.stringify({ error: message });
    }
  }
}
