//! Playbooks (#135): a written way of working that KALYPSO runs the same way every time.
//!
//! A playbook is Markdown with front matter: roles (which agent does what), phases (in order,
//! each with a role, instructions, what it produces and a gate) and, as the body, rules every
//! role is given. A run turns each phase into Board tasks (`task::create_step`) in one plan, and
//! [`advance`] moves it along as they finish:
//!
//! - `gate: { run: CMD }`: the task's check (#162). The Board retries a failure up to
//!   `max_attempts`; when it still fails the run waits for the user, who retries it or stops.
//! - `gate: { approval: human }`: the task goes to review on the Board, for a person to approve.
//! - `gate: { decide: QUESTION }`: the phase's role answers YES or NO; `review: ROLE` has another
//!   role answer. A NO goes back to `on_fail` with the notes, up to `max_attempts` passes.
//! - `foreach: PHASE.tasks`: one task per list item in that phase's answer, spread over the
//!   role's agents (`parallel: N` gives it N).
//!
//! Every step is saved as it happens, so a run resumes at the same phase after a restart.
//! Playbooks come built in, written in KALYPSO, or from a repository's `.kalypso/playbooks/`;
//! a repository's playbook runs only once the user approved that exact text.

use std::collections::BTreeMap;
use std::sync::Mutex;

use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use ts_rs::TS;

use crate::agent::{self, AgentRecord, NewAgent};
use crate::error::{KalypsoError, Result};
use crate::store::Db;
use crate::task::{self, Task};

const BUILT_IN: &[&str] = &[
    include_str!("playbooks/feature.md"),
    include_str!("playbooks/bugfix.md"),
    include_str!("playbooks/refactor.md"),
    include_str!("playbooks/pr-review.md"),
    include_str!("playbooks/research.md"),
    include_str!("playbooks/debug.md"),
    include_str!("playbooks/pentest.md"),
];
const MAX_PLAYBOOK: usize = 40_000;
const MAX_PHASES: usize = 12;
const MAX_PARALLEL: u32 = 4;
/// The most tasks a `foreach` phase makes from a plan.
const MAX_ITEMS: usize = 8;
const MAX_REQUEST: usize = 4_000;
/// How much of an earlier phase's answer a later phase's brief carries.
const MAX_CARRIED: usize = 4_000;
const MAX_BRIEF: usize = 24_000;
const ACTIONS: &[&str] = &["open_pr"];

