import { describe, expect, it } from "vitest";
import { lineage } from "./views/Agents";
import type { Agent } from "./types";

const agent = (id: string, forkedFrom?: string) => ({ id, name: id, forkedFrom }) as Agent;

describe("lineage", () => {
  it("lists each fork under its parent, and a fork whose parent is gone at the top", () => {
    const got = lineage([agent("b", "a"), agent("a"), agent("c", "b"), agent("d", "gone"), agent("e")]);
    expect(got.map(([a, d]) => `${a.id}${d}`)).toEqual(["a0", "b1", "c2", "d0", "e0"]);
  });
});
