import fs from "node:fs";
import path from "node:path";
import { analyzeRepository, listProjectFiles, searchRepo } from "../context/repoIndex.js";
import { isPathInsideRoot, requiresApproval } from "../security/policy.js";
import type { RegisteredTool } from "./registry.js";

function assertInside(projectRoot: string, target: string): string {
  const check = isPathInsideRoot(projectRoot, target);
  if (!check.allowed) {
    throw new Error(check.reason ?? "Access denied outside authorized project root.");
  }
  return check.resolved;
}

export const fsTools: RegisteredTool[] = [
  {
    definition: {
      name: "analyze_repo",
      description:
        "Analyze the authorized project repository: returns file count, language breakdown, manifests, file list, and README snippet.",
      parameters: {
        type: "object",
        properties: {
          maxFiles: { type: "number", description: "Max files to list (default 200)." },
        },
      },
    },
    async execute(args, ctx) {
      const maxFiles = typeof args.maxFiles === "number" ? args.maxFiles : 200;
      const summary = analyzeRepository(ctx.projectRoot, maxFiles);
      return JSON.stringify(summary, null, 2);
    },
  },
  {
    definition: {
      name: "list_files",
      description: "List files inside the authorized project directory.",
      parameters: {
        type: "object",
        properties: {
          maxFiles: { type: "number", description: "Max files to return (default 200)." },
        },
      },
    },
    async execute(args, ctx) {
      const maxFiles = typeof args.maxFiles === "number" ? args.maxFiles : 200;
      return JSON.stringify({ files: listProjectFiles(ctx.projectRoot, maxFiles) }, null, 2);
    },
  },
  {
    definition: {
      name: "search_repo",
      description: "Fast text search across the repository using ripgrep.",
      parameters: {
        type: "object",
        properties: {
          query: { type: "string", description: "Exact string to search for." },
          maxResults: { type: "number", description: "Maximum number of matches (default 40)." },
        },
        required: ["query"],
      },
    },
    async execute(args, ctx) {
      const query = String(args.query ?? "");
      const maxResults = typeof args.maxResults === "number" ? args.maxResults : 40;
      return JSON.stringify({ matches: searchRepo(ctx.projectRoot, query, maxResults) }, null, 2);
    },
  },
  {
    definition: {
      name: "read_file",
      description: "Read a text file inside the authorized project directory (supports line range).",
      parameters: {
        type: "object",
        properties: {
          path: { type: "string", description: "Relative or absolute path inside the project." },
          startLine: { type: "number", description: "1-indexed starting line." },
          endLine: { type: "number", description: "1-indexed ending line (inclusive)." },
        },
        required: ["path"],
      },
    },
    async execute(args, ctx) {
      const target = assertInside(ctx.projectRoot, String(args.path ?? ""));
      if (!fs.existsSync(target)) return JSON.stringify({ error: "File not found." });
      const lines = fs.readFileSync(target, "utf8").split(/\r?\n/);
      const start = typeof args.startLine === "number" ? Math.max(1, args.startLine) : 1;
      const end = typeof args.endLine === "number" ? Math.min(lines.length, args.endLine) : Math.min(lines.length, start + 399);
      const numbered = lines
        .slice(start - 1, end)
        .map((line, i) => `${start + i}: ${line}`)
        .join("\n");
      return JSON.stringify({
        path: path.relative(ctx.projectRoot, target),
        totalLines: lines.length,
        startLine: start,
        endLine: end,
        content: numbered,
      });
    },
  },
  {
    definition: {
      name: "create_file",
      description:
        "Create a new file inside the authorized project directory. If the file already exists, explicit user approval is required to overwrite.",
      parameters: {
        type: "object",
        properties: {
          path: { type: "string", description: "Relative path inside the project." },
          content: { type: "string", description: "Full file contents." },
        },
        required: ["path", "content"],
      },
    },
    async execute(args, ctx) {
      const target = assertInside(ctx.projectRoot, String(args.path ?? ""));
      const content = String(args.content ?? "");
      const exists = fs.existsSync(target);

      if (exists && requiresApproval("overwrite_file", true)) {
        const decision = await ctx.approve({
          action: "overwrite_file",
          target: path.relative(ctx.projectRoot, target),
          reason: "File already exists; overwriting full file contents.",
        });
        if (!decision.approved) {
          return JSON.stringify({ error: decision.message ?? "Overwrite denied." });
        }
      }

      const snap = ctx.snapshots.capture(target, exists ? "overwrite_file" : "create_file");
      fs.mkdirSync(path.dirname(target), { recursive: true });
      fs.writeFileSync(target, content, "utf8");
      ctx.logger.audit(exists ? "file_overwritten" : "file_created", {
        path: path.relative(ctx.projectRoot, target),
        snapshotId: snap.id,
      });
      return JSON.stringify({
        ok: true,
        path: path.relative(ctx.projectRoot, target),
        action: exists ? "overwritten" : "created",
        snapshotId: snap.id,
      });
    },
  },
  {
    definition: {
      name: "edit_file",
      description:
        "Make a targeted find-and-replace edit in an existing file inside the project. Automatically creates a rollback snapshot first.",
      parameters: {
        type: "object",
        properties: {
          path: { type: "string", description: "Relative path inside the project." },
          target: { type: "string", description: "Exact existing text to replace." },
          replacement: { type: "string", description: "Replacement text." },
        },
        required: ["path", "target", "replacement"],
      },
    },
    async execute(args, ctx) {
      const targetPath = assertInside(ctx.projectRoot, String(args.path ?? ""));
      if (!fs.existsSync(targetPath)) {
        return JSON.stringify({ error: "File not found." });
      }
      const oldContent = fs.readFileSync(targetPath, "utf8");
      const needle = String(args.target ?? "");
      const replacement = String(args.replacement ?? "");
      if (!needle || !oldContent.includes(needle)) {
        return JSON.stringify({ error: "Target snippet not found in file." });
      }
      const snap = ctx.snapshots.capture(targetPath, "edit_file");
      const newContent = oldContent.replace(needle, replacement);
      fs.writeFileSync(targetPath, newContent, "utf8");
      ctx.logger.audit("file_edited", {
        path: path.relative(ctx.projectRoot, targetPath),
        snapshotId: snap.id,
      });
      return JSON.stringify({
        ok: true,
        path: path.relative(ctx.projectRoot, targetPath),
        snapshotId: snap.id,
      });
    },
  },
  {
    definition: {
      name: "delete_file",
      description: "Delete a file inside the authorized project directory (ALWAYS requires explicit user approval).",
      parameters: {
        type: "object",
        properties: {
          path: { type: "string", description: "Relative path inside the project." },
          reason: { type: "string", description: "Why this file should be deleted." },
        },
        required: ["path"],
      },
    },
    async execute(args, ctx) {
      const targetPath = assertInside(ctx.projectRoot, String(args.path ?? ""));
      if (!fs.existsSync(targetPath)) {
        return JSON.stringify({ error: "File not found." });
      }
      const rel = path.relative(ctx.projectRoot, targetPath);
      const decision = await ctx.approve({
        action: "delete_file",
        target: rel,
        reason: String(args.reason ?? "Agent requested deleting this file."),
      });
      if (!decision.approved) {
        return JSON.stringify({ error: decision.message ?? "Delete denied." });
      }
      const snap = ctx.snapshots.capture(targetPath, "delete_file");
      fs.rmSync(targetPath, { force: true });
      ctx.logger.audit("file_deleted", { path: rel, snapshotId: snap.id });
      return JSON.stringify({ ok: true, deleted: rel, snapshotId: snap.id });
    },
  },
];
