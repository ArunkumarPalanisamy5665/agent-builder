import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { analyzeRepository, searchRepo } from "../src/context/repoIndex.js";

test("analyzeRepository and searchRepo inspect project files cleanly", () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "fca-repo-"));
  try {
    fs.mkdirSync(path.join(root, "src"), { recursive: true });
    fs.writeFileSync(path.join(root, "package.json"), '{"name":"demo"}', "utf8");
    fs.writeFileSync(path.join(root, "src/main.ts"), "export function helloWorld() { return 123; }\n", "utf8");

    const summary = analyzeRepository(root);
    assert.equal(summary.totalFiles, 2);
    assert.ok(summary.manifests.includes("package.json"));
    assert.equal(summary.languages[".ts"], 1);

    const matches = searchRepo(root, "helloWorld");
    assert.equal(matches.length, 1);
    assert.equal(matches[0].file, "src/main.ts");
    assert.equal(matches[0].line, 1);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});
