import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { createUiServer } from "../src/ui/server.js";

test("UI server serves IDE HTML and supports tree, file read/save, binary check, search, and approval endpoints", async () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "fca-ui-"));
  fs.mkdirSync(path.join(root, "src"), { recursive: true });
  fs.writeFileSync(path.join(root, "src/hello.ts"), "export const hi = 1;\n", "utf8");
  fs.writeFileSync(path.join(root, "app-release.apk"), Buffer.from([0x50, 0x4b, 0x00, 0x04]));

  const handle = await createUiServer({ initialProjectRoot: root, port: 0 });
  try {
    const htmlRes = await fetch(`${handle.url}/`);
    assert.equal(htmlRes.status, 200);
    const html = await htmlRes.text();
    assert.ok(html.includes("free-code-agent IDE"));
    assert.ok(html.includes("modelPopover"));
    assert.ok(html.includes("pickFolderBtn"));

    const stateRes = await fetch(`${handle.url}/api/state`);
    assert.equal(stateRes.status, 200);
    const state = (await stateRes.json()) as { projectRoot: string };
    assert.equal(state.projectRoot, path.resolve(root));

    // Tree listing (dirs first)
    const treeRes = await fetch(`${handle.url}/api/tree`);
    assert.equal(treeRes.status, 200);
    const tree = (await treeRes.json()) as { entries: Array<{ name: string; type: string }> };
    assert.equal(tree.entries[0].name, "src");
    assert.equal(tree.entries[0].type, "dir");

    // Text file read & save with snapshot
    const readRes = await fetch(`${handle.url}/api/file?path=src/hello.ts`);
    assert.equal(readRes.status, 200);
    const read = (await readRes.json()) as { binary: boolean; content: string };
    assert.equal(read.binary, false);
    assert.ok(read.content.includes("export const hi = 1;"));

    const saveRes = await fetch(`${handle.url}/api/file`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ path: "src/hello.ts", content: "export const hi = 2;\n" }),
    });
    assert.equal(saveRes.status, 200);
    const saved = (await saveRes.json()) as { ok: boolean; snapshotId: string };
    assert.equal(saved.ok, true);
    assert.ok(saved.snapshotId);

    // Binary file detection
    const binRes = await fetch(`${handle.url}/api/file?path=app-release.apk`);
    const bin = (await binRes.json()) as { binary: boolean };
    assert.equal(bin.binary, true);

    // Path traversal blocked
    const travRes = await fetch(`${handle.url}/api/file?path=../../etc/passwd`);
    assert.equal(travRes.status, 403);

    // Search
    const searchRes = await fetch(`${handle.url}/api/search?q=export`);
    const search = (await searchRes.json()) as { matches: Array<{ file: string }> };
    assert.ok(search.matches.some((m) => m.file.includes("hello.ts")));

    // Missing approval fails cleanly
    const approveRes = await fetch(`${handle.url}/api/approve`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ id: "missing", approved: true }),
    });
    assert.equal(approveRes.status, 404);

    // Stop endpoint succeeds cleanly even when no run is active
    const stopRes = await fetch(`${handle.url}/api/stop`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ runId: "none" }),
    });
    assert.equal(stopRes.status, 200);
    const stopJson = (await stopRes.json()) as { ok: boolean };
    assert.equal(stopJson.ok, true);

    // Diff endpoint returns added/removed lines for saved snapshot
    const diffRes = await fetch(`${handle.url}/api/diff?snapshotId=${encodeURIComponent(saved.snapshotId)}`);
    assert.equal(diffRes.status, 200);
    const diff = (await diffRes.json()) as { lines: Array<{ type: string; text: string }> };
    assert.ok(diff.lines.some((l) => l.type === "add" && l.text.includes("hi = 2")));
    assert.ok(diff.lines.some((l) => l.type === "remove" && l.text.includes("hi = 1")));

    // Saved chat sessions CRUD
    const saveSess = await fetch(`${handle.url}/api/sessions`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ id: "s1", title: "Test chat", turns: [{ role: "user", content: "hi" }] }),
    });
    assert.equal(saveSess.status, 200);
    const listSess = (await (await fetch(`${handle.url}/api/sessions`)).json()) as {
      sessions: Array<{ id: string }>;
    };
    assert.ok(listSess.sessions.some((s) => s.id === "s1"));

    // Explorer create & delete
    const mkRes = await fetch(`${handle.url}/api/fs/create`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ path: "src/temp.ts", type: "file", content: "export const t = 1;" }),
    });
    assert.equal(mkRes.status, 200);
    const delRes = await fetch(`${handle.url}/api/fs/delete`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ path: "src/temp.ts" }),
    });
    assert.equal(delRes.status, 200);

    // Integrated terminal
    const termRes = await fetch(`${handle.url}/api/terminal`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ command: "echo hello-terminal" }),
    });
    const term = (await termRes.json()) as { ok: boolean; output: string };
    assert.equal(term.ok, true);
    assert.ok(term.output.includes("hello-terminal"));

    // Git status endpoint works cleanly even outside a git repo
    const gitRes = await fetch(`${handle.url}/api/git/status`);
    assert.equal(gitRes.status, 200);
    const git = (await gitRes.json()) as { isRepo: boolean };
    assert.equal(git.isRepo, false);

    // Live permission mode switch endpoint
    const permRes = await fetch(`${handle.url}/api/permission`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ mode: "auto" }),
    });
    assert.equal(permRes.status, 200);
    const perm = (await permRes.json()) as { ok: boolean; mode: string };
    assert.equal(perm.ok, true);
    assert.equal(perm.mode, "auto");
  } finally {
    await handle.close();
    fs.rmSync(root, { recursive: true, force: true });
  }
});
