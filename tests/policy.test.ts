import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import {
  createMcpApprovalHandler,
  detectDependencyInstall,
  detectGitPushOrDeploy,
  isPathInsideRoot,
  isSafeReadOnlyCommand,
  requiresApproval,
} from "../src/security/policy.js";
import { redactSecrets, registerSecretForRedaction } from "../src/security/secrets.js";

test("isPathInsideRoot blocks traversal outside authorized project root", () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "fca-pol-"));
  try {
    assert.equal(isPathInsideRoot(root, "src/index.ts").allowed, true);
    assert.equal(isPathInsideRoot(root, "../etc/passwd").allowed, false);
    assert.equal(isPathInsideRoot(root, "/etc/hosts").allowed, false);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test("requiresApproval enforces Option 2 permission policy", () => {
  assert.equal(requiresApproval("read", true), false);
  assert.equal(requiresApproval("search", true), false);
  assert.equal(requiresApproval("create_file", true), false);
  assert.equal(requiresApproval("edit_file", true), false);
  assert.equal(requiresApproval("git_read", true), false);

  assert.equal(requiresApproval("overwrite_file", true), true);
  assert.equal(requiresApproval("delete_file", true), true);
  assert.equal(requiresApproval("run_command", true), true);
  assert.equal(requiresApproval("install_deps", true), true);
  assert.equal(requiresApproval("git_push", true), true);
  assert.equal(requiresApproval("read", false), true);
});

test("MCP approval handler fails closed unless explicitly approved", async () => {
  const deny = createMcpApprovalHandler(false);
  const res1 = await deny({ action: "run_command", target: "npm test", reason: "test" });
  assert.equal(res1.approved, false);
  assert.ok(res1.message?.includes("APPROVAL_REQUIRED"));

  const allow = createMcpApprovalHandler(true);
  const res2 = await allow({ action: "run_command", target: "npm test", reason: "test" });
  assert.equal(res2.approved, true);
});

test("command detectors identify dependency installs and git push", () => {
  assert.equal(detectDependencyInstall("npm install lodash"), true);
  assert.equal(detectDependencyInstall("pip install requests"), true);
  assert.equal(detectDependencyInstall("npm test"), false);

  assert.equal(detectGitPushOrDeploy("git push origin main"), true);
  assert.equal(detectGitPushOrDeploy("git status"), false);

  assert.equal(isSafeReadOnlyCommand('ls -la "Flutter Live Projects/MuthuAgri/"'), true);
  assert.equal(isSafeReadOnlyCommand("git status"), true);
  assert.equal(isSafeReadOnlyCommand("flutter --version"), true);
  assert.equal(isSafeReadOnlyCommand("rm -rf src"), false);
  assert.equal(isSafeReadOnlyCommand("ls && rm -rf src"), false);
  assert.equal(isSafeReadOnlyCommand("ls > out.txt"), false);
});

test("redactSecrets masks API keys and registered secrets", () => {
  registerSecretForRedaction("my-super-custom-secret-999");
  const sample =
    "keys: sk-or-v1-abcdefghijklmnopqrstuvwxyz123456, gsk_abcdefghijklmnopqrstuvwxyz123456, AIzaSyD1234567890123456789012345, my-super-custom-secret-999";
  const redacted = redactSecrets(sample);
  assert.ok(!redacted.includes("sk-or-v1-"));
  assert.ok(!redacted.includes("gsk_"));
  assert.ok(!redacted.includes("AIzaSyD"));
  assert.ok(!redacted.includes("my-super-custom-secret-999"));
});
