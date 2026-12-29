import fs from "node:fs";
import path from "node:path";
import readline from "node:readline/promises";
import { stdin, stdout } from "node:process";

export type ActionType =
  | "read"
  | "search"
  | "create_file"
  | "edit_file"
  | "overwrite_file"
  | "delete_file"
  | "run_command"
  | "install_deps"
  | "git_read"
  | "git_write"
  | "git_push"
  | "outside_root";

export interface ApprovalRequest {
  action: ActionType;
  target: string;
  reason: string;
}

export interface ApprovalResult {
  approved: boolean;
  message?: string;
}

export type ApprovalHandler = (req: ApprovalRequest) => Promise<ApprovalResult>;

export function isPathInsideRoot(projectRoot: string, targetPath: string): {
  allowed: boolean;
  resolved: string;
  reason?: string;
} {
  const realRoot = fs.existsSync(projectRoot)
    ? fs.realpathSync(projectRoot)
    : path.resolve(projectRoot);
  const candidate = path.isAbsolute(targetPath)
    ? path.resolve(targetPath)
    : path.resolve(realRoot, targetPath);

  // Resolve symlinks on the deepest existing ancestor to prevent symlink escapes.
  let checkPath = candidate;
  const suffix: string[] = [];
  while (!fs.existsSync(checkPath)) {
    const parent = path.dirname(checkPath);
    if (parent === checkPath) break;
    suffix.unshift(path.basename(checkPath));
    checkPath = parent;
  }
  const realAncestor = fs.existsSync(checkPath) ? fs.realpathSync(checkPath) : checkPath;
  const resolved = path.join(realAncestor, ...suffix);

  const relative = path.relative(realRoot, resolved);
  const inside =
    relative === "" || (!relative.startsWith("..") && !path.isAbsolute(relative));

  if (!inside) {
    return {
      allowed: false,
      resolved,
      reason: `Path '${targetPath}' resolves outside authorized project root '${realRoot}'.`,
    };
  }
  return { allowed: true, resolved };
}

export function requiresApproval(action: ActionType, insideRoot: boolean): boolean {
  if (!insideRoot) return true;
  switch (action) {
    case "read":
    case "search":
    case "create_file":
    case "edit_file":
    case "git_read":
      return false;
    case "overwrite_file":
    case "delete_file":
    case "run_command":
    case "install_deps":
    case "git_write":
    case "git_push":
    case "outside_root":
      return true;
  }
}

export function createCliApprovalHandler(autoApproveRisky = false): ApprovalHandler {
  return async (req: ApprovalRequest): Promise<ApprovalResult> => {
    if (autoApproveRisky) {
      return { approved: true, message: "Auto-approved by explicit CLI flag." };
    }
    if (!stdin.isTTY) {
      return {
        approved: false,
        message: `Approval required for '${req.action}' on '${req.target}' (non-interactive stdin; pass explicit approval or run interactively).`,
      };
    }
    const rl = readline.createInterface({ input: stdin, output: stdout });
    try {
      const answer = await rl.question(
        `\n[APPROVAL REQUIRED] Action: ${req.action}\n  Target: ${req.target}\n  Reason: ${req.reason}\n  Allow? (y/N): `
      );
      const approved = answer.trim().toLowerCase() === "y" || answer.trim().toLowerCase() === "yes";
      return {
        approved,
        message: approved ? "Approved by user." : "Denied by user.",
      };
    } finally {
      rl.close();
    }
  };
}

/**
 * MCP servers must fail closed for risky actions unless the caller passes an explicit
 * approval token matching the requested action.
 */
export function createMcpApprovalHandler(explicitlyApproved = false): ApprovalHandler {
  return async (req: ApprovalRequest): Promise<ApprovalResult> => {
    if (explicitlyApproved) {
      return { approved: true, message: "Explicitly approved by MCP caller." };
    }
    return {
      approved: false,
      message: `APPROVAL_REQUIRED: Action '${req.action}' on '${req.target}' requires explicit user approval (${req.reason}). Re-invoke with approved=true only after confirming with the user.`,
    };
  };
}

export function detectDependencyInstall(command: string): boolean {
  const c = command.trim();
  return /\b(npm\s+(install|i|add)|pnpm\s+(add|install)|yarn\s+add|bun\s+(add|install)|pip3?\s+install|uv\s+(add|pip\s+install)|brew\s+install|cargo\s+add|go\s+get|flutter\s+pub\s+add)\b/i.test(
    c
  );
}

export function detectGitPushOrDeploy(command: string): boolean {
  return /\b(git\s+push|vercel\s+--prod|netlify\s+deploy|firebase\s+deploy|fly\s+deploy|npm\s+publish|docker\s+push)\b/i.test(
    command
  );
}

/**
 * Strictly read-only inspection commands that cannot mutate files, install packages,
 * or run arbitrary chained/redirected shell commands.
 */
export function isSafeReadOnlyCommand(command: string): boolean {
  const c = command.trim();
  if (!c) return false;
  // Reject pipes, chaining, command substitution, or redirections.
  if (/[;&|><`$()]/.test(c)) return false;
  const safePrefixes = [
    /^ls(\s+[^;&|><`$()]+)?$/i,
    /^pwd$/i,
    /^tree(\s+[^;&|><`$()]+)?$/i,
    /^cat\s+[^;&|><`$()]+$/i,
    /^head(\s+-[nc]?\s*\d+)?\s+[^;&|><`$()]+$/i,
    /^tail(\s+-[nc]?\s*\d+)?\s+[^;&|><`$()]+$/i,
    /^wc(\s+-[lwc])?\s+[^;&|><`$()]+$/i,
    /^which\s+[A-Za-z0-9._-]+$/i,
    /^git\s+(status|branch|log|diff|show)(\s+[^;&|><`$()]+)?$/i,
    /^(node|npm|python3?|flutter|dart|git)\s+(-v|--version)$/i,
  ];
  return safePrefixes.some((re) => re.test(c));
}
