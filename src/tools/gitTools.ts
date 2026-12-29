import { execFileSync } from "node:child_process";
import { redactSecrets } from "../security/secrets.js";
import type { RegisteredTool } from "./registry.js";

function runGit(cwd: string, args: string[]): string {
  return redactSecrets(
    execFileSync("git", args, {
      cwd,
      encoding: "utf8",
      maxBuffer: 2 * 1024 * 1024,
      stdio: ["ignore", "pipe", "pipe"],
    })
  );
}

export const gitTools: RegisteredTool[] = [
  {
    definition: {
      name: "git_status",
      description: "Read-only git status inside the project repository.",
      parameters: { type: "object", properties: {} },
    },
    async execute(_args, ctx) {
      return JSON.stringify({ ok: true, output: runGit(ctx.projectRoot, ["status", "--short", "-b"]) });
    },
  },
  {
    definition: {
      name: "git_diff",
      description: "Read-only git diff (unstaged or staged) inside the project repository.",
      parameters: {
        type: "object",
        properties: {
          staged: { type: "boolean", description: "Show staged changes if true." },
        },
      },
    },
    async execute(args, ctx) {
      const gitArgs = args.staged ? ["diff", "--cached"] : ["diff"];
      return JSON.stringify({ ok: true, output: runGit(ctx.projectRoot, gitArgs).slice(0, 16_000) });
    },
  },
  {
    definition: {
      name: "git_log",
      description: "Read-only recent git commit log.",
      parameters: {
        type: "object",
        properties: {
          count: { type: "number", description: "Number of commits (default 10)." },
        },
      },
    },
    async execute(args, ctx) {
      const count = typeof args.count === "number" ? Math.min(Math.max(1, args.count), 50) : 10;
      return JSON.stringify({
        ok: true,
        output: runGit(ctx.projectRoot, ["log", `-n${count}`, "--oneline"]),
      });
    },
  },
  {
    definition: {
      name: "git_push",
      description: "Push commits to a remote Git repository (ALWAYS requires explicit user approval).",
      parameters: {
        type: "object",
        properties: {
          remote: { type: "string", description: "Remote name (default origin)." },
          branch: { type: "string", description: "Branch name (optional)." },
        },
      },
    },
    async execute(args, ctx) {
      const remote = String(args.remote ?? "origin");
      const branch = args.branch ? String(args.branch) : undefined;
      const target = branch ? `git push ${remote} ${branch}` : `git push ${remote}`;
      const decision = await ctx.approve({
        action: "git_push",
        target,
        reason: "Push local commits to remote repository.",
      });
      if (!decision.approved) {
        return JSON.stringify({ error: decision.message ?? "git push denied." });
      }
      const pushArgs = branch ? ["push", remote, branch] : ["push", remote];
      return JSON.stringify({ ok: true, output: runGit(ctx.projectRoot, pushArgs) });
    },
  },
];
