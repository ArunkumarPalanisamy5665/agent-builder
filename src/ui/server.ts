import { execFile } from "node:child_process";
import crypto from "node:crypto";
import fs from "node:fs";
import http from "node:http";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { runAgentTask, type ConversationTurn } from "../agent/loop.js";
import {
  getProjectStateDir,
  loadConfig,
  TaskCategorySchema,
  type TaskCategory,
} from "../config/loadConfig.js";
import { listProjectFiles, searchRepo } from "../context/repoIndex.js";
import { ModelRouter, type BenchmarkScoreEntry } from "../providers/router.js";
import type { DiscoveredModel } from "../providers/types.js";
import {
  isPathInsideRoot,
  type ApprovalHandler,
  type ApprovalRequest,
  type ApprovalResult,
} from "../security/policy.js";
import { redactSecrets } from "../security/secrets.js";
import { ExecutionLogger } from "../storage/logger.js";
import { SnapshotManager } from "../storage/snapshots.js";
import { createDefaultToolRegistry } from "../tools/index.js";

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);

const TREE_IGNORE = new Set([
  ".git",
  "node_modules",
  ".free-agent",
  ".dart_tool",
  "Pods",
  "__pycache__",
  ".venv",
  ".DS_Store",
]);

const BINARY_EXTS = new Set([
  ".apk",
  ".aab",
  ".ipa",
  ".png",
  ".jpg",
  ".jpeg",
  ".gif",
  ".webp",
  ".ico",
  ".pdf",
  ".zip",
  ".tar",
  ".gz",
  ".dmg",
  ".so",
  ".dylib",
  ".exe",
  ".bin",
  ".class",
  ".jar",
  ".woff",
  ".woff2",
  ".ttf",
  ".mp4",
  ".mp3",
  ".wav",
]);

interface PendingApproval {
  id: string;
  request: ApprovalRequest;
  resolve: (result: ApprovalResult) => void;
  timer: NodeJS.Timeout;
}

interface RecentProjectsFile {
  projects: string[];
}

function getRecentProjectsPath(): string {
  return path.resolve(__dirname, "..", "..", ".free-agent", "recent-projects.json");
}

function loadRecentProjects(current?: string): string[] {
  const file = getRecentProjectsPath();
  let list: string[] = [];
  if (fs.existsSync(file)) {
    try {
      const data = JSON.parse(fs.readFileSync(file, "utf8")) as RecentProjectsFile;
      list = Array.isArray(data.projects) ? data.projects : [];
    } catch {
      list = [];
    }
  }
  const filtered = list.filter((p) => p !== current && fs.existsSync(p));
  const merged = current ? [current, ...filtered].slice(0, 12) : filtered.slice(0, 12);
  try {
    fs.mkdirSync(path.dirname(file), { recursive: true });
    fs.writeFileSync(file, JSON.stringify({ projects: merged }, null, 2), "utf8");
  } catch {
    // ignore
  }
  return merged;
}

function loadBenchmarkMap(projectRoot: string): Map<string, BenchmarkScoreEntry> {
  const map = new Map<string, BenchmarkScoreEntry>();
  const file = path.join(getProjectStateDir(projectRoot), "benchmarks.json");
  if (!fs.existsSync(file)) return map;
  try {
    const data = JSON.parse(fs.readFileSync(file, "utf8")) as { scores?: BenchmarkScoreEntry[] };
    for (const s of data.scores ?? []) {
      map.set(`${s.providerId}::${s.model}`, s);
    }
  } catch {
    // ignore
  }
  return map;
}

function readJsonBody(req: http.IncomingMessage): Promise<Record<string, unknown>> {
  return new Promise((resolve, reject) => {
    let raw = "";
    req.on("data", (chunk) => {
      raw += chunk.toString();
      if (raw.length > 5 * 1024 * 1024) {
        reject(new Error("Request body too large."));
        req.destroy();
      }
    });
    req.on("end", () => {
      if (!raw.trim()) return resolve({});
      try {
        resolve(JSON.parse(raw) as Record<string, unknown>);
      } catch {
        reject(new Error("Invalid JSON body."));
      }
    });
    req.on("error", reject);
  });
}

function sendJson(res: http.ServerResponse, status: number, payload: unknown): void {
  res.writeHead(status, {
    "Content-Type": "application/json; charset=utf-8",
    "Cache-Control": "no-store",
  });
  res.end(JSON.stringify(payload));
}

