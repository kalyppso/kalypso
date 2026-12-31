import { describe, expect, it } from "vitest";
import type { Skill } from "./bindings/Skill";
import {
  MARK_KEY, PROFILE_KEY, crewFor, emptyProfile, firstTask, markInterview, memoryFor, opensInterview, pickModels, rulesFor, skillsFor, suggestCaps,
} from "./onboarding";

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

  it("gives each agent the installed skills that suit it", () => {
    const skill = (name: string, description: string, scope = "chosen", enabled = true): Skill =>
      ({ id: name, ns: "work", name, description, content: "", source: "", scope, agents: [], files: [], enabled, updated_at: "" });
    const installed = [
      skill("code-review", "Review a pull request and list what to fix."),
      skill("docker-compose", "Write and debug compose files."),
      skill("write-docs", "Keep the docs and README up to date."),
      skill("for-everyone", "Review anything.", "all"),
      skill("switched-off", "Review code.", "chosen", false),
    ];
    const [coder, reviewer] = crewFor({ ...emptyProfile(), work: ["Web app"] });
    expect(skillsFor(reviewer, installed).map((s) => s.name)).toEqual(["code-review"]);
    // "debug" matches the compose skill for the coder; "docs" doesn't match "docker".
    expect(skillsFor(coder, installed).map((s) => s.name)).toEqual(["docker-compose"]);
    const [writer] = crewFor({ ...emptyProfile(), role: "Writer" });
    expect(skillsFor(writer, installed).map((s) => s.name)).toEqual(["write-docs"]);
    expect(skillsFor(crewFor(emptyProfile())[0], installed)).toEqual([]);
    expect(skillsFor(reviewer, [])).toEqual([]);
  });
});

describe("skipping the interview", () => {
  it("marks the interview with one settings write and doesn't ask again", async () => {
    // A fake backend that records every call: markInterview (what skip calls) only writes the mark.
    const settings = new Map<string, unknown>();
    const calls: string[] = [];
    const api = new Proxy({} as Record<string, (...a: unknown[]) => Promise<unknown>>, {
      get: (_, name: string) => async (...args: unknown[]) => {
        calls.push(name);
        if (name === "settingsSet") settings.set(args[0] as string, args[1]);
        if (name === "settingsGet") return settings.get(args[0] as string) ?? null;
        return [];
      },
    });
    expect(opensInterview(await api.settingsGet(MARK_KEY), await api.settingsGet("setup"))).toBe(true);
    calls.length = 0;
    await markInterview(api as never, "skipped");
    expect(calls).toEqual(["settingsSet"]);
    expect([...settings]).toEqual([[MARK_KEY, "skipped"]]);
    // Next launch goes on to the tour offer, with no profile saved: the tour still ends on a task.
    expect(opensInterview(await api.settingsGet(MARK_KEY), await api.settingsGet("setup"))).toBe(false);
    expect(await api.settingsGet(PROFILE_KEY)).toBeNull();
    expect(firstTask(null)).toMatch(/workspace/);
  });
});
