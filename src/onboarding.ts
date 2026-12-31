import type { NewPolicy } from "./bindings/NewPolicy";
import type { Skill } from "./bindings/Skill";

// The setup interview's answers (#158) and the starting setup they lead to. Pure, so it can be
// tested; Onboarding.tsx asks the questions and applies what the user keeps. The profile stays in
// the local store (settings key "profile"); keys go straight to the Vault and never into it.

export type Care = "careful" | "balanced" | "handsoff";
export type Profile = {
  role: string;
  work: string[];
  /** Model providers connected during the interview (ids), or chosen as local only. */
  providers: string[];
  localOnly: boolean;
  code: "" | "github" | "gitlab" | "local";
  /** "owner/name" repositories agents may touch, or a local folder. */
  repos: string[];
  care: Care;
  /** Caps in dollars; 0 leaves that cap off. */
  daily: number;
  monthly: number;
  style: "concise" | "balanced" | "detailed";
  language: string;
};

export const PROFILE_KEY = "profile";
/** Settings key set once the interview is finished ("done") or skipped ("skipped"). */
export const MARK_KEY = "onboarding";
export const ROLES = ["Developer", "Data", "Ops", "Researcher", "Writer", "Founder"];
export const WORK = ["Web app", "Backend", "Infra", "Data pipelines", "Docs"];
export const CARE: { id: Care; label: string; hint: string }[] = [
  { id: "careful", label: "Careful", hint: "Pushes and deletes wait for you. kalypso can look at its own setup, not change it." },
  { id: "balanced", label: "Balanced", hint: "Pushes wait for you, deletes only warn." },
  { id: "handsoff", label: "Hands-off", hint: "Only the dangerous things are blocked; the rest just warns." },
];

export const emptyProfile = (): Profile => ({
  role: "", work: [], providers: [], localOnly: false, code: "", repos: [], care: "balanced", daily: 0, monthly: 0, style: "balanced", language: "",
});

/** Daily and monthly caps that suit the providers: frontier APIs cost more than cheap or local ones. */
export function suggestCaps(providers: string[], localOnly: boolean): { daily: number; monthly: number } {
  if (providers.some((p) => ["anthropic", "openai", "xai", "openrouter"].includes(p))) return { daily: 10, monthly: 100 };
  if (providers.some((p) => !["ollama", "lmstudio", "vllm"].includes(p))) return { daily: 3, monthly: 30 };
  return localOnly || providers.length ? { daily: 1, monthly: 10 } : { daily: 5, monthly: 50 };
}

/** A strong model for planning and a cheap one for routine work, on the best provider connected. */
export type Models = { runtime: string; strong: string; cheap: string } | { runtime: string; provider: string };
export function pickModels(providers: string[]): Models | null {
  if (providers.includes("anthropic")) return { runtime: "claude-sdk", strong: "claude-opus-5-5", cheap: "claude-haiku-5-5" };
  if (providers.includes("openai")) return { runtime: "openai-compat", strong: "openai/gpt-5", cheap: "openai/gpt-5-mini" };
  // Any other provider: its first listed model, looked up when the setup is applied.
  return providers[0] ? { runtime: "openai-compat", provider: providers[0] } : null;
}

/** `skills`: words that point to an installed skill suited to the agent (matched at a word start). */
export type CrewMember = { name: string; role: string; strong: boolean; repo: boolean; skills: string[] };
/** A first crew suited to the work: at least one agent, at most three. */
export function crewFor(p: Profile): CrewMember[] {
  const w = new Set(p.work);
  const crew: CrewMember[] = [];
  if (w.has("Web app") || w.has("Backend") || (p.role === "Developer" && !w.size)) {
    crew.push({ name: "coder", role: "Writes and changes code in your repositories.", strong: true, repo: true, skills: ["coding", "refactor", "test", "debug", "frontend", "backend"] });
    crew.push({ name: "reviewer", role: "Reviews changes and pull requests, and says what to fix.", strong: false, repo: true, skills: ["review", "pull request", "lint", "security", "audit"] });
  }
  if (w.has("Infra") || p.role === "Ops") crew.push({ name: "ops", role: "Looks after infrastructure: configs, deploys and incidents.", strong: true, repo: true, skills: ["deploy", "infra", "docker", "kubernetes", "terraform", "incident", "monitor"] });
  if (w.has("Data pipelines") || p.role === "Data") crew.push({ name: "analyst", role: "Works with data: queries, pipelines and reports.", strong: true, repo: false, skills: ["data", "sql", "query", "csv", "pipeline", "notebook"] });
  if (w.has("Docs") || p.role === "Writer") crew.push({ name: "writer", role: "Writes and keeps docs up to date.", strong: false, repo: true, skills: ["docs", "documentation", "writing", "readme", "changelog"] });
  if (p.role === "Researcher" && !crew.length) crew.push({ name: "researcher", role: "Finds and sums up sources.", strong: false, repo: false, skills: ["research", "search", "summar", "paper"] });
  if (!crew.length) crew.push({ name: "helper", role: "A general helper for whatever you hand it.", strong: false, repo: true, skills: [] });
  return crew.slice(0, 3);
}