function sendSse(res: http.ServerResponse, event: string, data: unknown): void {
  res.write(`event: ${event}\ndata: ${JSON.stringify(data)}\n\n`);
}

function pickMacFolder(): Promise<string | null> {
  return new Promise((resolve) => {
    if (process.platform !== "darwin") return resolve(null);
    execFile(
      "osascript",
      ["-e", 'POSIX path of (choose folder with prompt "Select Workspace Folder")'],
      { timeout: 120_000 },
      (err, stdout) => {
        if (err || !stdout.trim()) return resolve(null);
        resolve(stdout.trim().replace(/\/+$/, "") || "/");
      }
    );
  });
}

function getGitBranch(cwd: string): Promise<string | null> {
  return new Promise((resolve) => {
    execFile("git", ["branch", "--show-current"], { cwd, timeout: 4000 }, (err, stdout) => {
      if (err) return resolve(null);
      resolve(stdout.trim() || null);
    });
  });
}

function isBinaryBuffer(buf: Buffer, ext: string): boolean {
  if (BINARY_EXTS.has(ext.toLowerCase())) return true;
  const sample = buf.subarray(0, Math.min(buf.length, 4096));
  for (let i = 0; i < sample.length; i++) {
    if (sample[i] === 0) return true;
  }
  return false;
}

export interface UiServerHandle {
  server: http.Server;
  url: string;
  close: () => Promise<void>;
}

