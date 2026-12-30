import { useEffect, useState } from "react";
import { BookOpen, GitBranch, Upload } from "lucide-react";
import { api, errorMessage, isLive, onTaskChanged } from "../backend";
import type { PhaseInfo } from "../bindings/PhaseInfo";
import type { PlaybookInfo } from "../bindings/PlaybookInfo";
import type { PlaybookRun } from "../bindings/PlaybookRun";
import { Field, Modal, Status, usd, useErrors } from "../components/ui";
import { useNamespaced, useStore, useToast } from "../store";
import "../styles/prompts.css";

/**
 * Playbooks (#135): written ways of working (phases, roles, gates) that KALYPSO runs on the
 * Board. Built-in ones to copy, the namespace's own, and a repository's once approved.
 */
export function Playbooks() {
  const { state } = useStore();
  const toast = useToast();
  const live = isLive();
  const [books, setBooks] = useState<PlaybookInfo[]>([]);
  const [repoBooks, setRepoBooks] = useState<PlaybookInfo[]>([]);
  const [runs, setRuns] = useState<PlaybookRun[]>([]);
  const [open, setOpen] = useState<PlaybookInfo | null>(null);
  const [importing, setImporting] = useState(false);
  const [repo, setRepo] = useState("");
  const [reading, setReading] = useState(false);

  const load = () => {
    api.playbookList(state.ns).then(setBooks).catch((e) => toast(errorMessage(e), "err"));
    api.playbookRuns(state.ns).then(setRuns).catch(() => setRuns([]));
  };
  useEffect(() => {
    if (!live) return;
    // Nothing from the namespace left behind shows while the new one loads.
    setBooks([]);
    setRuns([]);
    setRepoBooks([]);
    setOpen(null);
    load();
    const off = onTaskChanged((ns) => { if (ns === state.ns) api.playbookRuns(ns).then(setRuns).catch(() => {}); });
    return () => { off.then((f) => f()); };
  }, [state.ns]);

  const readRepo = async () => {
    setReading(true);
    try {
      const found = await api.playbookRepo(state.ns, repo.trim());
      setRepoBooks(found);
      if (!found.length) toast(`${repo.trim()} has no playbooks in .kalypso/playbooks`, "warn");
    } catch (e) {
      toast(errorMessage(e), "err");
    } finally {
      setReading(false);
    }
  };

  return (
    <>
      <section className="pr-group">
        <div className="pr-group-head">
          <h3>Playbooks</h3>
          <span className="faint small">How a request gets done: phases, who does each, and what must pass before moving on.</span>
          <span className="spacer" />
          <button className="btn ghost" onClick={() => setImporting(true)}><Upload size={13} /> Import from Claude Code</button>
        </div>
        <div className="pr-grid">
          {[...books, ...repoBooks].map((b) => (
            <button key={`${b.source}/${b.name}`} className="pr-card" onClick={() => setOpen(b)}>
              <span className="pr-card-top">
                <BookOpen size={14} />
                <span className="pr-name clip">{b.name}</span>
                <span className="spacer" />
                <span className="faint small">{b.source.replace("repo:", "")}</span>
              </span>
              <span className="pr-desc">{b.error || b.description}</span>
              <span className="faint small">{b.phases.map((p) => p.id).join(" > ")}{b.approved ? "" : " (not approved)"}</span>
            </button>
          ))}
        </div>
        <div className="row" style={{ marginTop: 10, gap: 8 }}>
          <GitBranch size={14} className="faint" />
          <input className="input" style={{ maxWidth: 260 }} value={repo} onChange={(e) => setRepo(e.target.value)} placeholder="owner/name" aria-label="Repository" />
          <button className="btn ghost" onClick={readRepo} disabled={reading || !repo.includes("/")}>{reading ? "Reading…" : "Read its playbooks"}</button>
        </div>
      </section>

      {runs.length > 0 && (
        <section className="pr-group">
          <div className="pr-group-head">
            <h3>Runs</h3>
            <span className="faint small">Each phase runs as tasks on the Board.</span>
          </div>
          {runs.map((r) => <RunRow key={r.id} run={r} onChange={load} />)}
        </section>
      )}

      {open && <Detail book={open} onClose={() => setOpen(null)} onChanged={() => { setOpen(null); load(); }} onApproved={(b) => setRepoBooks((all) => all.map((x) => (x.name === b.name ? b : x)))} />}
      {importing && <Import onClose={() => setImporting(false)} />}
    </>
  );
}

