import fs from "node:fs";
import path from "node:path";
import { getProjectStateDir } from "../config/loadConfig.js";

export interface ContextNote {
  ts: string;
  key: string;
  value: string;
}

export interface SessionRecord {
  id: string;
  startedAt: string;
  task: string;
  modelUsed?: string;
  providerUsed?: string;
  summary: string;
}

export interface ProjectContextData {
  projectRoot: string;
  updatedAt: string;
  notes: ContextNote[];
  recentSessions: SessionRecord[];
}

export class ProjectContextStore {
  private readonly filePath: string;

  constructor(private readonly projectRoot: string) {
    this.filePath = path.join(getProjectStateDir(projectRoot), "context.json");
  }

  load(): ProjectContextData {
    if (!fs.existsSync(this.filePath)) {
      return {
        projectRoot: this.projectRoot,
        updatedAt: new Date().toISOString(),
        notes: [],
        recentSessions: [],
      };
    }
    try {
      return JSON.parse(fs.readFileSync(this.filePath, "utf8")) as ProjectContextData;
    } catch {
      return {
        projectRoot: this.projectRoot,
        updatedAt: new Date().toISOString(),
        notes: [],
        recentSessions: [],
      };
    }
  }

  save(data: ProjectContextData): void {
    fs.mkdirSync(path.dirname(this.filePath), { recursive: true });
    data.updatedAt = new Date().toISOString();
    data.notes = data.notes.slice(-50);
    data.recentSessions = data.recentSessions.slice(-20);
    fs.writeFileSync(this.filePath, JSON.stringify(data, null, 2), "utf8");
  }

  setNote(key: string, value: string): void {
    const data = this.load();
    const existing = data.notes.findIndex((n) => n.key === key);
    const note: ContextNote = { ts: new Date().toISOString(), key, value };
    if (existing >= 0) data.notes[existing] = note;
    else data.notes.push(note);
    this.save(data);
  }

  recordSession(session: SessionRecord): void {
    const data = this.load();
    data.recentSessions.push(session);
    this.save(data);
  }

  toPromptSummary(): string {
    const data = this.load();
    const parts: string[] = [];
    if (data.notes.length > 0) {
      parts.push("Saved project notes:");
      for (const n of data.notes.slice(-10)) {
        parts.push(`- ${n.key}: ${n.value}`);
      }
    }
    if (data.recentSessions.length > 0) {
      parts.push("Recent sessions:");
      for (const s of data.recentSessions.slice(-5)) {
        parts.push(`- [${s.startedAt.slice(0, 10)}] ${s.task.slice(0, 120)} -> ${s.summary.slice(0, 160)}`);
      }
    }
    return parts.join("\n");
  }
}
