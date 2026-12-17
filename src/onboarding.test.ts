import { describe, expect, it } from "vitest";
import { crewFor, emptyProfile, firstTask, memoryFor, pickModels, rulesFor, suggestCaps } from "./onboarding";

describe("onboarding plan", () => {
  it("always proposes at least one agent, at most three", () => {
    expect(crewFor(emptyProfile()).map((c) => c.name)).toEqual(["helper"]);
    const web = crewFor({ ...emptyProfile(), work: ["Web app"] }).map((c) => c.name);
    expect(web).toEqual(["coder", "reviewer"]);
    expect(crewFor({ ...emptyProfile(), work: ["Web app", "Infra", "Data pipelines", "Docs"] })).toHaveLength(3);
  });

  it("maps care to a rule set, keeping the hard blocks at every level", () => {
    const enf = (care: Parameters<typeof rulesFor>[0]) => Object.fromEntries(rulesFor(care).map((r) => [r.name, r.enforcement]));
    expect(enf("careful")).toMatchObject({ "Never drop databases": "block", "Ask before pushing": "approve", "Ask before deleting folders": "approve" });
    expect(enf("balanced")).toMatchObject({ "Ask before pushing": "approve", "Ask before deleting folders": "warn" });
    expect(enf("handsoff")).toMatchObject({ "Never drop databases": "block", "Never leak secrets": "block", "Ask before pushing": "warn" });
    expect(enf("handsoff")).not.toHaveProperty("Ask before deleting folders");
    // No plain-language rules: those need the judge, which fails closed.
    for (const care of ["careful", "balanced", "handsoff"] as const) expect(rulesFor(care).every((r) => r.spec.kind !== "text")).toBe(true);
  });

  it("picks models and caps from the providers", () => {
    expect(pickModels(["openai", "anthropic"])).toMatchObject({ runtime: "claude-sdk", strong: "claude-opus-5-5", cheap: "claude-haiku-5-5" });
    expect(pickModels(["groq"])).toEqual({ runtime: "openai-compat", provider: "groq" });
    expect(pickModels([])).toBeNull();
    expect(suggestCaps(["anthropic"], false).daily).toBeGreaterThan(suggestCaps(["ollama"], true).daily);
  });

  it("builds a first task and a memory note from the answers", () => {
    const p = { ...emptyProfile(), role: "Developer", code: "github" as const, repos: ["acme/web"], language: "French" };
    expect(firstTask(p)).toContain("acme/web");
    expect(firstTask(null)).toMatch(/workspace/);
    expect(firstTask({ ...p, code: "local", repos: ["~/code"] })).not.toContain("~/code");
    expect(memoryFor(p)).toContain("acme/web");
    expect(memoryFor(emptyProfile())).toBeNull();
  });
});