function RunRow({ run, onChange }: { run: PlaybookRun; onChange: () => void }) {
  const { state } = useStore();
  const toast = useToast();
  const { agents } = useNamespaced();
  const name = (id: string) => agents.find((a) => a.id === id)?.name ?? "";
  const tasks = run.phases.flatMap((p) => p.tasks);
  const byRole = new Map<string, number>();
  for (const p of run.phases) byRole.set(p.role, (byRole.get(p.role) ?? 0) + p.tasks.reduce((s, t) => s + t.cost_usd, 0));
  const stop = async () => {
    if (!confirm(`Stop this run of ${run.name}? Its unfinished tasks are cancelled.`)) return;
    try {
      await api.playbookStop(state.ns, run.id);
      onChange();
    } catch (e) {
      toast(errorMessage(e), "err");
    }
  };
  const skip = async () => {
    if (!confirm(`Skip ${run.phase} in this run of ${run.name}? Its unfinished tasks are cancelled and the run goes on to the next phase.`)) return;
    try {
      await api.playbookSkip(state.ns, run.id);
      onChange();
    } catch (e) {
      toast(errorMessage(e), "err");
    }
  };
  const live = run.status === "running" || run.status === "waiting";
  return (
    <div className="card" style={{ padding: "12px 14px", marginBottom: 8 }}>
      <div className="row" style={{ gap: 10 }}>
        <span className="pr-name">{run.name}</span>
        <span className="clip faint" style={{ flex: 1 }}>{run.request}</span>
        <span className="faint small">{usd(tasks.reduce((s, t) => s + t.cost_usd, 0))}</span>
        <Status value={run.status} />
        {live && <button className="btn ghost sm" onClick={skip}>Skip {run.phase}</button>}
        {live && <button className="btn ghost sm" onClick={stop}>Stop</button>}
      </div>
      {run.note && <p className="small" style={{ margin: "6px 0 0", color: "var(--text-2)" }}>{run.note}</p>}
      <div style={{ display: "grid", gap: 4, marginTop: 8 }}>
        {run.phases.map((p) => (
          <div key={p.id} className="row small" style={{ gap: 10, alignItems: "baseline" }}>
            <span style={{ width: 110, fontWeight: p.id === run.phase && live ? 600 : 400 }}>{p.id}</span>
            <span className="faint" style={{ width: 90 }}>{p.role}</span>
            <span style={{ flex: 1, display: "flex", flexWrap: "wrap", gap: 8 }}>
              {p.skipped
                ? <span className="faint">Skipped</span>
                : p.tasks.length === 0
                ? <span className="faint">{p.gate}</span>
                : p.tasks.map((t) => (
                  <span key={t.id} title={t.status_note || t.title}>
                    {name(t.agent_id)} <Status value={t.status} />{t.attempts > 1 ? ` ${t.attempts} attempts` : ""}
                  </span>
                ))}
            </span>
            <span className="faint">{usd(p.tasks.reduce((s, t) => s + t.cost_usd, 0))}</span>
          </div>
        ))}
      </div>
      {byRole.size > 1 && (
        <p className="faint small" style={{ margin: "8px 0 0" }}>
          By role: {[...byRole].map(([role, cost]) => `${role} ${usd(cost)}`).join(", ")}
        </p>
      )}
    </div>
  );
}

