//! Skills (#24): a `SKILL.md` (instructions, and when to use them) that agents can pick up.
//!
//! Skills are kept per namespace and go to every agent, chosen agents, or kalypso only. At each
//! start the supervisor writes an agent's skills to its sandbox's host folder, mounted read-only at
//! [`SANDBOX_DIR`], and passes their names in `KALYPSO_SKILLS` (the whole skills, capped, where a
//! provider can't mount it); the Claude runner copies them where the SDK discovers skills and
//! enables exactly those, and the OpenAI-compatible runner lists them in its instructions with a
//! path to open them. A skill's files are readable by the
//! agent, so they must never hold secrets.
//!
//! A skill can also be installed from a folder or a git repository ([`lookup`], [`install`]): every
//! file in its folder goes with it, and [`updates`] compares it with its source again.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use base64::Engine;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use rusqlite::OptionalExtension;

use crate::agent::AgentRecord;
use crate::error::{KalypsoError, Result};
use crate::store::Db;

const SCOPES: &[&str] = &["all", "chosen", "master"];
/// The largest SKILL.md.
const MAX_SKILL: usize = 100 * 1024;
/// The most an agent is handed in `KALYPSO_SKILLS` where its sandbox has no skills mount: Linux
/// takes up to 128 KB in one environment variable.
const MAX_PER_AGENT: usize = 120 * 1024;
/// Where a sandbox sees its skills, read-only: `<name>/SKILL.md` and the skill's other files.
pub const SANDBOX_DIR: &str = "/opt/kalypso/skills";
static ROOT: OnceLock<PathBuf> = OnceLock::new();

/// Set once at startup: the host folder holding each sandbox's skills folder.
pub fn init_root(dir: PathBuf) {
    let _ = ROOT.set(dir);
}

/// The host folder mounted at [`SANDBOX_DIR`] in a sandbox; it exists only if the sandbox was
/// made with the mount.
pub fn host_dir(ns: &str, id: &str) -> Option<PathBuf> {
    ROOT.get().map(|r| r.join(ns).join(id))
}

/// Make a sandbox's skills folder, for a provider to mount read-only at [`SANDBOX_DIR`].
pub fn mount_source(ns: &str, id: &str) -> Result<Option<String>> {
    let Some(dir) = host_dir(ns, id) else { return Ok(None) };
    std::fs::create_dir_all(&dir)?;
    readable(&dir, true)?;
    Ok(Some(dir.display().to_string()))
}

/// Open to every user: agents run as other users, which rootless engines map to other host uids.
fn readable(_p: &Path, _dir: bool) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(_p, std::fs::Permissions::from_mode(if _dir { 0o755 } else { 0o644 }))?;
    }
    Ok(())
}
/// The most files looked at in a folder or repository.
const MAX_FILES: usize = 5000;
const GIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

#[derive(Debug, Clone, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct Skill {
    pub id: String,
    pub ns: String,
    pub name: String,
    /// When to use it, from the SKILL.md front matter or typed in.
    pub description: String,
    /// The SKILL.md.
    pub content: String,
    /// Where it came from: a URL, a file name, or empty.
    pub source: String,
    /// "all", "chosen" or "master".
    pub scope: String,
    pub agents: Vec<String>,
    pub enabled: bool,
    pub updated_at: String,
    /// The other files in its folder, handed to agents with it.
    pub files: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, TS)]
#[ts(export)]
pub struct SkillInput {
    #[serde(default)]
    #[ts(optional)]
    pub id: Option<String>,
    /// Absent: taken from the SKILL.md front matter (`name:`).
    #[serde(default)]
    #[ts(optional)]
    pub name: Option<String>,
    #[serde(default)]
    #[ts(optional)]
    pub description: Option<String>,
    pub content: String,
    #[serde(default)]
    #[ts(optional)]
    pub source: Option<String>,
    #[serde(default)]
    #[ts(optional)]
    pub scope: Option<String>,
    #[serde(default)]
    #[ts(optional)]
    pub agents: Option<Vec<String>>,
    #[serde(default)]
    #[ts(optional)]
    pub enabled: Option<bool>,
}

/// `name:` and `description:` from a SKILL.md's front matter (`---` … `---`), if present.
pub fn front_matter(content: &str) -> (Option<String>, Option<String>) {
    let mut lines = content.lines();
    if lines.next().map(str::trim) != Some("---") {
        return (None, None);
    }
    let (mut name, mut description) = (None, None);
    let lines: Vec<&str> = lines.take_while(|l| l.trim() != "---").collect();
    for (i, line) in lines.iter().enumerate() {
        if let Some((k, v)) = line.split_once(':') {
            let mut v = v.trim().trim_matches('"').trim_matches('\'').to_string();
            // A YAML block (`>` or `|`): the indented lines under it.
            if matches!(v.as_str(), ">" | "|" | ">-" | "|-" | ">+" | "|+") {
                v = lines[i + 1..].iter().take_while(|l| l.starts_with([' ', '\t'])).map(|l| l.trim()).collect::<Vec<_>>().join(" ");
            }
            match k.trim() {
                "name" if !v.is_empty() => name = Some(v),
                "description" if !v.is_empty() => description = Some(v),
                _ => {}
            }
        }
    }
    (name, description)
}

