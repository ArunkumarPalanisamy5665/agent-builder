import { execFileSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";

const IGNORE_DIRS = new Set([
  ".git",
  "node_modules",
  "dist",
  "build",
  ".free-agent",
  ".next",
  ".dart_tool",
  "Pods",
  "__pycache__",
  ".venv",
  "venv",
  "coverage",
]);

export interface RepoSummary {
  root: string;
  totalFiles: number;
  files: string[];
  languages: Record<string, number>;
  manifests: string[];
  readmeSnippet?: string;
}

export function listProjectFiles(root: string, maxFiles = 300): string[] {
  const results: string[] = [];
  const walk = (dir: string): void => {
    if (results.length >= maxFiles) return;
    let entries: fs.Dirent[];
    try {
      entries = fs.readdirSync(dir, { withFileTypes: true });
    } catch {
      return;
    }
    for (const entry of entries) {
      if (results.length >= maxFiles) break;
      if (IGNORE_DIRS.has(entry.name)) continue;
      const full = path.join(dir, entry.name);
      if (entry.isDirectory()) {
        walk(full);
      } else if (entry.isFile()) {
        results.push(path.relative(root, full));
      }
    }
  };
  walk(root);
  return results.sort();
}

export function analyzeRepository(root: string, maxFiles = 300): RepoSummary {
  const files = listProjectFiles(root, maxFiles);
  const languages: Record<string, number> = {};
  const manifestNames = new Set([
    "package.json",
    "tsconfig.json",
    "pyproject.toml",
    "requirements.txt",
    "Cargo.toml",
    "go.mod",
    "pubspec.yaml",
    "pom.xml",
    "build.gradle",
    "Makefile",
    "Dockerfile",
  ]);
  const manifests: string[] = [];

  for (const rel of files) {
    const base = path.basename(rel);
    if (manifestNames.has(base)) manifests.push(rel);
    const ext = path.extname(rel).toLowerCase() || "(no-ext)";
    languages[ext] = (languages[ext] ?? 0) + 1;
  }

  let readmeSnippet: string | undefined;
  const readmePath = path.join(root, "README.md");
  if (fs.existsSync(readmePath)) {
    try {
      readmeSnippet = fs.readFileSync(readmePath, "utf8").slice(0, 1200);
    } catch {
      readmeSnippet = undefined;
    }
  }

  return {
    root,
    totalFiles: files.length,
    files,
    languages,
    manifests,
    readmeSnippet,
  };
}

export interface SearchMatch {
  file: string;
  line: number;
  text: string;
}

export function searchRepo(
  root: string,
  query: string,
  maxResults = 40
): SearchMatch[] {
  if (!query.trim()) return [];
  // Prefer ripgrep when installed (fast, respects .gitignore).
  try {
    const output = execFileSync(
      "rg",
      [
        "--no-heading",
        "--line-number",
        "--color",
        "never",
        "--max-count",
        String(maxResults),
        "--glob",
        "!.free-agent/**",
        "--glob",
        "!node_modules/**",
        "--glob",
        "!.git/**",
        "--fixed-strings",
        query,
        ".",
      ],
      { cwd: root, encoding: "utf8", maxBuffer: 2 * 1024 * 1024, stdio: ["ignore", "pipe", "ignore"] }
    );
    return output
      .split(/\r?\n/)
      .filter(Boolean)
      .slice(0, maxResults)
      .map((line) => {
        const first = line.indexOf(":");
        const second = line.indexOf(":", first + 1);
        return {
          file: line.slice(0, first).replace(/^\.\//, ""),
          line: Number(line.slice(first + 1, second)) || 0,
          text: line.slice(second + 1).slice(0, 240),
        };
      });
  } catch {
    // Fallback: simple JS substring search if rg returns no matches (exit 1) or isn't installed.
    const matches: SearchMatch[] = [];
    const needle = query.toLowerCase();
    for (const rel of listProjectFiles(root, 200)) {
      if (matches.length >= maxResults) break;
      const full = path.join(root, rel);
      try {
        const stat = fs.statSync(full);
        if (stat.size > 512_000) continue;
        const lines = fs.readFileSync(full, "utf8").split(/\r?\n/);
        for (let i = 0; i < lines.length; i++) {
          if (lines[i].toLowerCase().includes(needle)) {
            matches.push({ file: rel, line: i + 1, text: lines[i].slice(0, 240) });
            if (matches.length >= maxResults) break;
          }
        }
      } catch {
        continue;
      }
    }
    return matches;
  }
}
