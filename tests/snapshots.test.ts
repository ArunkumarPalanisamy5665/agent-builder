import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { SnapshotManager } from "../src/storage/snapshots.js";

test("SnapshotManager restores modified file and removes newly created file on rollback", () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "fca-snap-"));
  try {
    const snaps = new SnapshotManager(root);
    const existingFile = path.join(root, "app.ts");
    fs.writeFileSync(existingFile, "const v = 1;\n", "utf8");

    const editSnap = snaps.capture(existingFile, "edit_file");
    fs.writeFileSync(existingFile, "const v = 2;\n", "utf8");

    const newFile = path.join(root, "created.ts");
    const createSnap = snaps.capture(newFile, "create_file");
    fs.writeFileSync(newFile, "export const x = true;\n", "utf8");

    const r1 = snaps.rollback(createSnap.id);
    assert.equal(r1.action, "removed");
    assert.equal(fs.existsSync(newFile), false);

    const r2 = snaps.rollback(editSnap.id);
    assert.equal(r2.action, "restored");
    assert.equal(fs.readFileSync(existingFile, "utf8"), "const v = 1;\n");
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});
