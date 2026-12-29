import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { getProjectStateDir } from "../config/loadConfig.js";

export interface SnapshotEntry {
  id: string;
  ts: string;
  relativePath: string;
  existed: boolean;
  backupFile?: string;
  reason: string;
}

export class SnapshotManager {
  private readonly snapshotsDir: string;
  private readonly indexPath: string;

  constructor(private readonly projectRoot: string) {
    this.snapshotsDir = path.join(getProjectStateDir(projectRoot), "snapshots");
    this.indexPath = path.join(this.snapshotsDir, "index.json");
  }

  private readIndex(): SnapshotEntry[] {
    if (!fs.existsSync(this.indexPath)) return [];
    try {
      return JSON.parse(fs.readFileSync(this.indexPath, "utf8")) as SnapshotEntry[];
    } catch {
      return [];
    }
  }

  private writeIndex(entries: SnapshotEntry[]): void {
    fs.mkdirSync(this.snapshotsDir, { recursive: true });
    // Keep at most 200 snapshot entries to stay lightweight on disk.
    const trimmed = entries.slice(-200);
    fs.writeFileSync(this.indexPath, JSON.stringify(trimmed, null, 2), "utf8");
  }

  capture(targetPath: string, reason: string): SnapshotEntry {
    fs.mkdirSync(this.snapshotsDir, { recursive: true });
    const absPath = path.resolve(targetPath);
    const relativePath = path.relative(path.resolve(this.projectRoot), absPath);
    const id = `${Date.now()}-${crypto.randomBytes(4).toString("hex")}`;
    const existed = fs.existsSync(absPath);

    let backupFile: string | undefined;
    if (existed) {
      backupFile = path.join(this.snapshotsDir, `${id}.bak`);
      fs.copyFileSync(absPath, backupFile);
    }

    const entry: SnapshotEntry = {
      id,
      ts: new Date().toISOString(),
      relativePath,
      existed,
      backupFile,
      reason,
    };

    const entries = this.readIndex();
    entries.push(entry);
    this.writeIndex(entries);
    return entry;
  }

  list(limit = 20): SnapshotEntry[] {
    return this.readIndex().slice(-limit).reverse();
  }

  get(snapshotId: string): SnapshotEntry | undefined {
    return this.readIndex().find((e) => e.id === snapshotId);
  }

  getDiff(snapshotId: string): {
    entry: SnapshotEntry;
    lines: Array<{ type: "same" | "add" | "remove"; text: string }>;
  } {
    const entry = this.get(snapshotId);
    if (!entry) throw new Error(`Snapshot '${snapshotId}' not found.`);
    const target = path.resolve(this.projectRoot, entry.relativePath);
    const oldText =
      entry.existed && entry.backupFile && fs.existsSync(entry.backupFile)
        ? fs.readFileSync(entry.backupFile, "utf8")
        : "";
    const newText = fs.existsSync(target) ? fs.readFileSync(target, "utf8") : "";

    const oldLines = oldText ? oldText.split(/\r?\n/) : [];
    const newLines = newText ? newText.split(/\r?\n/) : [];

    // Lightweight Myers/LCS-lite diff capped for speed on very large files.
    const maxLines = 400;
    const a = oldLines.slice(0, maxLines);
    const b = newLines.slice(0, maxLines);
    const m = a.length;
    const n = b.length;
    const lines: Array<{ type: "same" | "add" | "remove"; text: string }> = [];

    if (m * n <= 160_000) {
      const dp: Uint16Array[] = Array.from({ length: m + 1 }, () => new Uint16Array(n + 1));
      for (let i = m - 1; i >= 0; i--) {
        for (let j = n - 1; j >= 0; j--) {
          dp[i][j] =
            a[i] === b[j]
              ? dp[i + 1][j + 1] + 1
              : Math.max(dp[i + 1][j], dp[i][j + 1]);
        }
      }
      let i = 0;
      let j = 0;
      while (i < m && j < n) {
        if (a[i] === b[j]) {
          lines.push({ type: "same", text: a[i] });
          i++;
          j++;
        } else if (dp[i + 1][j] >= dp[i][j + 1]) {
          lines.push({ type: "remove", text: a[i] });
          i++;
        } else {
          lines.push({ type: "add", text: b[j] });
          j++;
        }
      }
      while (i < m) lines.push({ type: "remove", text: a[i++] });
      while (j < n) lines.push({ type: "add", text: b[j++] });
    } else {
      for (const l of a) lines.push({ type: "remove", text: l });
      for (const l of b) lines.push({ type: "add", text: l });
    }

    return { entry, lines };
  }

  rollback(snapshotId?: string): { restored: SnapshotEntry; action: "restored" | "removed" } {
    const entries = this.readIndex();
    if (entries.length === 0) {
      throw new Error("No snapshots available to rollback.");
    }

    const idx = snapshotId
      ? entries.findIndex((e) => e.id === snapshotId)
      : entries.length - 1;

    if (idx === -1) {
      throw new Error(`Snapshot '${snapshotId}' not found.`);
    }

    const entry = entries[idx];
    const target = path.resolve(this.projectRoot, entry.relativePath);

    if (entry.existed) {
      if (!entry.backupFile || !fs.existsSync(entry.backupFile)) {
        throw new Error(`Backup file missing for snapshot '${entry.id}'.`);
      }
      fs.mkdirSync(path.dirname(target), { recursive: true });
      fs.copyFileSync(entry.backupFile, target);
      fs.rmSync(entry.backupFile, { force: true });
      entries.splice(idx, 1);
      this.writeIndex(entries);
      return { restored: entry, action: "restored" };
    } else {
      if (fs.existsSync(target)) {
        fs.rmSync(target, { force: true });
      }
      entries.splice(idx, 1);
      this.writeIndex(entries);
      return { restored: entry, action: "removed" };
    }
  }
}
