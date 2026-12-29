import { execFile } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { getProjectStateDir } from "../config/loadConfig.js";
import type { RegisteredTool } from "./registry.js";

function runAdb(args: string[], timeoutMs = 15_000): Promise<string> {
  return new Promise((resolve, reject) => {
    execFile("adb", args, { encoding: "utf8", timeout: timeoutMs, maxBuffer: 4 * 1024 * 1024 }, (err, stdout, stderr) => {
      if (err) return reject(new Error((stderr || stdout || err.message).trim()));
      resolve(stdout);
    });
  });
}

function runAdbBuffer(args: string[], timeoutMs = 15_000): Promise<Buffer> {
  return new Promise((resolve, reject) => {
    execFile("adb", args, { encoding: "buffer", timeout: timeoutMs, maxBuffer: 20 * 1024 * 1024 }, (err, stdout, stderr) => {
      if (err) return reject(new Error(String(stderr || err.message).trim()));
      resolve(stdout);
    });
  });
}

function sanitizeName(name: string): string {
  const cleaned = name.toLowerCase().replace(/[^a-z0-9_-]+/g, "_").replace(/^_+|_+$/g, "");
  return cleaned || `screen_${Date.now()}`;
}

export const deviceTools: RegisteredTool[] = [
  {
    definition: {
      name: "device_list",
      description: "List connected Android devices via adb (read-only).",
      parameters: { type: "object", properties: {} },
    },
    async execute() {
      const out = await runAdb(["devices", "-l"]);
      return JSON.stringify({ ok: true, devices: out.trim() });
    },
  },
  {
    definition: {
      name: "device_screenshot",
      description:
        "Capture a PNG screenshot from the connected Android device via adb and save it under .free-agent/screenshots/. Returns a markdown image snippet you MUST include in your final reply so the screenshot renders directly inside the chat.",
      parameters: {
        type: "object",
        properties: {
          name: { type: "string", description: "Short descriptive name (e.g. login_screen, home_screen)." },
          deviceId: { type: "string", description: "Optional adb device serial." },
        },
      },
    },
    async execute(args, ctx) {
      const fileBase = `${sanitizeName(String(args.name ?? "screen"))}_${Date.now()}.png`;
      const shotsDir = path.join(getProjectStateDir(ctx.projectRoot), "screenshots");
      fs.mkdirSync(shotsDir, { recursive: true });
      const absOut = path.join(shotsDir, fileBase);
      const adbArgs = args.deviceId
        ? ["-s", String(args.deviceId), "exec-out", "screencap", "-p"]
        : ["exec-out", "screencap", "-p"];
      const png = await runAdbBuffer(adbArgs, 20_000);
      fs.writeFileSync(absOut, png);
      const rel = path.relative(ctx.projectRoot, absOut).replace(/\\/g, "/");
      const markdown = `![${String(args.name ?? "Screenshot")}](/api/raw-file?path=${encodeURIComponent(rel)})`;
      ctx.logger.audit("device_screenshot", { path: rel, bytes: png.length });
      return JSON.stringify({ ok: true, path: rel, bytes: png.length, markdown });
    },
  },
  {
    definition: {
      name: "device_ui_dump",
      description:
        "Inspect visible UI elements (text, content-desc, resource-id, and center tap coordinates x/y) on the connected Android device screen.",
      parameters: {
        type: "object",
        properties: {
          deviceId: { type: "string", description: "Optional adb device serial." },
        },
      },
    },
    async execute(args) {
      const prefix = args.deviceId ? ["-s", String(args.deviceId)] : [];
      await runAdb([...prefix, "shell", "uiautomator", "dump", "/sdcard/fca_ui.xml"], 20_000);
      const xml = await runAdb([...prefix, "shell", "cat", "/sdcard/fca_ui.xml"], 15_000);
      const elements: Array<{ text: string; desc: string; id: string; clickable: boolean; x: number; y: number }> = [];
      const nodeRe = /<node\s+([^>]+?)\/?>/g;
      let m: RegExpExecArray | null;
      while ((m = nodeRe.exec(xml)) !== null) {
        const attrs = m[1];
        const get = (k: string): string => {
          const rm = attrs.match(new RegExp(`${k}="([^"]*)"`));
          return rm ? rm[1] : "";
        };
        const text = get("text");
        const desc = get("content-desc");
        const id = get("resource-id").split("/").pop() ?? "";
        const clickable = get("clickable") === "true";
        const bounds = get("bounds").match(/\[(\d+),(\d+)\]\[(\d+),(\d+)\]/);
        if (!bounds) continue;
        if (!text && !desc && !clickable) continue;
        const x = Math.round((Number(bounds[1]) + Number(bounds[3])) / 2);
        const y = Math.round((Number(bounds[2]) + Number(bounds[4])) / 2);
        elements.push({ text, desc, id, clickable, x, y });
        if (elements.length >= 60) break;
      }
      return JSON.stringify({ ok: true, count: elements.length, elements });
    },
  },
  {
    definition: {
      name: "device_tap",
      description: "Tap screen coordinates (x, y) on the connected Android device.",
      parameters: {
        type: "object",
        properties: {
          x: { type: "number" },
          y: { type: "number" },
          deviceId: { type: "string" },
        },
        required: ["x", "y"],
      },
    },
    async execute(args, ctx) {
      const x = Math.round(Number(args.x));
      const y = Math.round(Number(args.y));
      const decision = await ctx.approve({
        action: "run_command",
        target: `adb shell input tap ${x} ${y}`,
        reason: "Tap element on connected Android device.",
      });
      if (!decision.approved) return JSON.stringify({ error: decision.message ?? "Tap denied." });
      const prefix = args.deviceId ? ["-s", String(args.deviceId)] : [];
      await runAdb([...prefix, "shell", "input", "tap", String(x), String(y)]);
      return JSON.stringify({ ok: true, tapped: { x, y } });
    },
  },
  {
    definition: {
      name: "device_input_text",
      description: "Type text into the currently focused field on the connected Android device.",
      parameters: {
        type: "object",
        properties: {
          text: { type: "string" },
          deviceId: { type: "string" },
        },
        required: ["text"],
      },
    },
    async execute(args, ctx) {
      const raw = String(args.text ?? "");
      const escaped = raw.replace(/ /g, "%s").replace(/([&|;<>()$`\\"'])/g, "\\$1");
      const decision = await ctx.approve({
        action: "run_command",
        target: "adb shell input text [REDACTED]",
        reason: "Type text into focused field on connected Android device.",
      });
      if (!decision.approved) return JSON.stringify({ error: decision.message ?? "Input denied." });
      const prefix = args.deviceId ? ["-s", String(args.deviceId)] : [];
      await runAdb([...prefix, "shell", "input", "text", escaped]);
      return JSON.stringify({ ok: true });
    },
  },
  {
    definition: {
      name: "device_key",
      description: "Send an Android keyevent (e.g., KEYCODE_BACK, KEYCODE_ENTER, KEYCODE_HOME).",
      parameters: {
        type: "object",
        properties: {
          key: { type: "string" },
          deviceId: { type: "string" },
        },
        required: ["key"],
      },
    },
    async execute(args, ctx) {
      const key = String(args.key ?? "KEYCODE_BACK").replace(/[^A-Z0-9_]/g, "");
      const decision = await ctx.approve({
        action: "run_command",
        target: `adb shell input keyevent ${key}`,
        reason: `Press ${key} on connected Android device.`,
      });
      if (!decision.approved) return JSON.stringify({ error: decision.message ?? "Keyevent denied." });
      const prefix = args.deviceId ? ["-s", String(args.deviceId)] : [];
      await runAdb([...prefix, "shell", "input", "keyevent", key]);
      return JSON.stringify({ ok: true, key });
    },
  },
];