function Detail({ book, onClose, onChanged, onApproved }: { book: PlaybookInfo; onClose: () => void; onChanged: () => void; onApproved: (b: PlaybookInfo) => void }) {
  const { state } = useStore();
  const toast = useToast();
  const { errors, check, clear } = useErrors();
  const [content, setContent] = useState(book.content);
  const [request, setRequest] = useState("");
  const [repo, setRepo] = useState(book.source.startsWith("repo:") ? book.source.slice(5) : "");
  const [busy, setBusy] = useState(false);
  const [approved, setApproved] = useState(book.approved);
  const fromRepo = book.source.startsWith("repo:");
  const edited = content !== book.content;
  // The diagram and errors follow the text as it is typed.
  const [shown, setShown] = useState(book);
  useEffect(() => {
    if (!edited) return setShown(book);
    let live = true;
    const t = setTimeout(() => api.playbookCheck(state.ns, content).then((r) => live && setShown(r)).catch((e) => live && toast(errorMessage(e), "err")), 300);
    return () => { live = false; clearTimeout(t); };
  }, [content]);

  const act = async (what: () => Promise<unknown>, done: string) => {
    setBusy(true);
    try {
      await what();
      toast(done);
      return true;
    } catch (e) {
      toast(errorMessage(e), "err");
      return false;
    } finally {
      setBusy(false);
    }
  };
  const save = async () => { if (await act(() => api.playbookSave(state.ns, content), `Saved ${book.name} in ${state.ns}`)) onChanged(); };
  const remove = async () => {
    if (!confirm(`Delete ${book.name} from ${state.ns}?`)) return;
    if (await act(() => api.playbookDelete(state.ns, book.name), `Deleted ${book.name}`)) onChanged();
  };
  const approve = async () => {
    const ok = await act(async () => onApproved(await api.playbookApprove(state.ns, book.source, book.content)), "Approved this version");
    if (ok) setApproved(true);
  };
  const start = async () => {
    if (!check({ request: request.trim() ? undefined : "Say what the run is for." })) return;
    setBusy(true);
    try {
      if (!(await startRun(state.ns, book, request, repo.trim() || undefined))) return;
      toast(`Started ${book.name}. Its tasks are on the Board.`);
      onChanged();
    } catch (e) {
      toast(errorMessage(e), "err");
    } finally {
      setBusy(false);
    }
  };

  return (
    <Modal wide title={book.name} subtitle={fromRepo ? `From ${book.source.slice(5)}, version ${book.version.slice(0, 12)}` : book.source === "built-in" ? "Built in. Save a copy to change it." : `In ${state.ns}`} onClose={onClose}>
      {shown.error && <p className="small" style={{ color: "var(--err)", marginTop: 0 }}>{shown.error}</p>}
      <div className="pb-edit">
        <Field label="Playbook" hint={fromRepo ? "Read from the repository. Approving runs this exact text; any change needs a new approval." : "Front matter (roles, phases) and the rules every role is given. A role not written here comes from .kalypso/agents/ROLE.md in the repository."}>
          <textarea className="textarea pr-content" value={content} readOnly={fromRepo} onChange={(e) => setContent(e.target.value)} spellCheck={false} style={{ fontFamily: "var(--mono)", fontSize: 12.5 }} />
        </Field>
        <PhaseDiagram phases={shown.phases} />
      </div>
      {!fromRepo && (
        <div className="row" style={{ marginBottom: 14 }}>
          {book.source === "namespace" && <button className="btn ghost danger" onClick={remove} disabled={busy}>Delete</button>}
          <span className="spacer" />
          <button className="btn ghost" onClick={save} disabled={busy || (book.source === "namespace" && !edited)}>{book.source === "built-in" ? "Save a copy" : "Save"}</button>
        </div>
      )}
      {fromRepo && !approved ? (
        <div className="row">
          <span className="faint small">A repository's playbook runs only after you approve this version.</span>
          <span className="spacer" />
          <button className="btn primary" onClick={approve} disabled={busy}>Approve this version</button>
        </div>
      ) : !book.error && (
        <>
          <div className="field-row">
            <Field label="Request" error={errors.request}>
              <input className="input" value={request} onChange={(e) => { setRequest(e.target.value); clear("request"); }} placeholder="Add rate limiting to the public API" />
            </Field>
            <label className="field">Repository (optional)<input className="input" value={repo} onChange={(e) => setRepo(e.target.value)} placeholder="owner/name" /></label>
          </div>
          <div className="row">
            <span className="faint small">{edited ? "Save your changes first; a run uses the saved playbook." : "Agents it needs that don't exist yet are made for it."}</span>
            <span className="spacer" />
            <button className="btn primary" onClick={start} disabled={busy || edited}>Run</button>
          </div>
        </>
      )}
    </Modal>
  );
}

