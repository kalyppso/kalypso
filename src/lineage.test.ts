import { describe, expect, it } from "vitest";
import { forkPointFor, lineage } from "./views/Agents";
import type { Agent } from "./types";

const agent = (id: string, forkedFrom?: string) => ({ id, name: id, forkedFrom }) as Agent;

describe("lineage", () => {
  it("lists each fork under its parent, and a fork whose parent is gone at the top", () => {
    const got = lineage([agent("b", "a"), agent("a"), agent("c", "b"), agent("d", "gone"), agent("e")]);
    expect(got.map(([a, d]) => `${a.id}${d}`)).toEqual(["a0", "b1", "c2", "d0", "e0"]);
  });
});

describe("forkPointFor", () => {
  const p = (seq: number, text: string, ts: string) => ({ seq, text, ts });
  it("picks the stored message with that text nearest in time, or none", () => {
    const turns = [p(1, "build it", "2026-12-01 10:00:00"), p(5, "go on", "2026-12-01 10:05:00"), p(9, "go on", "2026-12-01 11:00:00")];
    expect(forkPointFor(turns, { text: "go on", ts: "2026-12-01 10:59:58" })).toBe(9);
    expect(forkPointFor(turns, { text: "go on", ts: "2026-12-01 10:05:01" })).toBe(5);
    expect(forkPointFor([p(2, "a".repeat(200), "2026-12-01 10:00:00")], { text: "a".repeat(300), ts: "2026-12-01 10:00:00" })).toBe(2);
    expect(forkPointFor(turns, { text: "something else", ts: "2026-12-01 10:00:00" })).toBeUndefined();
  });
  it("ignores the same text far away in time, and a short message that only starts the same", () => {
    const turns = [p(3, "continue", "2026-12-01 09:00:00"), p(4, "yes", "2026-12-01 10:00:00")];
    expect(forkPointFor(turns, { text: "continue", ts: "2026-12-01 12:00:00" })).toBeUndefined();
    expect(forkPointFor(turns, { text: "yes, go on", ts: "2026-12-01 10:00:01" })).toBeUndefined();
  });
});
