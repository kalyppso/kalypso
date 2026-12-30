// node --test runner/agent-sdk/loop.test.mjs
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { checkpoint, clip, collector, notesMessage, overflowed, parseArgs, shouldNudge, stuckDetector } from "./loop.mjs";

test("clip keeps a third from the start and two thirds from the end", () => {
  assert.equal(clip("short", 10), "short");
  const s = "a".repeat(100) + "z".repeat(200);
  const c = clip(s, 30);
  assert.ok(c.startsWith("a".repeat(10) + "\n… 270 chars omitted …\n"));
  assert.ok(c.endsWith("z".repeat(20)));
});

test("collected output keeps its start and its end, however long it runs", () => {
  const out = collector(10);
  out.add("HEAD-56789");
  for (let i = 0; i < 1000; i++) out.add("noise ");
  out.add("FAILED: 3 tests");
  const t = out.text();
  assert.ok(t.startsWith("HEAD-56789\n… "));
  assert.ok(t.endsWith(" 3 tests"));
  assert.match(t, /… 6005 chars omitted …/);
  const small = collector(10);
  small.add("abc");
  small.add("def");
  assert.equal(small.text(), "abcdef");
});

test("arguments that aren't a JSON object are reported, not run", () => {
  assert.deepEqual(parseArgs('{"command":"ls"}'), { args: { command: "ls" } });
  assert.deepEqual(parseArgs(""), { args: {} });
  for (const bad of ['{"command": "ls', "null", "[1]", '"ls"']) {
    assert.match(parseArgs(bad).error, /^Your arguments were not valid JSON: .*Call the tool again with valid JSON\.$/s, bad);
  }
  assert.equal(parseArgs("x".repeat(500)).error.length, "Your arguments were not valid JSON: . Call the tool again with valid JSON.".length + 200);
});

test("a prompt that is too long is recognised", () => {
  assert.ok(overflowed(413, "too big"));
  assert.ok(overflowed(400, { error: { message: "This model's maximum context length is 8192 tokens" } }));
  assert.ok(overflowed(400, "prompt is too long"));
  assert.ok(!overflowed(400, { error: { message: "unknown field 'foo'" } }));
  for (const m of ["context_length_exceeded: context window of 8192", "Input is too long for requested model", "prompt is too long: 210000 tokens > 200000 maximum", "This request exceeds the model's maximum", "input tokens exceed the configured limit"]) assert.ok(overflowed(400, { error: { message: m } }), m);
  assert.ok(!overflowed(400, { error: { message: "max_tokens is too large: 50000. This model supports at most 16384 completion tokens" } }), "a bad max_tokens is not a full window");
  assert.ok(!overflowed(400, { error: { message: "Invalid token in request" } }));
  assert.ok(!overflowed(500, "context"));
});

test("checkpoints at a third and two thirds of the turns", () => {
  const at = [];
  for (let t = 1; t <= 200; t++) if (checkpoint(t, 200)) at.push(t);
  assert.deepEqual(at, [66, 133]);
  assert.equal(checkpoint(66, 200), "You've used 66 of 200 turns. List what is verified done, what is left, and whether your approach is working. If it isn't, change it now.");
  assert.equal(checkpoint(1, 3), null, "not on the first turn");
});

test("notes are read from their file, the end kept when long", () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "kx-notes-"));
  const file = path.join(dir, "notes.md");
  assert.equal(notesMessage(file), null, "no file, no message");
  fs.writeFileSync(file, "  \n");
  assert.equal(notesMessage(file), null, "nothing written yet");
  fs.writeFileSync(file, "- the build needs node 22\n");
  assert.deepEqual(notesMessage(file), { role: "user", content: `Your notes (${file}):\n- the build needs node 22` });
  fs.writeFileSync(file, "old ".repeat(1000) + "LATEST");
  const m = notesMessage(file, 100);
  assert.ok(m.content.endsWith("LATEST") && m.content.length < 100 + file.length + 20);
  fs.rmSync(dir, { recursive: true });
});

const run = (d, steps) => steps.map(([tool, args, result]) => d.observe(tool, args, result));

test("the same action with the same result fires on the third try, and suggests kx-ask the next time", () => {
  const d = stuckDetector({ ask: true });
  const r = run(d, [["bash", { command: "make" }, "ok\n[exit 0]"], ["bash", { command: "make" }, "ok\n[exit 0]"], ["bash", { command: "make" }, "ok\n[exit 0]"], ["bash", { command: "make" }, "ok\n[exit 0]"]]);
  assert.deepEqual(r.slice(0, 2), [null, null]);
  assert.equal(r[2].pattern, "repeat");
  assert.match(r[2].note, /^You have tried this 3 times with the same result\. Stop repeating it\. Write three different hypotheses/);
  assert.doesNotMatch(r[2].note, /kx-ask/);
  assert.equal(r[3].count, 4);
  assert.match(r[3].note, /kx-ask/);
  const quiet = stuckDetector();
  const q = run(quiet, Array(4).fill(["bash", { command: "make" }, "x"]));
  assert.doesNotMatch(q[3].note, /kx-ask/, "only when kx-ask is there");
});

test("the same failure with changing details fires; different actions don't", () => {
  const d = stuckDetector();
  const r = run(d, [1, 2, 3].map((i) => ["bash", { command: "npm test" }, `started at 12:0${i}\nError: cannot find module x (pid ${i})\n[exit 1]`]));
  assert.equal(r[2]?.pattern, "error");
  const ok = stuckDetector();
  assert.ok(run(ok, [1, 2, 3].map((i) => ["bash", { command: `npm test ${i}` }, `Error ${i}\n[exit 1]`])).every((x) => x === null));
  const passing = stuckDetector();
  assert.ok(run(passing, [1, 2, 3].map((i) => ["bash", { command: "date" }, `${i}\n[exit 0]`])).every((x) => x === null), "changing output that succeeds is progress");
});

test("two actions alternating over six steps fire", () => {
  const d = stuckDetector();
  const a = ["edit_file", { path: "x" }, "edited x"];
  const b = ["bash", { command: "test" }, "fail\n[exit 1]"];
  const r = run(d, [a, b, a, b, a, b]);
  assert.deepEqual(r.slice(0, 5), [null, null, null, null, null]);
  assert.equal(r[5].pattern, "alternate");
  assert.equal(r[5].count, 6);
});

test("eight steps that find nothing new fire", () => {
  const d = stuckDetector();
  const seen = ["a", "b", "c"].map((x) => ["read_file", { path: x }, `content ${x}`]);
  run(d, seen);
  // Different actions in no fixed pattern, all answered with something seen before.
  const again = [0, 1, 2, 0, 2, 1, 0, 2].map((i, k) => ["bash", { command: `cat ${k}` }, `content ${"abc"[i]}`]);
  const r = run(d, again);
  assert.deepEqual(r.slice(0, 7), Array(7).fill(null));
  assert.equal(r[7].pattern, "stale");
  assert.equal(r[7].count, 8);
});

test("only a working agent, or an empty stop, gets the nudge, and only once", () => {
  assert.equal(shouldNudge({ nudged: false, usedTools: false, content: "Hi! How can I help?" }), false, "a chat answer finishes as it is");
  assert.equal(shouldNudge({ nudged: false, usedTools: true, content: "All done." }), true, "the agent was working: show the evidence");
  assert.equal(shouldNudge({ nudged: false, usedTools: false, content: "  " }), true, "an empty stop");
  assert.equal(shouldNudge({ nudged: false, usedTools: false, content: null }), true);
  assert.equal(shouldNudge({ nudged: true, usedTools: true, content: "" }), false, "once per task");
});