/** The phases top to bottom: who does each, and what must pass to leave it. */
function PhaseDiagram({ phases }: { phases: PhaseInfo[] }) {
  return (
    <ol className="pb-diagram" aria-label="Phases">
      {phases.map((p) => (
        <li key={p.id} className="pb-node">
          <span className="pr-name">{p.id}</span>
          <span className="faint small">{p.role}{p.foreach ? ", one task per planned item" : ""}</span>
          {p.gate && <span className="small pb-gate">{p.gate}{p.max_attempts > 1 ? `, up to ${p.max_attempts} attempts` : ""}</span>}
          {p.on_fail && <span className="faint small">Back to {p.on_fail} on no</span>}
        </li>
      ))}
    </ol>
  );
}

/**
 * Start a run once the user said yes to the repository's agent files it would make agents from.
 * False when they said no.
 */
async function startRun(ns: string, book: PlaybookInfo, request: string, repo?: string) {
  const files = await api.playbookAgentFiles(ns, book.source, book.name, repo);
  if (!files.approved && !confirm(`This run makes agents from the repository's .kalypso/agents files: ${files.agents.join(", ")}. Each file's text becomes that agent's prompt. Run it?`)) return false;
  await api.playbookStart(ns, book.source, book.name, request, repo, files.approved ? undefined : files.version);
  return true;
}

/** Where each kind of Claude Code file lives, and what it becomes here. */
const KINDS = [
  { id: "agent", label: "Agent", file: ".claude/agents/NAME.md", becomes: "An agent in its own sandbox, with the file's prompt as its persona." },
  { id: "skill", label: "Skill", file: ".claude/skills/NAME/SKILL.md", becomes: "A skill every agent has." },
  { id: "command", label: "Command", file: ".claude/commands/NAME.md", becomes: "A skill every agent has, named after the command." },
  { id: "agents-md", label: "AGENTS.md", file: "AGENTS.md", becomes: "An instruction for every agent in the namespace now." },
];

function Import({ onClose }: { onClose: () => void }) {
  const { state } = useStore();
  const toast = useToast();
  const { errors, check, clear } = useErrors();
  const [kind, setKind] = useState(KINDS[0]);
  const [content, setContent] = useState("");
  const [name, setName] = useState("");
  const [model, setModel] = useState("claude-sonnet-5-5");
  const [busy, setBusy] = useState(false);
  const save = async () => {
    if (!check({
      content: content.trim() ? undefined : "Paste the file.",
      model: kind.id !== "agent" || model.trim() ? undefined : "Pick a model.",
      name: kind.id !== "command" || name.trim() ? undefined : "Give the command's name.",
    })) return;
    setBusy(true);
    try {
      if (kind.id === "agent") {
        const a = await api.playbookImportRole(state.ns, content, model);
        toast(`Made ${a.name}, with the file's prompt as its persona`);
      } else {
        toast(`Made ${await api.playbookImport(state.ns, kind.id, name, content)}`);
      }
      onClose();
    } catch (e) {
      toast(errorMessage(e), "err");
    } finally {
      setBusy(false);
    }
  };
  return (
    <Modal wide title="Import from Claude Code" subtitle={kind.becomes} onClose={onClose}>
      <Field label="Kind of file">
        <select className="select" value={kind.id} onChange={(e) => setKind(KINDS.find((k) => k.id === e.target.value) ?? KINDS[0])}>
          {KINDS.map((k) => <option key={k.id} value={k.id}>{k.label} ({k.file})</option>)}
        </select>
      </Field>
      {kind.id === "command" && (
        <Field label="Command name" error={errors.name} hint="Its file name without .md: review-pr for /review-pr.">
          <input className="input" value={name} onChange={(e) => { setName(e.target.value); clear("name"); }} placeholder="review-pr" />
        </Field>
      )}
      <Field label={kind.file} error={errors.content}>
        <textarea className="textarea pr-content" value={content} onChange={(e) => { setContent(e.target.value); clear("content"); }} spellCheck={false}
          placeholder={kind.id === "agent" ? "---\nname: code-reviewer\ndescription: Reviews code for bugs\n---\nYou review code carefully…" : "Paste the file"} style={{ fontFamily: "var(--mono)", fontSize: 12.5 }} />
      </Field>
      {kind.id === "agent" && (
        <Field label="Model" error={errors.model} hint="Any model: a Claude model id, or provider/model for another provider.">
          <input className="input" value={model} onChange={(e) => { setModel(e.target.value); clear("model"); }} />
        </Field>
      )}
      <div className="row" style={{ marginTop: 14 }}>
        <span className="spacer" />
        <button className="btn ghost" onClick={onClose}>Cancel</button>
        <button className="btn primary" onClick={save} disabled={busy}>{busy ? "Importing…" : "Import"}</button>
      </div>
    </Modal>
  );
}

