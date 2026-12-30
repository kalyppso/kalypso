import { useEffect, useState, type ChangeEvent } from "react";
import { Check, Plus, RefreshCw } from "lucide-react";
import { api, errorMessage } from "../backend";
import type { Skill } from "../bindings/Skill";
import type { SkillLookup as FoundIn } from "../bindings/SkillLookup";
import type { SkillUpdate } from "../bindings/SkillUpdate";
import { diffLines, lookupSkills, parseRepo, parseSource, skillSlug, OFFICIAL, type FoundSkill, type SkillLookup } from "../github";
import { useStore, useToast } from "../store";
import { Field, Modal, ModalActions, Skeleton, useErrors } from "./ui";

/** Install skills found on GitHub, each with every file in its folder, pinned to the commit they were read at. */
export async function installSkills(ns: string, found: SkillLookup, chosen: FoundSkill[]) {
  await api.skillInstall(ns, `https://github.com/${found.owner}/${found.repo}`, found.sha, chosen.map((s) => s.path));
}

const sameText = (a: string, b: string) => a.replace(/\r\n/g, "\n") === b.replace(/\r\n/g, "\n");

/** Whether a skill came from a folder or repository, so it can be checked for updates. */
export const checkable = (source: string) => /@[0-9a-f]{40}$/.test(source) || /^(\/|[A-Za-z]:[\\/])/.test(source);

/** KALYPSO's own skills (#159), read from kalyppso/skills when this is opened and never before. */
export function OfficialSkills({ installed, onChanged, onCheck }: { installed: Skill[]; onChanged: () => void; onCheck: (s: Skill) => void }) {
  const { state } = useStore();
  const toast = useToast();
  const [found, setFound] = useState<SkillLookup | null>(null);
  const [failed, setFailed] = useState("");
  const [adding, setAdding] = useState("");
  const load = () => {
    setFailed("");
    setFound(null);
    lookupSkills(OFFICIAL).then(setFound).catch((e) => setFailed(e instanceof TypeError ? "GitHub can't be reached." : errorMessage(e)));
  };
  useEffect(load, []);
  const add = (s: FoundSkill) => {
    setAdding(s.path);
    installSkills(state.ns, found!, [s])
      .then(() => { toast(`${s.name} added. Give it to agents with Edit, or from their page.`); onChanged(); })
      .catch((e) => toast(errorMessage(e), "err"))
      .finally(() => setAdding(""));
  };

  if (failed) {
    return (
      <div className="no-engine" role="status">
        <div><div>The official skills can't be shown right now.</div><div className="faint small">{failed} The skills you have keep working.</div></div>
        <button className="btn sm" onClick={load}><RefreshCw size={12} /> Try again</button>
      </div>
    );
  }
  if (!found) return <Skeleton rows={3} />;
  return (
    <div className="skill-grid">
      {found.skills.map((s) => {
        const mine = installed.find((k) => { const from = parseSource(k.source); return from?.owner === OFFICIAL.owner && from.repo === OFFICIAL.repo && from.path === s.path; });
        const taken = !mine && installed.some((k) => k.name === skillSlug(s.name));
        return (
          <div key={s.path} className="card">
            <h2 className="clip">{s.name}</h2>
            <p className="dim clamp-3" style={{ margin: "8px 0" }} title={s.description}>{s.description}</p>
            <div className="row small" style={{ gap: 6 }}>
              <span className="faint mono">{found.sha.slice(0, 7)}</span>
              <span className="spacer" />
              {!mine && <button className="btn sm" disabled={taken || !!adding} title={taken ? `You already have a skill called ${s.name}` : undefined} onClick={() => add(s)}><Plus size={12} /> {adding === s.path ? "Adding…" : "Add"}</button>}
              {mine && sameText(mine.content, s.content) && <span className="faint"><Check size={12} /> Added</span>}
              {mine && !sameText(mine.content, s.content) && <button className="btn sm" onClick={() => onCheck(mine)}>Update available</button>}
            </div>
          </div>
        );
      })}
    </div>
  );
}

