import { useEffect, useRef, useState, type ReactNode } from "react";
import { Check, ChevronLeft, ChevronRight, Loader2, X } from "lucide-react";
import { api, errorMessage, isLive, syncNamespace } from "../backend";
import { useNamespaced, useStore } from "../store";
import { Modal } from "../components/ui";
import { ConnectProvider, providerModels, useProviders } from "../components/Providers";
import { askTour, replayWelcome } from "../components/VoiceWelcome";
import type { Skill } from "../bindings/Skill";
import { RUNNER_IMAGE } from "./Agents";
import { askDraft } from "./Chat";
import { openSetup } from "./Setup";
import {
  CARE, MARK_KEY, PROFILE_KEY, ROLES, WORK, approvalsFor, crewFor, emptyProfile, firstTask, markInterview, memoryFor, opensInterview, pickModels, playbookFor,
  rulesFor, skillsFor, suggestCaps, type Profile,
} from "../onboarding";

// The setup interview (#158): a few questions, one per screen, each skippable. The answers are a
// profile in the local store; from it kalypso proposes a starting setup, shown before anything is
// created, and applies only what the user keeps. Then it offers the tour. First launch opens it;
// Settings and the command palette open it again with the saved answers.

const PLAYBOOK_NAME = "How I like answers";
type StepId = "you" | "models" | "code" | "care" | "budget" | "answers" | "review" | "done";
const STEPS: { id: StepId; title: string }[] = [
  { id: "you", title: "About you" },
  { id: "models", title: "Models" },
  { id: "code", title: "Code" },
  { id: "care", title: "How careful" },
  { id: "budget", title: "Budget" },
  { id: "answers", title: "Answers" },
  { id: "review", title: "Your setup" },
];

/** Open the interview from anywhere (Settings, command palette). */
export const openOnboarding = () => window.dispatchEvent(new Event("kalypso:onboarding"));

export function Onboarding() {
  const { state } = useStore();
  const [profile, setProfile] = useState<Profile | null>(null);
  useEffect(() => {
    if (!isLive() || !state.session) return;
    // First launch: open unless it was finished or skipped, or the older setup was already done.
    Promise.all([api.settingsGet(MARK_KEY), api.settingsGet("setup")])
      .then(([mark, setup]) => (opensInterview(mark, setup) ? setProfile(emptyProfile()) : askTour()))
      .catch(() => {});
  }, [state.session]);
  useEffect(() => {
    const on = () => api.settingsGet(PROFILE_KEY).then((p) => setProfile({ ...emptyProfile(), ...((p ?? {}) as Partial<Profile>) })).catch(() => setProfile(emptyProfile()));
    window.addEventListener("kalypso:onboarding", on);
    return () => window.removeEventListener("kalypso:onboarding", on);
  }, []);
  if (!profile || !isLive()) return null;
  // Then the tour, unless the user went straight to a first task (it is offered next launch).
  const close = (mark: "done" | "skipped", tour = true) => {
    markInterview(api, mark).catch(() => {});
    setProfile(null);
    if (tour) askTour();
  };
  return <Interview start={profile} onClose={close} />;
}