/** Open the run form from anywhere: the command palette, or a task on the Board. */
export const openStartPlaybook = (request = "") => window.dispatchEvent(new CustomEvent("kalypso:playbook", { detail: request }));

/** Run a built-in or namespace playbook on a request. Mounted once, opened by openStartPlaybook. */
export function StartPlaybook() {
  const { state } = useStore();
  const toast = useToast();
  const { errors, check, clear } = useErrors();
  const [request, setRequest] = useState<string | null>(null);
  const [books, setBooks] = useState<PlaybookInfo[]>([]);
  const [pick, setPick] = useState("");
  const [repo, setRepo] = useState("");
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    const on = (e: Event) => {
      setRequest((e as CustomEvent<string>).detail ?? "");
      api.playbookList(state.ns).then((all) => {
        const ok = all.filter((b) => !b.error);
        setBooks(ok);
        setPick((p) => (ok.some((b) => b.name === p) ? p : ok[0]?.name ?? ""));
      }).catch((err) => toast(errorMessage(err), "err"));
    };
    window.addEventListener("kalypso:playbook", on);
    return () => window.removeEventListener("kalypso:playbook", on);
  }, [state.ns]);
  if (request === null || !isLive()) return null;
  // A namespace playbook wins over the built-in one of the same name, as when kalypso runs it.
  const book = books.filter((b) => b.name === pick).pop();
  const close = () => setRequest(null);
  const start = async () => {
    if (!book || !check({ request: request.trim() ? undefined : "Say what the run is for." })) return;
    setBusy(true);
    try {
      if (!(await startRun(state.ns, book, request, repo.trim() || undefined))) return;
      toast(`Started ${book.name}. Its tasks are on the Board.`);
      close();
    } catch (e) {
      toast(errorMessage(e), "err");
    } finally {
      setBusy(false);
    }
  };
  return (
    <Modal title="Run a playbook" subtitle={book?.description} onClose={close}>
      <Field label="Playbook">
        <select className="select" value={pick} onChange={(e) => setPick(e.target.value)}>
          {[...new Set(books.map((b) => b.name))].map((n) => <option key={n} value={n}>{n}</option>)}
        </select>
      </Field>
      {book && <PhaseDiagram phases={book.phases} />}
      <Field label="Request" error={errors.request}>
        <textarea className="textarea" rows={3} value={request} onChange={(e) => { setRequest(e.target.value); clear("request"); }} placeholder="Add rate limiting to the public API" />
      </Field>
      <label className="field">Repository (optional)<input className="input" value={repo} onChange={(e) => setRepo(e.target.value)} placeholder="owner/name" /></label>
      <div className="row">
        <span className="faint small">Agents it needs that don't exist yet are made for it.</span>
        <span className="spacer" />
        <button className="btn ghost" onClick={close}>Cancel</button>
        <button className="btn primary" onClick={start} disabled={busy || !book}>{busy ? "Starting…" : "Run"}</button>
      </div>
    </Modal>
  );
}