/** What each update changes. Nothing changes until it is accepted. */
export function ReviewUpdates({ updates, onClose, onSaved }: { updates: SkillUpdate[]; onClose: () => void; onSaved: () => void }) {
  const { state } = useStore();
  const toast = useToast();
  const [saving, setSaving] = useState("");
  const [done, setDone] = useState<string[]>([]);
  const ready = updates.filter((u) => !u.problem && !done.includes(u.id));
  const apply = async (list: SkillUpdate[]) => {
    for (const u of list) {
      setSaving(u.id);
      try {
        await api.skillUpdate(state.ns, u.id, u.sha);
        setDone((d) => [...d, u.id]);
      } catch (e) {
        toast(`${u.name}: ${errorMessage(e)}`, "err");
        break;
      }
    }
    setSaving("");
    onSaved();
  };
  return (
    <Modal title="Skill updates" subtitle="Updating replaces any edits you made to a skill. Its name and who has it stay; agents get it when they next start." onClose={onClose} wide>
      {updates.map((u) => (
        <div key={u.id} className="list-row" style={{ alignItems: "flex-start", padding: "8px 0" }}>
          <div style={{ minWidth: 0, flex: 1 }}>
            <div className="row" style={{ gap: 8 }}>
              <strong style={{ fontWeight: 500 }}>{u.name}</strong>
              {u.sha && <span className="faint small mono">{u.sha.slice(0, 7)}</span>}
            </div>
            {u.problem ? <div className="faint small">Couldn't check: {u.problem}</div> : (
              <>
                {u.files.length > 0 && <div className="faint small clip" title={u.files.join("\n")}>{u.files.length} other file{u.files.length === 1 ? "" : "s"} changed: {u.files.join(", ")}</div>}
                {!sameText(u.content, u.next) && (
                  <details className="small"><summary className="faint">Changes to SKILL.md</summary>
                    <pre className="skill-md" aria-label={`Changes to ${u.name}'s SKILL.md`}>
                      {diffLines(u.content, u.next).map((l, i) => <div key={i} className={`diff-${l.kind}`}>{l.kind === "add" ? "+ " : l.kind === "del" ? "- " : "  "}{l.text}</div>)}
                    </pre>
                  </details>
                )}
              </>
            )}
          </div>
          {!u.problem && (done.includes(u.id)
            ? <span className="faint small"><Check size={12} /> Updated</span>
            : <button className="btn sm" disabled={!!saving} onClick={() => apply([u])}>{saving === u.id ? "Updating…" : "Update"}</button>)}
        </div>
      ))}
      <div className="row" style={{ justifyContent: "flex-end", marginTop: 4 }}>
        <button className="btn ghost" onClick={onClose}>Close</button>
        {ready.length > 1 && <button className="btn primary" disabled={!!saving} onClick={() => apply(ready)}>{saving ? "Updating…" : `Update all ${ready.length}`}</button>}
      </div>
    </Modal>
  );
}

/** Install skills from a folder on this computer or any git repository, each with every file in
 *  its folder, after reading its README. A repository is pinned to the commit it was read at. */