function Interview({ start, onClose }: { start: Profile; onClose: (mark: "done" | "skipped", tour?: boolean) => void }) {
  const { state } = useStore();
  const [p, setP] = useState(start);
  const set = (patch: Partial<Profile>) => setP((x) => ({ ...x, ...patch }));
  const [step, setStep] = useState<StepId>("you");
  const { providers, connected, reload } = useProviders();
  const at = STEPS.findIndex((s) => s.id === step);
  // Suggest caps once, and only for a fresh profile: 0 is an answer ("leave the cap off") and must stick.
  const suggested = useRef(JSON.stringify(start) !== JSON.stringify(emptyProfile()));
  const go = (id: StepId) => {
    if (id === "budget" && !suggested.current && !p.daily && !p.monthly) set(suggestCaps(connected.map((c) => c.id), p.localOnly));
    if (id === "budget") suggested.current = true;
    setStep(id);
  };
  const next = () => go(STEPS[at + 1]?.id ?? "done");
  // The profile keeps the providers that are connected, never their keys.
  const profile = { ...p, providers: connected.map((c) => c.id) };
  const save = () => api.settingsSet(PROFILE_KEY, profile).catch(() => {});

  return (
    <Modal wide title="Set up KALYPSO" subtitle={`A few questions, then a starting setup for ${state.ns}. Your answers stay on this machine.`} onClose={() => onClose(step === "done" ? "done" : "skipped")}>
      <div className="setup">
        <ol className="setup-steps" aria-label="Steps">
          {STEPS.map((s, i) => (
            <li key={s.id}>
              <button className={`setup-step${step === s.id ? " on" : ""}${i < at || step === "done" ? " done" : ""}`} onClick={() => step !== "done" && go(s.id)} aria-current={step === s.id ? "step" : undefined}>
                <span className="gs-mark" aria-hidden>{i < at || step === "done" ? <Check size={13} /> : i + 1}</span>
                {s.title}
              </button>
            </li>
          ))}
        </ol>
        <div className="setup-body">
          {step === "you" && (
            <Panel title="Who are you, and what do you work on?" lead="This picks your first crew.">
              <Chips label="Role" options={ROLES} value={p.role ? [p.role] : []} onChange={(v) => set({ role: v[v.length - 1] ?? "" })} />
              <Chips label="Projects" options={WORK} value={p.work} onChange={(work) => set({ work })} />
            </Panel>
          )}
          {step === "models" && (
            <Panel title="Which models can you use?" lead="Keys go straight to the Vault with the gateway scope. Agents never see them, and the profile only keeps which providers are connected.">
              {connected.length > 0 && <p className="setup-status ok" role="status"><Check size={14} /> Connected: {connected.map((c) => c.name).join(", ")}</p>}
              {providers ? <ConnectProvider providers={providers} compact onConnected={() => reload()} /> : <p className="faint"><Loader2 size={14} className="spin" /> Loading providers…</p>}
              <label className="row" style={{ gap: 8 }}>
                <input type="checkbox" checked={p.localOnly} onChange={(e) => set({ localOnly: e.target.checked })} /> Local models only (Ollama, LM Studio)
              </label>
            </Panel>
          )}
          {step === "code" && (
            <Panel title="Where does your code live?" lead="Agents only touch the repositories you list here.">
              <div className="segmented" role="group" aria-label="Where code lives">
                {(["github", "gitlab", "local"] as const).map((c) => (
                  <button key={c} className={p.code === c ? "active" : ""} aria-pressed={p.code === c} onClick={() => set({ code: p.code === c ? "" : c })}>{c === "github" ? "GitHub" : c === "gitlab" ? "GitLab" : "A local folder"}</button>
                ))}
              </div>
              {p.code && (
                <label className="field">
                  {p.code === "local" ? "Folder" : "Repositories, comma separated"}
                  <input className="input mono" value={p.repos.join(", ")} placeholder={p.code === "local" ? "~/code/app" : "acme/web, acme/api"}
                    onChange={(e) => set({ repos: e.target.value.split(",").map((r) => r.trim()).filter(Boolean) })} />
                </label>
              )}
            </Panel>
          )}
          {step === "care" && (
            <Panel title="How careful should agents be?" lead="This sets your first rules and how long a held call waits for you.">
              <div className="segmented" role="group" aria-label="How careful">
                {CARE.map((c) => <button key={c.id} className={p.care === c.id ? "active" : ""} aria-pressed={p.care === c.id} onClick={() => set({ care: c.id })}>{c.label}</button>)}
              </div>
              <p className="faint small">{CARE.find((c) => c.id === p.care)?.hint}</p>
            </Panel>
          )}
          {step === "budget" && (
            <Panel title="How much may agents spend?" lead="Requests pause at a cap until the next day or month. The numbers are a suggestion for the providers you picked; 0 leaves a cap off.">
              <div className="field-row">
                <label className="field">Per day ($)<input className="input" type="number" min={0} value={p.daily} onChange={(e) => set({ daily: Math.max(0, +e.target.value || 0) })} /></label>
                <label className="field">Per month ($)<input className="input" type="number" min={0} value={p.monthly} onChange={(e) => set({ monthly: Math.max(0, +e.target.value || 0) })} /></label>
              </div>
            </Panel>
          )}
          {step === "answers" && (
            <Panel title="How do you like answers?">
              <div className="segmented" role="group" aria-label="Report style">
                {(["concise", "balanced", "detailed"] as const).map((s) => <button key={s} className={p.style === s ? "active" : ""} aria-pressed={p.style === s} onClick={() => set({ style: s })}>{s === "concise" ? "Short" : s === "balanced" ? "Balanced" : "Detailed"}</button>)}
              </div>
              <label className="field">Language<input className="input" value={p.language} placeholder="English" onChange={(e) => set({ language: e.target.value })} /></label>
            </Panel>
          )}
          {step === "review" && <Review profile={profile} onApplied={() => { save(); setStep("done"); }} onEmpty={() => { save(); onClose("skipped"); }} />}
          {step === "done" && <Done profile={profile} onClose={(tour) => onClose("done", tour)} />}
        </div>
      </div>
      {step !== "done" && step !== "review" && (
        <div className="setup-foot">
          {at > 0 && <button className="btn ghost sm" onClick={() => go(STEPS[at - 1].id)}><ChevronLeft size={13} /> Back</button>}
          <button className="btn ghost sm" onClick={next}>Skip question</button>
          <button className="btn primary sm" onClick={next}>Next <ChevronRight size={13} /></button>
          <span className="spacer" />
          <button className="btn ghost sm" onClick={() => onClose("skipped")}>Skip setup</button>
        </div>
      )}
    </Modal>
  );
}

