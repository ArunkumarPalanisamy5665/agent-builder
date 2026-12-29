import fs from "node:fs";
import path from "node:path";
import { getProjectStateDir } from "../config/loadConfig.js";
import { redactSecrets } from "../security/secrets.js";

export interface LogEvent {
  ts: string;
  level: "info" | "warn" | "error" | "audit";
  event: string;
  data?: Record<string, unknown>;
}

export class ExecutionLogger {
  private readonly logFile: string;

  constructor(projectRoot: string, sessionId?: string) {
    const dir = path.join(getProjectStateDir(projectRoot), "logs");
    fs.mkdirSync(dir, { recursive: true });
    const day = new Date().toISOString().slice(0, 10);
    const name = sessionId ? `${day}-${sessionId}.jsonl` : `${day}.jsonl`;
    this.logFile = path.join(dir, name);
  }

  get path(): string {
    return this.logFile;
  }

  log(level: LogEvent["level"], event: string, data?: Record<string, unknown>): void {
    const record: LogEvent = {
      ts: new Date().toISOString(),
      level,
      event,
      data,
    };
    const safeLine = redactSecrets(JSON.stringify(record));
    try {
      fs.appendFileSync(this.logFile, `${safeLine}\n`, "utf8");
    } catch {
      // Never crash the agent because logging failed
    }
  }

  info(event: string, data?: Record<string, unknown>): void {
    this.log("info", event, data);
  }

  warn(event: string, data?: Record<string, unknown>): void {
    this.log("warn", event, data);
  }

  error(event: string, data?: Record<string, unknown>): void {
    this.log("error", event, data);
  }

  audit(event: string, data?: Record<string, unknown>): void {
    this.log("audit", event, data);
  }
}