/** Installed Toolkit skills that suit an agent, at most three. Only skills given to chosen agents:
 *  ones for every agent already reach it, and ones for kalypso only stay that way. */
export function skillsFor(c: CrewMember, installed: Skill[]): Skill[] {
  const words = c.skills.map((w) => new RegExp(`\\b${w}`, "i"));
  return installed.filter((s) => s.enabled && s.scope === "chosen" && words.some((w) => w.test(`${s.name} ${s.description}`))).slice(0, 3);
}

/** First launch opens the interview unless it was finished or skipped, or the older setup was done. */
export const opensInterview = (mark: unknown, setup: unknown) => !mark && !(setup as { done?: boolean } | null)?.done;

/** Close the interview as finished or skipped. Skipping creates nothing: the app starts empty and
 *  still works, and the interview doesn't open again on the next launch. */
export const markInterview = (api: { settingsSet: (key: string, value: unknown) => Promise<unknown> }, mark: "done" | "skipped") =>
  api.settingsSet(MARK_KEY, mark);

type Enf = "block" | "approve" | "warn";
/** The starting rule set for a level of care. Checkable rules only: no plain-language ones that need the judge. */
export function rulesFor(care: Care): NewPolicy[] {
  const at = (careful: Enf | null, balanced: Enf | null, handsoff: Enf | null) => ({ careful, balanced, handsoff })[care];
  const rules: (Omit<NewPolicy, "enforcement"> & { enforcement: Enf | null })[] = [
    {
      name: "Never drop databases", rule: "Never run DROP, TRUNCATE or delete-all statements against any database.", category: "deploy", enforcement: "block",
      spec: { kind: "command", patterns: ["(?i)\\b(drop\\s+(table|database|schema)|truncate\\s+table)\\b", "(?i)\\bdelete\\s+from\\s+\\w+\\s*(;|$)"] },
    },
    { name: "Never leak secrets", rule: "Never put a secret value in a command, file or message.", category: "secrets", enforcement: "block", spec: { kind: "secrets" } },
    { name: "Ask before pushing", rule: "Ask before pushing to a git remote.", category: "git", enforcement: at("approve", "approve", "warn"), spec: { kind: "command", patterns: ["\\bgit\\s+push\\b"] } },
    { name: "Ask before deleting folders", rule: "Ask before deleting folders recursively.", category: "filesystem", enforcement: at("approve", "warn", null), spec: { kind: "command", patterns: ["\\brm\\s+-[a-zA-Z]*[rR]"] } },
  ];
  return rules.filter((r): r is NewPolicy & { enforcement: Enf } => r.enforcement !== null);
}

/** How long an Ask me call waits, in minutes, and what kalypso may do to its own setup. */
export const approvalsFor = (care: Care) =>
  ({ careful: { wait: 60, manage: "read" }, balanced: { wait: 15, manage: "full" }, handsoff: { wait: 5, manage: "full" } })[care];

/** The Playbook entry for how answers should read. */
export function playbookFor(p: Profile): string {
  const lines = [
    p.style === "concise" ? "Keep reports short: what you did, what changed, what is left. No preamble." :
      p.style === "detailed" ? "Write detailed reports: what you did and why, what changed, what you checked, and what is left." :
        "Report what you did and what is left, with detail only where it matters.",
  ];
  if (p.language.trim()) lines.push(`Answer in ${p.language.trim()}.`);
  return lines.join("\n");
}

/** A memory note about the user, so the first chat already knows them. Null when there is nothing to say. */
export function memoryFor(p: Profile): string | null {
  const parts: string[] = [];
  if (p.role) parts.push(`The user works as: ${p.role.toLowerCase()}.`);
  if (p.work.length) parts.push(`Their projects: ${p.work.join(", ").toLowerCase()}.`);
  if (p.code && p.repos.length) parts.push(`Code lives ${p.code === "local" ? "in" : `on ${p.code === "github" ? "GitHub" : "GitLab"}:`} ${p.repos.join(", ")}.`);
  if (p.language.trim()) parts.push(`They prefer answers in ${p.language.trim()}.`);
  return parts.length ? parts.join(" ") : null;
}

/** A first task to try, built from the profile. */
export function firstTask(p: Profile | null): string {
  const repo = p?.code && p.code !== "local" ? p.repos[0] : undefined;
  if (repo) return `Review the latest pull request in ${repo} and tell me what needs fixing.`;
  if (p?.work.includes("Infra")) return "Look over the infrastructure config in my workspace and list anything risky.";
  if (p?.work.includes("Docs")) return "Read the docs in my workspace and list what is out of date.";
  return "Look around your workspace, then tell me in a few lines what you found.";
}