function Panel({ title, lead, children }: { title: string; lead?: ReactNode; children?: ReactNode }) {
  return (
    <section className="setup-panel">
      <h3>{title}</h3>
      {lead && <p className="setup-lead">{lead}</p>}
      {children}
    </section>
  );
}

function Chips({ label, options, value, onChange }: { label: string; options: string[]; value: string[]; onChange: (v: string[]) => void }) {
  return (
    <div className="field" role="group" aria-label={label}>
      {label}
      <div className="chips">
        {options.map((o) => {
          const on = value.includes(o);
          return <button key={o} className={`chip${on ? " on" : ""}`} aria-pressed={on} onClick={() => onChange(on ? value.filter((v) => v !== o) : [...value, o])}>{o}</button>;
        })}
      </div>
    </div>
  );
}

type Item = { id: string; label: string; detail: string };
type Outcome = { label: string; error?: string };

/** What the profile leads to, item by item, each one ticked until the user unticks it. */
function planItems(p: Profile, installed: Skill[]): Item[] {
  const models = pickModels(p.providers);
  const modelText = (strong: boolean) => !models ? "no model yet: connect a provider first" : "provider" in models ? `${models.provider}'s first model` : strong ? models.strong : models.cheap;
  const care = CARE.find((c) => c.id === p.care)!;
  const ap = approvalsFor(p.care);
  const memory = memoryFor(p);
  return [
    ...crewFor(p).map((c) => {
      const skills = skillsFor(c, installed).map((s) => s.name);
      const withSkills = skills.length ? ` Skills: ${skills.join(", ")}.` : "";
      return { id: `agent:${c.name}`, label: `Agent: ${c.name}`, detail: `${c.role} On ${modelText(c.strong)}, in a sandbox with the agent runner.${withSkills}` };
    }),
    { id: "rules", label: `Rules: ${care.label}`, detail: rulesFor(p.care).map((r) => `${r.name} (${r.enforcement === "approve" ? "ask me" : r.enforcement})`).join(", ") },
    { id: "approvals", label: "Approvals", detail: `Held calls wait ${ap.wait} minutes. kalypso may ${ap.manage === "read" ? "look at its own setup, not change it" : "change its own setup"}.` },
    ...(p.daily || p.monthly ? [{ id: "caps", label: "Spending caps", detail: [p.daily ? `$${p.daily} a day` : "", p.monthly ? `$${p.monthly} a month` : ""].filter(Boolean).join(", ") }] : []),
    { id: "playbook", label: `Playbook: ${PLAYBOOK_NAME}`, detail: playbookFor(p).replace("\n", " ") },
    ...(memory ? [{ id: "memory", label: "A memory note about you", detail: memory }] : []),
  ];
}

