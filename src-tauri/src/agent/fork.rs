//! Forks (#102): a copy of an agent, made at a point in its conversation, to try another
//! approach while the original keeps working.
//!
//! A fork gets the parent's settings and its conversation up to the chosen turn, and a sandbox of
//! its own: a copy of the parent's `/work`, or a fresh one. Its own sandbox means its own gateway
//! key; the parent's secret grants are never copied. What it changes in `/work` can be brought
//! back to the parent, file by file, after the user has seen the diff.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::{create_by, get, latest_run, session, set_task_sent, update, AgentPatch, AgentRecord, NewAgent};
use crate::error::{KalypsoError, Result};
use crate::sandbox::{self, NewSandbox, Runtime};
use crate::store::Db;

/// What to fork, from the fork dialog.
#[derive(Debug, Clone, Deserialize, TS)]
#[ts(export)]
pub struct NewFork {
    pub name: String,
    /// The user message (its sequence number in the session) whose turn the fork ends with; the
    /// whole conversation when absent.
    #[serde(default)]
    #[ts(optional, type = "number")]
    pub at: Option<i64>,
    /// "copy" (default): a new sandbox holding a copy of the parent's `/work`. "fresh": an empty one.
    #[serde(default)]
    #[ts(optional)]
    pub workspace: Option<String>,
    /// Settings that differ from the parent's.
    #[serde(default)]
    #[ts(optional)]
    pub settings: Option<AgentPatch>,
    /// A monthly spending cap of its own, in micro-dollars: a budget rule that pauses its sandbox.
    /// It spends against the namespace's budget either way.
    #[serde(default)]
    #[ts(optional, type = "number")]
    pub budget: Option<i64>,
}

/// A file the fork changed in its `/work` since it was made.
#[derive(Debug, Clone, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct ForkChange {
    pub path: String,
    /// "added", "modified" or "deleted".
    pub status: String,
    /// The parent changed this file too since the fork was made: applying replaces its version.
    pub conflict: bool,
}

/// Fork the agent. The fork is created stopped, in a sandbox of its own.
pub async fn fork(db: &Db, rt: &Runtime, ns: &str, id: &str, f: NewFork) -> Result<AgentRecord> {
    let parent = get(db, ns, id)?;
    if parent.master {
        return Err(KalypsoError::Invalid(format!("{} is the master agent; it can't be forked", parent.name)));
    }
    let workspace = f.workspace.as_deref().unwrap_or("copy");
    if !["copy", "fresh"].contains(&workspace) {
        return Err(KalypsoError::Invalid(
            "a fork works in a copy of /work or a fresh sandbox; sharing its parent's would share its gateway key".into(),
        ));
    }
    let psb = parent.sandbox_id.as_deref().ok_or_else(|| KalypsoError::Invalid(format!("{} has no sandbox to fork", parent.name)))?;
    let psb = sandbox::get(db, ns, psb)?;
    if workspace == "copy" && psb.status == "paused" {
        return Err(KalypsoError::Invalid(format!("{} is paused; resume it before copying its /work", psb.name)));
    }
    if f.budget.is_some_and(|cap| cap <= 0) {
        return Err(KalypsoError::Invalid("a cap must be more than $0".into()));
    }
    // The record first: it checks the name before any sandbox is made.
    let child = new_child(db, &parent, f.name.clone())?;
    let mut made = None;
    let copy = workspace == "copy";
    match prepare(db, rt, &parent, &psb, &child, f, copy, &mut made).await {
        Ok(a) => {
            db.audit(Some(ns), "user", "agent.fork", &format!("{} from {}", a.name, parent.name))?;
            Ok(a)
        }
        Err(e) => {
            // Leave nothing half made behind.
            if let Some(sb) = made {
                let _ = sandbox::remove(db, rt, ns, &sb).await;
            }
            let _ = super::delete(db, ns, &child.id);
            Err(e)
        }
    }
}

/// The fork's record: the parent's settings, no sandbox yet, and none of its secret grants.
fn new_child(db: &Db, parent: &AgentRecord, name: String) -> Result<AgentRecord> {
    create_by(
        db,
        &parent.ns,
        NewAgent {
            name,
            role: Some(parent.role.clone()),
            runtime: parent.runtime.clone(),
            model: Some(parent.model.clone()),
            sandbox_id: None,
            command: Some(parent.command.clone()),
            max_turns: Some(parent.max_turns),
            restart: Some(parent.restart.clone()),
            max_restarts: Some(parent.max_restarts),
            repo: parent.repo.clone(),
            repo_account: parent.repo_account.clone(),
            effort: Some(parent.effort.clone()),
        },
        "user",
    )
}

