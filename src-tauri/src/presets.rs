//! Project presets (#136): a ready setup for a kind of project (crew, sandboxes, allowed hosts,
//! MCP servers, skills, rules, a daily cap and Playbook entries). kalypso proposes one as a plan
//! and sets it up through `kx preset apply` (gateway/kx.rs), on one approval from the user.
//!
//! Built-in presets ship in `presets.default.json`. Saved ones (from a namespace's setup, or
//! edited) live in the `presets` setting, shared by every namespace.

use serde::{Deserialize, Serialize};

use crate::agent::master;
use crate::error::{KalypsoError, Result};
use crate::policy::{self, Spec};
use crate::sandbox::{self, NewSandbox, Profile};
use crate::store::Db;
use crate::{agent, budget, mcp, prompts, skills};

const BUILT_IN: &str = include_str!("presets.default.json");
const SETTING: &str = "presets";
const MAX_SAVED: usize = 100;

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Preset {
    pub name: String,
    pub description: String,
    /// Words and files that point to this kind of project ("website", "package.json").
    pub signs: Vec<String>,
    pub sandboxes: Vec<PresetSandbox>,
    pub crew: Vec<PresetAgent>,
    /// Hosts added to the namespace's allow-list ("Ask before new hosts").
    pub hosts: Vec<String>,
    /// MCP servers (by name, from Toolkit) and the crew members that get them.
    pub mcp: Vec<Grant>,
    pub skills: Vec<Grant>,
    pub rules: Vec<PresetRule>,
    /// A daily cap on the namespace's spend, in dollars; 0 for none.
    pub daily_cap_usd: f64,
    pub playbook: Vec<PresetPrompt>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PresetSandbox {
    pub name: String,
    #[serde(default = "namespace")]
    pub network: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mem_mb: Option<i64>,
    /// A debug or pentest sandbox (see `sandbox::Profile`), on its profile's image unless `image` says otherwise.
    #[serde(default, skip_serializing_if = "Profile::is_standard")]
    pub profile: Profile,
}

fn namespace() -> String {
    "namespace".into()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PresetAgent {
    pub name: String,
    pub role: String,
    /// The sandbox it runs in: one of the preset's.
    pub sandbox: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Grant {
    pub name: String,
    pub agents: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PresetRule {
    pub name: String,
    pub rule: String,
    #[serde(default = "custom")]
    pub category: String,
    #[serde(default = "block")]
    pub enforcement: String,
    #[serde(default = "text")]
    pub spec: Spec,
}

fn custom() -> String {
    "custom".into()
}
fn block() -> String {
    "block".into()
}
fn text() -> Spec {
    Spec::Text
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PresetPrompt {
    pub name: String,
    #[serde(default = "instruction")]
    pub kind: String,
    #[serde(default)]
    pub description: String,
    pub content: String,
    #[serde(default)]
    pub agents: Vec<String>,
}

fn instruction() -> String {
    "instruction".into()
}

fn built_in() -> Vec<Preset> {
    serde_json::from_str(BUILT_IN).expect("presets.default.json is valid")
}

fn saved(db: &Db) -> Result<Vec<Preset>> {
    Ok(db.setting(SETTING)?.and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default())
}

/// Every preset, saved ones first; a saved preset hides a built-in one with its name.
pub fn list(db: &Db) -> Result<Vec<(Preset, bool)>> {
    let mine = saved(db)?;
    let names: Vec<String> = mine.iter().map(|p| p.name.to_lowercase()).collect();
    let mut all: Vec<(Preset, bool)> = mine.into_iter().map(|p| (p, true)).collect();
    all.extend(built_in().into_iter().filter(|p| !names.contains(&p.name.to_lowercase())).map(|p| (p, false)));
    Ok(all)
}

pub fn get(db: &Db, name: &str) -> Result<Preset> {
    list(db)?
        .into_iter()
        .map(|(p, _)| p)
        .find(|p| p.name.eq_ignore_ascii_case(name.trim()))
        .ok_or_else(|| KalypsoError::NotFound(format!("preset {name}")))
}

/// Save (or replace) a preset under its name, after checking it.
pub fn save(db: &Db, p: Preset) -> Result<Preset> {
    validate(&p)?;
    let mut all = saved(db)?;
    all.retain(|q| !q.name.eq_ignore_ascii_case(&p.name));
    if all.len() >= MAX_SAVED {
        return Err(KalypsoError::Invalid(format!("there are already {MAX_SAVED} saved presets")));
    }
    all.insert(0, p.clone());
    db.set_setting(SETTING, &serde_json::to_value(&all).map_err(|e| KalypsoError::Invalid(e.to_string()))?)?;
    Ok(p)
}

/// Check a preset is well formed and its parts refer to each other.
pub fn validate(p: &Preset) -> Result<()> {
    let bad = |m: String| Err(KalypsoError::Invalid(m));
    let name_ok = |n: &str| !n.trim().is_empty() && n.len() <= 40;
    if !name_ok(&p.name) || p.description.len() > 500 {
        return bad("give the preset a name (up to 40 characters) and a short description".into());
    }
    if p.sandboxes.len() > crate::gateway::kx::MAX_SANDBOXES || p.crew.len() > master::MAX_WORKERS {
        return bad(format!("a preset holds up to {} sandboxes and {} agents", crate::gateway::kx::MAX_SANDBOXES, master::MAX_WORKERS));
    }
    let mut boxes: Vec<&str> = vec![];
    for s in &p.sandboxes {
        sandbox::validate(&new_sandbox(s))?;
        if boxes.contains(&s.name.as_str()) {
            return bad(format!("sandbox {} is in the preset twice", s.name));
        }
        boxes.push(&s.name);
    }
    let mut crew: Vec<&str> = vec![];
    for a in &p.crew {
        if !name_ok(&a.name) || a.role.trim().is_empty() || crew.contains(&a.name.as_str()) {
            return bad(format!("each agent needs its own name and a role ({})", a.name));
        }
        if !boxes.contains(&a.sandbox.as_str()) {
            return bad(format!("{} runs in sandbox {}, which isn't in the preset", a.name, a.sandbox));
        }
        crew.push(&a.name);
    }
    if !p.hosts.is_empty() {
        policy::validate_spec(&Spec::Host { allow: p.hosts.clone(), deny: vec![] })?;
    }
    for g in p.mcp.iter().chain(&p.skills) {
        if let Some(a) = g.agents.iter().find(|a| !crew.contains(&a.as_str())) {
            return bad(format!("{} goes to {a}, who isn't in the crew", g.name));
        }
    }
    for r in &p.rules {
        policy::check_fields(&r.name, &r.rule, &r.enforcement)?;
        if !policy::CATEGORIES.contains(&r.category.as_str()) {
            return bad(format!("unknown category {}", r.category));
        }
        policy::validate_spec(&r.spec)?;
    }
    if !p.daily_cap_usd.is_finite() || !(0.0..=1e6).contains(&p.daily_cap_usd) {
        return bad("the daily cap is an amount in dollars, like 10".into());
    }
    for e in &p.playbook {
        // Playbook names go up to 80, as in prompts::save, so any namespace's entries can be saved.
        if e.name.trim().is_empty()
            || e.name.len() > 80
            || e.content.trim().is_empty()
            || !["instruction", "persona"].contains(&e.kind.as_str())
        {
            return bad(format!("Playbook entry {} needs a name, an instruction or persona kind, and content", e.name));
        }
        if let Some(a) = e.agents.iter().find(|a| !crew.contains(&a.as_str())) {
            return bad(format!("{} goes to {a}, who isn't in the crew", e.name));
        }
    }
    Ok(())
}

pub fn new_sandbox(s: &PresetSandbox) -> NewSandbox {
    NewSandbox {
        name: s.name.trim().to_string(),
        image: s.image.clone().filter(|i| !i.trim().is_empty()).unwrap_or_else(|| s.profile.image().into()),
        cpu: s.cpu.unwrap_or(2.0),
        mem_mb: s.mem_mb.unwrap_or(2048),
        network: s.network.clone(),
        provider: None,
        profile: s.profile,
    }
}

/// The namespace's host allow-list: its own enabled host rule that lists allowed hosts.
pub fn host_rule(db: &Db, ns: &str) -> Result<Option<policy::Policy>> {
    Ok(policy::list(db, ns)?
        .into_iter()
        .find(|p| p.ns == ns && p.enabled && matches!(&p.spec, Spec::Host { allow, .. } if !allow.is_empty())))
}

/// The namespace's setup as a preset: its crew (not kalypso) and their sandboxes, MCP servers,
/// skills and Playbook entries, its own rules, host allow-list and daily cap. Never secrets.
pub fn snapshot(db: &Db, ns: &str, name: &str, description: &str) -> Result<Preset> {
    let all = sandbox::list(db, ns)?;
    let crew_records: Vec<_> = agent::list(db, ns)?.into_iter().filter(|a| !a.master).collect();
    let box_name = |id: &Option<String>| all.iter().find(|s| Some(&s.id) == id.as_ref()).map(|s| s.name.clone());
    let crew: Vec<PresetAgent> = crew_records
        .iter()
        .filter_map(|a| {
            Some(PresetAgent {
                name: a.name.clone(),
                role: a.role.clone(),
                sandbox: box_name(&a.sandbox_id)?,
                model: Some(a.model.clone()).filter(|m| !m.is_empty()),
                effort: Some(a.effort.clone()).filter(|e| !e.is_empty()),
            })
        })
        .collect();
    let sandboxes = all
        .iter()
        .filter(|s| crew.iter().any(|a| a.sandbox == s.name))
        .map(|s| PresetSandbox {
            name: s.name.clone(),
            network: s.network.clone(),
            image: Some(s.image.clone()).filter(|i| i != agent::runtime::RUNNER_IMAGE),
            cpu: Some(s.cpu),
            mem_mb: Some(s.mem_mb),
            profile: s.profile,
        })
        .collect();
    // Assignments by crew name; servers and skills for every agent come with the namespace.
    let names = |ids: &[String]| -> Vec<String> {
        crew_records.iter().filter(|a| ids.contains(&a.id) && crew.iter().any(|c| c.name == a.name)).map(|a| a.name.clone()).collect()
    };
    let grant = |name: &str, ids: &[String]| Some(Grant { name: name.into(), agents: names(ids) }).filter(|g| !g.agents.is_empty());
    let mcp = mcp::list(db, ns)?.iter().filter(|s| s.scope == "chosen").filter_map(|s| grant(&s.name, &s.agents)).collect();
    let skills = skills::list(db, ns)?.iter().filter_map(|s| grant(&s.name, &s.agents)).collect();
    let host = host_rule(db, ns)?;
    // Only the allow-list goes to `hosts`; other host rules (blocked hosts) stay rules.
    let rules = policy::list(db, ns)?
        .into_iter()
        .filter(|p| p.ns == ns && p.enabled && host.as_ref().is_none_or(|h| h.id != p.id))
        .map(|p| PresetRule { name: p.name, rule: p.rule, category: p.category, enforcement: p.enforcement, spec: p.spec })
        .collect();
    let hosts = match host.map(|p| p.spec) {
        Some(Spec::Host { allow, .. }) => allow,
        _ => vec![],
    };
    let daily_cap_usd = budget::list_rules(db, ns)?
        .iter()
        .find(|r| r.target == "namespace" && r.period == "day")
        .map(|r| r.cap as f64 / 1e6)
        .unwrap_or(0.0);
    let playbook = prompts::list(db, ns)?
        .into_iter()
        .map(|p| PresetPrompt { agents: names(&p.agents), name: p.name, kind: p.kind, description: p.description, content: p.content })
        .collect();
    let p = Preset {
        name: name.trim().into(),
        description: description.trim().into(),
        signs: vec![],
        sandboxes,
        crew,
        hosts,
        mcp,
        skills,
        rules,
        daily_cap_usd,
        playbook,
    };
    validate(&p)?;
    Ok(p)
}

/// One change a preset makes. Crew members are named: they may not exist until the plan runs.
#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    Sandbox(PresetSandbox),
    Agent(PresetAgent),
    /// Add `add` to the host rule's allow-list.
    Hosts {
        rule: policy::Policy,
        add: Vec<String>,
    },
    Mcp {
        server_id: String,
        server: String,
        agent: String,
    },
    Skill {
        skill_id: String,
        skill: String,
        agent: String,
    },
    Rule(PresetRule),
    Cap(f64),
    /// Add the entry when `existing` is None, then give it to its agents.
    Prompt {
        entry: PresetPrompt,
        existing: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub op: Op,
    /// In a line: "create sandbox web (internet)".
    pub what: String,
    /// Why it gives agents more reach, when it does.
    pub widens: Option<String>,
}

/// What applying `p` to `ns` would change, and what it leaves as it is (and why).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Plan {
    pub steps: Vec<Step>,
    pub skipped: Vec<String>,
}

/// Work out the plan against the namespace as it is now. `own_sandbox` is kalypso's: no preset
/// puts agents in it.
pub fn plan(db: &Db, ns: &str, own_sandbox: Option<&str>, p: &Preset) -> Result<Plan> {
    validate(p)?;
    let mut plan = Plan::default();
    let step = |op: Op, what: String, widens: Option<String>| Step { op, what, widens };

    let boxes = sandbox::list(db, ns)?;
    let mut new_boxes = 0;
    for s in &p.sandboxes {
        match boxes.iter().find(|b| b.name == s.name) {
            Some(b) if Some(b.id.as_str()) == own_sandbox => {
                return Err(KalypsoError::Conflict(format!("sandbox {} is kalypso's own; rename it in the preset", s.name)))
            }
            Some(b) => plan.skipped.push(format!("sandbox {} exists ({}); it is used as it is", s.name, b.network)),
            None => {
                new_boxes += 1;
                let widens: Vec<String> = [
                    (s.network == "internet").then(|| format!("agents in {} can reach hosts outside KALYPSO", s.name)),
                    s.profile.why().map(|why| format!("{} is a {} sandbox: {why}", s.name, s.profile.as_str())),
                ]
                .into_iter()
                .flatten()
                .collect();
                let mode = if s.profile.is_standard() { s.network.clone() } else { format!("{}, {}", s.network, s.profile.as_str()) };
                plan.steps.push(step(
                    Op::Sandbox(s.clone()),
                    format!("create sandbox {} ({mode})", s.name),
                    Some(widens.join("; ")).filter(|w| !w.is_empty()),
                ));
            }
        }
    }
    if boxes.len() + new_boxes > crate::gateway::kx::MAX_SANDBOXES {
        return Err(KalypsoError::Conflict(format!(
            "this would make {} sandboxes, more than the {} kalypso may have",
            boxes.len() + new_boxes,
            crate::gateway::kx::MAX_SANDBOXES
        )));
    }

    let agents = agent::list(db, ns)?;
    let mut new_agents = 0;
    for a in &p.crew {
        if agents.iter().any(|x| x.name == a.name) {
            plan.skipped.push(format!("agent {} exists; it is left as it is", a.name));
            continue;
        }
        new_agents += 1;
        let effort = a.effort.as_deref().map(|e| format!(", {e} effort")).unwrap_or_default();
        // A sandbox made by this plan is flagged at its own step; one that exists is not.
        let widens = boxes
            .iter()
            .any(|b| b.name == a.sandbox && b.network == "internet")
            .then(|| format!("{} runs in {}, which has internet access", a.name, a.sandbox));
        plan.steps.push(step(Op::Agent(a.clone()), format!("create agent {} ({}{effort}) in {}", a.name, a.role, a.sandbox), widens));
    }
    if master::own_workers(&agents) + new_agents > master::MAX_WORKERS {
        return Err(KalypsoError::Conflict(format!("this would make more than the {} agents kalypso may have", master::MAX_WORKERS)));
    }

    if !p.hosts.is_empty() {
        match host_rule(db, ns)? {
            Some(rule) => {
                let Spec::Host { allow, .. } = &rule.spec else { unreachable!("host_rule finds host rules") };
                let add: Vec<String> = p
                    .hosts
                    .iter()
                    .filter(|h| !allow.iter().any(|a| a.eq_ignore_ascii_case(h.trim())))
                    .map(|h| h.trim().to_string())
                    .collect();
                if add.is_empty() {
                    plan.skipped.push(format!("the hosts are already allowed by \"{}\"", rule.name));
                } else {
                    let what = format!("allow {} in \"{}\"", add.join(", "), rule.name);
                    let widens = Some(format!("agents with internet access can reach {} without asking", add.join(", ")));
                    plan.steps.push(step(Op::Hosts { rule, add }, what, widens));
                }
            }
            None => plan.skipped.push("there is no host allow-list here, so no hosts are added".into()),
        }
    }

    let servers = mcp::list(db, ns)?;
    for g in &p.mcp {
        let Some(s) = servers.iter().find(|s| s.name == g.name) else {
            plan.skipped.push(format!("MCP server {} isn't in Toolkit; add it there, then ask again", g.name));
            continue;
        };
        if s.scope != "chosen" {
            plan.skipped.push(format!("MCP server {} already goes to every agent", s.name));
            continue;
        }
        for a in &g.agents {
            let has = agents.iter().any(|x| &x.name == a && s.agents.contains(&x.id));
            if !has {
                let op = Op::Mcp { server_id: s.id.clone(), server: s.name.clone(), agent: a.clone() };
                let widens = Some(format!("{a} gets the tools of {}, and whatever they can reach", s.name));
                plan.steps.push(step(op, format!("give MCP server {} to {a}", s.name), widens));
            }
        }
    }

    let all_skills = skills::list(db, ns)?;
    for g in &p.skills {
        let Some(s) = all_skills.iter().find(|s| s.name == g.name) else {
            plan.skipped.push(format!("skill {} isn't in Toolkit; add it there, then ask again", g.name));
            continue;
        };
        for a in &g.agents {
            if !agents.iter().any(|x| &x.name == a && s.agents.contains(&x.id)) {
                let op = Op::Skill { skill_id: s.id.clone(), skill: s.name.clone(), agent: a.clone() };
                plan.steps.push(step(op, format!("give skill {} to {a}", s.name), None));
            }
        }
    }

    let rules = policy::list(db, ns)?;
    for r in &p.rules {
        if rules.iter().any(|x| x.name.eq_ignore_ascii_case(r.name.trim())) {
            plan.skipped.push(format!("rule \"{}\" exists", r.name));
            continue;
        }
        let widens = (matches!(r.spec, Spec::SecretRequest { .. }) && r.enforcement == "warn")
            .then(|| format!("\"{}\" lets secret requests run without asking", r.name));
        plan.steps.push(step(Op::Rule(r.clone()), format!("add rule \"{}\" ({})", r.name, r.enforcement), widens));
    }

    if p.daily_cap_usd > 0.0 {
        let cap = (p.daily_cap_usd * 1e6).round() as i64;
        match budget::list_rules(db, ns)?.iter().find(|r| r.target == "namespace" && r.period == "day") {
            Some(r) => plan.skipped.push(format!("the namespace already has a {} daily cap", budget::usd(r.cap))),
            None => plan.steps.push(step(Op::Cap(p.daily_cap_usd), format!("cap the namespace at {} a day", budget::usd(cap)), None)),
        }
    }

    let entries = prompts::list(db, ns)?;
    for e in &p.playbook {
        let found = entries.iter().find(|x| x.name == e.name);
        let existing = found.map(|x| x.id.clone());
        let mut e = e.clone();
        // Only agents that don't have it yet: Undo then never takes away an assignment made before.
        if let Some(x) = found {
            e.agents.retain(|n| !agents.iter().any(|a| &a.name == n && x.agents.contains(&a.id)));
        }
        let to = if e.agents.is_empty() { String::new() } else { format!(" for {}", e.agents.join(", ")) };
        let what = if existing.is_some() {
            if e.agents.is_empty() {
                plan.skipped.push(format!("Playbook entry \"{}\" exists", e.name));
                continue;
            }
            format!("give Playbook entry \"{}\"{to}", e.name)
        } else {
            format!("add {} \"{}\" to the Playbook{to}", e.kind, e.name)
        };
        plan.steps.push(step(Op::Prompt { entry: e, existing }, what, None));
    }
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Db {
        let db = Db::open_in_memory().unwrap();
        db.with(|c| Ok(c.execute_batch("INSERT INTO namespaces (id, name) VALUES ('work','work'), ('lab','lab');")?)).unwrap();
        policy::seed_defaults(&db, "work").unwrap();
        db
    }

    #[test]
    fn built_in_presets_are_valid() {
        let all = built_in();
        assert!(all.iter().any(|p| p.name == "website"));
        for p in &all {
            validate(p).unwrap_or_else(|e| panic!("{}: {e}", p.name));
        }
    }

    #[test]
    fn the_pentester_preset_makes_a_pentest_sandbox_on_the_pentest_image_with_raw_packets_only() {
        let db = db();
        let p = get(&db, "pentester").unwrap();
        assert_eq!(p.sandboxes.len(), 1);
        let s = &p.sandboxes[0];
        let spec = new_sandbox(s);
        assert!(spec.profile == Profile::Pentest && spec.image == agent::runtime::PENTEST_IMAGE);
        assert_eq!(spec.network, "internet");
        assert_eq!(spec.profile.caps(), ["NET_RAW", "NET_ADMIN"]);
        let plan = plan(&db, "work", None, &p).unwrap();
        let step = plan.steps.iter().find(|st| matches!(&st.op, Op::Sandbox(_))).unwrap();
        assert!(step.what.contains("pentest"), "{}", step.what);
        let widens = step.widens.as_deref().unwrap_or_default();
        assert!(widens.contains("NET_RAW") && widens.contains("NET_ADMIN") && widens.contains("outside KALYPSO"), "{step:?}");
        assert!(!widens.contains("SYS_PTRACE") && !widens.contains("BPF"), "{step:?}");
    }

    #[test]
    fn the_debugger_preset_makes_a_debug_sandbox_on_the_debug_image_and_says_so() {
        let db = db();
        let p = get(&db, "debugger").unwrap();
        let s = &p.sandboxes[0];
        let spec = new_sandbox(s);
        assert!(spec.profile == Profile::Debug && spec.image == agent::runtime::DEBUG_IMAGE);
        let plan = plan(&db, "work", None, &p).unwrap();
        let step = plan.steps.iter().find(|st| matches!(&st.op, Op::Sandbox(_))).unwrap();
        assert!(step.what.contains("debug"), "{}", step.what);
        assert!(step.widens.as_deref().is_some_and(|w| w.contains("SYS_PTRACE")), "{step:?}");
    }

    #[test]
    fn a_website_plan_has_a_crew_a_sandbox_with_its_hosts_rules_and_a_cap() {
        let db = db();
        let p = get(&db, "Website").unwrap();
        let plan = plan(&db, "work", None, &p).unwrap();
        let kinds: Vec<&str> = plan
            .steps
            .iter()
            .map(|s| match s.op {
                Op::Sandbox(_) => "sandbox",
                Op::Agent(_) => "agent",
                Op::Hosts { .. } => "hosts",
                Op::Rule(_) => "rule",
                Op::Cap(_) => "cap",
                Op::Prompt { .. } => "prompt",
                Op::Mcp { .. } | Op::Skill { .. } => "toolkit",
            })
            .collect();
        for k in ["sandbox", "agent", "hosts", "rule", "cap", "prompt"] {
            assert!(kinds.contains(&k), "{k} in {kinds:?}");
        }
        // Internet access and new hosts widen access; agents, rules and the cap don't.
        let widening: Vec<&str> = plan.steps.iter().filter(|s| s.widens.is_some()).map(|s| s.what.as_str()).collect();
        assert!(widening.iter().any(|w| w.contains("(internet)")), "{widening:?}");
        assert!(widening.iter().any(|w| w.starts_with("allow ")), "{widening:?}");
        assert!(plan.steps.iter().filter(|s| matches!(s.op, Op::Agent(_) | Op::Rule(_) | Op::Cap(_))).all(|s| s.widens.is_none()));
        // The default "No pushes to main" is there already; an MCP server not in Toolkit is skipped.
        assert!(plan.skipped.iter().any(|s| s.contains("No pushes to main")), "{:?}", plan.skipped);
        assert!(plan.skipped.iter().any(|s| s.contains("isn't in Toolkit")), "{:?}", plan.skipped);
    }

    #[test]
    fn a_namespace_saved_as_a_preset_is_listed_and_checked() {
        let db = db();
        db.with(|c| {
            Ok(c.execute_batch(
                "INSERT INTO sandboxes (id, ns, name, runtime, image, cpu, mem_mb, network) VALUES ('sb-1','work','web','docker','img',1,512,'internet');",
            )?)
        })
        .unwrap();
        let new = |name: &str| agent::NewAgent {
            name: name.into(),
            role: Some(format!("{name} role")),
            runtime: "claude-sdk".into(),
            model: Some("claude-sonnet-5-5".into()),
            sandbox_id: Some("sb-1".into()),
            command: None,
            max_turns: None,
            restart: None,
            max_restarts: None,
            repo: None,
            repo_account: None,
            effort: Some("low".into()),
        };
        let builder = agent::create(&db, "work", new("builder")).unwrap();
        budget::create_rule(
            &db,
            "work",
            budget::NewBudgetRule {
                target: "namespace".into(),
                period: "day".into(),
                cap: 7_000_000,
                action: "pause".into(),
                downgrade_to: None,
            },
        )
        .unwrap();
        let entry = prompts::PromptInput {
            id: None,
            name: "Style".into(),
            kind: "instruction".into(),
            description: String::new(),
            content: "Small commits.".into(),
            agents: vec![builder.id.clone()],
        };
        prompts::save(&db, "work", entry).unwrap();

        let p = save(&db, snapshot(&db, "work", "mine", "our setup").unwrap()).unwrap();
        assert_eq!(p.crew.len(), 1);
        assert_eq!(p.crew[0].effort.as_deref(), Some("low"));
        assert_eq!(p.sandboxes[0].network, "internet");
        assert_eq!(p.daily_cap_usd, 7.0);
        assert_eq!(p.playbook[0].agents, ["builder"]);
        assert!(p.rules.iter().any(|r| r.name == "No pushes to main") && p.hosts.contains(&"github.com".to_string()));
        assert_eq!(list(&db).unwrap()[0], (p.clone(), true));

        // Applied to another namespace, it makes all of it there.
        let there = plan(&db, "lab", None, &get(&db, "MINE").unwrap()).unwrap();
        assert!(there.steps.iter().any(|s| matches!(&s.op, Op::Agent(a) if a.name == "builder")));
        assert!(there.steps.iter().any(|s| s.what == "cap the namespace at $7.00 a day"));

        // Broken presets are refused.
        let mut broken = p.clone();
        broken.crew[0].sandbox = "nowhere".into();
        assert!(save(&db, broken).is_err());
        let mut broken = p;
        broken.playbook[0].agents = vec!["stranger".into()];
        assert!(save(&db, broken).is_err());
    }

    #[test]
    fn an_existing_internet_sandbox_widens_and_held_entries_are_left_alone() {
        let db = db();
        db.with(|c| {
            Ok(c.execute_batch(
                "INSERT INTO sandboxes (id, ns, name, runtime, image, cpu, mem_mb, network) VALUES ('sb-w','work','web','docker','img',1,512,'internet');",
            )?)
        })
        .unwrap();
        let builder = agent::NewAgent {
            name: "builder".into(),
            role: Some("builds".into()),
            runtime: "claude-sdk".into(),
            model: None,
            sandbox_id: Some("sb-w".into()),
            command: None,
            max_turns: None,
            restart: None,
            max_restarts: None,
            repo: None,
            repo_account: None,
            effort: None,
        };
        let builder = agent::create(&db, "work", builder).unwrap();
        let entry = prompts::PromptInput {
            id: None,
            name: "Web work".into(),
            kind: "instruction".into(),
            description: String::new(),
            content: "Mine.".into(),
            agents: vec![builder.id],
        };
        prompts::save(&db, "work", entry).unwrap();

        let plan = plan(&db, "work", None, &get(&db, "website").unwrap()).unwrap();
        let reviewer = plan.steps.iter().find(|s| matches!(&s.op, Op::Agent(a) if a.name == "reviewer")).unwrap();
        assert!(reviewer.widens.as_deref().is_some_and(|w| w.contains("internet")), "{reviewer:?}");
        // builder has the entry already, so only reviewer gets it (and Undo can't take builder's away).
        let given: Vec<_> = plan
            .steps
            .iter()
            .filter_map(|s| match &s.op {
                Op::Prompt { entry, existing: Some(_) } => Some(entry.agents.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(given, [vec!["reviewer".to_string()]]);
    }

    #[test]
    fn kalypsos_own_sandbox_is_never_used() {
        let db = db();
        db.with(|c| {
            Ok(c.execute_batch(
                "INSERT INTO sandboxes (id, ns, name, runtime, image, cpu, mem_mb, network) VALUES ('sb-m','work','web','docker','img',1,512,'isolated');",
            )?)
        })
        .unwrap();
        let p = get(&db, "website").unwrap();
        assert!(plan(&db, "work", Some("sb-m"), &p).is_err());
    }
}