const COLS: &str = "id, ns, name, description, content, source, scope, enabled, updated_at,
     (SELECT group_concat(agent_id) FROM agent_skills WHERE skill_id = skills.id), files";

fn row(r: &rusqlite::Row) -> rusqlite::Result<Skill> {
    Ok(Skill {
        id: r.get(0)?,
        ns: r.get(1)?,
        name: r.get(2)?,
        description: r.get(3)?,
        content: r.get(4)?,
        source: r.get(5)?,
        scope: r.get(6)?,
        enabled: r.get::<_, i64>(7)? != 0,
        updated_at: r.get(8)?,
        agents: r.get::<_, Option<String>>(9)?.map(|s| s.split(',').map(str::to_string).collect()).unwrap_or_default(),
        files: packed_paths(&r.get::<_, String>(10)?),
    })
}

/// The paths in a skill's packed files (`[{"path", …}]`).
fn packed_paths(packed: &str) -> Vec<String> {
    let all: Vec<serde_json::Value> = serde_json::from_str(packed).unwrap_or_default();
    all.iter().filter_map(|f| f["path"].as_str().map(str::to_string)).collect()
}

/// A skill's other files as stored: `[{"path", "text"|"base64"}]`.
fn files_of(db: &Db, id: &str) -> Result<String> {
    db.with(|c| Ok(c.query_row("SELECT files FROM skills WHERE id = ?1", [id], |r| r.get(0))?))
}