#[allow(clippy::too_many_arguments)]
async fn prepare(
    db: &Db,
    rt: &Runtime,
    parent: &AgentRecord,
    psb: &sandbox::SandboxRecord,
    child: &AgentRecord,
    f: NewFork,
    copy: bool,
    made: &mut Option<String>,
) -> Result<AgentRecord> {
    let ns = parent.ns.as_str();
    let seq = if parent.runtime == "command" { 0 } else { session::fork(db, ns, &parent.id, &child.id, f.at)? };
    // The conversation it carries already had the first task.
    set_task_sent(db, &child.id, seq > 0 && parent.task_sent)?;
    if let Some(mut p) = f.settings {
        // Its sandbox is the one made here; secret grants it asks for itself.
        (p.sandbox_id, p.secrets) = (None, None);
        update(db, ns, &child.id, p)?;
    }
    let spec = NewSandbox {
        name: format!("fork-{}", child.name).chars().take(40).collect(),
        image: psb.image.clone(),
        cpu: psb.cpu,
        mem_mb: psb.mem_mb,
        network: psb.network.clone(),
        provider: Some(psb.runtime.clone()),
        profile: psb.profile,
    };
    let sb = match sandbox::create(db, rt, ns, spec.clone()).await {
        // A sandbox keeps its name after its agent is deleted: forking under that name again
        // (or a name sharing its first 35 characters) needs another one.
        Err(KalypsoError::Conflict(_)) => {
            let name = format!("{}-{}", spec.name.chars().take(33).collect::<String>(), &child.id[child.id.len().saturating_sub(6)..]);
            sandbox::create(db, rt, ns, NewSandbox { name, ..spec }).await
        }
        r => r,
    }?;
    *made = Some(sb.id.clone());
    let base = if copy {
        // The fork's sandbox first, so a failure here leaves the parent's as it was.
        sandbox::start(db, rt, ns, &sb.id).await?;
        let was = psb.status.clone();
        if was != "running" {
            sandbox::start(db, rt, ns, &psb.id).await?;
        }
        let copied = sandbox::copy_work(db, rt, ns, &psb.id, &sb.id, &[]).await;
        if was != "running" {
            let _ = sandbox::stop(db, rt, ns, &psb.id).await;
        }
        copied?;
        sandbox::work_files(rt, ns, &sb.id).await?
    } else {
        BTreeMap::new()
    };
    let run = latest_run(db, parent).map(|r| r.id);
    db.with(|c| {
        c.execute("UPDATE agents SET sandbox_id = ?2 WHERE id = ?1", (&child.id, &sb.id))?;
        c.execute(
            "INSERT INTO agent_forks (agent_id, parent_id, run_id, seq, base) VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![child.id, parent.id, run, seq, serde_json::to_string(&base).unwrap_or_default()],
        )?;
        Ok(())
    })?;
    if let Some(cap) = f.budget {
        let target = format!("sandbox:{}", sb.id);
        crate::budget::create_rule(
            db,
            ns,
            crate::budget::NewBudgetRule { target, period: "month".into(), cap, action: "pause".into(), downgrade_to: None },
        )?;
    }
    get(db, ns, &child.id)
}

/// The agent a promote would replace, after checking the fork can replace it: run before
/// stopping the parent, so a refused promote leaves it running.
pub fn promotable(db: &Db, ns: &str, id: &str) -> Result<AgentRecord> {
    let fork = get(db, ns, id)?;
    let parent_id =
        fork.forked_from.ok_or_else(|| KalypsoError::Invalid(format!("{} isn't a fork of an agent that still exists", fork.name)))?;
    let parent = get(db, ns, &parent_id)?;
    if parent.master {
        return Err(KalypsoError::Invalid(format!("{} is the master agent; a fork can't replace it", parent.name)));
    }
    Ok(parent)
}

/// Promote: the fork takes its parent's place. The parent, already stopped, is kept under a new
/// name (`<name>-archived`), set never to restart; the fork takes its name and stops being a fork.
pub fn promote(db: &Db, ns: &str, id: &str) -> Result<AgentRecord> {
    let parent = promotable(db, ns, id)?;
    let fork = get(db, ns, id)?;
    if !["stopped", "failed"].contains(&parent.status.as_str()) {
        return Err(KalypsoError::Invalid(format!("stop {} before its fork replaces it", parent.name)));
    }
    let archived = format!("{}-archived", parent.name.chars().take(31).collect::<String>());
    let patch = |name: String| AgentPatch { name: Some(name), restart: Some("never".into()), ..Default::default() };
    match update(db, ns, &parent.id, patch(archived.clone())) {
        // Promoted before under this name: tell this one apart by its id.
        Err(KalypsoError::Conflict(_)) => {
            let name = format!("{}-{}", archived.chars().take(33).collect::<String>(), &parent.id[parent.id.len().saturating_sub(6)..]);
            update(db, ns, &parent.id, patch(name))
        }
        r => r,
    }?;
    super::set_status(db, &parent.id, "stopped", &format!("replaced by its fork {}", fork.name))?;
    update(db, ns, id, AgentPatch { name: Some(parent.name.clone()), ..Default::default() })?;
    db.with(|c| Ok(c.execute("DELETE FROM agent_forks WHERE agent_id = ?1", [id])?))?;
    db.audit(Some(ns), "user", "agent.fork.promote", &format!("{} replaces {}", fork.name, parent.name))?;
    get(db, ns, id)
}

/// One message in a fork's or its parent's conversation, for comparing them.
#[derive(Debug, Clone, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct ForkLine {
    /// "user" or "assistant".
    pub role: String,
    /// The message, clipped.
    pub text: String,
}

/// Both conversations after the fork point, for side by side.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct ForkTranscripts {
    pub parent: Vec<ForkLine>,
    pub fork: Vec<ForkLine>,
}

