import { test } from "node:test";
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { writeFileSync, mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

test("kx-proof refuses a command that only prints a file", () => {
  const key = join(mkdtempSync(join(tmpdir(), "kxp-")), "key");
  writeFileSync(key, "k");
  const r = spawnSync(process.execPath, [new URL("./kx-proof.mjs", import.meta.url).pathname, "run", "report", "--", "cat", "/work/report.md"], { encoding: "utf8", env: { ...process.env, KALYPSO_GATEWAY_KEY_FILE: key } });
  assert.equal(r.status, 2);
  assert.match(r.stderr, /proves nothing/);
});