pub fn list(db: &Db, ns: &str) -> Result<Vec<Skill>> {
    db.with(|c| {
        let mut st = c.prepare(&format!("SELECT {COLS} FROM skills WHERE ns = ?1 ORDER BY name"))?;
        let rows = st.query_map([ns], row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

pub fn get(db: &Db, ns: &str, id: &str) -> Result<Skill> {
    db.with(|c| Ok(c.query_row(&format!("SELECT {COLS} FROM skills WHERE ns = ?1 AND id = ?2"), [ns, id], row).optional()?))?
        .ok_or_else(|| KalypsoError::NotFound(format!("skill {id}")))
}

/// Skill names are folder names: lowercase letters, digits and dashes.
fn check_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && name.chars().next().is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if ok {
        Ok(())
    } else {
        Err(KalypsoError::Invalid("name the skill with lowercase letters, digits and dashes, like release-notes".into()))
    }
}

pub fn save(db: &Db, ns: &str, input: SkillInput) -> Result<Skill> {
    store(db, ns, input, None)
}

/// Save a skill; `files` replaces its other files, `None` keeps the ones it has.
fn store(db: &Db, ns: &str, input: SkillInput, files: Option<&str>) -> Result<Skill> {
    let content = input.content.replace("\r\n", "\n");
    if content.trim().is_empty() {
        return Err(KalypsoError::Invalid("paste or upload the skill's SKILL.md".into()));
    }
    if content.len() > MAX_SKILL {
        return Err(KalypsoError::Invalid(format!("a SKILL.md can be up to {} KB", MAX_SKILL / 1024)));
    }
    let (fm_name, fm_desc) = front_matter(&content);
    let name = input.name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty()).or(fm_name).unwrap_or_default();
    check_name(&name)?;
    let description = input.description.map(|d| d.trim().to_string()).filter(|d| !d.is_empty()).or(fm_desc).unwrap_or_default();
    if description.is_empty() {
        return Err(KalypsoError::Invalid(
            "say when the skill should be used (its description), so agents know when to reach for it".into(),
        ));
    }
    let scope = input.scope.unwrap_or_else(|| "chosen".into());
    if !SCOPES.contains(&scope.as_str()) {
        return Err(KalypsoError::Invalid("who gets it: all agents, chosen agents, or kalypso only".into()));
    }
    let agents = input.agents.unwrap_or_default();
    let ns_agents: Vec<String> = crate::agent::list(db, ns)?.into_iter().map(|a| a.id).collect();
    if let Some(bad) = agents.iter().find(|a| !ns_agents.contains(a)) {
        return Err(KalypsoError::Invalid(format!("agent {bad} isn't in {ns}")));
    }
    let id = match &input.id {
        Some(id) => get(db, ns, id)?.id,
        None => crate::vault::new_id("skill"),
    };
    let written = db.with(|c| {
        c.execute(
            "INSERT INTO skills (id, ns, name, description, content, source, scope, enabled, files)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, COALESCE(?9, '[]'))
             ON CONFLICT (id) DO UPDATE SET name = excluded.name, description = excluded.description, content = excluded.content,
               source = excluded.source, scope = excluded.scope, enabled = excluded.enabled,
               files = COALESCE(?9, files), updated_at = CURRENT_TIMESTAMP",
            rusqlite::params![
                id,
                ns,
                name,
                description,
                content,
                input.source.unwrap_or_default(),
                scope,
                input.enabled.unwrap_or(true),
                files
            ],
        )?;
        c.execute("DELETE FROM agent_skills WHERE skill_id = ?1", [&id])?;
        if scope == "chosen" {
            for a in &agents {
                c.execute("INSERT OR IGNORE INTO agent_skills (skill_id, agent_id) VALUES (?1, ?2)", (&id, a))?;
            }
        }
        Ok(())
    });
    match written {
        Err(KalypsoError::Db(rusqlite::Error::SqliteFailure(e, _))) if e.code == rusqlite::ErrorCode::ConstraintViolation => {
            return Err(KalypsoError::Conflict(format!("skill {name} in {ns}")));
        }
        r => r?,
    }
    db.audit(Some(ns), "user", if input.id.is_some() { "skill.update" } else { "skill.create" }, &name)?;
    get(db, ns, &id)
}

pub fn delete(db: &Db, ns: &str, id: &str) -> Result<()> {
    let s = get(db, ns, id)?;
    db.with(|c| Ok(c.execute("DELETE FROM skills WHERE id = ?1", [id])?))?;
    db.audit(Some(ns), "user", "skill.delete", &s.name)
}

/// Give one agent a skill, or take it away, without touching anyone else's.
pub fn assign(db: &Db, ns: &str, id: &str, agent_id: &str, on: bool) -> Result<Skill> {
    let s = get(db, ns, id)?;
    crate::agent::get(db, ns, agent_id)?;
    if s.scope != "chosen" {
        return Err(KalypsoError::Invalid(format!(
            "{} goes to {}; change who gets it in Toolkit",
            s.name,
            if s.scope == "all" { "every agent" } else { "kalypso only" }
        )));
    }
    db.with(|c| {
        if on {
            c.execute("INSERT OR IGNORE INTO agent_skills (skill_id, agent_id) VALUES (?1, ?2)", (id, agent_id))?;
        } else {
            c.execute("DELETE FROM agent_skills WHERE skill_id = ?1 AND agent_id = ?2", (id, agent_id))?;
        }
        Ok(())
    })?;
    get(db, ns, id)
}

/// The skills an agent gets: enabled, and meant for it.
pub fn for_agent(db: &Db, a: &AgentRecord) -> Result<Vec<Skill>> {
    Ok(list(db, &a.ns)?
        .into_iter()
        .filter(|s| s.enabled)
        .filter(|s| match s.scope.as_str() {
            "all" => true,
            "master" => a.master,
            _ => s.agents.contains(&a.id),
        })
        .collect())
}

/// What the runner receives. With `mount` (the sandbox's skills folder), the skills are written
/// there and it gets `[{"name", "description"}]`; without, `[{"name", "description", "content",
/// "files"}]`, within the per-agent size cap.
pub fn bundle_for(db: &Db, a: &AgentRecord, mount: Option<&Path>) -> Result<String> {
    if let Some(dir) = mount {
        return write_mount(db, a, dir);
    }
    let mut total = 0;
    let mut out = Vec::new();
    for s in for_agent(db, a)? {
        let files: serde_json::Value = serde_json::from_str(&files_of(db, &s.id)?).unwrap_or_default();
        let entry = serde_json::json!({ "name": s.name, "description": s.description, "content": s.content, "files": files });
        let size = entry.to_string().len();
        if total + size > MAX_PER_AGENT {
            tracing::warn!(agent = %a.name, skill = %s.name, "skills past the size cap are left out");
            continue;
        }
        total += size;
        out.push(entry);
    }
    Ok(serde_json::Value::Array(out).to_string())
}

/// Empty `dir`, then write the agent's skills into it, one folder each.
// shortcut: two agents starting at once in one sandbox can see each other's skills folder half
// written; runners copy it when they start, so give agents their own sandboxes if that matters.
fn write_mount(db: &Db, a: &AgentRecord, dir: &Path) -> Result<String> {
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        if e.file_type()?.is_dir() {
            std::fs::remove_dir_all(e.path())?;
        } else {
            std::fs::remove_file(e.path())?;
        }
    }
    let mut out = Vec::new();
    for s in for_agent(db, a)? {
        if check_name(&s.name).is_err() {
            continue;
        }
        let home = dir.join(&s.name);
        std::fs::create_dir(&home)?;
        readable(&home, true)?;
        std::fs::write(home.join("SKILL.md"), &s.content)?;
        readable(&home.join("SKILL.md"), false)?;
        let files: Vec<serde_json::Value> = serde_json::from_str(&files_of(db, &s.id)?).unwrap_or_default();
        for f in files {
            let rel = Path::new(f["path"].as_str().unwrap_or(""));
            // Never outside the skill's folder.
            if rel.as_os_str().is_empty() || !rel.components().all(|c| matches!(c, Component::Normal(_))) {
                continue;
            }
            let bytes = match (f["text"].as_str(), f["base64"].as_str()) {
                (Some(t), _) => t.as_bytes().to_vec(),
                (_, Some(b)) => match base64::engine::general_purpose::STANDARD.decode(b) {
                    Ok(b) => b,
                    Err(_) => continue,
                },
                _ => continue,
            };
            let file = home.join(rel);
            let mut parent = home.clone();
            for c in rel.parent().into_iter().flat_map(Path::components) {
                parent.push(c);
                if !parent.is_dir() {
                    std::fs::create_dir(&parent)?;
                    readable(&parent, true)?;
                }
            }
            std::fs::write(&file, bytes)?;
            readable(&file, false)?;
        }
        out.push(serde_json::json!({ "name": s.name, "description": s.description }));
    }
    Ok(serde_json::Value::Array(out).to_string())
}

// ---------- Installing from a folder or a git repository ----------

/// The skills in a folder or a repository, ready to install.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct SkillLookup {
    /// The folder's full path, or the git URL.
    pub source: String,
    /// The exact commit read, so an install never changes under you; "" for a folder.
    pub sha: String,
    /// The README at its top, if it has one.
    pub readme: String,
    pub skills: Vec<FoundSkill>,
    /// Skills that can't be installed, and why.
    pub skipped: Vec<String>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct FoundSkill {
    /// The folder holding its SKILL.md, "" for the top.
    pub path: String,
    pub name: String,
    pub description: String,
    /// The SKILL.md.
    pub content: String,
    /// The README in its folder, if it has one.
    pub readme: String,
    /// Its other files, all handed to agents with it.
    pub files: Vec<String>,
    #[serde(skip)]
    #[ts(skip)]
    packed: String,
}

/// A skill installed from a folder or repository whose source has changed.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct SkillUpdate {
    pub id: String,
    pub name: String,
    /// The SKILL.md it has, and the one at its source.
    pub content: String,
    pub next: String,
    /// Its other files that were added, changed or removed.
    pub files: Vec<String>,
    /// The commit to update to; "" for a folder.
    pub sha: String,
    /// Why it couldn't be checked; then nothing else is set.
    pub problem: String,
}

