import { execFileSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import type { ProviderConfig } from "../config/loadConfig.js";
import { getAgentHomeDir } from "../config/loadConfig.js";

const SECRET_PATTERNS: RegExp[] = [
  /sk-or-v1-[A-Za-z0-9_-]{16,}/g,
  /sk-or-[A-Za-z0-9_-]{16,}/g,
  /sk-[A-Za-z0-9_-]{20,}/g,
  /gsk_[A-Za-z0-9_-]{20,}/g,
  /AIza[0-9A-Za-z_-]{20,}/g,
  /Bearer\s+[A-Za-z0-9._-]{16,}/gi,
];

const registeredSecrets = new Set<string>();

export function registerSecretForRedaction(secret: string | undefined): void {
  if (!secret || secret.trim().length < 6) return;
  registeredSecrets.add(secret.trim());
}

export function redactSecrets(input: string): string {
  let out = input;
  for (const secret of registeredSecrets) {
    if (out.includes(secret)) {
      out = out.split(secret).join("[REDACTED]");
    }
  }
  for (const re of SECRET_PATTERNS) {
    out = out.replace(re, (match) => {
      if (match.toLowerCase().startsWith("bearer ")) return "Bearer [REDACTED]";
      return "[REDACTED]";
    });
  }
  return out;
}

export function parseEnvFile(envPath: string): Record<string, string> {
  if (!fs.existsSync(envPath)) return {};
  const content = fs.readFileSync(envPath, "utf8");
  const result: Record<string, string> = {};
  for (const line of content.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (!trimmed || trimmed.startsWith("#")) continue;
    const eq = trimmed.indexOf("=");
    if (eq <= 0) continue;
    const key = trimmed.slice(0, eq).trim();
    let val = trimmed.slice(eq + 1).trim();
    if ((val.startsWith('"') && val.endsWith('"')) || (val.startsWith("'") && val.endsWith("'"))) {
      val = val.slice(1, -1);
    }
    result[key] = val;
  }
  return result;
}

export function getFromKeychain(service: string): string | undefined {
  if (process.platform !== "darwin") return undefined;
  try {
    const account = process.env.USER ?? "free-code-agent";
    const value = execFileSync(
      "security",
      ["find-generic-password", "-a", account, "-s", service, "-w"],
      { encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] }
    ).trim();
    return value || undefined;
  } catch {
    return undefined;
  }
}

export function saveToKeychain(service: string, secret: string): boolean {
  if (process.platform !== "darwin") return false;
  try {
    const account = process.env.USER ?? "free-code-agent";
    execFileSync(
      "security",
      ["add-generic-password", "-U", "-a", account, "-s", service, "-w", secret],
      { stdio: ["ignore", "ignore", "ignore"] }
    );
    registerSecretForRedaction(secret);
    return true;
  } catch {
    return false;
  }
}

export function deleteFromKeychain(service: string): boolean {
  if (process.platform !== "darwin") return false;
  try {
    const account = process.env.USER ?? "free-code-agent";
    execFileSync(
      "security",
      ["delete-generic-password", "-a", account, "-s", service],
      { stdio: ["ignore", "ignore", "ignore"] }
    );
    return true;
  } catch {
    return false;
  }
}

export function saveToEnvFile(envKey: string, secret: string, envPath?: string): string {
  const target = envPath ?? path.join(getAgentHomeDir(), ".env");
  const existing = parseEnvFile(target);
  existing[envKey] = secret;
  const lines = Object.entries(existing).map(([k, v]) => `${k}=${v}`);
  fs.writeFileSync(target, `${lines.join("\n")}\n`, { mode: 0o600 });
  try {
    fs.chmodSync(target, 0o600);
  } catch {
    // ignore on platforms without chmod
  }
  registerSecretForRedaction(secret);
  return target;
}

export type ApiKeySource = "env" | "keychain" | "dotenv" | "missing";

export function resolveApiKey(
  provider: ProviderConfig,
  projectRoot?: string
): { key?: string; source: ApiKeySource } {
  const envVal = process.env[provider.apiKeyEnv]?.trim();
  if (envVal) {
    registerSecretForRedaction(envVal);
    return { key: envVal, source: "env" };
  }

  if (provider.keychainService) {
    const kc = getFromKeychain(provider.keychainService);
    if (kc) {
      registerSecretForRedaction(kc);
      return { key: kc, source: "keychain" };
    }
  }

  const candidateDotenvs = [
    projectRoot ? path.join(projectRoot, ".env") : undefined,
    path.join(getAgentHomeDir(), ".env"),
  ].filter((p): p is string => Boolean(p));

  for (const envPath of candidateDotenvs) {
    const parsed = parseEnvFile(envPath);
    const val = parsed[provider.apiKeyEnv]?.trim();
    if (val) {
      registerSecretForRedaction(val);
      return { key: val, source: "dotenv" };
    }
  }

  return { source: "missing" };
}
