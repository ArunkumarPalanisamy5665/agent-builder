import { execFile } from "node:child_process";
import {
  detectDependencyInstall,
  detectGitPushOrDeploy,
  isSafeReadOnlyCommand,
} from "../security/policy.js";
import { redactSecrets } from "../security/secrets.js";
import type { RegisteredTool } from "./registry.js";

function runShellAsync(
  command: string,
  cwd: string,
  timeoutMs: number
): Promise<{ ok: boolean; exitCode: number; output: string }> {
  return new Promise((resolve) => {
    execFile(
      "/bin/sh",
      ["-c", command],
      { cwd, encoding: "utf8", timeout: timeoutMs, maxBuffer: 2 * 1024 * 1024 },
      (err, stdout, stderr) => {
        if (!err) {
          resolve({ ok: true, exitCode: 0, output: redactSecrets(String(stdout ?? "").slice(0, 12_000)) });
          return;
        }
        const e = err as { code?: number; killed?: boolean; message?: string };
        const combined = redactSecrets(
          `${stdout ?? ""}\n${stderr ?? ""}\n${e.killed ? "Command timed out." : e.message ?? ""}`.trim()
        );
        resolve({
          ok: false,
          exitCode: typeof e.code === "number" ? e.code : 1,
          output: combined.slice(0, 12_000),
        });
      }
    );
  });
}

export const shellTools: RegisteredTool[] = [
  {
    definition: {
      name: "run_command",
      description:
        "Execute a shell command inside the project root. Safe read-only commands auto-run; mutating/build/install/push commands require approval.",
      parameters: {
        type: "object",
        properties: {
          command: { type: "string", description: "Exact shell command to execute." },
          reason: { type: "string", description: "Why this command is needed." },
          timeoutMs: { type: "number", description: "Optional timeout in ms (default 30000)." },
        },
        required: ["command"],
      },
    },
    async execute(args, ctx) {
      const command = String(args.command ?? "").trim();
      if (!command) return JSON.stringify({ error: "Empty command." });

      const action = detectGitPushOrDeploy(command)
        ? "git_push"
        : detectDependencyInstall(command)
          ? "install_deps"
          : "run_command";

      if (action === "run_command" && isSafeReadOnlyCommand(command)) {
        ctx.logger.audit("safe_readonly_command", { command: redactSecrets(command) });
      } else {
        const decision = await ctx.approve({
          action,
          target: command,
          reason: String(args.reason ?? `Execute ${action} inside project root.`),
        });
        if (!decision.approved) {
          return JSON.stringify({ error: decision.message ?? "Command denied by user." });
        }
      }

      const timeoutMs = typeof args.timeoutMs === "number" ? Math.min(args.timeoutMs, 60_000) : 30_000;
      const result = await runShellAsync(command, ctx.projectRoot, timeoutMs);
      ctx.logger.audit("command_executed", {
        action,
        command: redactSecrets(command),
        ok: result.ok,
        status: result.exitCode,
      });
      return JSON.stringify(result);
    },
  },
];