enum Place {
    Folder(PathBuf),
    Git(String),
}

/// A folder's full path, a git URL (https, ssh, git or user@host:path), or GitHub's `owner/repo`.
fn place(source: &str) -> Result<Place> {
    let s = source.trim();
    if Path::new(s).is_absolute() {
        return Ok(Place::Folder(PathBuf::from(s)));
    }
    let scheme = ["https://", "http://", "ssh://", "git://"].iter().any(|p| s.starts_with(p));
    let scp = s.split_once(':').is_some_and(|(host, _)| host.contains('@') && !host.contains('/') && !host.starts_with('-'));
    if (scheme || scp) && !s.chars().any(char::is_whitespace) {
        return Ok(Place::Git(s.to_string()));
    }
    let parts: Vec<&str> = s.split('/').collect();
    let simple =
        |p: &&str| !p.is_empty() && !p.starts_with(['.', '-']) && p.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    if parts.len() == 2 && parts.iter().all(simple) {
        return Ok(Place::Git(format!("https://github.com/{s}")));
    }
    Err(KalypsoError::Invalid("give a folder's full path, or a git URL like https://gitlab.com/team/skills.git".into()))
}

fn is_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Where an installed skill came from: the folder or git URL, and its folder there. `None` for
/// one pasted or uploaded.
fn origin(source: &str) -> Option<(String, String)> {
    if let Some((left, _)) = source.rsplit_once('@').filter(|(_, sha)| is_sha(sha)) {
        if let Some((url, path)) = left.rsplit_once('#') {
            return Some((url.to_string(), path.to_string()));
        }
        if let Ok(Place::Git(url)) = place(left) {
            return Some((url, String::new()));
        }
        // `owner/repo/folder@sha`, from Add from GitHub.
        let mut parts = left.splitn(3, '/');
        let (owner, repo) = (parts.next()?, parts.next()?);
        return Some((format!("https://github.com/{owner}/{repo}"), parts.next().unwrap_or("").to_string()));
    }
    Path::new(source).is_absolute().then(|| (source.to_string(), String::new()))
}

/// What an installed skill records as its source: its folder, or `url#folder@sha`.
fn recorded(found: &SkillLookup, s: &FoundSkill) -> String {
    match (found.sha.is_empty(), s.path.is_empty()) {
        (true, true) => found.source.clone(),
        (true, false) => Path::new(&found.source).join(&s.path).to_string_lossy().into_owned(),
        (false, true) => format!("{}@{}", found.source, found.sha),
        (false, false) => format!("{}#{}@{}", found.source, s.path, found.sha),
    }
}

/// A folder to read skills from; a git checkout is removed when this is dropped.
struct Checkout {
    dir: PathBuf,
    sha: String,
    temp: bool,
}