/// What the parent and the fork said after the fork was made: the session the fork copied from
/// (the parent's, even if it has started another since) and the fork's first session.
pub fn transcripts(db: &Db, ns: &str, id: &str) -> Result<ForkTranscripts> {
    let fork = get(db, ns, id)?;
    db.with(|c| {
        use rusqlite::OptionalExtension;
        let seq: i64 = c
            .query_row("SELECT seq FROM agent_forks WHERE agent_id = ?1", [id], |r| r.get(0))
            .optional()?
            .ok_or_else(|| KalypsoError::Invalid(format!("{} isn't a fork", fork.name)))?;
        let mine: Option<(String, Option<String>)> = c
            .query_row("SELECT id, parent_id FROM agent_sessions WHERE agent_id = ?1 ORDER BY created_at, rowid LIMIT 1", [id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?;
        let lines = |session: Option<&String>| -> Result<Vec<ForkLine>> {
            let Some(session) = session else { return Ok(Vec::new()) };
            let mut st = c.prepare(
                "SELECT role, substr(text, 1, 4000) FROM agent_messages
                 WHERE session_id = ?1 AND seq > ?2 AND role IN ('user', 'assistant') AND text != '' ORDER BY seq LIMIT 400",
            )?;
            let rows = st.query_map((session, seq), |r| Ok(ForkLine { role: r.get(0)?, text: r.get(1)? }))?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        };
        let (mine, theirs) = mine.map(|(m, p)| (Some(m), p)).unwrap_or_default();
        Ok(ForkTranscripts { parent: lines(theirs.as_ref())?, fork: lines(mine.as_ref())? })
    })
}

/// The fork's sandbox, its parent's, and `/work` as the fork got it.
struct Pair {
    fork_sb: String,
    parent_sb: String,
    base: BTreeMap<String, String>,
}

fn pair(db: &Db, ns: &str, id: &str) -> Result<Pair> {
    let fork = get(db, ns, id)?;
    let row: Option<(Option<String>, String)> = db.with(|c| {
        use rusqlite::OptionalExtension;
        Ok(c.query_row("SELECT parent_id, base FROM agent_forks WHERE agent_id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?)
    })?;
    let (parent, base) = row.ok_or_else(|| KalypsoError::Invalid(format!("{} isn't a fork", fork.name)))?;
    let parent = get(db, ns, &parent.ok_or_else(|| KalypsoError::Invalid(format!("{}'s parent was deleted", fork.name)))?)?;
    let running = |a: &AgentRecord| -> Result<String> {
        let sb = a.sandbox_id.as_deref().ok_or_else(|| KalypsoError::Invalid(format!("{} has no sandbox", a.name)))?;
        let sb = sandbox::get(db, ns, sb)?;
        if sb.status != "running" {
            return Err(KalypsoError::Invalid(format!("start {}'s sandbox {} to compare its files", a.name, sb.name)));
        }
        Ok(sb.id)
    };
    Ok(Pair { fork_sb: running(&fork)?, parent_sb: running(&parent)?, base: serde_json::from_str(&base).unwrap_or_default() })
}

/// What changed in the fork since `base`, and whether the parent changed the same file.
fn compare(base: &BTreeMap<String, String>, mine: &BTreeMap<String, String>, theirs: &BTreeMap<String, String>) -> Vec<ForkChange> {
    let paths: std::collections::BTreeSet<&String> = base.keys().chain(mine.keys()).collect();
    paths
        .into_iter()
        .filter(|p| mine.get(*p) != base.get(*p))
        .map(|p| ForkChange {
            path: p.clone(),
            status: match (base.contains_key(p), mine.contains_key(p)) {
                (false, _) => "added",
                (_, false) => "deleted",
                _ => "modified",
            }
            .into(),
            conflict: theirs.get(p) != base.get(p) && theirs.get(p) != mine.get(p),
        })
        .collect()
}

async fn changes_with(db: &Db, rt: &Runtime, ns: &str, id: &str) -> Result<(Pair, BTreeMap<String, String>, Vec<ForkChange>)> {
    let pair = pair(db, ns, id)?;
    let mine = sandbox::work_files(rt, ns, &pair.fork_sb).await?;
    let theirs = sandbox::work_files(rt, ns, &pair.parent_sb).await?;
    let list = compare(&pair.base, &mine, &theirs);
    Ok((pair, mine, list))
}

/// The files the fork changed since it was made.
pub async fn changes(db: &Db, rt: &Runtime, ns: &str, id: &str) -> Result<Vec<ForkChange>> {
    Ok(changes_with(db, rt, ns, id).await?.2)
}

/// Text files are compared up to this many bytes.
const MAX_DIFF_BYTES: &str = "262144";

/// One changed file as a diff from the parent's version to the fork's.
pub async fn diff(db: &Db, rt: &Runtime, ns: &str, id: &str, path: &str) -> Result<String> {
    let (pair, _, list) = changes_with(db, rt, ns, id).await?;
    if !list.iter().any(|c| c.path == path) {
        return Err(KalypsoError::Invalid(format!("{path} isn't one of the fork's changes")));
    }
    let file = format!("/work/{path}");
    let read = |sb: String| {
        let file = file.clone();
        async move {
            let (code, out) = sandbox::exec(rt, ns, &sb, &["head", "-c", MAX_DIFF_BYTES, "--", &file], false).await?;
            Ok::<_, KalypsoError>(if code == 0 { out } else { String::new() })
        }
    };
    let (old, new) = (read(pair.parent_sb).await?, read(pair.fork_sb).await?);
    if old.contains('\0') || new.contains('\0') {
        return Ok("Binary file: no text diff.".into());
    }
    Ok(unified(&old, &new))
}

/// Bring the chosen changes into the parent's `/work`: the fork's version of each file, or its
/// removal. Only files the fork changed can be chosen. Returns how many were applied.
pub async fn apply(db: &Db, rt: &Runtime, ns: &str, id: &str, paths: &[String]) -> Result<usize> {
    let (mut pair, mine, list) = changes_with(db, rt, ns, id).await?;
    if let Some(p) = paths.iter().find(|p| !list.iter().any(|c| &c.path == *p)) {
        return Err(KalypsoError::Invalid(format!("{p} isn't one of the fork's changes")));
    }
    let (copy, remove): (Vec<String>, Vec<String>) = paths.iter().cloned().partition(|p| mine.contains_key(p));
    if !copy.is_empty() {
        sandbox::copy_work(db, rt, ns, &pair.fork_sb, &pair.parent_sb, &copy).await?;
    }
    if !remove.is_empty() {
        let files: Vec<String> = remove.iter().map(|p| format!("/work/{p}")).collect();
        let mut cmd = vec!["rm", "-f", "--"];
        cmd.extend(files.iter().map(String::as_str));
        let (code, out) = sandbox::exec(rt, ns, &pair.parent_sb, &cmd, false).await?;
        if code != 0 {
            return Err(KalypsoError::Runtime(format!("could not remove files: {}", out.trim())));
        }
    }
    // Applied changes are now the parent's too: they stop showing as the fork's.
    for p in paths {
        match mine.get(p) {
            Some(h) => pair.base.insert(p.clone(), h.clone()),
            None => pair.base.remove(p),
        };
    }
    db.with(|c| {
        c.execute("UPDATE agent_forks SET base = ?2 WHERE agent_id = ?1", (id, serde_json::to_string(&pair.base).unwrap_or_default()))?;
        Ok(())
    })?;
    let fork = get(db, ns, id)?;
    db.audit(Some(ns), "user", "agent.fork.apply", &format!("{}: {} files", fork.name, paths.len()))?;
    Ok(paths.len())
}

/// A line diff of `old` to `new`, changed lines with three lines around them.
fn unified(old: &str, new: &str) -> String {
    const CONTEXT: usize = 3;
    let (a, b): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    if a.len().saturating_mul(b.len()) > 4_000_000 {
        return format!("Too long to compare here: {} lines before, {} after.", a.len(), b.len());
    }
    // lcs[i][j]: lines a[i..] and b[j..] have in common.
    let w = b.len() + 1;
    let mut lcs = vec![0u32; (a.len() + 1) * w];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            lcs[i * w + j] = if a[i] == b[j] { lcs[(i + 1) * w + j + 1] + 1 } else { lcs[(i + 1) * w + j].max(lcs[i * w + j + 1]) };
        }
    }
    let mut ops = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < a.len() || j < b.len() {
        if i < a.len() && j < b.len() && a[i] == b[j] {
            ops.push((' ', a[i]));
            (i, j) = (i + 1, j + 1);
        } else if j < b.len() && (i == a.len() || lcs[i * w + j + 1] > lcs[(i + 1) * w + j]) {
            ops.push(('+', b[j]));
            j += 1;
        } else {
            ops.push(('-', a[i]));
            i += 1;
        }
    }
    let mut keep = vec![false; ops.len()];
    for (k, _) in ops.iter().enumerate().filter(|(_, (op, _))| *op != ' ') {
        keep[k.saturating_sub(CONTEXT)..(k + CONTEXT + 1).min(ops.len())].fill(true);
    }
    let mut out = String::new();
    let mut gap = false;
    for (k, (op, line)) in ops.iter().enumerate() {
        if !keep[k] {
            gap = true;
            continue;
        }
        if gap || out.is_empty() {
            out.push_str("@@\n");
            gap = false;
        }
        out.push(*op);
        out.push_str(line);
        out.push('\n');
    }
    if out.is_empty() {
        "No text changes.".into()
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{self, session::Append};

    fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn only_the_forks_own_changes_count() {
        let base = map(&[("a", "1"), ("b", "1"), ("c", "1"), ("d", "1")]);
        // The fork edits a, deletes b and adds e; the parent edits c on its own, and d both did.
        let mine = map(&[("a", "2"), ("c", "1"), ("d", "2"), ("e", "1")]);
        let theirs = map(&[("a", "1"), ("b", "1"), ("c", "9"), ("d", "3")]);
        let got = compare(&base, &mine, &theirs);
        let short: Vec<(&str, &str, bool)> = got.iter().map(|c| (c.path.as_str(), c.status.as_str(), c.conflict)).collect();
        assert_eq!(short, [("a", "modified", false), ("b", "deleted", false), ("d", "modified", true), ("e", "added", false)]);
    }

    #[test]
    fn diffs_show_changes_with_context() {
        let old = (1..=20).map(|i| format!("l{i}")).collect::<Vec<_>>().join("\n");
        let new = old.replace("l10", "ten").replace("l20", "l20\nl21");
        let d = unified(&old, &new);
        assert_eq!(d, "@@\n l7\n l8\n l9\n-l10\n+ten\n l11\n l12\n l13\n@@\n l18\n l19\n l20\n+l21\n");
        assert_eq!(unified("same", "same"), "No text changes.");
    }

    #[test]
    fn a_fork_has_no_grants_and_needs_a_sandbox_of_its_own() {
        let db = Db::open_in_memory().unwrap();
        db.with(|c| Ok(c.execute("INSERT INTO namespaces (id, name) VALUES ('work', 'work')", [])?)).unwrap();
        db.with(|c| {
            c.execute("INSERT INTO sandboxes (id, ns, name, runtime, image, cpu, mem_mb, network, status) VALUES ('sb1', 'work', 'box', 'docker', 'img', 1, 512, 'namespace', 'running')", [])?;
            c.execute("INSERT INTO secrets (id, ns, key, scope, nonce, ciphertext) VALUES ('s1', 'work', 'TOKEN', 'agent', x'00', x'00')", [])?;
            Ok(())
        })
        .unwrap();
        let parent = agent::create(
            &db,
            "work",
            NewAgent {
                name: "main".into(),
                role: Some("builder".into()),
                runtime: "claude-sdk".into(),
                model: Some("claude-haiku-5-5".into()),
                sandbox_id: Some("sb1".into()),
                command: None,
                max_turns: Some(7),
                restart: None,
                max_restarts: None,
                repo: None,
                repo_account: None,
                effort: None,
            },
        )
        .unwrap();
        agent::update(&db, "work", &parent.id, AgentPatch { secrets: Some(vec!["s1".into()]), ..Default::default() }).unwrap();
        let s = session::current(&db, "work", &parent.id).unwrap();
        let m = session::Message {
            seq: 1,
            role: "user".into(),
            text: "build it".into(),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            is_error: false,
            covers: None,
            model: String::new(),
            input_tokens: 0,
            output_tokens: 0,
        };
        session::append(&db, "work", &parent.id, &Append { session: s, messages: vec![m], ..Default::default() }).unwrap();

        // The record and conversation as `fork` makes them, with a sandbox row standing in for the engine.
        let child = new_child(&db, &parent, "try".into()).unwrap();
        assert_eq!((child.role.as_str(), child.max_turns, child.sandbox_id.as_deref()), ("builder", 7, None));
        assert_eq!(session::fork(&db, "work", &parent.id, &child.id, None).unwrap(), 1);
        db.with(|c| {
            c.execute("INSERT INTO sandboxes (id, ns, name, runtime, image, cpu, mem_mb, network, status) VALUES ('sb2', 'work', 'fork-try', 'docker', 'img', 1, 512, 'namespace', 'stopped')", [])?;
            c.execute("UPDATE agents SET sandbox_id = 'sb2' WHERE id = ?1", [&child.id])?;
            c.execute("INSERT INTO agent_forks (agent_id, parent_id, seq) VALUES (?1, ?2, 1)", (&child.id, &parent.id))?;
            Ok(())
        })
        .unwrap();
        let child = get(&db, "work", &child.id).unwrap();
        assert!(child.secrets.is_empty(), "a fork asks for its own grants");
        assert_eq!(child.forked_from.as_deref(), Some(parent.id.as_str()));
        // Keys belong to sandboxes: the fork's own sandbox gets a key the parent's never had.
        let pk = crate::gateway::mint_for_sandbox(&db, "work", "sb1", "box").unwrap();
        let fk = crate::gateway::mint_for_sandbox(&db, "work", "sb2", "fork-try").unwrap();
        assert_ne!(pk, fk);
        let live: Vec<Option<String>> =
            crate::gateway::list_keys(&db, "work").unwrap().into_iter().filter(|k| k.revoked_at.is_none()).map(|k| k.sandbox_id).collect();
        assert_eq!(live.len(), 2, "the fork's key leaves the parent's alone");
        assert!(live.contains(&Some("sb1".into())) && live.contains(&Some("sb2".into())));

        // Deleting the parent keeps the fork.
        agent::delete(&db, "work", &parent.id).unwrap();
        let child = get(&db, "work", &child.id).unwrap();
        assert_eq!(child.forked_from, None);
        assert_eq!(session::view(&db, "work", &child.id).unwrap().messages.len(), 1);
    }

    /// An engine that keeps each sandbox's `/work` in memory as path → sha256: enough for
    /// `fork`, `changes` and `apply` without containers.
    #[derive(Default)]
    struct WorkFake {
        work: std::sync::Mutex<std::collections::HashMap<String, BTreeMap<String, String>>>,
    }

    impl WorkFake {
        fn files(&self, sb: &str) -> BTreeMap<String, String> {
            self.work.lock().unwrap().get(sb).cloned().unwrap_or_default()
        }
        fn edit(&self, sb: &str, f: impl FnOnce(&mut BTreeMap<String, String>)) {
            f(self.work.lock().unwrap().entry(sb.into()).or_default())
        }
    }

    #[async_trait::async_trait]
    impl sandbox::SandboxProvider for WorkFake {
        fn info(&self) -> sandbox::ProviderInfo {
            sandbox::ProviderInfo {
                kind: "fake".into(),
                label: "Fake".into(),
                isolation: "microvm".into(),
                network_modes: vec!["isolated".into()],
                resource_limits: false,
                remote: false,
            }
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
        async fn prepare_namespace(&self, _: &str) -> Result<()> {
            Ok(())
        }
        async fn teardown_namespace(&self, _: &str) -> Result<()> {
            Ok(())
        }
        async fn create(&self, _: &str, id: &str, _: &NewSandbox) -> Result<String> {
            Ok(format!("fake-{id}"))
        }
        async fn start(&self, _: &str, _: &str) -> Result<()> {
            Ok(())
        }
        async fn resume(&self, _: &str, _: &str) -> Result<()> {
            Ok(())
        }
        async fn pause(&self, _: &str, _: &str) -> Result<()> {
            Ok(())
        }
        async fn stop(&self, _: &str, _: &str) -> Result<()> {
            Ok(())
        }
        async fn remove(&self, _: &str, id: &str) -> Result<()> {
            self.work.lock().unwrap().remove(id);
            Ok(())
        }
        async fn status(&self, _: &str, _: &str) -> Result<&'static str> {
            Ok("running")
        }
        // `work_files` lists with sh; `apply` removes with rm.
        async fn exec(&self, _: &str, id: &str, cmd: &[&str], _: bool) -> Result<(i64, String)> {
            match cmd {
                ["sh", ..] => Ok((0, self.files(id).iter().map(|(p, h)| format!("{h}  ./{p}\n")).collect())),
                ["rm", "-f", "--", files @ ..] => {
                    self.edit(id, |w| files.iter().for_each(|f| drop(w.remove(f.trim_start_matches("/work/")))));
                    Ok((0, String::new()))
                }
                _ => Ok((1, "not in the fake".into())),
            }
        }
        async fn exec_with_stdin(&self, _: &str, _: &str, _: &[&str], _: &[u8]) -> Result<i64> {
            Ok(0)
        }
        async fn open_stream(&self, _: &str, _: &str, _: &[&str]) -> Result<sandbox::ExecStream> {
            Err(KalypsoError::Runtime("no streams in the fake".into()))
        }
        async fn address(&self, _: &str, _: &str) -> Result<Option<String>> {
            Ok(None)
        }
        async fn alive(&self) -> bool {
            true
        }
        fn watch(&self) -> Result<futures_util::stream::BoxStream<'static, sandbox::SandboxStatusEvent>> {
            Ok(futures_util::stream::StreamExt::boxed(futures_util::stream::empty()))
        }
        async fn copy_work(&self, _: &str, from: &str, to: &str, paths: &[String]) -> Result<()> {
            let src = self.files(from);
            self.edit(to, |w| {
                for (p, h) in
                    src.iter().filter(|(p, _)| if paths.is_empty() { !p.starts_with(".kalypso/agents/") } else { paths.contains(p) })
                {
                    w.insert(p.clone(), h.clone());
                }
            });
            Ok(())
        }
    }

    fn command_agent(name: &str, sandbox_id: &str) -> NewAgent {
        NewAgent {
            name: name.into(),
            role: Some("builder".into()),
            runtime: "command".into(),
            model: None,
            sandbox_id: Some(sandbox_id.into()),
            command: Some("cat".into()),
            max_turns: None,
            restart: None,
            max_restarts: None,
            repo: None,
            repo_account: None,
            effort: None,
        }
    }

    /// The fork's /work is a copy: what it changes stays out of the parent's files until applied.
    #[tokio::test]
    async fn a_forks_work_changes_leave_the_parents_files_alone() {
        let fake = std::sync::Arc::new(WorkFake::default());
        let rt = Runtime::with(vec![fake.clone()]);
        let db = Db::open_in_memory().unwrap();
        db.with(|c| Ok(c.execute("INSERT INTO namespaces (id, name) VALUES ('lab', 'lab')", [])?)).unwrap();
        let spec = NewSandbox {
            name: "parent".into(),
            image: "img".into(),
            cpu: 1.0,
            mem_mb: 256,
            network: "isolated".into(),
            provider: None,
            profile: Default::default(),
        };
        let psb = sandbox::create(&db, &rt, "lab", spec).await.unwrap().id;
        sandbox::start(&db, &rt, "lab", &psb).await.unwrap();
        let h = |c: char| c.to_string().repeat(64);
        fake.edit(&psb, |w| {
            w.insert("src/a.txt".into(), h('1'));
            w.insert("b.txt".into(), h('2'));
            w.insert(".kalypso/agents/x/session".into(), h('3'));
        });
        let parent = agent::create(&db, "lab", command_agent("main", &psb)).unwrap();
        let f = NewFork { name: "try".into(), at: None, workspace: None, settings: None, budget: Some(2_000_000) };
        let child = fork(&db, &rt, "lab", &parent.id, f).await.unwrap();
        let csb = child.sandbox_id.clone().unwrap();
        assert_ne!(csb, psb);
        let before = fake.files(&psb);
        assert_eq!(fake.files(&csb).keys().collect::<Vec<_>>(), ["b.txt", "src/a.txt"], "other agents' state stays behind");

        // Its own cap, on its own sandbox.
        let rules = crate::budget::list_rules(&db, "lab").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!((rules[0].target.clone(), rules[0].cap, rules[0].action.as_str()), (format!("sandbox:{csb}"), 2_000_000, "pause"));

        // The fork edits, adds and deletes: the parent's files don't move.
        fake.edit(&csb, |w| {
            w.insert("src/a.txt".into(), h('9'));
            w.insert("c.txt".into(), h('4'));
            w.remove("b.txt");
        });
        assert_eq!(fake.files(&psb), before);
        let list = changes(&db, &rt, "lab", &child.id).await.unwrap();
        let short: Vec<(&str, &str)> = list.iter().map(|c| (c.path.as_str(), c.status.as_str())).collect();
        assert_eq!(short, [("b.txt", "deleted"), ("c.txt", "added"), ("src/a.txt", "modified")]);

        // Only what is applied reaches the parent.
        assert_eq!(apply(&db, &rt, "lab", &child.id, &["src/a.txt".into()]).await.unwrap(), 1);
        let after = fake.files(&psb);
        assert_eq!((after.get("src/a.txt"), after.get("b.txt"), after.get("c.txt")), (Some(&h('9')), Some(&h('2')), None));

        // A cap of nothing is refused before anything is made.
        let f = NewFork { name: "free".into(), at: None, workspace: None, settings: None, budget: Some(0) };
        assert_eq!(fork(&db, &rt, "lab", &parent.id, f).await.unwrap_err().code(), "invalid");
        assert!(agent::list(&db, "lab").unwrap().iter().all(|a| a.name != "free"));
    }

    #[test]
    fn a_promoted_fork_takes_its_parents_place() {
        let db = Db::open_in_memory().unwrap();
        db.with(|c| {
            c.execute("INSERT INTO namespaces (id, name) VALUES ('work', 'work')", [])?;
            c.execute("INSERT INTO sandboxes (id, ns, name, runtime, image, cpu, mem_mb, network, status) VALUES ('sb1', 'work', 'box', 'docker', 'img', 1, 512, 'namespace', 'running')", [])?;
            Ok(())
        })
        .unwrap();
        let parent = agent::create(&db, "work", command_agent("main", "sb1")).unwrap();
        let child = new_child(&db, &parent, "try".into()).unwrap();
        db.with(|c| Ok(c.execute("INSERT INTO agent_forks (agent_id, parent_id) VALUES (?1, ?2)", (&child.id, &parent.id))?)).unwrap();

        // A running parent is stopped first.
        agent::set_status(&db, &parent.id, "running", "").unwrap();
        assert_eq!(promote(&db, "work", &child.id).unwrap_err().code(), "invalid");
        agent::set_status(&db, &parent.id, "stopped", "stopped by you").unwrap();

        let got = promote(&db, "work", &child.id).unwrap();
        assert_eq!((got.name.as_str(), got.forked_from.as_deref()), ("main", None));
        let old = get(&db, "work", &parent.id).unwrap();
        assert_eq!(
            (old.name.as_str(), old.restart.as_str(), old.status_reason.as_str()),
            ("main-archived", "never", "replaced by its fork try")
        );
        assert_eq!(promote(&db, "work", &child.id).unwrap_err().code(), "invalid", "no longer a fork");

        // Promoted again from a parent of the same name: the archived name is taken, so the id tells it apart.
        let parent2 = agent::create(&db, "work", command_agent("main2", "sb1")).unwrap();
        agent::update(&db, "work", &got.id, AgentPatch { name: Some("main-x".into()), ..Default::default() }).unwrap();
        agent::update(&db, "work", &parent2.id, AgentPatch { name: Some("main".into()), ..Default::default() }).unwrap();
        let child2 = new_child(&db, &parent2, "try2".into()).unwrap();
        db.with(|c| Ok(c.execute("INSERT INTO agent_forks (agent_id, parent_id) VALUES (?1, ?2)", (&child2.id, &parent2.id))?)).unwrap();
        promote(&db, "work", &child2.id).unwrap();
        let old2 = get(&db, "work", &parent2.id).unwrap().name;
        assert!(old2.starts_with("main-archived-") && old2 != "main-archived", "{old2}");

        // A 40-character name, twice: both archived names fit the limit.
        for _ in 0..2 {
            let long = "a".repeat(40);
            let p = agent::create(&db, "work", command_agent(&long, "sb1")).unwrap();
            let c = new_child(&db, &p, format!("f{}", &p.id[..6])).unwrap();
            db.with(|x| Ok(x.execute("INSERT INTO agent_forks (agent_id, parent_id) VALUES (?1, ?2)", (&c.id, &p.id))?)).unwrap();
            assert_eq!(promote(&db, "work", &c.id).unwrap().name, long);
            assert!(get(&db, "work", &p.id).unwrap().name.len() <= 40);
            // Free the long name for the next round.
            agent::update(&db, "work", &c.id, AgentPatch { name: Some(format!("g{}", &c.id[..6])), ..Default::default() }).unwrap();
        }

        // The master agent is neither forked nor replaced.
        db.with(|c| Ok(c.execute("UPDATE agents SET master = 1 WHERE id = ?1", [&parent2.id])?)).unwrap();
        let child3 = new_child(&db, &parent2, "try3".into()).unwrap();
        db.with(|c| Ok(c.execute("INSERT INTO agent_forks (agent_id, parent_id) VALUES (?1, ?2)", (&child3.id, &parent2.id))?)).unwrap();
        assert_eq!(promotable(&db, "work", &child3.id).unwrap_err().code(), "invalid");
    }

    #[test]
    fn transcripts_compare_from_the_fork_point() {
        let db = Db::open_in_memory().unwrap();
        db.with(|c| {
            c.execute("INSERT INTO namespaces (id, name) VALUES ('work', 'work')", [])?;
            c.execute("INSERT INTO sandboxes (id, ns, name, runtime, image, cpu, mem_mb, network, status) VALUES ('sb1', 'work', 'box', 'docker', 'img', 1, 512, 'namespace', 'running')", [])?;
            Ok(())
        })
        .unwrap();
        let parent = agent::create(
            &db,
            "work",
            NewAgent { runtime: "claude-sdk".into(), model: Some("claude-haiku-5-5".into()), ..command_agent("main", "sb1") },
        )
        .unwrap();
        let say = |agent: &str, seq: i64, role: &str, text: &str| {
            let s = session::current(&db, "work", agent).unwrap();
            let m = session::Message {
                seq,
                role: role.into(),
                text: text.into(),
                tool_calls: None,
                tool_call_id: None,
                name: None,
                is_error: false,
                covers: None,
                model: String::new(),
                input_tokens: 0,
                output_tokens: 0,
            };
            session::append(&db, "work", agent, &Append { session: s, messages: vec![m], ..Default::default() }).unwrap();
        };
        say(&parent.id, 1, "user", "build it");
        say(&parent.id, 2, "assistant", "built");
        say(&parent.id, 3, "user", "now test it");
        let child = new_child(&db, &parent, "try".into()).unwrap();
        let seq = session::fork(&db, "work", &parent.id, &child.id, Some(1)).unwrap();
        db.with(|c| Ok(c.execute("INSERT INTO agent_forks (agent_id, parent_id, seq) VALUES (?1, ?2, ?3)", (&child.id, &parent.id, seq))?))
            .unwrap();
        say(&child.id, 3, "user", "use rust instead");
        say(&parent.id, 4, "assistant", "tested");

        let t = transcripts(&db, "work", &child.id).unwrap();
        let texts = |l: &[ForkLine]| l.iter().map(|m| format!("{}: {}", m.role, m.text)).collect::<Vec<_>>();
        assert_eq!(texts(&t.parent), ["user: now test it", "assistant: tested"]);
        assert_eq!(texts(&t.fork), ["user: use rust instead"]);
    }

    /// End to end, on a real engine: the fork works on its own copy of /work, and only the
    /// changes picked are brought back to the parent.
    #[tokio::test]
    async fn a_forks_files_are_its_own_until_applied() {
        if std::env::var("KALYPSO_TEST_RUNTIME").is_err() {
            return;
        }
        let rt = Runtime::detect().await;
        let db = Db::open_in_memory().unwrap();
        let ns = format!("fk{}", &crate::vault::new_id("x")[2..8]);
        db.with(|c| Ok(c.execute("INSERT INTO namespaces (id, name) VALUES (?1, ?1)", [&ns])?)).unwrap();
        let spec = NewSandbox {
            name: "parent".into(),
            image: "docker.io/library/alpine:3.20".into(),
            cpu: 1.0,
            mem_mb: 256,
            network: "namespace".into(),
            provider: None,
            profile: Default::default(),
        };
        let psb = sandbox::create(&db, &rt, &ns, spec).await.unwrap();
        sandbox::start(&db, &rt, &ns, &psb.id).await.unwrap();
        let sh = |sb: String, script: &'static str| {
            let (rt, ns) = (rt.clone(), ns.clone());
            async move { sandbox::exec(&rt, &ns, &sb, &["sh", "-c", script], false).await.unwrap() }
        };
        sh(psb.id.clone(), "cd /work && mkdir -p src .kalypso/agents/x && echo one > src/a.txt && echo keep > b.txt && echo private > .kalypso/agents/x/session").await;
        let new = NewAgent {
            name: "main".into(),
            role: None,
            runtime: "command".into(),
            model: None,
            sandbox_id: Some(psb.id.clone()),
            command: Some("cat".into()),
            max_turns: None,
            restart: None,
            max_restarts: None,
            repo: None,
            repo_account: None,
            effort: None,
        };
        let parent = crate::agent::create(&db, &ns, new).unwrap();
        let f = NewFork { name: "try".into(), at: None, workspace: None, settings: None, budget: None };
        let child = fork(&db, &rt, &ns, &parent.id, f).await.unwrap();
        let csb = child.sandbox_id.clone().unwrap();
        assert_ne!(csb, psb.id);
        assert_eq!(sh(csb.clone(), "cat /work/src/a.txt").await.1, "one\n");
        assert_ne!(sh(csb.clone(), "test -e /work/.kalypso/agents/x/session").await.0, 0, "other agents' state stays behind");

        // The fork edits, adds and deletes; the parent's files don't move. The parent's own work isn't the fork's.
        sh(csb.clone(), "cd /work && echo two > src/a.txt && echo new > c.txt && rm b.txt").await;
        sh(psb.id.clone(), "echo mine > /work/d.txt").await;
        assert_eq!(sh(psb.id.clone(), "cat /work/src/a.txt /work/b.txt; test -e /work/c.txt || echo no-c").await.1, "one\nkeep\nno-c\n");
        let list = changes(&db, &rt, &ns, &child.id).await.unwrap();
        let short: Vec<(&str, &str)> = list.iter().map(|c| (c.path.as_str(), c.status.as_str())).collect();
        assert_eq!(short, [("b.txt", "deleted"), ("c.txt", "added"), ("src/a.txt", "modified")]);
        assert!(diff(&db, &rt, &ns, &child.id, "src/a.txt").await.unwrap().contains("-one\n+two\n"));

        // Only what was picked comes back.
        assert!(apply(&db, &rt, &ns, &child.id, &["d.txt".into()]).await.is_err());
        assert_eq!(apply(&db, &rt, &ns, &child.id, &["src/a.txt".into(), "b.txt".into()]).await.unwrap(), 2);
        assert_eq!(
            sh(psb.id.clone(), "cat /work/src/a.txt; test -e /work/b.txt || echo no-b; test -e /work/c.txt || echo no-c").await.1,
            "two\nno-b\nno-c\n"
        );
        let left: Vec<String> = changes(&db, &rt, &ns, &child.id).await.unwrap().into_iter().map(|c| c.path).collect();
        assert_eq!(left, ["c.txt"]);

        sandbox::remove(&db, &rt, &ns, &csb).await.unwrap();
        sandbox::remove(&db, &rt, &ns, &psb.id).await.unwrap();
        rt.remove_network(&ns).await.unwrap();
    }
}