export function InstallSkill({ existing, onClose, onInstalled }: { existing: string[]; onClose: () => void; onInstalled: () => void }) {
  const { state } = useStore();
  const toast = useToast();
  const [source, setSource] = useState("");
  const [ref, setRef] = useState("");
  const [busy, setBusy] = useState(false);
  const [found, setFound] = useState<FoundIn | null>(null);
  const [picked, setPicked] = useState<string[]>([]);
  const { errors, check, clear } = useErrors();

  const look = () => {
    if (!check({ source: source.trim() ? undefined : "Give a folder's full path or a git URL." })) return;
    // A github.com link to a folder: the repository, its version, and that folder picked.
    const gh = /^(https?:\/\/)?(www\.)?github\.com\//i.test(source.trim()) ? parseRepo(source, ref) : null;
    setBusy(true);
    setFound(null);
    api.skillLookup(gh ? `https://github.com/${gh.owner}/${gh.repo}` : source.trim(), gh?.ref ?? ref.trim())
      .then((r) => {
        if (!r.skills.length) return void check({ source: r.skipped[0] ?? "No SKILL.md found there." });
        setFound(r);
        setPicked(r.skills.length === 1 ? [r.skills[0].path] : r.skills.filter((s) => gh?.path && s.path === gh.path).map((s) => s.path));
      })
      .catch((e) => check({ source: errorMessage(e) }))
      .finally(() => setBusy(false));
  };

  const install = async () => {
    if (busy) return;
    if (!found) return look();
    const chosen = found.skills.filter((s) => picked.includes(s.path));
    const clash = chosen.find((s) => existing.includes(s.name));
    if (!check({ pick: chosen.length ? (clash ? `A skill called ${clash.name} is already installed.` : undefined) : "Pick at least one skill." })) return;
    setBusy(true);
    try {
      await api.skillInstall(state.ns, found.source, found.sha, picked);
      toast(`Installed ${chosen.length === 1 ? chosen[0].name : `${chosen.length} skills`}. Give them to agents with Edit, or from an agent's page.`);
      onInstalled();
      onClose();
    } catch (e) {
      check({ pick: errorMessage(e) });
    } finally {
      setBusy(false);
    }
  };

  const toggle = (p: string) => { setPicked(picked.includes(p) ? picked.filter((x) => x !== p) : [...picked, p]); clear("pick"); };
  const edit = (set: (v: string) => void) => (e: ChangeEvent<HTMLInputElement>) => { set(e.target.value); setFound(null); clear("source"); };

  return (
    <Modal title="Install skills" subtitle="From a folder on this computer or a git repository. Every file in a skill's folder goes to agents with it, so read it first." onClose={onClose} wide>
      <div className="field-row">
        <Field label="Folder or git URL" error={errors.source} hint="A full path, a git URL, or owner/repo on GitHub.">
          <input className="input mono" autoFocus value={source} placeholder="https://gitlab.com/team/skills.git" onChange={edit(setSource)} onKeyDown={(e) => e.key === "Enter" && look()} />
        </Field>
        <Field label="Version (optional)" hint="Branch, tag or full commit. The default branch otherwise.">
          <input className="input mono" value={ref} placeholder="default branch" onChange={edit(setRef)} onKeyDown={(e) => e.key === "Enter" && look()} />
        </Field>
      </div>

      {busy && !found && <div className="faint small">Reading {source.trim()}…</div>}

      {found && (
        <div>
          <div className="row small" style={{ marginBottom: 8 }}>
            <span className="dim">{found.skills.length} skill{found.skills.length === 1 ? "" : "s"}</span>
            {found.sha && <span className="badge mono">{found.sha.slice(0, 7)}</span>}
            <span className="spacer" />
            {found.skills.length > 1 && (
              <button className="btn ghost sm" onClick={() => setPicked(picked.length === found.skills.length ? [] : found.skills.map((s) => s.path))}>
                {picked.length === found.skills.length ? "Clear" : "Select all"}
              </button>
            )}
          </div>
          {found.readme && <details className="small" open><summary className="faint">README</summary><pre className="skill-md">{found.readme}</pre></details>}
          <div style={{ maxHeight: 320, overflow: "auto", margin: "8px -4px 0" }}>
            {found.skills.map((s) => (
              <label key={s.path} className="list-row" style={{ cursor: "pointer", padding: "8px 4px", alignItems: "flex-start" }}>
                <input type="checkbox" checked={picked.includes(s.path)} onChange={() => toggle(s.path)} style={{ accentColor: "var(--accent)", marginTop: 3 }} />
                <div style={{ minWidth: 0, flex: 1 }}>
                  <div className="row" style={{ gap: 8 }}>
                    <strong style={{ fontWeight: 500 }}>{s.name}</strong>
                    {existing.includes(s.name) && <span className="badge">installed</span>}
                    <span className="faint small mono clip">{s.path || "/"}</span>
                  </div>
                  <div className="dim small clamp-2" style={{ marginTop: 2 }} title={s.description}>{s.description}</div>
                  {s.files.length > 0 && <div className="faint small clip" title={s.files.join("\n")}>With {s.files.length} other file{s.files.length === 1 ? "" : "s"}: {s.files.join(", ")}</div>}
                  {s.readme && s.readme !== found.readme && <details className="small" onClick={(e) => e.stopPropagation()}><summary className="faint">Read its README</summary><pre className="skill-md">{s.readme}</pre></details>}
                  <details className="small" onClick={(e) => e.stopPropagation()}><summary className="faint">Read SKILL.md</summary><pre className="skill-md">{s.content}</pre></details>
                </div>
              </label>
            ))}
          </div>
          {found.skipped.length > 0 && <div className="faint small" style={{ marginTop: 8 }}>Can't be installed: {found.skipped.join("; ")}.</div>}
          {errors.pick && <span className="field-error" role="alert">{errors.pick}</span>}
        </div>
      )}

      <ModalActions onCancel={onClose} onConfirm={install} confirm={!found ? (busy ? "Reading…" : "Look up") : busy ? "Installing…" : picked.length > 1 ? `Install ${picked.length} skills` : "Install"} />
    </Modal>
  );
}