impl Drop for Checkout {
    fn drop(&mut self) {
        if self.temp {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

async fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .args(["-c", "protocol.ext.allow=never", "-c", "advice.detachedHead=false"])
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        // No console window flashing up from a GUI app.
        cmd.creation_flags(0x0800_0000);
    }
    let out = tokio::time::timeout(GIT_TIMEOUT, cmd.output())
        .await
        .map_err(|_| KalypsoError::Runtime("git took longer than 2 minutes".into()))?
        .map_err(|e| KalypsoError::Runtime(format!("git couldn't run, is it installed? ({e})")))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let last = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("it failed");
        return Err(KalypsoError::Invalid(format!("git: {}", last.trim())));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The folder, or a shallow checkout of the repository at `git_ref` (its default branch when empty).
async fn checkout(place: &Place, git_ref: &str) -> Result<Checkout> {
    match place {
        Place::Folder(dir) if dir.is_dir() => Ok(Checkout { dir: dir.clone(), sha: String::new(), temp: false }),
        Place::Folder(dir) => Err(KalypsoError::Invalid(format!("{} isn't a folder on this computer", dir.display()))),
        Place::Git(url) => {
            let mut co = Checkout { dir: std::env::temp_dir().join(crate::vault::new_id("kalypso-skill")), sha: String::new(), temp: true };
            std::fs::create_dir_all(&co.dir)?;
            let want = if git_ref.trim().is_empty() { "HEAD" } else { git_ref.trim() };
            git(&co.dir, &["init", "-q"]).await?;
            git(&co.dir, &["fetch", "-q", "--depth", "1", "--", url, want]).await?;
            git(&co.dir, &["checkout", "-q", "FETCH_HEAD"]).await?;
            co.sha = git(&co.dir, &["rev-parse", "HEAD"]).await?;
            Ok(co)
        }
    }
}

/// Every regular file under `root`, as paths with `/`, leaving out `.git` and links (a link could
/// point anywhere on this computer).
fn walk(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut dirs = vec![String::new()];
    while let Some(rel) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(root.join(&rel)) else { continue };
        for e in entries.flatten() {
            let (Some(name), Ok(kind)) = (e.file_name().to_str().map(str::to_string), e.file_type()) else { continue };
            let path = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
            if kind.is_dir() && name != ".git" {
                dirs.push(path);
            } else if kind.is_file() {
                out.push(path);
            }
            // shortcut: a folder past MAX_FILES files is read in part; walk further if real skill repos get that big.
            if out.len() >= MAX_FILES {
                return out;
            }
        }
    }
    out.sort();
    out
}

fn readme_in(root: &Path, files: &[String], dir: &str) -> String {
    let want = if dir.is_empty() { "readme.md".to_string() } else { format!("{dir}/readme.md").to_lowercase() };
    files
        .iter()
        .find(|f| f.to_lowercase() == want)
        .and_then(|f| std::fs::read_to_string(root.join(f)).ok())
        .map(|t| t.chars().take(MAX_SKILL).collect())
        .unwrap_or_default()
}

/// The skills under `root`: each folder with a SKILL.md, with every other file in it (but those
/// of skills inside it).
fn read_skills(root: &Path, fallback: &str) -> (Vec<FoundSkill>, Vec<String>) {
    let files = walk(root);
    let dirs: Vec<&str> = files
        .iter()
        .filter_map(|f| {
            let (dir, name) = f.rsplit_once('/').unwrap_or(("", f));
            name.eq_ignore_ascii_case("SKILL.md").then_some(dir)
        })
        .collect();
    let (mut found, mut skipped) = (Vec::new(), Vec::new());
    for &dir in &dirs {
        let prefix = if dir.is_empty() { String::new() } else { format!("{dir}/") };
        let shown = if dir.is_empty() { "SKILL.md".to_string() } else { format!("{dir}/SKILL.md") };
        let inner = |f: &str| dirs.iter().any(|o| o.len() > dir.len() && o.starts_with(&prefix) && f.starts_with(&format!("{o}/")));
        let skill_md = files.iter().find(|f| f.starts_with(&prefix) && f[prefix.len()..].eq_ignore_ascii_case("SKILL.md"));
        let Some(content) = skill_md.and_then(|f| std::fs::read_to_string(root.join(f)).ok()) else {
            skipped.push(format!("{shown} isn't text"));
            continue;
        };
        if content.len() > MAX_SKILL {
            skipped.push(format!("{shown} is larger than {} KB", MAX_SKILL / 1024));
            continue;
        }
        let (fm_name, fm_desc) = front_matter(&content.replace("\r\n", "\n"));
        let folder = dir.rsplit('/').next().filter(|d| !d.is_empty()).unwrap_or(fallback);
        let name = slug(&fm_name.unwrap_or_else(|| folder.to_string()));
        let Some(description) = fm_desc else {
            skipped.push(format!("{shown} doesn't say when to use it (a description in its front matter)"));
            continue;
        };
        let mut packed = Vec::new();
        let mut paths = Vec::new();
        for f in files.iter().filter(|f| f.starts_with(&prefix) && Some(*f) != skill_md && !inner(f)) {
            let rel = f[prefix.len()..].to_string();
            let Ok(bytes) = std::fs::read(root.join(f)) else { continue };
            packed.push(match String::from_utf8(bytes) {
                Ok(text) => serde_json::json!({ "path": rel, "text": text }),
                Err(e) => serde_json::json!({ "path": rel, "base64": base64::engine::general_purpose::STANDARD.encode(e.into_bytes()) }),
            });
            paths.push(rel);
        }
        let packed = serde_json::Value::Array(packed).to_string();
        found.push(FoundSkill {
            path: dir.to_string(),
            name,
            description,
            readme: readme_in(root, &files, dir),
            content,
            files: paths,
            packed,
        });
    }
    (found, skipped)
}

/// A name agents can use: lowercase letters, digits and dashes.
fn slug(name: &str) -> String {
    let s: String = name.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    s.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-").chars().take(64).collect()
}

/// The skills in a folder, or in a git repository at `git_ref` (its default branch when empty).
pub async fn lookup(source: &str, git_ref: &str) -> Result<SkillLookup> {
    let place = place(source)?;
    let co = checkout(&place, git_ref).await?;
    let source = match &place {
        Place::Folder(_) => co.dir.to_string_lossy().into_owned(),
        Place::Git(url) => url.clone(),
    };
    let fallback =
        source.trim_end_matches(['/', '\\']).trim_end_matches(".git").rsplit(['/', '\\', ':']).next().unwrap_or("skill").to_string();
    let root = co.dir.clone();
    let ((skills, skipped), readme) = tokio::task::spawn_blocking(move || {
        let files = walk(&root);
        (read_skills(&root, &fallback), readme_in(&root, &files, ""))
    })
    .await
    .map_err(|e| KalypsoError::Runtime(e.to_string()))?;
    if skills.is_empty() && skipped.is_empty() {
        return Err(KalypsoError::Invalid(format!("no SKILL.md in {source}")));
    }
    Ok(SkillLookup { source, sha: co.sha.clone(), readme, skills, skipped })
}

/// Install the skills at `paths` from a folder or repository, read at `sha` (the one shown before
/// installing), each with every file in its folder.
pub async fn install(db: &Db, ns: &str, source: &str, sha: &str, paths: &[String]) -> Result<Vec<Skill>> {
    let found = lookup(source, sha).await?;
    let mut out = Vec::new();
    for p in paths {
        let s = found.skills.iter().find(|s| &s.path == p).ok_or_else(|| KalypsoError::NotFound(format!("a skill at {p} in {source}")))?;
        let input = SkillInput {
            id: None,
            name: Some(s.name.clone()),
            description: Some(s.description.clone()),
            content: s.content.clone(),
            source: Some(recorded(&found, s)),
            scope: None,
            agents: None,
            enabled: None,
        };
        out.push(store(db, ns, input, Some(s.packed.as_str()))?);
    }
    Ok(out)
}

/// The skills (all, or just `id`) whose folder or repository has a newer version. Each source is
/// read once, at its default branch.
pub async fn updates(db: &Db, ns: &str, id: Option<&str>) -> Result<Vec<SkillUpdate>> {
    let mut read: HashMap<String, std::result::Result<SkillLookup, String>> = HashMap::new();
    let mut out = Vec::new();
    for s in list(db, ns)?.into_iter().filter(|s| id.is_none_or(|id| id == s.id)) {
        let Some((from, path)) = origin(&s.source) else { continue };
        if !read.contains_key(&from) {
            read.insert(from.clone(), lookup(&from, "").await.map_err(|e| e.to_string()));
        }
        let mut u = SkillUpdate {
            id: s.id.clone(),
            name: s.name.clone(),
            content: String::new(),
            next: String::new(),
            files: vec![],
            sha: String::new(),
            problem: String::new(),
        };
        match &read[&from] {
            Err(e) => u.problem = e.clone(),
            Ok(found) => match found.skills.iter().find(|f| f.path == path) {
                None => u.problem = format!("it's no longer in {from}; the one you have keeps working"),
                Some(next) => {
                    let files = changed_files(&files_of(db, &s.id)?, &next.packed);
                    if next.content == s.content && files.is_empty() {
                        continue;
                    }
                    (u.content, u.next, u.files, u.sha) = (s.content, next.content.clone(), files, found.sha.clone());
                }
            },
        }
        out.push(u);
    }
    Ok(out)
}

/// The paths that differ between two packed file lists.
fn changed_files(before: &str, after: &str) -> Vec<String> {
    let map = |packed: &str| -> BTreeMap<String, serde_json::Value> {
        let all: Vec<serde_json::Value> = serde_json::from_str(packed).unwrap_or_default();
        all.into_iter().filter_map(|f| Some((f["path"].as_str()?.to_string(), f))).collect()
    };
    let (a, b) = (map(before), map(after));
    let out: BTreeSet<String> = a.keys().chain(b.keys()).filter(|k| a.get(*k) != b.get(*k)).cloned().collect();
    out.into_iter().collect()
}

/// Bring an installed skill to the version at `sha` (from [`updates`]). Its name, who has it and
/// whether it is on stay as they are.
pub async fn update(db: &Db, ns: &str, id: &str, sha: &str) -> Result<Skill> {
    let s = get(db, ns, id)?;
    let (from, path) =
        origin(&s.source).ok_or_else(|| KalypsoError::Invalid(format!("{} wasn't installed from a folder or repository", s.name)))?;
    let found = lookup(&from, sha).await?;
    let next = found.skills.iter().find(|f| f.path == path).ok_or_else(|| KalypsoError::NotFound(format!("{} in {from}", s.name)))?;
    let input = SkillInput {
        id: Some(s.id.clone()),
        name: Some(s.name.clone()),
        description: Some(next.description.clone()),
        content: next.content.clone(),
        source: Some(recorded(&found, next)),
        scope: Some(s.scope.clone()),
        agents: Some(s.agents.clone()),
        enabled: Some(s.enabled),
    };
    store(db, ns, input, Some(next.packed.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{self, NewAgent};

    const SKILL: &str = "---\nname: release-notes\ndescription: Write release notes from merged pull requests\n---\n\n# Release notes\n\n1. List merged PRs.\n";

    fn db() -> Db {
        let db = Db::open_in_memory().unwrap();
        db.with(|c| Ok(c.execute_batch("INSERT INTO namespaces (id, name) VALUES ('work','work');")?)).unwrap();
        db
    }

    fn agent(db: &Db, name: &str) -> AgentRecord {
        let n = NewAgent {
            name: name.into(),
            role: None,
            runtime: "claude-sdk".into(),
            model: None,
            sandbox_id: None,
            command: None,
            max_turns: None,
            restart: None,
            max_restarts: None,
            repo: None,
            repo_account: None,
            effort: None,
        };
        agent::create(db, "work", n).unwrap()
    }

    fn input(content: &str) -> SkillInput {
        SkillInput {
            id: None,
            name: None,
            description: None,
            content: content.into(),
            source: None,
            scope: None,
            agents: None,
            enabled: None,
        }
    }

    #[test]
    fn name_and_description_come_from_the_front_matter() {
        assert_eq!(front_matter(SKILL), (Some("release-notes".into()), Some("Write release notes from merged pull requests".into())));
        assert_eq!(front_matter("# no front matter"), (None, None));
        let db = db();
        let s = save(&db, "work", input(SKILL)).unwrap();
        assert_eq!((s.name.as_str(), s.scope.as_str()), ("release-notes", "chosen"));
        assert!(save(&db, "work", input("# Untitled\n")).unwrap_err().to_string().contains("name the skill"));
        let mut no_desc = input("---\nname: x\n---\n");
        no_desc.name = Some("x".into());
        assert!(save(&db, "work", no_desc).unwrap_err().to_string().contains("description"));
        assert_eq!(save(&db, "work", input(SKILL)).unwrap_err().code(), "conflict");
    }

    #[test]
    fn agents_get_the_skills_given_to_them() {
        let db = db();
        let coder = agent(&db, "coder");
        let writer = agent(&db, "writer");
        let s = save(&db, "work", input(SKILL)).unwrap();
        assert!(for_agent(&db, &writer).unwrap().is_empty(), "chosen, and nobody chosen yet");
        assign(&db, "work", &s.id, &writer.id, true).unwrap();
        assert_eq!(for_agent(&db, &writer).unwrap().len(), 1);
        assert!(for_agent(&db, &coder).unwrap().is_empty());
        let bundle: serde_json::Value = serde_json::from_str(&bundle_for(&db, &writer, None).unwrap()).unwrap();
        assert_eq!(bundle[0]["name"], "release-notes");
        assign(&db, "work", &s.id, &writer.id, false).unwrap();
        assert!(for_agent(&db, &writer).unwrap().is_empty());

        let mut all = input(SKILL);
        all.id = Some(s.id.clone());
        all.scope = Some("all".into());
        save(&db, "work", all).unwrap();
        assert_eq!(for_agent(&db, &coder).unwrap().len(), 1, "every agent");
        assert!(assign(&db, "work", &s.id, &coder.id, false).unwrap_err().to_string().contains("every agent"));
    }

    #[test]
    fn changed_files_are_listed_once() {
        let a = r#"[{"path":"x","text":"1"},{"path":"y","text":"1"}]"#;
        let b = r#"[{"path":"x","text":"2"},{"path":"y","text":"2"},{"path":"z","text":"1"}]"#;
        assert_eq!(changed_files(a, b), ["x", "y", "z"]);
        assert!(changed_files(a, a).is_empty());
    }

    #[test]
    fn a_block_description_is_read_whole() {
        let md = "---\nname: x\ndescription: >\n  Write notes\n  from PRs\n---\nbody";
        assert_eq!(front_matter(md).1.as_deref(), Some("Write notes from PRs"));
    }

    #[test]
    fn sources_name_where_a_skill_came_from() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let at = |s: &str| origin(&format!("{s}@{sha}"));
        assert_eq!(at("https://gitlab.com/t/s.git#skills/a"), Some(("https://gitlab.com/t/s.git".into(), "skills/a".into())));
        assert_eq!(at("git@host:t/s.git"), Some(("git@host:t/s.git".into(), "".into())));
        assert_eq!(
            at("kalyppso/skills/skills/a"),
            Some(("https://github.com/kalyppso/skills".into(), "skills/a".into())),
            "Add from GitHub"
        );
        assert_eq!(origin("SKILL.md"), None);
        assert_eq!(origin(""), None);
        assert!(matches!(place("owner/repo"), Ok(Place::Git(u)) if u == "https://github.com/owner/repo"));
        assert!(place("ext::sh -c touch% /tmp/x").is_err());
        assert!(place("-u/x").is_err());
    }

    fn write(root: &Path, files: &[(&str, &[u8])]) {
        for (p, data) in files {
            let f = root.join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, data).unwrap();
        }
    }

    #[tokio::test]
    async fn a_folder_installs_with_every_file_and_updates() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(
            root,
            &[
                ("README.md", b"# My skills"),
                ("a/SKILL.md", b"---\nname: alpha\ndescription: Do alpha things\n---\nRun scripts/go.sh"),
                ("a/scripts/go.sh", b"echo go"),
                ("a/logo.png", &[0x89, 0x50, 0xff, 0x00]),
                ("a/README.md", b"About alpha"),
                ("a/inner/SKILL.md", b"---\nname: inner\ndescription: Inside alpha\n---\n"),
                ("b/SKILL.md", b"---\nname: b\n---\nno description"),
                (".git/SKILL.md", b"---\nname: hidden\ndescription: x\n---\n"),
            ],
        );
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc/hostname", root.join("a/link")).unwrap();
        let found = lookup(&root.to_string_lossy(), "").await.unwrap();
        assert_eq!(found.readme, "# My skills");
        assert_eq!(found.skills.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["alpha", "inner"]);
        let alpha = &found.skills[0];
        assert_eq!(alpha.files, ["README.md", "logo.png", "scripts/go.sh"], "not SKILL.md, the inner skill's files, or links");
        assert_eq!(alpha.readme, "About alpha");
        assert!(found.skipped[0].contains("b/SKILL.md doesn't say when"));

        let db = db();
        let writer = agent(&db, "writer");
        let s = install(&db, "work", &found.source, "", &["a".into()]).await.unwrap().remove(0);
        assert_eq!(s.source, root.join("a").to_string_lossy());
        assign(&db, "work", &s.id, &writer.id, true).unwrap();
        let bundle: serde_json::Value = serde_json::from_str(&bundle_for(&db, &writer, None).unwrap()).unwrap();
        let files = bundle[0]["files"].as_array().unwrap();
        assert!(files.iter().any(|f| f["path"] == "scripts/go.sh" && f["text"] == "echo go"));
        assert!(files.iter().any(|f| f["path"] == "logo.png" && f["base64"] == "iVD/AA=="));

        // A sandbox with a skills mount: written to its folder, which then holds only these;
        // the runner gets names and descriptions, and a path leaving the skill's folder is skipped.
        let mount = tempfile::tempdir().unwrap();
        write(mount.path(), &[("stale/SKILL.md", b"old")]);
        let before = files_of(&db, &s.id).unwrap();
        db.with(|c| {
            let bad = r#"[{"path":"../escape","text":"x"},{"path":"/etc/x","text":"x"},{"path":"scripts/go.sh","text":"echo go"},{"path":"logo.png","base64":"iVD/AA=="}]"#;
            Ok(c.execute("UPDATE skills SET files = ?1 WHERE id = ?2", (bad, &s.id))?)
        })
        .unwrap();
        let named: serde_json::Value = serde_json::from_str(&bundle_for(&db, &writer, Some(mount.path())).unwrap()).unwrap();
        assert_eq!(named, serde_json::json!([{ "name": "alpha", "description": s.description }]));
        let alpha_dir = mount.path().join("alpha");
        assert_eq!(std::fs::read_to_string(alpha_dir.join("scripts/go.sh")).unwrap(), "echo go");
        assert_eq!(std::fs::read(alpha_dir.join("logo.png")).unwrap(), [0x89, 0x50, 0xff, 0x00]);
        assert_eq!(std::fs::read_to_string(alpha_dir.join("SKILL.md")).unwrap(), s.content);
        let mut left: Vec<_> = std::fs::read_dir(mount.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        left.sort();
        assert_eq!(left, ["alpha"], "the stale skill is gone, nothing escaped");
        assert!(!mount.path().join("escape").exists());
        db.with(|c| Ok(c.execute("UPDATE skills SET files = ?1 WHERE id = ?2", (&before, &s.id))?)).unwrap();

        assert!(updates(&db, "work", None).await.unwrap().is_empty(), "up to date");
        write(root, &[("a/scripts/go.sh", b"echo went")]);
        let u = updates(&db, "work", None).await.unwrap();
        assert_eq!((u.len(), u[0].files.as_slice(), u[0].problem.as_str()), (1, ["scripts/go.sh".to_string()].as_slice(), ""));
        save(
            &db,
            "work",
            SkillInput {
                id: Some(s.id.clone()),
                source: Some(s.source.clone()),
                agents: Some(vec![writer.id.clone()]),
                ..input(&s.content)
            },
        )
        .unwrap();
        assert_eq!(get(&db, "work", &s.id).unwrap().files.len(), 3, "editing it keeps its files");
        let s = update(&db, "work", &s.id, "").await.unwrap();
        assert_eq!(s.agents, std::slice::from_ref(&writer.id), "who has it stays");
        assert!(updates(&db, "work", None).await.unwrap().is_empty());
        std::fs::remove_dir_all(root.join("a")).unwrap();
        assert!(!updates(&db, "work", None).await.unwrap()[0].problem.is_empty());
    }

    #[tokio::test]
    async fn a_git_repository_is_read_at_one_commit() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path();
        let run = |args: &[&str]| std::process::Command::new("git").arg("-C").arg(repo).args(args).output().map(|o| o.status.success());
        if run(&["init", "-q"]).ok() != Some(true) {
            return; // no git here
        }
        write(repo, &[("s/SKILL.md", b"---\nname: s\ndescription: Do s\n---\n"), ("s/ref.md", b"v1")]);
        run(&["add", "."]).unwrap();
        run(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "one"]).unwrap();
        let co = checkout(&Place::Git(repo.to_string_lossy().into_owned()), "").await.unwrap();
        assert!(is_sha(&co.sha));
        let (found, _) = read_skills(&co.dir, "repo");
        assert_eq!(found[0].files, ["ref.md"]);
        let dir = co.dir.clone();
        drop(co);
        assert!(!dir.exists(), "the checkout is cleaned up");
    }
}