// ---------- the format ----------

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Role {
    /// The agent's name; the role's name when left out.
    #[serde(default)]
    pub agent: Option<String>,
    /// The model an agent made for this role uses.
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub parallel: Option<u32>,
    #[serde(default)]
    pub description: Option<String>,
    // shortcut: tools are read but not enforced; agents keep their runtime's tools and the
    // namespace's policies. Enforce per role when agents get tool allow-lists.
    #[serde(default)]
    pub tools: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Gate {
    #[serde(default)]
    pub run: Option<String>,
    #[serde(default)]
    pub decide: Option<String>,
    #[serde(default)]
    pub approval: Option<String>,
    #[serde(default)]
    pub review: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Phase {
    pub id: String,
    pub role: String,
    #[serde(default)]
    pub produces: Option<String>,
    #[serde(default)]
    pub instructions: Option<String>,
    #[serde(default)]
    pub gate: Option<Gate>,
    #[serde(default)]
    pub max_attempts: Option<u32>,
    #[serde(default)]
    pub on_fail: Option<String>,
    #[serde(default)]
    pub foreach: Option<String>,
    #[serde(default)]
    pub action: Option<String>,
}

impl Phase {
    fn gate(&self) -> Gate {
        self.gate.clone().unwrap_or_default()
    }

    /// Attempts per task, and passes through a NO gate.
    fn attempts(&self) -> u32 {
        self.max_attempts.unwrap_or(if self.gate().run.is_some() { task::CHECKED_ATTEMPTS } else { 1 })
    }

    fn gate_text(&self) -> String {
        let g = self.gate();
        if let Some(c) = g.run {
            format!("run: {c}")
        } else if let Some(q) = g.decide {
            format!("decide: {q}")
        } else if g.approval.is_some() {
            "approval".into()
        } else if let Some(r) = g.review {
            format!("review by {r}")
        } else {
            String::new()
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Front {
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    roles: BTreeMap<String, Option<Role>>,
    #[serde(default)]
    phases: Vec<Phase>,
}

#[derive(Debug, Clone)]
pub struct Playbook {
    pub name: String,
    pub description: String,
    pub roles: BTreeMap<String, Role>,
    pub phases: Vec<Phase>,
    /// The body: standing guidance every role is given.
    pub rules: String,
}

/// Split `---` front matter from the body.
fn split_front(content: &str) -> Result<(&str, &str)> {
    let bad = || KalypsoError::Invalid("a playbook starts with front matter between two --- lines".into());
    let rest = content.trim_start_matches('\u{feff}').strip_prefix("---").ok_or_else(bad)?;
    let rest = rest.strip_prefix("\r\n").or_else(|| rest.strip_prefix('\n')).ok_or_else(bad)?;
    let mut at = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end() == "---" {
            return Ok((&rest[..at], &rest[at + line.len()..]));
        }
        at += line.len();
    }
    Err(bad())
}

fn simple_name(s: &str) -> bool {
    (1..=40).contains(&s.len())
        && s.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Read and check a playbook.
pub fn parse(content: &str) -> Result<Playbook> {
    if content.len() > MAX_PLAYBOOK {
        return Err(KalypsoError::Invalid(format!("a playbook is at most {MAX_PLAYBOOK} characters")));
    }
    let (front, body) = split_front(content)?;
    let value = yaml::parse(front).map_err(|e| KalypsoError::Invalid(format!("front matter: {e}")))?;
    let f: Front = serde_json::from_value(value).map_err(|e| KalypsoError::Invalid(format!("front matter: {e}")))?;
    let pb = Playbook {
        name: f.name.trim().to_string(),
        description: f.description.trim().to_string(),
        roles: f.roles.into_iter().map(|(k, v)| (k, v.unwrap_or_default())).collect(),
        phases: f.phases,
        rules: body.trim().to_string(),
    };
    check(&pb)?;
    Ok(pb)
}

fn check(pb: &Playbook) -> Result<()> {
    let bad = |m: String| Err(KalypsoError::Invalid(m));
    if !simple_name(&pb.name) {
        return bad("name: use letters, digits, - and _ (up to 40)".into());
    }
    for (name, r) in &pb.roles {
        let agent = r.agent.as_deref().unwrap_or(name);
        if !simple_name(name) || !simple_name(agent) {
            return bad(format!("role {name}: role and agent names use letters, digits, - and _ (up to 40)"));
        }
        if !(1..=MAX_PARALLEL).contains(&r.parallel.unwrap_or(1)) {
            return bad(format!("role {name}: parallel is between 1 and {MAX_PARALLEL}"));
        }
    }
    if pb.phases.is_empty() || pb.phases.len() > MAX_PHASES {
        return bad(format!("give the playbook 1 to {MAX_PHASES} phases"));
    }
    for (i, p) in pb.phases.iter().enumerate() {
        let id = &p.id;
        let earlier = |x: &str| pb.phases[..i].iter().any(|e| e.id == x);
        if !simple_name(id) {
            return bad(format!("phase {id}: ids use letters, digits, - and _ (up to 40)"));
        }
        if earlier(id) {
            return bad(format!("phase {id} is there twice"));
        }
        // A role not written here comes from `.kalypso/agents/<role>.md` or an agent of that name.
        if !simple_name(&p.role) {
            return bad(format!("phase {id}: role names use letters, digits, - and _ (up to 40)"));
        }
        if !(1..=10).contains(&p.attempts()) {
            return bad(format!("phase {id}: max_attempts is between 1 and 10"));
        }
        let g = p.gate();
        let kinds = [g.run.is_some(), g.decide.is_some(), g.approval.is_some(), g.review.is_some()];
        if kinds.iter().filter(|k| **k).count() > 1 {
            return bad(format!("phase {id}: one gate per phase"));
        }
        if g.run.as_deref().is_some_and(|c| c.trim().is_empty() || c.len() > 1_000) {
            return bad(format!("phase {id}: the run gate needs a command under 1000 characters"));
        }
        if g.decide.as_deref().is_some_and(|q| q.trim().is_empty() || q.len() > 500) {
            return bad(format!("phase {id}: the decide gate needs a question under 500 characters"));
        }
        if g.approval.as_deref().is_some_and(|a| a != "human") {
            return bad(format!("phase {id}: approval is human"));
        }
        if g.review.as_deref().is_some_and(|r| !simple_name(r)) {
            return bad(format!("phase {id}: role names use letters, digits, - and _ (up to 40)"));
        }
        if let Some(back) = &p.on_fail {
            if !(earlier(back) || back == id) {
                return bad(format!("phase {id}: on_fail goes back to an earlier phase, and {back} isn't one"));
            }
            if g.decide.is_none() && g.review.is_none() {
                return bad(format!("phase {id}: on_fail needs a decide or review gate"));
            }
        }
        if let Some(src) = &p.foreach {
            if !src.strip_suffix(".tasks").is_some_and(earlier) {
                return bad(format!("phase {id}: foreach takes PHASE.tasks, naming an earlier phase"));
            }
        }
        if p.action.as_deref().is_some_and(|a| !ACTIONS.contains(&a)) {
            return bad(format!("phase {id}: the only action is open_pr"));
        }
    }
    Ok(())
}

/// The sha256 of a playbook's exact text: what a user approves.
pub fn version(content: &str) -> String {
    Sha256::digest(content.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

// ---------- where they come from ----------

pub const SOURCE_BUILT_IN: &str = "built-in";
pub const SOURCE_NAMESPACE: &str = "namespace";

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct PhaseInfo {
    pub id: String,
    pub role: String,
    /// "run: CMD", "decide: Q", "approval", "review by ROLE" or "".
    pub gate: String,
    pub max_attempts: u32,
    pub on_fail: String,
    pub foreach: bool,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct PlaybookInfo {
    pub name: String,
    pub description: String,
    /// "built-in", "namespace" or "repo:owner/name".
    pub source: String,
    /// sha256 of the text.
    pub version: String,
    pub content: String,
    /// Built-in and namespace playbooks always; repository ones once the user approved this version.
    pub approved: bool,
    pub phases: Vec<PhaseInfo>,
    /// Why it can't run, when it doesn't parse.
    pub error: String,
}

fn info(db: &Db, ns: &str, source: &str, content: &str) -> Result<PlaybookInfo> {
    let v = version(content);
    let approved = !source.starts_with("repo:") || is_approved(db, ns, source, &v)?;
    let (name, description, phases, error) = match parse(content) {
        Ok(pb) => (
            pb.name,
            pb.description,
            pb.phases
                .iter()
                .map(|p| PhaseInfo {
                    id: p.id.clone(),
                    role: p.role.clone(),
                    gate: p.gate_text(),
                    max_attempts: p.attempts(),
                    on_fail: p.on_fail.clone().unwrap_or_default(),
                    foreach: p.foreach.is_some(),
                })
                .collect(),
            String::new(),
        ),
        Err(e) => (crate::skills::front_matter(content).0.unwrap_or_default(), String::new(), vec![], e.to_string()),
    };
    Ok(PlaybookInfo { name, description, source: source.into(), version: v, content: content.into(), approved, phases, error })
}

/// The built-in playbooks, then the namespace's own.
pub fn list(db: &Db, ns: &str) -> Result<Vec<PlaybookInfo>> {
    let mut out: Vec<PlaybookInfo> = BUILT_IN.iter().map(|c| info(db, ns, SOURCE_BUILT_IN, c)).collect::<Result<_>>()?;
    let own: Vec<String> = db.with(|c| {
        let mut st = c.prepare("SELECT content FROM playbooks WHERE ns = ?1 ORDER BY name")?;
        let rows = st.query_map([ns], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?;
        Ok(rows)
    })?;
    for c in own {
        out.push(info(db, ns, SOURCE_NAMESPACE, &c)?);
    }
    Ok(out)
}

/// Save a playbook written in KALYPSO (a copy of a built-in one, say). Its name is its key.
pub fn save(db: &Db, ns: &str, content: &str) -> Result<PlaybookInfo> {
    let pb = parse(content)?;
    db.with(|c| {
        c.execute(
            "INSERT INTO playbooks (ns, name, content) VALUES (?1, ?2, ?3)
             ON CONFLICT(ns, name) DO UPDATE SET content = ?3, updated_at = CURRENT_TIMESTAMP",
            (ns, &pb.name, content),
        )?;
        Ok(())
    })?;
    db.audit(Some(ns), "user", "playbook.save", &pb.name)?;
    info(db, ns, SOURCE_NAMESPACE, content)
}

pub fn delete(db: &Db, ns: &str, name: &str) -> Result<()> {
    let n = db.with(|c| Ok(c.execute("DELETE FROM playbooks WHERE ns = ?1 AND name = ?2", [ns, name])?))?;
    if n == 0 {
        return Err(KalypsoError::NotFound(format!("playbook {name}")));
    }
    db.audit(Some(ns), "user", "playbook.delete", name)?;
    Ok(())
}

fn is_approved(db: &Db, ns: &str, source: &str, version: &str) -> Result<bool> {
    db.with(|c| {
        Ok(c.query_row(
            "SELECT EXISTS (SELECT 1 FROM playbook_approvals WHERE ns = ?1 AND source = ?2 AND version = ?3)",
            [ns, source, version],
            |r| r.get(0),
        )?)
    })
}

/// The user approves this exact text of a repository's playbook; any change needs a new yes.
pub fn approve(db: &Db, ns: &str, source: &str, content: &str) -> Result<PlaybookInfo> {
    if !source.starts_with("repo:") {
        return Err(KalypsoError::Invalid("only playbooks from a repository need approving".into()));
    }
    let pb = parse(content)?;
    db.with(|c| {
        c.execute("INSERT OR IGNORE INTO playbook_approvals (ns, source, version) VALUES (?1, ?2, ?3)", (ns, source, version(content)))?;
        Ok(())
    })?;
    db.audit(Some(ns), "user", "playbook.approve", &format!("{} from {source} ({})", pb.name, &version(content)[..12]))?;
    info(db, ns, source, content)
}

fn valid_repo(repo: &str) -> bool {
    let ok =
        |s: &str| !s.is_empty() && s != "." && s != ".." && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    matches!(repo.split_once('/'), Some((o, n)) if ok(o) && ok(n))
}

/// The playbooks in a repository's `.kalypso/playbooks/`: `<name>/playbook.md` or `<name>.md`,
/// read from GitHub with the first of the namespace's accounts that can see the repository.
pub async fn from_repo(
    db: &Db,
    vault: &crate::vault::Vault,
    hub: &crate::github::GitHub,
    ns: &str,
    repo: &str,
) -> Result<Vec<PlaybookInfo>> {
    let repo = repo.trim().trim_end_matches(".git");
    if !valid_repo(repo) {
        return Err(KalypsoError::Invalid("name the repository as owner/name".into()));
    }
    let accounts: Vec<_> = crate::github::for_ns(db, ns)?.into_iter().filter(|a| a.status == "ok").collect();
    if accounts.is_empty() {
        return Err(KalypsoError::Invalid("connect a GitHub account to this namespace to read a repository's playbooks".into()));
    }
    let mut last = None;
    for a in accounts {
        let tok = crate::github::token(db, vault, hub, &a.id).await?;
        let dir = format!("/repos/{repo}/contents/.kalypso/playbooks");
        let entries: Vec<serde_json::Value> = match hub.get_json(&tok, &dir).await {
            Ok(e) => e,
            Err(e) => {
                last = Some(KalypsoError::from(e));
                continue;
            }
        };
        let mut out = Vec::new();
        for e in &entries {
            let name = e["name"].as_str().unwrap_or_default();
            let path = match e["type"].as_str() {
                Some("dir") => format!("{dir}/{name}/playbook.md"),
                Some("file") if name.ends_with(".md") => format!("{dir}/{name}"),
                _ => continue,
            };
            let Some(content) = repo_file(hub, &tok, &path).await else { continue };
            out.push(info(db, ns, &format!("repo:{repo}"), &content)?);
        }
        return Ok(out);
    }
    Err(last.unwrap_or_else(|| KalypsoError::NotFound(format!("{repo}/.kalypso/playbooks"))))
}

/// A text file from GitHub's contents API, or None when it isn't there or isn't text.
async fn repo_file(hub: &crate::github::GitHub, tok: &str, path: &str) -> Option<String> {
    use base64::Engine as _;
    let file = hub.get_json::<serde_json::Value>(tok, path).await.ok()?;
    let b64: String = file["content"].as_str().unwrap_or_default().chars().filter(|c| !c.is_whitespace()).collect();
    String::from_utf8(base64::engine::general_purpose::STANDARD.decode(b64).ok()?).ok()
}

/// Where the user's yes to a set of agent files is kept, by [`files_version`].
const SOURCE_AGENT_FILES: &str = "agent-files";

/// The sha256 of the agent files a run would use (names and exact text): what a user approves.
pub fn files_version(files: &BTreeMap<String, String>) -> String {
    let mut h = Sha256::new();
    for (name, content) in files {
        h.update(format!("{}\0{name}\0{}\0{content}", name.len(), content.len()).as_bytes());
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Whether the user approved these agent files; no files need no yes.
pub fn files_approved(db: &Db, ns: &str, files: &BTreeMap<String, String>) -> Result<bool> {
    Ok(files.is_empty() || is_approved(db, ns, SOURCE_AGENT_FILES, &files_version(files))?)
}

/// The user approves these exact agent files; any change needs a new yes.
pub fn approve_files(db: &Db, ns: &str, files: &BTreeMap<String, String>, by: &str) -> Result<()> {
    if files.is_empty() {
        return Ok(());
    }
    let v = files_version(files);
    db.with(|c| {
        c.execute("INSERT OR IGNORE INTO playbook_approvals (ns, source, version) VALUES (?1, ?2, ?3)", (ns, SOURCE_AGENT_FILES, &v))?;
        Ok(())
    })?;
    let names: Vec<&str> = files.keys().map(String::as_str).collect();
    db.audit(Some(ns), by, "playbook.approve", &format!(".kalypso/agents {} ({})", names.join(", "), &v[..12]))
}

/// The agent files a run would use, as the user is asked about them.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct AgentFiles {
    /// [`files_version`]: given back when the user says yes.
    pub version: String,
    /// No files, or the user already approved these.
    pub approved: bool,
    /// One per file: `coder (model x)`.
    pub agents: Vec<String>,
}

pub fn agent_files(db: &Db, ns: &str, files: &BTreeMap<String, String>) -> Result<AgentFiles> {
    Ok(AgentFiles { version: files_version(files), approved: files_approved(db, ns, files)?, agents: describe_files(files) })
}

/// The agents these files would make, for the user to approve: `coder (model x)`, one per file.
pub fn describe_files(files: &BTreeMap<String, String>) -> Vec<String> {
    files.iter().map(|(name, c)| file_model(c).map_or_else(|| name.clone(), |m| format!("{name} (model {m})"))).collect()
}

/// The agent files (`.kalypso/agents/<agent>.md`, the shape of `.claude/agents`) for the agents a
/// run would have to make, read from the playbook's repository, else the run's. Missing ones are left
/// out, and so are all when GitHub can't be reached. A run uses them only once the user approved
/// them ([`files_approved`]).
pub async fn role_files(
    db: &Db,
    vault: &crate::vault::Vault,
    hub: &crate::github::GitHub,
    ns: &str,
    p: &PlaybookInfo,
    repo: &str,
) -> Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    let repo = p.source.strip_prefix("repo:").unwrap_or(repo).trim().trim_end_matches(".git");
    let Ok(pb) = parse(&p.content) else { return Ok(out) };
    if !valid_repo(repo) {
        return Ok(out);
    }
    let existing = agent::list(db, ns)?;
    let wanted: std::collections::BTreeSet<String> = used_roles(&pb)
        .filter_map(|role| role_agents(&pb, &role).into_iter().next())
        .filter(|n| !existing.iter().any(|a| a.name.eq_ignore_ascii_case(n)))
        .collect();
    if wanted.is_empty() {
        return Ok(out);
    }
    let Some(a) = crate::github::for_ns(db, ns)?.into_iter().find(|a| a.status == "ok") else { return Ok(out) };
    let tok = match crate::github::token(db, vault, hub, &a.id).await {
        Ok(t) => t,
        Err(e) => {
            tracing::warn!(error = %e, repo, "could not read the agent files");
            return Ok(out);
        }
    };
    for name in wanted {
        if let Some(c) = repo_file(hub, &tok, &format!("/repos/{repo}/contents/.kalypso/agents/{name}.md")).await {
            out.insert(name, c);
        }
    }
    Ok(out)
}

/// The text of the playbook `name` from `source`. Repository playbooks are read again, so a run
/// always gets what the repository holds now (and its approval is checked against that).
pub async fn resolve(
    db: &Db,
    vault: &crate::vault::Vault,
    hub: &crate::github::GitHub,
    ns: &str,
    source: &str,
    name: &str,
) -> Result<PlaybookInfo> {
    let all = match source.strip_prefix("repo:") {
        Some(repo) => from_repo(db, vault, hub, ns, repo).await?,
        None => list(db, ns)?.into_iter().filter(|p| p.source == source).collect(),
    };
    all.into_iter().find(|p| p.name == name).ok_or_else(|| KalypsoError::NotFound(format!("playbook {name} ({source})")))
}

// ---------- roles from Claude Code subagent files ----------

/// A Claude Code subagent file (`.claude/agents/*.md`: `name`, `description`, `model`, `tools`
/// front matter, the prompt as body) as an agent: its prompt becomes the agent's persona, and it
/// runs on `model`, whatever model the file names.
pub async fn import_role(db: &Db, rt: &crate::sandbox::Runtime, ns: &str, content: &str, model: &str) -> Result<AgentRecord> {
    let (name, description) = crate::skills::front_matter(content);
    let name = name.ok_or_else(|| KalypsoError::Invalid("the file has no name: in its front matter".into()))?;
    let body = split_front(content).map(|(_, b)| b).unwrap_or(content).trim();
    if body.is_empty() {
        return Err(KalypsoError::Invalid("the file has no prompt under its front matter".into()));
    }
    let model = model.trim();
    if model.is_empty() {
        return Err(KalypsoError::Invalid("pick the model it runs on".into()));
    }
    if agent::list(db, ns)?.iter().any(|a| a.name.eq_ignore_ascii_case(&name)) {
        return Err(KalypsoError::Conflict(format!("agent {name} in {ns}")));
    }
    let sandbox_id = agent::master::sandbox_named(db, rt, ns, &name).await?;
    let a = agent::create(
        db,
        ns,
        NewAgent {
            name: name.clone(),
            role: description.clone(),
            runtime: agent::runtime_for_model(model).into(),
            model: Some(model.into()),
            sandbox_id: Some(sandbox_id),
            command: None,
            max_turns: Some(agent::master::WORKER_TURNS),
            restart: Some("on-failure".into()),
            max_restarts: None,
            repo: None,
            repo_account: None,
            effort: None,
        },
    )?;
    crate::prompts::save(
        db,
        ns,
        crate::prompts::PromptInput {
            id: None,
            name: format!("{name} (imported)"),
            kind: "persona".into(),
            description: description.unwrap_or_default(),
            content: body.into(),
            agents: vec![a.id.clone()],
        },
    )?;
    Ok(a)
}

/// The rest of Claude Code's files: a skill (`.claude/skills/*/SKILL.md`) or a command
/// (`.claude/commands/NAME.md`) becomes a skill every agent has; `AGENTS.md` becomes an
/// instruction for every agent in the namespace now. Returns what it made, for the user.
pub fn import_file(db: &Db, ns: &str, kind: &str, name: &str, content: &str) -> Result<String> {
    let name = name.trim();
    let skill = |name: Option<String>, description: Option<String>, source: &str| {
        crate::skills::save(
            db,
            ns,
            crate::skills::SkillInput {
                id: None,
                name,
                description,
                content: content.into(),
                source: Some(source.into()),
                scope: Some("all".into()),
                agents: None,
                enabled: None,
            },
        )
    };
    match kind {
        "skill" => Ok(format!("the skill {}", skill((!name.is_empty()).then(|| name.into()), None, ".claude/skills")?.name)),
        "command" => {
            // A command is named by its file: `review-pr.md` is /review-pr.
            let name = name.trim_start_matches('/').trim_end_matches(".md").to_ascii_lowercase();
            if name.is_empty() {
                return Err(KalypsoError::Invalid("give the command's name, its file name without .md".into()));
            }
            let description = crate::skills::front_matter(content).1.unwrap_or_else(|| format!("Follow this when asked to run /{name}."));
            Ok(format!("the skill {}", skill(Some(name.clone()), Some(description), ".claude/commands")?.name))
        }
        "agents-md" => {
            // A second import of the same name replaces the first.
            let name = if name.is_empty() { "AGENTS.md" } else { name };
            let id = crate::prompts::list(db, ns)?.into_iter().find(|p| p.name == name).map(|p| p.id);
            let p = crate::prompts::save(
                db,
                ns,
                crate::prompts::PromptInput {
                    id,
                    name: name.into(),
                    kind: "instruction".into(),
                    description: "Imported from AGENTS.md".into(),
                    content: content.into(),
                    agents: agent::list(db, ns)?.into_iter().map(|a| a.id).collect(),
                },
            )?;
            Ok(format!("the instruction {}", p.name))
        }
        _ => Err(KalypsoError::Invalid(format!("import an agent, skill, command or AGENTS.md, not {kind}"))),
    }
}

/// Read a playbook being written, for the editor: its phases, or why it doesn't read.
pub fn check_text(db: &Db, ns: &str, content: &str) -> Result<PlaybookInfo> {
    info(db, ns, SOURCE_NAMESPACE, content)
}

// ---------- runs ----------

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct RunPhase {
    pub id: String,
    pub role: String,
    pub gate: String,
    /// The tasks of its latest pass, a review gate's check last.
    pub tasks: Vec<Task>,
    /// The user skipped its latest pass.
    pub skipped: bool,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct PlaybookRun {
    pub id: String,
    pub ns: String,
    pub name: String,
    pub source: String,
    pub version: String,
    pub request: String,
    pub repo: String,
    pub plan_id: String,
    /// "running", "waiting" (on the user), "done", "failed" or "stopped".
    pub status: String,
    /// The current phase.
    pub phase: String,
    /// Times the current gate sent the work back.
    pub loops: u32,
    /// What it is doing or waiting for.
    pub note: String,
    pub created_by: String,
    pub created_at: String,
    pub updated_at: String,
    pub phases: Vec<RunPhase>,
    #[serde(skip)]
    #[ts(skip)]
    content: String,
    #[serde(skip)]
    #[ts(skip)]
    round: u32,
    #[serde(skip)]
    #[ts(skip)]
    notes: String,
    #[serde(skip)]
    #[ts(skip)]
    skipped: String,
}

const RUN_COLS: &str =
    "id, ns, name, source, version, request, repo, plan_id, status, phase, loops, note, created_by, created_at, updated_at, content, round, notes, skipped";

fn run_row(r: &rusqlite::Row) -> rusqlite::Result<PlaybookRun> {
    Ok(PlaybookRun {
        id: r.get(0)?,
        ns: r.get(1)?,
        name: r.get(2)?,
        source: r.get(3)?,
        version: r.get(4)?,
        request: r.get(5)?,
        repo: r.get(6)?,
        plan_id: r.get(7)?,
        status: r.get(8)?,
        phase: r.get(9)?,
        loops: r.get(10)?,
        note: r.get(11)?,
        created_by: r.get(12)?,
        created_at: r.get(13)?,
        updated_at: r.get(14)?,
        content: r.get(15)?,
        round: r.get(16)?,
        notes: r.get(17)?,
        skipped: r.get(18)?,
        phases: vec![],
    })
}

fn load(db: &Db, ns: &str, id: &str) -> Result<PlaybookRun> {
    db.with(|c| {
        Ok(c.query_row(&format!("SELECT {RUN_COLS} FROM playbook_runs WHERE ns = ?1 AND id = ?2"), [ns, id], run_row).optional()?)
    })?
    .ok_or_else(|| KalypsoError::NotFound(format!("playbook run {id}")))
}

/// The run with its phases and their latest tasks, for the run view.
pub fn get(db: &Db, ns: &str, id: &str) -> Result<PlaybookRun> {
    let mut run = load(db, ns, id)?;
    let steps = steps(db, &run)?;
    if let Ok(pb) = parse(&run.content) {
        run.phases = pb
            .phases
            .iter()
            .map(|p| {
                let last = steps.iter().filter(|(k, _)| phase_of(k) == p.id).map(|(k, _)| round_of(k)).max();
                let skip = run.skipped.split(',').filter(|k| phase_of(k) == p.id).map(round_of).max();
                RunPhase {
                    id: p.id.clone(),
                    role: p.role.clone(),
                    gate: p.gate_text(),
                    tasks: steps.iter().filter(|(k, _)| phase_of(k) == p.id && Some(round_of(k)) == last).map(|(_, t)| t.clone()).collect(),
                    skipped: skip.is_some() && skip >= last,
                }
            })
            .collect();
    }
    Ok(run)
}

/// The namespace's runs, newest first.
pub fn runs(db: &Db, ns: &str) -> Result<Vec<PlaybookRun>> {
    let ids: Vec<String> = db.with(|c| {
        let mut st = c.prepare("SELECT id FROM playbook_runs WHERE ns = ?1 ORDER BY created_at DESC, rowid DESC LIMIT 50")?;
        let rows = st.query_map([ns], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?;
        Ok(rows)
    })?;
    ids.iter().map(|id| get(db, ns, id)).collect()
}

/// Every task of the run with its phase key (`phase#round`, `/review` for a review gate's check), oldest first.
fn steps(db: &Db, run: &PlaybookRun) -> Result<Vec<(String, Task)>> {
    let keys: Vec<(String, String)> = db.with(|c| {
        let mut st = c.prepare("SELECT id, phase FROM tasks WHERE plan_id = ?1 AND phase != '' ORDER BY rowid")?;
        let rows = st.query_map([&run.plan_id], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })?;
    keys.into_iter().map(|(id, k)| Ok((k, task::get(db, &run.ns, &id)?))).collect()
}

fn phase_of(key: &str) -> &str {
    key.split('#').next().unwrap_or_default()
}

fn round_of(key: &str) -> u32 {
    key.split('#').nth(1).and_then(|r| r.split('/').next()).and_then(|r| r.parse().ok()).unwrap_or(0)
}

/// The agents playing `role`: its agent, then `agent-2`, `agent-3`… with `parallel`.
fn role_agents(pb: &Playbook, role: &str) -> Vec<String> {
    let r = pb.roles.get(role).cloned().unwrap_or_default();
    let base = r.agent.unwrap_or_else(|| role.to_string());
    (1..=r.parallel.unwrap_or(1)).map(|n| if n == 1 { base.clone() } else { format!("{base}-{n}") }).collect()
}

/// Every role a phase or a review gate names, in order (repeats included).
fn used_roles(pb: &Playbook) -> impl Iterator<Item = String> + '_ {
    pb.phases.iter().flat_map(|p| [Some(p.role.clone()), p.gate().review]).flatten()
}

/// The agents the playbook needs that don't exist yet: (agent, role, the agent file for it). A role
/// not written in the playbook needs its agent file or an agent of its name.
fn missing_agents<'a>(
    pb: &Playbook,
    existing: &[AgentRecord],
    files: &'a BTreeMap<String, String>,
) -> Result<Vec<(String, String, Option<&'a str>)>> {
    let mut missing: Vec<(String, String, Option<&str>)> = Vec::new();
    for role in used_roles(pb) {
        let names = role_agents(pb, &role);
        let file = files.get(&names[0]).map(String::as_str);
        for name in names {
            if existing.iter().any(|a| a.name.eq_ignore_ascii_case(&name)) || missing.iter().any(|(n, _, _)| n == &name) {
                continue;
            }
            if file.is_none() && !pb.roles.contains_key(&role) {
                return Err(KalypsoError::Invalid(format!(
                    "there is no role {role}: write it in the playbook, add .kalypso/agents/{role}.md to the repository, or make an agent called {role}"
                )));
            }
            if file.is_some_and(|f| persona(f).len() > crate::prompts::MAX_PROMPT) {
                return Err(KalypsoError::Invalid(format!(
                    ".kalypso/agents/{name}.md is too long: its prompt may be at most {} characters",
                    crate::prompts::MAX_PROMPT
                )));
            }
            missing.push((name, role.clone(), file));
        }
    }
    Ok(missing)
}

/// An agent file's prompt: its text under the front matter.
fn persona(file: &str) -> &str {
    split_front(file).map(|(_, b)| b).unwrap_or(file).trim()
}

/// `model:` from an agent file's front matter, unless it is a Claude Code alias (sonnet, opus,
/// haiku, inherit), which leaves the choice to KALYPSO.
fn file_model(content: &str) -> Option<String> {
    let (front, _) = split_front(content).ok()?;
    let m = front.lines().find_map(|l| l.trim().strip_prefix("model:"))?.trim().trim_matches(['"', '\'']);
    (!m.is_empty() && !matches!(m, "sonnet" | "opus" | "haiku" | "inherit")).then(|| m.to_string())
}

/// Make the agents the playbook needs that don't exist yet, each in its own sandbox, on the
/// role's model (else its agent file's, else kalypso's), linked to `repo` when there is one. An
/// agent file's prompt becomes the agent's persona.
async fn ensure_agents(
    db: &Db,
    rt: &crate::sandbox::Runtime,
    ns: &str,
    pb: &Playbook,
    files: &BTreeMap<String, String>,
    repo: &str,
    by: &str,
) -> Result<()> {
    let existing = agent::list(db, ns)?;
    let missing = missing_agents(pb, &existing, files)?;
    if missing.is_empty() {
        return Ok(());
    }
    // kalypso's own agents count toward its cap (#160); the user's never do.
    if by == "kalypso" && agent::master::own_workers(&existing) + missing.len() > agent::master::MAX_WORKERS {
        return Err(KalypsoError::Invalid(format!(
            "this playbook needs {} new agents, more than you may make; reuse or delete some of yours first",
            missing.len()
        )));
    }
    let master_model = agent::master::get(db, ns)?.map(|m| m.model).filter(|m| !m.is_empty());
    let repo_account = if repo.is_empty() {
        None
    } else {
        Some(
            crate::github::for_ns(db, ns)?
                .into_iter()
                .next()
                .ok_or_else(|| KalypsoError::Invalid("connect a GitHub account to this namespace to work in a repository".into()))?
                .id,
        )
    };
    for (name, role, file) in missing {
        let r = pb.roles.get(&role).cloned().unwrap_or_default();
        let model =
            r.model.or_else(|| file.and_then(file_model)).or_else(|| master_model.clone()).unwrap_or_else(|| agent::master::MODEL.into());
        let description = r.description.or_else(|| file.and_then(|f| crate::skills::front_matter(f).1));
        let sandbox_id = agent::master::sandbox_named(db, rt, ns, &name).await?;
        let a = agent::create_by(
            db,
            ns,
            NewAgent {
                name: name.clone(),
                role: Some(description.clone().unwrap_or_else(|| format!("{role} for the {} playbook", pb.name))),
                runtime: agent::runtime_for_model(&model).into(),
                model: Some(model),
                sandbox_id: Some(sandbox_id),
                command: None,
                max_turns: Some(agent::master::WORKER_TURNS),
                restart: Some("on-failure".into()),
                max_restarts: None,
                repo: (!repo.is_empty()).then(|| repo.to_string()),
                repo_account: repo_account.clone(),
                effort: None,
            },
            by,
        )?;
        if let Some(body) = file.map(persona).filter(|b| !b.is_empty()) {
            // One left by a deleted agent of the same name is taken over, not a conflict.
            let pname = format!("{name} (.kalypso/agents)");
            let id = crate::prompts::list(db, ns)?.into_iter().find(|p| p.name == pname).map(|p| p.id);
            crate::prompts::save(
                db,
                ns,
                crate::prompts::PromptInput {
                    id,
                    name: pname,
                    kind: "persona".into(),
                    description: description.unwrap_or_default(),
                    content: body.into(),
                    agents: vec![a.id.clone()],
                },
            )?;
        }
    }
    Ok(())
}

/// Start a run of `p` (from [`resolve`]) on `request`, with its agent files (from [`role_files`]).
/// `by` is "user" or "kalypso". The caller wakes the Board afterwards.
#[allow(clippy::too_many_arguments)]
pub async fn start(
    db: &Db,
    rt: &crate::sandbox::Runtime,
    ns: &str,
    p: &PlaybookInfo,
    files: &BTreeMap<String, String>,
    request: &str,
    repo: &str,
    by: &str,
) -> Result<PlaybookRun> {
    let pb = parse(&p.content)?;
    if !p.approved || (p.source.starts_with("repo:") && !is_approved(db, ns, &p.source, &version(&p.content))?) {
        return Err(KalypsoError::Invalid(format!(
            "this version of {} from {} isn't approved yet; the user approves it on the Playbook page",
            p.name,
            p.source.trim_start_matches("repo:")
        )));
    }
    let request = request.trim();
    if request.is_empty() || request.len() > MAX_REQUEST {
        return Err(KalypsoError::Invalid(format!("say what the run is for, in under {MAX_REQUEST} characters")));
    }
    let repo = repo.trim().trim_end_matches(".git");
    if !repo.is_empty() && !valid_repo(repo) {
        return Err(KalypsoError::Invalid("name the repository as owner/name".into()));
    }
    if !files_approved(db, ns, files)? {
        return Err(KalypsoError::Invalid(format!(
            "the agent files it would use ({}) aren't approved yet; they set the new agents' prompts and models",
            describe_files(files).join(", ")
        )));
    }
    ensure_agents(db, rt, ns, &pb, files, repo, by).await?;
    let id = crate::vault::new_id("pbr");
    let plan_id = crate::vault::new_id("plan");
    let title = clip(&format!("{}: {request}", pb.name), 200);
    db.with(|c| {
        let tx = c.unchecked_transaction()?;
        tx.execute("INSERT INTO task_plans (id, ns, title, created_by) VALUES (?1, ?2, ?3, 'playbook')", (&plan_id, ns, &title))?;
        tx.execute(
            "INSERT INTO playbook_runs (id, ns, name, source, version, content, request, repo, plan_id, phase, created_by)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            rusqlite::params![id, ns, pb.name, p.source, p.version, p.content, request, repo, plan_id, pb.phases[0].id, by],
        )?;
        tx.commit()?;
        Ok(())
    })?;
    db.audit(Some(ns), by, "playbook.run", &format!("{} ({})", pb.name, p.source))?;
    advance(db, ns)?;
    get(db, ns, &id)
}

/// Stop a run: its unfinished tasks are cancelled and their agents stopped.
pub async fn stop(db: &Db, board: &task::Board, ns: &str, id: &str, by: &str) -> Result<PlaybookRun> {
    let run = load(db, ns, id)?;
    if matches!(run.status.as_str(), "running" | "waiting") {
        set(db, &run, "stopped", &format!("stopped by {by}"))?;
        board.stop_plan(ns, &run.plan_id, by).await?;
        db.audit(Some(ns), by, "playbook.stop", &run.name)?;
    }
    get(db, ns, id)
}

/// Skip the run's current phase (the user confirmed it): its unfinished tasks are cancelled and the
/// run goes on to the next phase, or ends. The skip is kept on the run and in the audit log.
pub async fn skip(db: &Db, board: &task::Board, ns: &str, id: &str, by: &str) -> Result<PlaybookRun> {
    let (run, open) = {
        let _one = ADVANCING.lock().unwrap_or_else(|e| e.into_inner());
        let run = load(db, ns, id)?;
        if !matches!(run.status.as_str(), "running" | "waiting") {
            return Err(KalypsoError::Invalid(format!("the run is {}; only a running run can skip a phase", run.status)));
        }
        let pb = parse(&run.content)?;
        let idx = pb.phases.iter().position(|p| p.id == run.phase).ok_or_else(|| KalypsoError::NotFound(format!("phase {}", run.phase)))?;
        let open: Vec<Task> =
            steps(db, &run)?.into_iter().filter(|(k, _)| phase_of(k) == run.phase && round_of(k) == run.round).map(|(_, t)| t).collect();
        let key = format!("{}#{}", run.phase, run.round);
        db.with(|c| {
            c.execute(
                "UPDATE playbook_runs SET skipped = CASE WHEN skipped = '' THEN ?2 ELSE skipped || ',' || ?2 END WHERE id = ?1",
                (&run.id, &key),
            )?;
            Ok(())
        })?;
        match pb.phases.get(idx + 1) {
            Some(next) => go_to(db, &run, &next.id, 0, "")?,
            None => {
                set(db, &run, "done", &format!("{} skipped by {by}; every other phase passed", run.phase))?;
            }
        }
        (run, open)
    };
    board.cancel_tasks(ns, &open, by).await?;
    db.audit(Some(ns), by, "playbook.skip", &format!("{}: {}", run.name, run.phase))?;
    get(db, ns, id)
}

/// One run moves at a time: the Board's updates and a start can come at once.
static ADVANCING: Mutex<()> = Mutex::new(());

/// Move every live run in `ns` as far as it can go now. Returns whether anything changed.
pub fn advance(db: &Db, ns: &str) -> Result<bool> {
    let _one = ADVANCING.lock().unwrap_or_else(|e| e.into_inner());
    let live: Vec<PlaybookRun> = db.with(|c| {
        let mut st =
            c.prepare(&format!("SELECT {RUN_COLS} FROM playbook_runs WHERE ns = ?1 AND status IN ('running', 'waiting') ORDER BY rowid"))?;
        let rows = st.query_map([ns], run_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })?;
    let mut changed = false;
    for run in live {
        // A few steps at most: a phase ends, the next one starts.
        for _ in 0..4 {
            let run = load(db, ns, &run.id)?;
            if !matches!(run.status.as_str(), "running" | "waiting") || !step(db, &run)? {
                break;
            }
            changed = true;
        }
    }
    Ok(changed)
}

/// Set the run's status and note; true when that changed anything.
fn set(db: &Db, run: &PlaybookRun, status: &str, note: &str) -> Result<bool> {
    if run.status == status && run.note == note {
        return Ok(false);
    }
    db.with(|c| {
        c.execute(
            "UPDATE playbook_runs SET status = ?2, note = ?3, updated_at = CURRENT_TIMESTAMP WHERE id = ?1",
            (&run.id, status, note),
        )?;
        Ok(())
    })?;
    Ok(true)
}

/// Go to `phase`: a new pass, whose tasks the next step makes.
fn go_to(db: &Db, run: &PlaybookRun, phase: &str, loops: u32, notes: &str) -> Result<()> {
    db.with(|c| {
        c.execute(
            "UPDATE playbook_runs SET phase = ?2, round = round + 1, loops = ?3, notes = ?4, status = 'running', note = '',
               updated_at = CURRENT_TIMESTAMP WHERE id = ?1",
            rusqlite::params![run.id, phase, loops, notes],
        )?;
        Ok(())
    })
}

/// A gate's answer: YES (or PASS, APPROVE) on its first line passes.
fn says_yes(answer: &str) -> bool {
    let first = answer.lines().map(|l| l.trim_matches(|c: char| !c.is_ascii_alphanumeric())).find(|l| !l.is_empty()).unwrap_or_default();
    let word = first.split(|c: char| !c.is_ascii_alphabetic()).next().unwrap_or_default().to_ascii_uppercase();
    matches!(word.as_str(), "YES" | "PASS" | "PASSED" | "APPROVE" | "APPROVED" | "LGTM")
}

/// The top-level list items in a plan: `- x`, `* x`, `1. x`, `1) x`.
fn items(plan: &str) -> Vec<String> {
    plan.lines()
        .filter_map(|l| {
            let rest = l.strip_prefix("- ").or_else(|| l.strip_prefix("* ")).or_else(|| {
                let digits = l.chars().take_while(char::is_ascii_digit).count();
                (digits > 0).then(|| l[digits..].strip_prefix(". ").or_else(|| l[digits..].strip_prefix(") "))).flatten()
            })?;
            let rest = rest.trim();
            (!rest.is_empty()).then(|| rest.to_string())
        })
        .take(MAX_ITEMS)
        .collect()
}

fn clip(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

/// One step of the run's state machine. Returns whether it changed anything.
fn step(db: &Db, run: &PlaybookRun) -> Result<bool> {
    let pb = match parse(&run.content) {
        Ok(pb) => pb,
        Err(e) => return set(db, run, "failed", &e.to_string()),
    };
    let Some(idx) = pb.phases.iter().position(|p| p.id == run.phase) else {
        return set(db, run, "failed", &format!("the playbook has no phase {}", run.phase));
    };
    let ph = &pb.phases[idx];
    let key = format!("{}#{}", ph.id, run.round);
    let all = steps(db, run)?;
    let work: Vec<&Task> = all.iter().filter(|(k, _)| *k == key).map(|(_, t)| t).collect();
    if work.is_empty() {
        return start_phase(db, run, &pb, idx, &all, &key);
    }
    if let Some(changed) = settled(db, run, ph, &work)? {
        return Ok(changed);
    }
    // The work is done: now the gate.
    let g = ph.gate();
    let answer = if let Some(reviewer) = &g.review {
        let gate_key = format!("{key}/review");
        let checks: Vec<&Task> = all.iter().filter(|(k, _)| *k == gate_key).map(|(_, t)| t).collect();
        if checks.is_empty() {
            let agents = agent::list(db, &run.ns)?;
            let Some(a) = agents.iter().find(|a| role_agents(&pb, reviewer).first() == Some(&a.name)) else {
                return set(db, run, "waiting", &format!("{}: there is no agent for the {reviewer} role", ph.id));
            };
            let said: Vec<String> = work.iter().map(|t| format!("### {}\n{}", t.title, clip(&t.result, MAX_CARRIED))).collect();
            let brief = format!(
                "{}\n\nReview the work of the {} phase:\n\n{}\n\n{}",
                header(&pb, run, idx),
                ph.id,
                said.join("\n\n"),
                verdict_ask("Does this work do what the request asks, following the rules, with no blocking issues?")
            );
            task::create_step(
                db,
                &run.ns,
                &run.plan_id,
                &a.id,
                &format!("{}: review", ph.id),
                &clip(&brief, MAX_BRIEF),
                &gate_key,
                "kalypso",
                "",
                1,
            )?;
            return set(db, run, "running", &format!("{}: in review by {reviewer}", ph.id)).map(|_| true);
        }
        if let Some(changed) = settled(db, run, ph, &checks)? {
            return Ok(changed);
        }
        checks.iter().map(|t| t.result.as_str()).collect::<Vec<_>>()
    } else if g.decide.is_some() {
        work.iter().map(|t| t.result.as_str()).collect()
    } else {
        vec![]
    };
    if !answer.iter().all(|a| says_yes(a)) {
        let notes = answer.iter().filter(|a| !says_yes(a)).map(|a| clip(a, MAX_CARRIED)).collect::<Vec<_>>().join("\n\n");
        // Passes through this phase so far, counted from its rounds: moving on to the next phase
        // resets `loops`, so it can't bound a gate that sends the work back to an earlier phase.
        let passes = all
            .iter()
            .filter(|(k, _)| !k.contains('/') && phase_of(k) == ph.id)
            .map(|(k, _)| round_of(k))
            .collect::<std::collections::BTreeSet<_>>()
            .len() as u32;
        if let Some(back) = &ph.on_fail {
            if passes < ph.attempts() {
                go_to(db, run, back, passes, &notes)?;
                return Ok(true);
            }
        }
        return set(
            db,
            run,
            "waiting",
            &clip(
                &format!(
                    "{}: the gate said no after {passes} pass{}. Retry the phase's task on the Board, or stop the run. Last notes: {notes}",
                    ph.id,
                    if passes == 1 { "" } else { "es" }
                ),
                2_000,
            ),
        );
    }
    match pb.phases.get(idx + 1) {
        Some(next) => go_to(db, run, &next.id, 0, "")?,
        None => {
            set(db, run, "done", "every phase passed")?;
        }
    }
    Ok(true)
}

/// While the phase's tasks aren't all done: Some(changed) with the run's status set to match.
fn settled(db: &Db, run: &PlaybookRun, ph: &Phase, tasks: &[&Task]) -> Result<Option<bool>> {
    if let Some(t) = tasks.iter().find(|t| t.status == "failed") {
        let why = if t.status_note.is_empty() { "it failed".to_string() } else { t.status_note.clone() };
        let note = format!("{}: \"{}\" failed ({why}). Retry it on the Board, or stop the run.", ph.id, t.title);
        return set(db, run, "waiting", &clip(&note, 2_000)).map(Some);
    }
    if tasks.iter().any(|t| t.status == "review") {
        return set(db, run, "waiting", &format!("{}: waiting for your approval on the Board", ph.id)).map(Some);
    }
    if tasks.iter().any(|t| t.status != "done") {
        let done = tasks.iter().filter(|t| t.status == "done").count();
        return set(db, run, "running", &format!("{}: {done} of {} done", ph.id, tasks.len())).map(Some);
    }
    Ok(None)
}

fn header(pb: &Playbook, run: &PlaybookRun, idx: usize) -> String {
    let mut h = format!(
        "You are working on a run of the \"{}\" playbook, phase \"{}\" ({} of {}).\n\nThe request: {}",
        pb.name,
        pb.phases[idx].id,
        idx + 1,
        pb.phases.len(),
        run.request
    );
    if !run.repo.is_empty() {
        h.push_str(&format!("\nThe repository: {}", run.repo));
    }
    if !pb.rules.is_empty() {
        h.push_str(&format!("\n\nHow we work (the playbook's rules):\n{}", pb.rules));
    }
    h
}

fn verdict_ask(question: &str) -> String {
    format!("Answer this: {question}\nStart your reply with YES or NO on its own line, then your reasons. With NO, say exactly what must change.")
}

/// Make the phase's tasks: one, or one per plan item spread over the role's agents.
fn start_phase(db: &Db, run: &PlaybookRun, pb: &Playbook, idx: usize, all: &[(String, Task)], key: &str) -> Result<bool> {
    let ph = &pb.phases[idx];
    let agents = agent::list(db, &run.ns)?;
    let names = role_agents(pb, &ph.role);
    let crew: Vec<&AgentRecord> = names.iter().filter_map(|n| agents.iter().find(|a| &a.name == n)).collect();
    if crew.is_empty() {
        return set(db, run, "waiting", &format!("{}: there is no agent called {} for the {} role", ph.id, names[0], ph.role));
    }
    // What the earlier phases produced: the latest pass of each.
    let mut earlier = String::new();
    for p in &pb.phases[..idx] {
        let last = all.iter().filter(|(k, _)| phase_of(k) == p.id && !k.contains('/')).map(|(k, _)| round_of(k)).max();
        let done: Vec<&Task> = all
            .iter()
            .filter(|(k, t)| !k.contains('/') && phase_of(k) == p.id && Some(round_of(k)) == last && t.status == "done")
            .map(|(_, t)| t)
            .collect();
        for t in done {
            let what = p.produces.as_deref().map(|f| format!(" ({f})")).unwrap_or_default();
            earlier.push_str(&format!("\n\n### {}{what}\n{}", t.title, clip(&t.result, MAX_CARRIED)));
        }
    }
    let mut brief = header(pb, run, idx);
    if !earlier.is_empty() {
        brief.push_str(&format!("\n\nWhat the earlier phases produced:{earlier}"));
    }
    if !run.notes.is_empty() {
        brief.push_str(&format!("\n\nThe work was sent back to this phase. The reviewer's notes:\n{}", run.notes));
    }
    brief.push_str(&format!(
        "\n\nYour part: {}",
        ph.instructions.as_deref().map(str::trim).filter(|i| !i.is_empty()).unwrap_or("do this phase of the playbook for the request.")
    ));
    if let Some(f) = &ph.produces {
        brief.push_str(&format!("\nWrite {f} with your work, and put its full text in your reply so the next phase gets it."));
    }
    if pb.phases[idx + 1..].iter().any(|p| p.foreach.as_deref() == Some(&format!("{}.tasks", ph.id))) {
        brief.push_str(&format!(
            "\nEnd your reply with the tasks as a list, one line each starting with \"- \", at most {MAX_ITEMS}, each one able to be built on its own."
        ));
    }
    if ph.foreach.is_some() && !run.repo.is_empty() {
        brief.push_str("\nCommit on your own branch and push it.");
    }
    if ph.action.as_deref() == Some("open_pr") {
        let others: Vec<String> = role_agents(pb, &ph.role).into_iter().skip(1).collect();
        if !others.is_empty() {
            brief.push_str(&format!(
                "\nFirst bring in the branches the other agents of your role pushed ({}): fetch, then merge each into your branch.",
                others.join(", ")
            ));
        }
        brief.push_str("\nThen push your branch and open one pull request for the request with gh-api. Put its URL in your reply.");
    }
    let g = ph.gate();
    if let Some(q) = &g.decide {
        brief.push_str(&format!("\n\n{}", verdict_ask(q)));
    }
    let by = if g.approval.is_some() { "user" } else { "kalypso" };
    let verify = g.run.clone().unwrap_or_default();
    let attempts = ph.attempts();
    let items = match ph.foreach.as_deref().and_then(|f| f.strip_suffix(".tasks")) {
        Some(src) => {
            let last = all.iter().filter(|(k, _)| phase_of(k) == src && !k.contains('/')).map(|(k, _)| round_of(k)).max();
            let plan: Vec<&str> = all
                .iter()
                .filter(|(k, t)| !k.contains('/') && phase_of(k) == src && Some(round_of(k)) == last && t.status == "done")
                .map(|(_, t)| t.result.as_str())
                .collect();
            items(&plan.join("\n"))
        }
        None => vec![],
    };
    if items.is_empty() {
        let title = clip(&format!("{}: {}", ph.id, run.request), 120);
        task::create_step(db, &run.ns, &run.plan_id, &crew[0].id, &title, &clip(&brief, MAX_BRIEF), key, by, &verify, attempts)?;
    } else {
        for (n, item) in items.iter().enumerate() {
            let a = crew[n % crew.len()];
            let mine = format!("{brief}\n\nYour task ({} of {}): {item}", n + 1, items.len());
            let title = clip(&format!("{}: {item}", ph.id), 120);
            task::create_step(db, &run.ns, &run.plan_id, &a.id, &title, &clip(&mine, MAX_BRIEF), key, by, &verify, attempts)?;
        }
    }
    set(db, run, "running", &format!("{}: started", ph.id))?;
    Ok(true)
}

/// Follow the Board: each change may finish a phase. Also picks up runs left from before a restart.
pub fn spawn(db: std::sync::Arc<Db>, board: std::sync::Arc<task::Board>) {
    let mut changes = board.subscribe();
    tauri::async_runtime::spawn(async move {
        let live: Vec<String> = db
            .with(|c| {
                let mut st = c.prepare("SELECT DISTINCT ns FROM playbook_runs WHERE status IN ('running', 'waiting')")?;
                let rows = st.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?;
                Ok(rows)
            })
            .unwrap_or_default();
        for ns in live {
            wake(&db, &board, &ns).await;
        }
        loop {
            match changes.recv().await {
                Ok(ns) => wake(&db, &board, &ns).await,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => return,
            }
        }
    });
}

/// Advance the namespace's runs, and hand any new tasks out.
pub async fn wake(db: &Db, board: &task::Board, ns: &str) {
    match advance(db, ns) {
        Ok(true) => {
            board.changed(ns);
            board.pump_waiting(ns).await;
        }
        Ok(false) => {
            // Tasks requeued at a restart wait for their agents to start.
            board.pump_waiting(ns).await;
        }
        Err(e) => tracing::error!(error = %e, ns, "could not move the playbook runs along"),
    }
}

// ---------- the front matter: a small YAML subset ----------

/// Enough YAML for front matter: block maps and lists, `- key: value` items, flow `{}` and `[]`,
/// quoted and plain scalars, `|` and `>` blocks, and `#` comments. Anchors, tags and multi-line
/// plain scalars are not supported.
mod yaml {
    use serde_json::{Map, Value};

    pub fn parse(src: &str) -> Result<Value, String> {
        let mut lines = Vec::new();
        for (n, l) in src.lines().enumerate() {
            let t = l.trim_start_matches(' ');
            if t.starts_with('\t') {
                return Err(format!("line {}: indent with spaces, not tabs", n + 1));
            }
            lines.push((l.len() - t.len(), t.trim_end().to_string()));
        }
        let mut p = P { lines, i: 0 };
        let Some((ind, _)) = p.peek() else { return Ok(Value::Object(Map::new())) };
        let v = p.block(ind)?;
        if p.peek().is_some() {
            return Err(p.err("unexpected indentation"));
        }
        Ok(v)
    }

    struct P {
        lines: Vec<(usize, String)>,
        i: usize,
    }

    fn is_item(t: &str) -> bool {
        t == "-" || t.starts_with("- ")
    }

    impl P {
        fn err(&self, m: &str) -> String {
            format!("line {}: {m}", self.i + 1)
        }

        fn peek(&mut self) -> Option<(usize, String)> {
            while self.lines.get(self.i).is_some_and(|(_, t)| t.is_empty() || t.starts_with('#')) {
                self.i += 1;
            }
            self.lines.get(self.i).cloned()
        }

        fn block(&mut self, ind: usize) -> Result<Value, String> {
            match self.peek() {
                Some((_, t)) if is_item(&t) => self.seq(ind),
                _ => self.map(ind),
            }
        }

        fn map(&mut self, ind: usize) -> Result<Value, String> {
            let mut m = Map::new();
            while let Some((i, t)) = self.peek() {
                if i < ind || (i == ind && is_item(&t)) {
                    break;
                }
                if i > ind {
                    return Err(self.err("unexpected indentation"));
                }
                let (k, rest) = split_key(&t).ok_or_else(|| self.err("expected key: value"))?;
                self.i += 1;
                let v = self.value(ind, &rest)?;
                if m.insert(k.clone(), v).is_some() {
                    return Err(format!("{k} is given twice"));
                }
            }
            Ok(Value::Object(m))
        }

        /// What follows `key:` on a line indented `ind`.
        fn value(&mut self, ind: usize, rest: &str) -> Result<Value, String> {
            let rest = strip_comment(rest).trim().to_string();
            if matches!(rest.as_str(), "|" | "|-" | "|+" | ">" | ">-" | ">+") {
                return Ok(Value::String(self.text(ind, rest.starts_with('>'))));
            }
            if !rest.is_empty() {
                return scalar(&rest);
            }
            match self.peek() {
                Some((i, _)) if i > ind => self.block(i),
                Some((i, t)) if i == ind && is_item(&t) => self.seq(ind),
                _ => Ok(Value::Null),
            }
        }

        /// A `|` (or folded `>`) block: the lines indented more than `ind`.
        fn text(&mut self, ind: usize, fold: bool) -> String {
            let start = self.i;
            while self.lines.get(self.i).is_some_and(|(i, t)| t.is_empty() || *i > ind) {
                self.i += 1;
            }
            let body = &self.lines[start..self.i];
            let base = body.iter().filter(|(_, t)| !t.is_empty()).map(|(i, _)| *i).min().unwrap_or(0);
            let lines: Vec<String> =
                body.iter().map(|(i, t)| if t.is_empty() { String::new() } else { format!("{}{t}", " ".repeat(i - base)) }).collect();
            let s = if fold { lines.join(" ") } else { lines.join("\n") };
            s.trim().to_string()
        }

        fn seq(&mut self, ind: usize) -> Result<Value, String> {
            let mut v = Vec::new();
            while let Some((i, t)) = self.peek() {
                if i != ind || !is_item(&t) {
                    if i > ind {
                        return Err(self.err("unexpected indentation"));
                    }
                    break;
                }
                let after = t[1..].trim_start().to_string();
                let at = ind + (t.len() - after.len());
                if after.is_empty() {
                    self.i += 1;
                    v.push(match self.peek() {
                        Some((j, _)) if j > ind => self.block(j)?,
                        _ => Value::Null,
                    });
                } else if !after.starts_with(['{', '[', '"', '\'']) && split_key(&after).is_some() {
                    // `- key: value` starts a map whose keys line up with `key`.
                    self.lines[self.i] = (at, after);
                    v.push(self.map(at)?);
                } else {
                    self.i += 1;
                    v.push(scalar(strip_comment(&after).trim())?);
                }
            }
            Ok(Value::Array(v))
        }
    }

    /// `key: rest` (or `key:`), split at the first `: ` outside quotes and brackets.
    fn split_key(t: &str) -> Option<(String, String)> {
        let (mut quote, mut depth) = (None, 0i32);
        let b = t.as_bytes();
        for (n, ch) in t.char_indices() {
            match (quote, ch) {
                (Some(q), c) if c == q => quote = None,
                (Some(_), _) => {}
                (None, '"' | '\'') if n == 0 => quote = Some(ch),
                (None, '{' | '[') => depth += 1,
                (None, '}' | ']') => depth -= 1,
                (None, '#') if n == 0 || b[n - 1] == b' ' => return None,
                (None, ':') if depth == 0 && (n + 1 == t.len() || b[n + 1] == b' ') => {
                    let k = unquote(t[..n].trim());
                    return (!k.is_empty()).then(|| (k, t[n + 1..].to_string()));
                }
                _ => {}
            }
        }
        None
    }

    fn unquote(k: &str) -> String {
        match scalar(k) {
            Ok(Value::String(s)) => s,
            _ => k.to_string(),
        }
    }

    /// Cut a `#` comment that isn't inside quotes.
    fn strip_comment(s: &str) -> &str {
        let mut quote = None;
        let b = s.as_bytes();
        for (n, ch) in s.char_indices() {
            match (quote, ch) {
                (Some(q), c) if c == q => quote = None,
                (Some(_), _) => {}
                (None, '"' | '\'') => quote = Some(ch),
                (None, '#') if n == 0 || b[n - 1] == b' ' => return &s[..n],
                _ => {}
            }
        }
        s
    }

    fn scalar(s: &str) -> Result<Value, String> {
        let s = s.trim();
        if s.starts_with(['{', '[']) {
            let cs: Vec<char> = s.chars().collect();
            let mut i = 0;
            let v = flow(&cs, &mut i)?;
            skip_ws(&cs, &mut i);
            if i != cs.len() {
                return Err(format!("unexpected text after {s}"));
            }
            return Ok(v);
        }
        if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
            return serde_json::from_str::<String>(s).map(Value::String).map_err(|e| format!("{s}: {e}"));
        }
        if s.len() >= 2 && s.starts_with('\'') && s.ends_with('\'') {
            return Ok(Value::String(s[1..s.len() - 1].replace("''", "'")));
        }
        Ok(match s {
            "" | "~" | "null" => Value::Null,
            "true" => Value::Bool(true),
            "false" => Value::Bool(false),
            _ => s.parse::<i64>().map(Value::from).unwrap_or_else(|_| Value::String(s.to_string())),
        })
    }

    fn skip_ws(cs: &[char], i: &mut usize) {
        while cs.get(*i).is_some_and(|c| c.is_whitespace()) {
            *i += 1;
        }
    }

    /// A flow value: `{ a: b, c: [d, e] }`, `[…]`, a quoted string, or plain text up to `,` `}` `]`.
    fn flow(cs: &[char], i: &mut usize) -> Result<Value, String> {
        skip_ws(cs, i);
        match cs.get(*i) {
            Some('{') => {
                *i += 1;
                let mut m = Map::new();
                loop {
                    skip_ws(cs, i);
                    if cs.get(*i) == Some(&'}') {
                        *i += 1;
                        return Ok(Value::Object(m));
                    }
                    let start = *i;
                    while cs.get(*i).is_some_and(|c| !matches!(c, ':' | ',' | '}')) {
                        *i += 1;
                    }
                    if cs.get(*i) != Some(&':') {
                        return Err("expected key: value inside { }".into());
                    }
                    let k = unquote(cs[start..*i].iter().collect::<String>().trim());
                    *i += 1;
                    let v = flow(cs, i)?;
                    m.insert(k, v);
                    skip_ws(cs, i);
                    match cs.get(*i) {
                        Some(',') => *i += 1,
                        Some('}') => {}
                        _ => return Err("expected , or } in { }".into()),
                    }
                }
            }
            Some('[') => {
                *i += 1;
                let mut v = Vec::new();
                loop {
                    skip_ws(cs, i);
                    if cs.get(*i) == Some(&']') {
                        *i += 1;
                        return Ok(Value::Array(v));
                    }
                    v.push(flow(cs, i)?);
                    skip_ws(cs, i);
                    match cs.get(*i) {
                        Some(',') => *i += 1,
                        Some(']') => {}
                        _ => return Err("expected , or ] in [ ]".into()),
                    }
                }
            }
            Some(q @ ('"' | '\'')) => {
                let q = *q;
                let start = *i;
                *i += 1;
                while let Some(c) = cs.get(*i) {
                    if *c == '\\' && q == '"' {
                        *i += 2;
                        continue;
                    }
                    *i += 1;
                    if *c == q {
                        if q == '\'' && cs.get(*i) == Some(&'\'') {
                            *i += 1;
                            continue;
                        }
                        return scalar(&cs[start..*i].iter().collect::<String>());
                    }
                }
                Err("a quoted string isn't closed".into())
            }
            Some(_) => {
                let start = *i;
                while cs.get(*i).is_some_and(|c| !matches!(c, ',' | '}' | ']')) {
                    *i += 1;
                }
                scalar(&cs[start..*i].iter().collect::<String>())
            }
            None => Err("a { or [ isn't closed".into()),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::parse;
        use serde_json::json;

        #[test]
        fn reads_the_front_matter_shapes_playbooks_use() {
            let src = r#"
name: feature   # a comment
description: "Build: a feature"
roles:
  planner:  { agent: planner }
  reviewer: { model: claude-opus-5-5, tools: [read, comment] }
phases:
  - id: spec
    gate: { approval: human }
  - id: implement
    gate: { run: "npm test && npm run lint" }
    max_attempts: 3
    instructions: |
      Line one.
        Indented.
  -
    id: last
tags:
- a
- 'it''s'
"#;
            let v = parse(src).unwrap();
            assert_eq!(
                v,
                json!({
                    "name": "feature",
                    "description": "Build: a feature",
                    "roles": { "planner": { "agent": "planner" }, "reviewer": { "model": "claude-opus-5-5", "tools": ["read", "comment"] } },
                    "phases": [
                        { "id": "spec", "gate": { "approval": "human" } },
                        { "id": "implement", "gate": { "run": "npm test && npm run lint" }, "max_attempts": 3, "instructions": "Line one.\n  Indented." },
                        { "id": "last" }
                    ],
                    "tags": ["a", "it's"]
                })
            );
        }

        #[test]
        fn says_where_it_went_wrong() {
            assert!(parse("a: 1\n   b: 2").unwrap_err().contains("line 2"));
            assert!(parse("a: { b: 1").is_err());
            assert!(parse("a: 1\na: 2").unwrap_err().contains("twice"));
            assert!(parse("\ta: 1").unwrap_err().contains("tabs"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Db {
        let db = Db::open_in_memory().unwrap();
        db.with(|c| {
            Ok(c.execute_batch(
                "INSERT INTO namespaces (id, name) VALUES ('work','work');
                 INSERT INTO sandboxes (id, ns, name, runtime, image, cpu, mem_mb, network) VALUES ('sb-1','work','box','fake','alpine',1,512,'isolated');",
            )?)
        })
        .unwrap();
        db
    }

    fn agent(db: &Db, name: &str) -> AgentRecord {
        let new = NewAgent {
            name: name.into(),
            role: None,
            runtime: "command".into(),
            model: None,
            sandbox_id: Some("sb-1".into()),
            command: Some("true".into()),
            max_turns: None,
            restart: None,
            max_restarts: None,
            repo: None,
            repo_account: None,
            effort: None,
        };
        agent::create(db, "work", new).unwrap()
    }

    /// Start a run without the container engine: the agents exist already.
    fn run(db: &Db, content: &str, source: &str) -> PlaybookRun {
        let p = info(db, "work", source, content).unwrap();
        let rt = crate::sandbox::Runtime::with(vec![]);
        tauri::async_runtime::block_on(start(db, &rt, "work", &p, &BTreeMap::new(), "Add rate limiting to the API", "", "user")).unwrap()
    }

    /// The agent finishes a task the way the Board records it.
    fn finish(db: &Db, t: &Task, status: &str, result: &str) {
        db.with(|c| {
            Ok(c.execute(
                "UPDATE tasks SET status = ?2, result = ?3, status_note = ?4, attempts = attempts + 1 WHERE id = ?1",
                (&t.id, status, result, if status == "failed" { "check failed after 3 attempts" } else { "" }),
            )?)
        })
        .unwrap();
    }

    fn current(db: &Db, r: &PlaybookRun) -> (PlaybookRun, Vec<Task>) {
        advance(db, "work").unwrap();
        let r = get(db, "work", &r.id).unwrap();
        let tasks = r.phases.iter().find(|p| p.id == r.phase).map(|p| p.tasks.clone()).unwrap_or_default();
        (r, tasks)
    }

    fn crew(db: &Db) {
        for n in ["planner", "coder", "coder-2", "reviewer"] {
            agent(db, n);
        }
    }

    #[test]
    fn the_built_in_playbooks_are_valid() {
        let all = list(&db(), "work").unwrap();
        let names: Vec<&str> = all.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["feature", "bugfix", "refactor", "pr-review", "research", "debug", "pentest"]);
        assert!(all.iter().all(|p| p.error.is_empty() && p.approved), "{all:?}");
    }

    #[test]
    fn checks_what_a_playbook_says() {
        let pb = |front: &str| parse(&format!("---\nname: x\nroles:\n  a: {{ agent: a }}\n{front}\n---\nrules"));
        assert!(pb("phases:\n  - id: p\n    role: a").is_ok());
        let err = |front: &str| pb(front).unwrap_err().to_string();
        assert!(pb("phases:\n  - id: p\n    role: b").is_ok(), "b comes from .kalypso/agents/b.md");
        assert!(err("phases:\n  - id: p\n    role: ../b").contains("role names"));
        assert!(err("phases:\n  - id: p\n    role: a\n    on_fail: q").contains("on_fail"));
        assert!(err("phases:\n  - id: p\n    role: a\n    gate: { run: x, decide: y }").contains("one gate"));
        assert!(err("phases:\n  - id: p\n    role: a\n    foreach: later.tasks").contains("foreach"));
        assert!(err("phases:\n  - id: p\n    role: a\n    max_attempt: 3").contains("unknown field"));
        assert!(err("phases:\n  - id: p\n    role: a\n    action: deploy").contains("open_pr"));
        assert!(parse("no front matter").is_err());
    }

    #[test]
    fn helpers_read_verdicts_and_plans() {
        assert!(says_yes("YES\nlooks good"));
        assert!(says_yes("**Yes.** Ready."));
        assert!(!says_yes("NO\nthe tests are missing"));
        assert!(!says_yes("Yesterday it broke"));
        assert_eq!(items("Plan:\n- a\n  - nested\n* b\n1. c\n2) d\n\ntext"), ["a", "b", "c", "d"]);
    }

    #[test]
    fn the_feature_playbook_goes_from_spec_to_pull_request() {
        let db = db();
        crew(&db);
        let r = run(&db, BUILT_IN[0], SOURCE_BUILT_IN);
        let (r, t) = current(&db, &r);
        assert_eq!((r.phase.as_str(), t.len(), t[0].created_by.as_str()), ("spec", 1, "user"), "the spec waits for a person");

        // Approved on the Board: the plan phase starts.
        finish(&db, &t[0], "review", "spec.md: limit each key to 100 requests a minute");
        let (r, _) = current(&db, &r);
        assert_eq!((r.status.as_str(), r.phase.as_str()), ("waiting", "spec"));
        task::review(&db, "work", &t[0].id, true, "").unwrap();
        let (r, t) = current(&db, &r);
        assert_eq!(r.phase, "plan");
        assert!(t[0].description.contains("100 requests a minute"), "the spec is passed on");
        assert!(t[0].description.contains("starting with \"- \""), "asked for a task list");

        // Two tasks, one for each coder, with the test gate.
        finish(&db, &t[0], "done", "Tasks:\n- Add the limiter middleware\n- Add the 429 response and its test");
        let (r, t) = current(&db, &r);
        assert_eq!(r.phase, "implement");
        let coders: Vec<String> = t.iter().map(|t| agent::get(&db, "work", &t.agent_id).unwrap().name).collect();
        assert_eq!(coders, ["coder", "coder-2"]);
        assert!(t.iter().all(|t| t.verify == "npm test" && t.max_attempts == 3));

        // The reviewer says no: back to implement, with the notes.
        for x in &t {
            finish(&db, x, "done", "built it");
        }
        let (r, rev) = current(&db, &r);
        assert_eq!(r.phase, "review");
        finish(&db, &rev[0], "done", "NO\nThe 429 has no Retry-After header.");
        let (r, t) = current(&db, &r);
        assert_eq!((r.phase.as_str(), t.len(), r.loops), ("implement", 2, 1));
        assert!(t[0].description.contains("Retry-After"), "{}", t[0].description);

        // Then yes, and the pull request.
        for x in &t {
            finish(&db, x, "done", "added the header");
        }
        let (r, rev) = current(&db, &r);
        finish(&db, &rev[0], "done", "YES\nGood to go.");
        let (r, t) = current(&db, &r);
        assert_eq!(r.phase, "ship");
        assert!(t[0].description.contains("open one pull request") && t[0].description.contains("coder-2"));
        finish(&db, &t[0], "done", "https://github.com/acme/api/pull/7");
        let (r, _) = current(&db, &r);
        assert_eq!(r.status, "done");
    }

    #[test]
    fn a_failing_gate_waits_for_the_user_who_can_retry() {
        let db = db();
        crew(&db);
        let pb = "---\nname: t\nroles:\n  coder: {}\nphases:\n  - id: fix\n    role: coder\n    gate: { run: npm test }\n    max_attempts: 3\n---\n";
        let r = run(&db, pb, SOURCE_NAMESPACE);
        let (_, t) = current(&db, &r);
        assert_eq!((t[0].verify.as_str(), t[0].max_attempts), ("npm test", 3), "the Board retries up to max_attempts");
        finish(&db, &t[0], "failed", "");
        let (r, _) = current(&db, &r);
        assert_eq!(r.status, "waiting");
        assert!(r.note.contains("Retry it on the Board"), "{}", r.note);
        task::retry(&db, "work", &t[0].id, "you").unwrap();
        let (r, _) = current(&db, &r);
        assert_eq!((r.status.as_str(), r.phase.as_str()), ("running", "fix"));
    }

    #[test]
    fn a_review_gate_asks_another_role() {
        let db = db();
        crew(&db);
        let pb = "---\nname: t\nroles:\n  coder: {}\n  reviewer: {}\nphases:\n  - id: fix\n    role: coder\n    gate: { review: reviewer }\n    on_fail: fix\n    max_attempts: 2\n---\n";
        let r = run(&db, pb, SOURCE_NAMESPACE);
        let (_, t) = current(&db, &r);
        finish(&db, &t[0], "done", "fixed");
        let (_, t) = current(&db, &r);
        let check = t.last().unwrap();
        assert_eq!(agent::get(&db, "work", &check.agent_id).unwrap().name, "reviewer");
        finish(&db, check, "done", "NO\nmissing test");
        let (r, t) = current(&db, &r);
        assert_eq!((r.loops, t.len()), (1, 1));
        assert!(t[0].description.contains("missing test"));
        // Out of passes: it waits for the user.
        finish(&db, &t[0], "done", "fixed again");
        let (_, t) = current(&db, &r);
        finish(&db, t.last().unwrap(), "done", "NO\nstill no test");
        let (r, _) = current(&db, &r);
        assert_eq!(r.status, "waiting");
    }

    #[test]
    fn a_gate_that_sends_work_to_an_earlier_phase_stops_after_max_attempts() {
        let db = db();
        crew(&db);
        let pb = "---\nname: t\nroles:\n  coder: {}\n  reviewer: {}\nphases:\n  - id: build\n    role: coder\n  - id: check\n    role: reviewer\n    gate: { decide: ready? }\n    on_fail: build\n    max_attempts: 2\n---\n";
        let r = run(&db, pb, SOURCE_NAMESPACE);
        for pass in 1..=2 {
            let (_, t) = current(&db, &r);
            finish(&db, &t[0], "done", "built");
            let (r2, t) = current(&db, &r);
            assert_eq!(r2.phase, "check");
            finish(&db, &t[0], "done", "NO\nnot yet");
            let (r2, _) = current(&db, &r);
            if pass == 1 {
                assert_eq!((r2.phase.as_str(), r2.status.as_str()), ("build", "running"));
            } else {
                assert_eq!((r2.phase.as_str(), r2.status.as_str()), ("check", "waiting"), "{}", r2.note);
                assert!(r2.note.contains("after 2 passes"), "{}", r2.note);
            }
        }
    }

    #[test]
    fn repository_names_cannot_climb_out_of_the_api_path() {
        assert!(valid_repo("acme/api"));
        assert!(!valid_repo("../api") && !valid_repo("acme/..") && !valid_repo("acme/."));
    }

    #[test]
    fn a_repository_playbook_runs_only_once_that_version_is_approved() {
        let db = db();
        crew(&db);
        let source = "repo:acme/api";
        let content = "---\nname: t\nroles:\n  coder: {}\nphases:\n  - id: a\n    role: coder\n---\n";
        let p = info(&db, "work", source, content).unwrap();
        assert!(!p.approved);
        let rt = crate::sandbox::Runtime::with(vec![]);
        let err = tauri::async_runtime::block_on(start(&db, &rt, "work", &p, &BTreeMap::new(), "go", "", "user")).unwrap_err();
        assert!(err.to_string().contains("isn't approved"), "{err}");
        approve(&db, "work", source, content).unwrap();
        assert!(info(&db, "work", source, content).unwrap().approved);
        let changed = content.replace("id: a", "id: b");
        assert!(!info(&db, "work", source, &changed).unwrap().approved, "a new version needs a new yes");
        let p = info(&db, "work", source, content).unwrap();
        assert!(tauri::async_runtime::block_on(start(&db, &rt, "work", &p, &BTreeMap::new(), "go", "", "user")).is_ok());
    }

    #[test]
    fn agent_files_are_used_only_once_the_user_approved_them() {
        let db = db();
        crew(&db);
        let p =
            info(&db, "work", SOURCE_BUILT_IN, "---\nname: t\nroles:\n  coder: {}\nphases:\n  - id: a\n    role: coder\n---\n").unwrap();
        let files = BTreeMap::from([("planner".to_string(), "---\nname: planner\n---\nYou plan.".to_string())]);
        let rt = crate::sandbox::Runtime::with(vec![]);
        let err = tauri::async_runtime::block_on(start(&db, &rt, "work", &p, &files, "go", "", "user")).unwrap_err();
        assert!(err.to_string().contains("planner") && err.to_string().contains("aren't approved"), "{err}");
        assert!(!agent_files(&db, "work", &files).unwrap().approved);
        approve_files(&db, "work", &files, "user").unwrap();
        assert!(files_approved(&db, "work", &files).unwrap());
        let changed = BTreeMap::from([("planner".to_string(), "---\nname: planner\n---\nYou plan badly.".to_string())]);
        assert!(!files_approved(&db, "work", &changed).unwrap(), "a changed file needs a new yes");
        assert!(files_approved(&db, "work", &BTreeMap::new()).unwrap());
        assert!(tauri::async_runtime::block_on(start(&db, &rt, "work", &p, &files, "go", "", "user")).is_ok());
    }

    #[test]
    fn a_restart_resumes_the_run_at_the_same_phase() {
        let db = db();
        agent(&db, "researcher");
        let r = run(&db, BUILT_IN[4], SOURCE_BUILT_IN);
        let (_, t) = current(&db, &r);
        finish(&db, &t[0], "done", "the question");
        let (_, t) = current(&db, &r);
        db.with(|c| Ok(c.execute("UPDATE tasks SET status = 'running', started_at = CURRENT_TIMESTAMP WHERE id = ?1", [&t[0].id])?))
            .unwrap();
        // KALYPSO quits and opens again.
        task::reset_after_restart(&db).unwrap();
        let (r, t2) = current(&db, &r);
        assert_eq!((r.phase.as_str(), r.status.as_str()), ("sources", "running"));
        assert_eq!((t2[0].id.as_str(), t2[0].status.as_str()), (t[0].id.as_str(), "queued"));
        assert_eq!(t2[0].max_attempts, t[0].max_attempts + 1, "the cut-short attempt doesn't count");
    }

    #[test]
    fn agents_are_made_before_the_run_starts() {
        let db = db();
        let pb = "---\nname: t\nroles:\n  coder: {}\nphases:\n  - id: a\n    role: coder\n---\n";
        let p = info(&db, "work", SOURCE_NAMESPACE, pb).unwrap();
        // No engine to make the agent in.
        let rt = crate::sandbox::Runtime::with(vec![]);
        assert!(tauri::async_runtime::block_on(start(&db, &rt, "work", &p, &BTreeMap::new(), "go", "", "user")).is_err());
        assert!(runs(&db, "work").unwrap().is_empty());
    }

    #[test]
    fn a_role_not_in_the_playbook_comes_from_its_agent_file() {
        let db = db();
        let pb =
            parse("---\nname: t\nroles:\n  coder: {}\nphases:\n  - id: a\n    role: planner\n  - id: b\n    role: coder\n---\n").unwrap();
        let none = BTreeMap::new();
        let err = missing_agents(&pb, &[], &none).unwrap_err().to_string();
        assert!(err.contains(".kalypso/agents/planner.md"), "{err}");
        let files = BTreeMap::from([("planner".to_string(), "---\nname: planner\nmodel: openai/gpt-5\n---\nYou plan.".to_string())]);
        let m = missing_agents(&pb, &[], &files).unwrap();
        assert_eq!(
            m.iter().map(|(n, r, f)| (n.as_str(), r.as_str(), f.is_some())).collect::<Vec<_>>(),
            [("planner", "planner", true), ("coder", "coder", false)]
        );
        assert_eq!(file_model(m[0].2.unwrap()).as_deref(), Some("openai/gpt-5"));
        assert_eq!(file_model("---\nname: x\nmodel: sonnet\n---\nhi"), None, "a Claude Code alias leaves the model to KALYPSO");
        let long = BTreeMap::from([("planner".to_string(), "x".repeat(crate::prompts::MAX_PROMPT + 1))]);
        assert!(missing_agents(&pb, &[], &long).unwrap_err().to_string().contains("too long"), "refused before any agent is made");
        // An agent called planner does as well as a file.
        let existing = [agent(&db, "planner")];
        assert_eq!(missing_agents(&pb, &existing, &none).unwrap().len(), 1);
    }

    #[test]
    fn skipping_a_phase_moves_on_and_is_kept() {
        let db = std::sync::Arc::new(db());
        crew(&db);
        let pb = "---\nname: t\nroles:\n  coder: {}\nphases:\n  - id: a\n    role: coder\n  - id: b\n    role: coder\n---\n";
        let r = run(&db, pb, SOURCE_NAMESPACE);
        let (_, t) = current(&db, &r);
        let sup = crate::agent::supervisor::Supervisor::new(
            db.clone(),
            std::sync::Arc::new(crate::vault::Vault::ephemeral()),
            crate::sandbox::Runtime::none(),
        );
        let board = task::Board::new(db.clone(), sup);
        let r = tauri::async_runtime::block_on(skip(&db, &board, "work", &r.id, "you")).unwrap();
        assert_eq!(r.phase, "b");
        assert_eq!(task::get(&db, "work", &t[0].id).unwrap().status, "failed", "its task is cancelled");
        let (r, t) = current(&db, &r);
        assert_eq!((r.phase.as_str(), t.len()), ("b", 1));
        assert!(r.phases[0].skipped && !r.phases[1].skipped);
        // The last phase: the run ends.
        let r = tauri::async_runtime::block_on(skip(&db, &board, "work", &r.id, "you")).unwrap();
        assert_eq!(r.status, "done");
        assert!(tauri::async_runtime::block_on(skip(&db, &board, "work", &r.id, "you")).is_err(), "a finished run has nothing to skip");
        let logged: i64 =
            db.with(|c| Ok(c.query_row("SELECT COUNT(*) FROM audit_log WHERE action = 'playbook.skip'", [], |r| r.get(0))?)).unwrap();
        assert_eq!(logged, 2);
    }

    #[test]
    fn imports_claude_code_skills_commands_and_agents_md() {
        let db = db();
        let coder = agent(&db, "coder");
        let made =
            import_file(&db, "work", "skill", "", "---\nname: release-notes\ndescription: Writing release notes\n---\nSteps").unwrap();
        assert_eq!(made, "the skill release-notes");
        assert_eq!(import_file(&db, "work", "command", "/Review-PR.md", "Review the PR $ARGUMENTS").unwrap(), "the skill review-pr");
        let s = crate::skills::list(&db, "work").unwrap();
        assert!(s.iter().all(|s| s.scope == "all"));
        assert!(s.iter().any(|s| s.description == "Follow this when asked to run /review-pr."));
        assert_eq!(import_file(&db, "work", "agents-md", "", "Small commits.").unwrap(), "the instruction AGENTS.md");
        let p = crate::prompts::list(&db, "work").unwrap();
        assert_eq!((p[0].kind.as_str(), p[0].agents.clone()), ("instruction", vec![coder.id]));
        assert!(import_file(&db, "work", "agents-md", "", "Squash commits.").is_ok(), "a second import replaces the first");
        let p = crate::prompts::list(&db, "work").unwrap();
        assert_eq!((p.len(), p[0].content.as_str()), (1, "Squash commits."));
        assert!(import_file(&db, "work", "command", "", "x").is_err());
        assert!(import_file(&db, "work", "rule", "", "x").is_err());
    }

    #[test]
    fn a_claude_code_subagent_file_parts() {
        let file = "---\nname: code-reviewer\ndescription: Reviews code for bugs\ntools: Read, Grep\nmodel: opus\n---\nYou review code carefully.\n";
        assert_eq!(crate::skills::front_matter(file), (Some("code-reviewer".into()), Some("Reviews code for bugs".into())));
        assert_eq!(split_front(file).unwrap().1.trim(), "You review code carefully.");
    }
}