const micros = (usd: number) => Math.round(usd * 1e6);

function Review({ profile, onApplied, onEmpty }: { profile: Profile; onApplied: () => void; onEmpty: () => void }) {
  const { state, dispatch } = useStore();
  const { sandboxes, agents } = useNamespaced();
  const ns = state.ns;
  // Skills already in Toolkit: each agent gets the ones that suit it.
  const [installed, setInstalled] = useState<Skill[]>([]);
  useEffect(() => { api.skillList(ns).then(setInstalled).catch(() => {}); }, [ns]);
  const items = planItems(profile, installed);
  const [off, setOff] = useState<Set<string>>(new Set());
  const [busy, setBusy] = useState(false);
  const [results, setResults] = useState<Outcome[] | null>(null);
  const [engineOk, setEngineOk] = useState(true);
  useEffect(() => { api.setupEngine().then((e) => setEngineOk(e.connected !== "none")).catch(() => setEngineOk(false)); }, []);
  // Only parts the review shows can apply: no caps or memory note when the profile has none.
  const on = (id: string) => items.some((i) => i.id === id) && !off.has(id);
  const wantsCrew = items.some((i) => i.id.startsWith("agent:") && on(i.id));

  const apply = async () => {
    setBusy(true);
    const out: Outcome[] = [];
    const step = async (label: string, run: () => Promise<unknown>) => {
      try { await run(); out.push({ label }); } catch (e) { out.push({ label, error: errorMessage(e) }); }
    };
    const crewIds: string[] = [];
    const assigns: [string, string][] = [];
    const crew = crewFor(profile).filter((c) => on(`agent:${c.name}`));
    if (crew.length) {
      await step(`Crew: ${crew.map((c) => c.name).join(", ")}`, async () => {
        const models = pickModels(profile.providers);
        if (!models) throw new Error("Connect a model provider first, then run this again from Settings.");
        let strong: string, cheap: string;
        if ("provider" in models) {
          const first = (await providerModels(ns, models.provider))[0];
          if (!first) throw new Error(`${models.provider} lists no models an agent can use.`);
          strong = cheap = `${models.provider}/${first}`;
        } else ({ strong, cheap } = models);
        let boxId = sandboxes.find((s) => /agent-runner/.test(s.image))?.id;
        if (!boxId) {
          let name = "workspace";
          for (let i = 2; sandboxes.some((s) => s.name === name); i++) name = `workspace-${i}`;
          boxId = (await api.sandboxCreate(ns, { name, image: RUNNER_IMAGE, cpu: 2, mem_mb: 2048, network: "namespace" })).id;
        }
        // A repository only when it is on GitHub and an account may reach it from this namespace.
        const repo = profile.code === "github" ? profile.repos[0] : undefined;
        const account = repo ? (await api.ghAccounts().catch(() => [])).find((a) => a.namespaces.includes(ns)) : undefined;
        for (const c of crew) {
          const id = agents.find((a) => a.name === c.name)?.id ?? (await api.agentCreate(ns, {
            name: c.name, role: c.role, runtime: models.runtime, model: c.strong ? strong : cheap, sandbox_id: boxId,
            restart: "on-failure", max_restarts: 3, max_turns: 40, ...(c.repo && account ? { repo, repo_account: account.id } : {}),
          })).id;
          crewIds.push(id);
          for (const s of skillsFor(c, installed)) if (!s.agents.includes(id)) assigns.push([s.id, id]);
        }
      });
    }
    // Skills are an extra: their own line, so one failing never cuts the crew short.
    if (assigns.length) await step("Skills", async () => {
      for (const [skill, agent] of assigns) await api.skillAssign(ns, skill, agent, true);
    });
    if (on("rules")) await step("Rules", async () => {
      const have = new Set((await api.policyList(ns)).map((r) => r.name));
      for (const r of rulesFor(profile.care)) if (!have.has(r.name)) await api.policyCreate(ns, r);
    });
    if (on("approvals")) await step("Approvals", async () => {
      const ap = approvalsFor(profile.care);
      dispatch({ type: "prefs", patch: { approvalTimeoutMin: ap.wait } });
      const chat = await api.chatSettingsGet(ns);
      await api.chatSettingsSet(ns, { ...chat, manage: ap.manage, style: profile.style });
    });
    if (on("caps")) await step("Spending caps", async () => {
      if (profile.monthly) await api.budgetSet(ns, micros(profile.monthly), 0.8);
      const daily = { target: "namespace", period: "day", cap: micros(profile.daily), action: "pause" };
      // Applying again must not stack a second copy of the same cap.
      const same = (await api.budgetOverview(ns)).rules.some(({ rule: r }) => r.target === daily.target && r.period === daily.period && r.cap === daily.cap && r.action === daily.action);
      if (profile.daily && !same) await api.budgetRuleCreate(ns, daily);
    });
    if (on("playbook")) await step("Playbook", async () => {
      const have = (await api.promptList(ns)).find((x) => x.name === PLAYBOOK_NAME);
      await api.promptSave(ns, { id: have?.id, name: PLAYBOOK_NAME, kind: "instruction", description: "From your setup answers.", content: playbookFor(profile), agents: [...new Set([...(have?.agents ?? []), ...crewIds])] });
    });
    const memory = memoryFor(profile);
    if (on("memory") && memory) await step("Memory note", () => api.memoryAdd(ns, memory, "About the user"));
    await syncNamespace(ns, dispatch).catch(() => {});
    setResults(out);
    setBusy(false);
    if (out.every((o) => !o.error)) onApplied();
  };

  if (results) {
    return (
      <Panel title="Some parts didn't apply." lead="The rest is in place. Fix what the details point at and apply again; parts already made are kept.">
        <ul className="setup-howto">
          {results.map((r) => <li key={r.label}>{r.error ? <X size={13} /> : <Check size={13} />} {r.label}{r.error && <span className="faint small">: {r.error}</span>}</li>)}
        </ul>
        <div className="setup-actions">
          <button className="btn primary" onClick={() => { setResults(null); apply(); }}>Apply again</button>
          <button className="btn ghost" onClick={onApplied}>Continue</button>
        </div>
      </Panel>
    );
  }
  return (
    <Panel title="Your starting setup" lead="Nothing is made until you apply. Untick anything you don't want.">
      <ul className="setup-howto" style={{ listStyle: "none", paddingLeft: 0 }}>
        {items.map((i) => (
          <li key={i.id}>
            <label className="row" style={{ gap: 8, alignItems: "flex-start" }}>
              <input type="checkbox" checked={on(i.id)} onChange={() => setOff((s) => { const n = new Set(s); if (n.has(i.id)) n.delete(i.id); else n.add(i.id); return n; })} />
              <span><b>{i.label}</b><br /><span className="faint small">{i.detail}</span></span>
            </label>
          </li>
        ))}
      </ul>
      {wantsCrew && !engineOk && (
        <p className="faint small">No container engine is running, so the crew's sandbox can't be made yet. <button className="link-btn" onClick={openSetup}>Connect one</button>, or untick the agents.</p>
      )}
      <div className="setup-actions">
        <button className="btn primary" disabled={busy || items.every((i) => !on(i.id))} onClick={apply}>{busy && <Loader2 size={13} className="spin" />} Apply</button>
        <button className="btn ghost" disabled={busy} onClick={onEmpty}>Start empty</button>
      </div>
    </Panel>
  );
}

function Done({ profile, onClose }: { profile: Profile; onClose: (tour: boolean) => void }) {
  const { dispatch } = useStore();
  const task = firstTask(profile);
  return (
    <Panel title="You're set up." lead="Change your answers any time in Settings, Preferences, Your profile. Try this first:">
      <p className="setup-cmd"><code>{task}</code></p>
      <div className="setup-actions">
        <button className="btn primary" onClick={() => { dispatch({ type: "view", view: "chat" }); askDraft(task); onClose(false); }}>Ask kalypso <ChevronRight size={13} /></button>
        <button className="btn" onClick={() => { onClose(false); replayWelcome(); }}>Show me around first</button>
      </div>
    </Panel>
  );
}