export function createUiServer(options: {
  initialProjectRoot?: string;
  port?: number;
} = {}): Promise<UiServerHandle> {
  const config = loadConfig();
  let projectRoot = path.resolve(options.initialProjectRoot ?? process.cwd());
  let logger = new ExecutionLogger(projectRoot, "ui");
  let snapshots = new SnapshotManager(projectRoot);
  let router = new ModelRouter(config, projectRoot, logger);
  const tools = createDefaultToolRegistry();
  const pendingApprovals = new Map<string, PendingApproval>();
  const activeRuns = new Map<string, AbortController>();
  let livePermissionMode: "required" | "auto" = "required";

  const setProject = (newRoot: string): string => {
    const resolved = path.resolve(newRoot.trim());
    if (!fs.existsSync(resolved) || !fs.statSync(resolved).isDirectory()) {
      throw new Error(`Directory not found: ${resolved}`);
    }
    projectRoot = resolved;
    logger = new ExecutionLogger(projectRoot, "ui");
    snapshots = new SnapshotManager(projectRoot);
    router = new ModelRouter(config, projectRoot, logger);
    return projectRoot;
  };

  const resolveHtmlPath = (): string => {
    const distPath = path.join(__dirname, "public", "index.html");
    if (fs.existsSync(distPath)) return distPath;
    return path.resolve(__dirname, "..", "..", "src", "ui", "public", "index.html");
  };

  const server = http.createServer(async (req, res) => {
    try {
      const urlObj = new URL(req.url ?? "/", `http://${req.headers.host ?? "127.0.0.1"}`);
      const pathname = urlObj.pathname;

      if (req.method === "GET" && (pathname === "/" || pathname === "/index.html")) {
        const html = fs.readFileSync(resolveHtmlPath(), "utf8");
        res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
        res.end(html);
        return;
      }

      if (req.method === "GET" && pathname === "/api/state") {
        const recent = loadRecentProjects(projectRoot);
        const branch = await getGitBranch(projectRoot);
        sendJson(res, 200, {
          projectRoot,
          projectName: path.basename(projectRoot),
          branch,
          recentProjects: recent,
          configuredProviders: router.adapters
            .filter((a) => a.isConfigured(projectRoot))
            .map((a) => a.id),
        });
        return;
      }

      if (req.method === "POST" && pathname === "/api/pick-folder") {
        const chosen = await pickMacFolder();
        if (!chosen) {
          sendJson(res, 200, { ok: false, cancelled: true });
          return;
        }
        const nextRoot = setProject(chosen);
        const branch = await getGitBranch(nextRoot);
        sendJson(res, 200, {
          ok: true,
          projectRoot: nextRoot,
          projectName: path.basename(nextRoot),
          branch,
          recentProjects: loadRecentProjects(nextRoot),
        });
        return;
      }

      if (req.method === "POST" && pathname === "/api/project") {
        const body = await readJsonBody(req);
        const nextRoot = setProject(String(body.path ?? ""));
        const branch = await getGitBranch(nextRoot);
        sendJson(res, 200, {
          ok: true,
          projectRoot: nextRoot,
          projectName: path.basename(nextRoot),
          branch,
          recentProjects: loadRecentProjects(nextRoot),
        });
        return;
      }

      if (req.method === "GET" && pathname === "/api/tree") {
        const relDir = urlObj.searchParams.get("dir") ?? "";
        const check = isPathInsideRoot(projectRoot, relDir || ".");
        if (!check.allowed) {
          sendJson(res, 403, { error: check.reason ?? "Outside project root" });
          return;
        }
        if (!fs.existsSync(check.resolved) || !fs.statSync(check.resolved).isDirectory()) {
          sendJson(res, 404, { error: "Directory not found" });
          return;
        }
        const dirents = fs.readdirSync(check.resolved, { withFileTypes: true });
        const entries = dirents
          .filter((d) => !TREE_IGNORE.has(d.name))
          .map((d) => {
            const full = path.join(check.resolved, d.name);
            const rel = path.relative(projectRoot, full);
            const isDir = d.isDirectory();
            let size = 0;
            if (!isDir) {
              try {
                size = fs.statSync(full).size;
              } catch {
                size = 0;
              }
            }
            return { name: d.name, path: rel, type: isDir ? "dir" : "file", size };
          })
          .sort((a, b) => {
            if (a.type !== b.type) return a.type === "dir" ? -1 : 1;
            return a.name.localeCompare(b.name);
          });
        sendJson(res, 200, { dir: relDir, entries });
        return;
      }

      if (req.method === "GET" && pathname === "/api/raw-file") {
        const relPath = urlObj.searchParams.get("path") ?? "";
        if (!relPath) {
          sendJson(res, 400, { error: "Missing path parameter." });
          return;
        }
        const check = isPathInsideRoot(projectRoot, relPath);
        if (!check.allowed) {
          sendJson(res, 403, { error: check.reason ?? "Outside project root" });
          return;
        }
        if (!fs.existsSync(check.resolved) || !fs.statSync(check.resolved).isFile()) {
          sendJson(res, 404, { error: "File not found." });
          return;
        }
        const ext = path.extname(check.resolved).toLowerCase();
        const mime =
          ext === ".png"
            ? "image/png"
            : ext === ".jpg" || ext === ".jpeg"
              ? "image/jpeg"
              : ext === ".webp"
                ? "image/webp"
                : ext === ".gif"
                  ? "image/gif"
                  : "application/octet-stream";
        res.writeHead(200, { "Content-Type": mime, "Cache-Control": "no-store" });
        fs.createReadStream(check.resolved).pipe(res);
        return;
      }

      if (req.method === "GET" && pathname === "/api/file") {
        const relPath = urlObj.searchParams.get("path") ?? "";
        if (!relPath) {
          sendJson(res, 400, { error: "Missing path parameter." });
          return;
        }
        const check = isPathInsideRoot(projectRoot, relPath);
        if (!check.allowed) {
          sendJson(res, 403, { error: check.reason ?? "Outside project root" });
          return;
        }
        if (!fs.existsSync(check.resolved) || !fs.statSync(check.resolved).isFile()) {
          sendJson(res, 404, { error: "File not found." });
          return;
        }
        const stat = fs.statSync(check.resolved);
        const ext = path.extname(check.resolved);
        if (stat.size > 2 * 1024 * 1024 || BINARY_EXTS.has(ext.toLowerCase())) {
          sendJson(res, 200, {
            path: path.relative(projectRoot, check.resolved),
            binary: true,
            size: stat.size,
            tooLarge: stat.size > 2 * 1024 * 1024,
          });
          return;
        }
        const buf = fs.readFileSync(check.resolved);
        if (isBinaryBuffer(buf, ext)) {
          sendJson(res, 200, {
            path: path.relative(projectRoot, check.resolved),
            binary: true,
            size: stat.size,
          });
          return;
        }
        sendJson(res, 200, {
          path: path.relative(projectRoot, check.resolved),
          binary: false,
          size: stat.size,
          content: buf.toString("utf8"),
        });
        return;
      }

      if (req.method === "POST" && pathname === "/api/file") {
        const body = await readJsonBody(req);
        const relPath = String(body.path ?? "");
        const content = String(body.content ?? "");
        const check = isPathInsideRoot(projectRoot, relPath);
        if (!check.allowed) {
          sendJson(res, 403, { error: check.reason ?? "Outside project root" });
          return;
        }
        const snap = snapshots.capture(check.resolved, "manual_save");
        fs.mkdirSync(path.dirname(check.resolved), { recursive: true });
        fs.writeFileSync(check.resolved, content, "utf8");
        logger.audit("manual_file_saved", { path: relPath, snapshotId: snap.id });
        sendJson(res, 200, {
          ok: true,
          path: path.relative(projectRoot, check.resolved),
          snapshotId: snap.id,
          snapshots: snapshots.list(30),
        });
        return;
      }

      if (req.method === "GET" && pathname === "/api/search") {
        const q = urlObj.searchParams.get("q") ?? "";
        const matches = searchRepo(projectRoot, q, 50);
        sendJson(res, 200, { query: q, matches });
        return;
      }

      if (req.method === "GET" && pathname === "/api/files") {
        const q = (urlObj.searchParams.get("q") ?? "").toLowerCase();
        const all = listProjectFiles(projectRoot, 250);
        const filtered = q
          ? all.filter((f) => f.toLowerCase().includes(q)).slice(0, 30)
          : all.slice(0, 60);
        sendJson(res, 200, { files: filtered, total: all.length });
        return;
      }

      if (req.method === "GET" && pathname === "/api/models") {
        const forceRefresh = urlObj.searchParams.get("refresh") === "1";
        const categories: TaskCategory[] = ["FAST", "CODE", "REASONING", "LARGE_CONTEXT"];
        const benchMap = loadBenchmarkMap(projectRoot);
        const groups: Record<
          string,
          Array<DiscoveredModel & { benchmarkPassRate?: number; avgLatencyMs?: number }>
        > = {};

        const cooldownMap = new Map<string, { until: string; reason: string }>();
        for (const a of router.adapters) {
          for (const cd of router.health.getCooldownsForProvider(a.id)) {
            cooldownMap.set(`${a.id}::${cd.model}`, { until: cd.until, reason: cd.reason });
          }
        }
        const attachMeta = (m: DiscoveredModel) => {
          const bench = benchMap.get(`${m.providerId}::${m.id}`);
          const cd = cooldownMap.get(`${m.providerId}::${m.id}`);
          return {
            ...m,
            benchmarkPassRate: bench?.passRate,
            avgLatencyMs: bench?.avgLatencyMs,
            cooldownUntil: cd?.until,
            cooldownReason: cd?.reason,
          };
        };

        const { models: allDiscovered } = await router.discovery.discoverAll(router.adapters, {
          forceRefresh: forceRefresh,
        });
        for (const cat of categories) {
          const ranked = await router.rankCandidates(cat, { forceRefresh: false });
          const healthyIds = new Set(ranked.map((m) => `${m.providerId}::${m.id}`));
          const cooling = allDiscovered.filter(
            (m) =>
              m.providerId !== "ollama" &&
              !healthyIds.has(`${m.providerId}::${m.id}`) &&
              cooldownMap.has(`${m.providerId}::${m.id}`)
          );
          const combined = [...ranked.filter((m) => m.providerId !== "ollama"), ...cooling].slice(0, 10);
          groups[cat] = combined.map(attachMeta);
        }

        // Always expose local Ollama models in their own visible group
        groups.LOCAL = allDiscovered
          .filter((m) => m.providerId === "ollama")
          .map(attachMeta);

        sendJson(res, 200, { groups, updatedAt: new Date().toISOString() });
        return;
      }

      if (req.method === "GET" && pathname === "/api/health") {
        const statuses = await router.checkHealth();
        sendJson(res, 200, { providers: statuses });
        return;
      }

      if (req.method === "GET" && pathname === "/api/snapshots") {
        sendJson(res, 200, { snapshots: snapshots.list(30) });
        return;
      }

      if (req.method === "GET" && pathname === "/api/diff") {
        const snapshotId = urlObj.searchParams.get("snapshotId") ?? "";
        if (!snapshotId) {
          sendJson(res, 400, { error: "Missing snapshotId." });
          return;
        }
        const diff = snapshots.getDiff(snapshotId);
        sendJson(res, 200, diff);
        return;
      }

      // Saved chat sessions per workspace (.free-agent/ui-sessions.json)
      if (pathname === "/api/sessions") {
        const sessionsFile = path.join(getProjectStateDir(projectRoot), "ui-sessions.json");
        const readSessions = (): Array<Record<string, unknown>> => {
          if (!fs.existsSync(sessionsFile)) return [];
          try {
            return JSON.parse(fs.readFileSync(sessionsFile, "utf8")) as Array<Record<string, unknown>>;
          } catch {
            return [];
          }
        };
        const writeSessions = (list: Array<Record<string, unknown>>): void => {
          fs.mkdirSync(path.dirname(sessionsFile), { recursive: true });
          fs.writeFileSync(sessionsFile, JSON.stringify(list.slice(0, 30), null, 2), "utf8");
        };

        if (req.method === "GET") {
          sendJson(res, 200, { sessions: readSessions() });
          return;
        }
        if (req.method === "POST") {
          const body = await readJsonBody(req);
          const id = String(body.id ?? crypto.randomBytes(5).toString("hex"));
          const list = readSessions().filter((s) => s.id !== id);
          list.unshift({
            id,
            title: String(body.title ?? "Untitled chat").slice(0, 80),
            updatedAt: new Date().toISOString(),
            turns: Array.isArray(body.turns) ? body.turns.slice(-40) : [],
          });
          writeSessions(list);
          sendJson(res, 200, { ok: true, id, sessions: list.slice(0, 30) });
          return;
        }
        if (req.method === "DELETE") {
          const id = urlObj.searchParams.get("id") ?? "";
          const list = readSessions().filter((s) => s.id !== id);
          writeSessions(list);
          sendJson(res, 200, { ok: true, sessions: list });
          return;
        }
      }

      // Explorer file operations (strictly inside authorized project root)
      if (req.method === "POST" && pathname === "/api/fs/create") {
        const body = await readJsonBody(req);
        const relPath = String(body.path ?? "").trim();
        const type = body.type === "dir" ? "dir" : "file";
        const check = isPathInsideRoot(projectRoot, relPath);
        if (!check.allowed) {
          sendJson(res, 403, { error: check.reason ?? "Outside project root." });
          return;
        }
        if (type === "dir") {
          fs.mkdirSync(check.resolved, { recursive: true });
        } else {
          if (fs.existsSync(check.resolved)) {
            sendJson(res, 409, { error: "File already exists." });
            return;
          }
          snapshots.capture(check.resolved, "create_file");
          fs.mkdirSync(path.dirname(check.resolved), { recursive: true });
          fs.writeFileSync(check.resolved, String(body.content ?? ""), "utf8");
        }
        sendJson(res, 200, { ok: true, path: path.relative(projectRoot, check.resolved), type });
        return;
      }

      if (req.method === "POST" && pathname === "/api/fs/rename") {
        const body = await readJsonBody(req);
        const oldCheck = isPathInsideRoot(projectRoot, String(body.oldPath ?? ""));
        const newCheck = isPathInsideRoot(projectRoot, String(body.newPath ?? ""));
        if (!oldCheck.allowed || !newCheck.allowed) {
          sendJson(res, 403, { error: "Outside project root." });
          return;
        }
        if (!fs.existsSync(oldCheck.resolved)) {
          sendJson(res, 404, { error: "Source path not found." });
          return;
        }
        fs.mkdirSync(path.dirname(newCheck.resolved), { recursive: true });
        fs.renameSync(oldCheck.resolved, newCheck.resolved);
        sendJson(res, 200, { ok: true, newPath: path.relative(projectRoot, newCheck.resolved) });
        return;
      }

      if (req.method === "POST" && pathname === "/api/fs/delete") {
        const body = await readJsonBody(req);
        const check = isPathInsideRoot(projectRoot, String(body.path ?? ""));
        if (!check.allowed) {
          sendJson(res, 403, { error: check.reason ?? "Outside project root." });
          return;
        }
        if (!fs.existsSync(check.resolved)) {
          sendJson(res, 404, { error: "Path not found." });
          return;
        }
        if (fs.statSync(check.resolved).isFile()) {
          snapshots.capture(check.resolved, "delete_file");
        }
        fs.rmSync(check.resolved, { recursive: true, force: true });
        sendJson(res, 200, { ok: true, snapshots: snapshots.list(30) });
        return;
      }

      // Git Status / Stage / Commit controls (strictly inside workspace; push remains approval-gated)
      if (req.method === "GET" && pathname === "/api/git/status") {
        execFile(
          "git",
          ["status", "--porcelain=v1"],
          { cwd: projectRoot, timeout: 5000 },
          (err, stdout) => {
            if (err) {
              sendJson(res, 200, { isRepo: false, files: [] });
              return;
            }
            const files = stdout
              .split(/\r?\n/)
              .filter(Boolean)
              .map((line) => ({
                indexStatus: line[0],
                workTreeStatus: line[1],
                path: line.slice(3).trim(),
              }));
            sendJson(res, 200, { isRepo: true, files });
          }
        );
        return;
      }

      if (req.method === "POST" && pathname === "/api/git/stage") {
        const body = await readJsonBody(req);
        const relPath = String(body.path ?? ".");
        const unstage = body.unstage === true;
        if (relPath !== ".") {
          const check = isPathInsideRoot(projectRoot, relPath);
          if (!check.allowed) {
            sendJson(res, 403, { error: "Outside project root." });
            return;
          }
        }
        const gitArgs = unstage ? ["reset", "HEAD", "--", relPath] : ["add", "--", relPath];
        execFile("git", gitArgs, { cwd: projectRoot, timeout: 5000 }, (err, _out, stderr) => {
          if (err) {
            sendJson(res, 500, { error: redactSecrets(stderr || err.message) });
            return;
          }
          sendJson(res, 200, { ok: true });
        });
        return;
      }

      if (req.method === "POST" && pathname === "/api/git/commit") {
        const body = await readJsonBody(req);
        const message = String(body.message ?? "").trim();
        if (!message) {
          sendJson(res, 400, { error: "Commit message is required." });
          return;
        }
        execFile(
          "git",
          ["commit", "-m", message],
          { cwd: projectRoot, timeout: 10_000 },
          (err, stdout, stderr) => {
            if (err) {
              sendJson(res, 400, { error: redactSecrets((stderr || stdout || err.message).trim()) });
              return;
            }
            logger.audit("ui_git_commit", { message });
            sendJson(res, 200, { ok: true, output: redactSecrets(stdout.trim()) });
          }
        );
        return;
      }

      // Integrated Terminal command runner (user-initiated inside workspace)
      if (req.method === "POST" && pathname === "/api/terminal") {
        const body = await readJsonBody(req);
        const command = String(body.command ?? "").trim();
        if (!command) {
          sendJson(res, 400, { error: "Empty command." });
          return;
        }
        execFile(
          "/bin/sh",
          ["-c", command],
          { cwd: projectRoot, timeout: 60_000, maxBuffer: 2 * 1024 * 1024 },
          (err, stdout, stderr) => {
            const out = redactSecrets(`${stdout ?? ""}${stderr ?? ""}`.slice(0, 16_000));
            logger.audit("ui_terminal_command", { command: redactSecrets(command), ok: !err });
            sendJson(res, 200, {
              ok: !err,
              exitCode: err ? (err as { code?: number }).code ?? 1 : 0,
              output: out || (err ? redactSecrets(err.message) : ""),
            });
          }
        );
        return;
      }

      if (req.method === "POST" && pathname === "/api/rollback") {
        const body = await readJsonBody(req);
        const snapshotId = typeof body.snapshotId === "string" ? body.snapshotId : undefined;
        const result = snapshots.rollback(snapshotId);
        sendJson(res, 200, { ok: true, ...result, snapshots: snapshots.list(30) });
        return;
      }

      if (req.method === "POST" && pathname === "/api/approve") {
        const body = await readJsonBody(req);
        const id = String(body.id ?? "");
        const approved = body.approved === true;
        const pending = pendingApprovals.get(id);
        if (!pending) {
          sendJson(res, 404, { error: "Approval request not found or expired." });
          return;
        }
        clearTimeout(pending.timer);
        pendingApprovals.delete(id);
        pending.resolve({
          approved,
          message: approved ? "Approved by user in UI." : "Denied by user in UI.",
        });
        sendJson(res, 200, { ok: true, id, approved });
        return;
      }

      if (req.method === "POST" && pathname === "/api/stop") {
        const body = await readJsonBody(req);
        const runId = String(body.runId ?? "");
        const ctrl = runId ? activeRuns.get(runId) : undefined;
        if (ctrl) {
          ctrl.abort();
          activeRuns.delete(runId);
        } else {
          for (const [k, c] of activeRuns.entries()) {
            c.abort();
            activeRuns.delete(k);
          }
        }
        // Cancel any pending approvals so the blocked tool returns immediately.
        for (const [id, p] of pendingApprovals.entries()) {
          clearTimeout(p.timer);
          pendingApprovals.delete(id);
          p.resolve({ approved: false, message: "Stopped by user." });
        }
        sendJson(res, 200, { ok: true });
        return;
      }

      if (req.method === "POST" && pathname === "/api/optimize-prompt") {
        const body = await readJsonBody(req);
        const raw = String(body.prompt ?? "").trim();
        if (!raw || raw.length < 4 || body.providerId === "ollama") {
          sendJson(res, 200, { ok: true, optimized: raw, changed: false });
          return;
        }
        // Preserve leading slash command verbatim if present
        const slashMatch = raw.match(/^(\/[a-z-]+)\s+([\s\S]*)$/i);
        const slashPrefix = slashMatch ? `${slashMatch[1]} ` : "";
        const textToFix = slashMatch ? slashMatch[2].trim() : raw;
        if (!textToFix) {
          sendJson(res, 200, { ok: true, optimized: raw, changed: false });
          return;
        }
        try {
          // Only use fast cloud providers (never block Send waiting on local Ollama!)
          const fastCloud = (await router.rankCandidates("FAST", { requireTools: false })).find(
            (m) => m.providerId !== "ollama"
          );
          if (!fastCloud) {
            sendJson(res, 200, { ok: true, optimized: raw, changed: false });
            return;
          }
          const adapter = router.adapters.find((a) => a.id === fastCloud.providerId);
          if (!adapter) {
            sendJson(res, 200, { ok: true, optimized: raw, changed: false });
            return;
          }
          const resp = await adapter.chat(
            {
              model: fastCloud.id,
              messages: [
                {
                  role: "system",
                  content:
                    "Fix spelling, grammar, and clarity of the user's software-engineering prompt so an AI coding agent understands it accurately. Preserve ALL file paths, folder names, code identifiers, and technical terms verbatim. Do NOT answer the prompt. Return ONLY the rewritten prompt text with no quotes or explanation.",
                },
                { role: "user", content: textToFix },
              ],
              temperature: 0,
              maxTokens: 200,
              timeoutMs: 3000,
            },
            fetch,
            projectRoot
          );
          const cleaned = resp.content.replace(/^["'`]+|["'`]+$/g, "").trim();
          const finalPrompt = cleaned ? `${slashPrefix}${cleaned}` : raw;
          sendJson(res, 200, {
            ok: true,
            optimized: finalPrompt,
            changed: finalPrompt !== raw,
            providerId: resp.providerId,
            model: resp.model,
          });
        } catch {
          // Never block sending if optimizer is rate-limited or offline
          sendJson(res, 200, { ok: true, optimized: raw, changed: false });
        }
        return;
      }

      if (req.method === "POST" && pathname === "/api/permission") {
        const body = await readJsonBody(req);
        livePermissionMode = body.mode === "auto" ? "auto" : "required";
        let autoApprovedCount = 0;
        if (livePermissionMode === "auto") {
          for (const [id, p] of pendingApprovals.entries()) {
            clearTimeout(p.timer);
            pendingApprovals.delete(id);
            p.resolve({ approved: true, message: "Auto-approved (switched to Auto-Approve mid-run)." });
            autoApprovedCount++;
          }
        }
        sendJson(res, 200, { ok: true, mode: livePermissionMode, autoApprovedCount });
        return;
      }

      if (req.method === "POST" && pathname === "/api/chat") {
        const body = await readJsonBody(req);
        const task = String(body.task ?? "").trim();
        if (!task) {
          sendJson(res, 400, { error: "Prompt cannot be empty." });
          return;
        }

        const rawHistory = Array.isArray(body.history) ? body.history : [];
        const history: ConversationTurn[] = rawHistory
          .filter(
            (h): h is { role: "user" | "assistant"; content: string } =>
              Boolean(h) &&
              ((h as { role?: string }).role === "user" || (h as { role?: string }).role === "assistant") &&
              typeof (h as { content?: unknown }).content === "string"
          )
          .slice(-16);

        const rawImages = Array.isArray(body.images) ? body.images : [];
        const images = rawImages
          .filter((img): img is string => typeof img === "string" && /^data:image\/(png|jpeg|jpg|webp|gif);base64,/i.test(img))
          .slice(0, 4);

        const runId = crypto.randomBytes(6).toString("hex");
        const abortCtrl = new AbortController();
        activeRuns.set(runId, abortCtrl);
        req.on("close", () => {
          if (!res.writableEnded) abortCtrl.abort();
        });

        if (body.permissionMode === "auto" || body.permissionMode === "required") {
          livePermissionMode = body.permissionMode;
        }
        const catParsed = TaskCategorySchema.safeParse(body.category);
        const preferredProvider =
          typeof body.providerId === "string" && body.providerId ? body.providerId : undefined;
        const preferredModel =
          typeof body.model === "string" && body.model ? body.model : undefined;

        res.writeHead(200, {
          "Content-Type": "text/event-stream; charset=utf-8",
          "Cache-Control": "no-cache, no-transform",
          Connection: "keep-alive",
        });

        sendSse(res, "run_started", { runId });

        const beforeIds = new Set(snapshots.list(200).map((s) => s.id));

        const approve: ApprovalHandler = (approvalReq) => {
          if (livePermissionMode === "auto") {
            logger.audit("auto_approved", { action: approvalReq.action, target: redactSecrets(approvalReq.target) });
            return Promise.resolve({ approved: true, message: "Auto-approved (Auto-Approve mode)." });
          }
          return new Promise<ApprovalResult>((resolve) => {
            if (abortCtrl.signal.aborted) {
              return resolve({ approved: false, message: "Stopped by user." });
            }
            const id = crypto.randomBytes(6).toString("hex");
            const timer = setTimeout(() => {
              pendingApprovals.delete(id);
              resolve({ approved: false, message: "Approval timed out after 120s." });
            }, 120_000);
            pendingApprovals.set(id, { id, request: approvalReq, resolve, timer });
            sendSse(res, "approval_required", { id, runId, ...approvalReq });
          });
        };

        try {
          sendSse(res, "status", { message: "Thinking & routing free model..." });
          const result = await runAgentTask({
            task,
            projectRoot,
            router,
            tools,
            snapshots,
            logger,
            approve,
            history,
            images: images.length > 0 ? images : undefined,
            signal: abortCtrl.signal,
            category: catParsed.success ? catParsed.data : undefined,
            maxSteps: config.maxAgentSteps,
            preferredProvider,
            preferredModel,
            onToken: (token) => sendSse(res, "token", { token: redactSecrets(token) }),
            onEvent: (msg) => {
              sendSse(res, "step", { message: redactSecrets(msg) });
              for (const snap of snapshots.list(20)) {
                if (!beforeIds.has(snap.id)) {
                  beforeIds.add(snap.id);
                  sendSse(res, "file_changed", {
                    path: snap.relativePath,
                    reason: snap.reason,
                    snapshotId: snap.id,
                  });
                }
              }
            },
          });
          sendSse(res, "done", {
            ...result,
            snapshots: snapshots.list(30),
          });
        } catch (err) {
          sendSse(res, "agent_error", {
            message: redactSecrets(err instanceof Error ? err.message : String(err)),
          });
        } finally {
          activeRuns.delete(runId);
          res.end();
        }
        return;
      }

      sendJson(res, 404, { error: "Not found" });
    } catch (err) {
      sendJson(res, 500, {
        error: redactSecrets(err instanceof Error ? err.message : String(err)),
      });
    }
  });

  const port = options.port ?? 4317;
  return new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(port, "127.0.0.1", () => {
      const addr = server.address();
      const actualPort = typeof addr === "object" && addr ? addr.port : port;
      resolve({
        server,
        url: `http://127.0.0.1:${actualPort}`,
        close: () =>
          new Promise<void>((done) => {
            for (const p of pendingApprovals.values()) {
              clearTimeout(p.timer);
              p.resolve({ approved: false, message: "Server shutting down." });
            }
            pendingApprovals.clear();
            server.close(() => done());
          }),
      });
    });
  });
}
