//! Server inventory (#71): machines agents can run on or reach, kept per namespace.
//!
//! - **Login:** an SSH key or a password, kept in the vault with the `gateway` scope
//!   (`SERVER_<ID>_KEY` or `SERVER_<ID>_PASSWORD`): only the core reads it, no sandbox gets it.
//! - **Host key pinning:** the server's key is recorded on first connect. A different key later
//!   is refused, so a swapped machine can't pass for a known one, and the server shows
//!   `host_key_changed` until someone accepts the new key.
//! - **Health:** every few minutes, and on demand, KALYPSO connects and records reachability,
//!   latency, OS, architecture and the container engines installed (`ssh.rs`).
//! - **Jump hosts:** a server can be reached through another server of the same namespace.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::error::{KalypsoError, Result};
use crate::store::Db;
use crate::vault::{new_id, Vault};

/// Prefix of the provider kind of a server's engine (#72): `server:<id>`.
pub const SERVER_KIND: &str = "server:";

pub const HEARTBEAT: std::time::Duration = std::time::Duration::from_secs(300);
/// Checks kept per server.
const HISTORY: usize = 50;

#[derive(Debug, Clone, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct Server {
    pub id: String,
    pub ns: String,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    /// "key" or "password".
    pub auth: String,
    /// The server this one is reached through.
    pub via: Option<String>,
    pub tags: Vec<String>,
    pub notes: String,
    /// The pinned host key, `SHA256:…`, once KALYPSO has connected.
    pub host_key: Option<String>,
    /// "up", "down", "unknown" (not checked yet) or "host_key_changed".
    pub status: String,
    pub reason: String,
    pub latency_ms: Option<u32>,
    pub os: String,
    pub arch: String,
    /// Container engines found: "docker", "podman".
    pub engines: Vec<String>,
    pub checked_at: Option<String>,
    pub created_at: String,
}

/// What the form sends. `secret` is the private key or password: given when adding a server,
/// and when editing only to replace it.
#[derive(Debug, Clone, Default, Deserialize, TS)]
#[ts(export)]
pub struct ServerInput {
    #[serde(default)]
    #[ts(optional)]
    pub id: Option<String>,
    pub name: String,
    pub host: String,
    #[serde(default)]
    #[ts(optional)]
    pub port: Option<u16>,
    pub user: String,
    pub auth: String,
    #[serde(default)]
    #[ts(optional)]
    pub secret: Option<String>,
    #[serde(default)]
    #[ts(optional)]
    pub via: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub notes: String,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct ServerCheck {
    pub at: String,
    pub status: String,
    pub latency_ms: Option<u32>,
    pub reason: String,
}

const COLS: &str =
    "id, ns, name, host, port, user, auth, via, tags, notes, host_key, status, reason, latency_ms, os, arch, engines, checked_at, created_at";

fn row(r: &rusqlite::Row) -> rusqlite::Result<Server> {
    let list = |i: usize| -> rusqlite::Result<Vec<String>> { Ok(serde_json::from_str(&r.get::<_, String>(i)?).unwrap_or_default()) };
    Ok(Server {
        id: r.get(0)?,
        ns: r.get(1)?,
        name: r.get(2)?,
        host: r.get(3)?,
        port: r.get::<_, i64>(4)?.clamp(1, 65535) as u16,
        user: r.get(5)?,
        auth: r.get(6)?,
        via: r.get(7)?,
        tags: list(8)?,
        notes: r.get(9)?,
        host_key: r.get(10)?,
        status: r.get(11)?,
        reason: r.get(12)?,
        latency_ms: r.get::<_, Option<i64>>(13)?.map(|n| n.max(0) as u32),
        os: r.get(14)?,
        arch: r.get(15)?,
        engines: list(16)?,
        checked_at: r.get(17)?,
        created_at: r.get(18)?,
    })
}

pub fn list(db: &Db, ns: &str) -> Result<Vec<Server>> {
    db.with(|c| {
        let mut st = c.prepare(&format!("SELECT {COLS} FROM servers WHERE ns = ?1 ORDER BY name"))?;
        let rows = st.query_map([ns], row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

pub fn all(db: &Db) -> Result<Vec<Server>> {
    db.with(|c| {
        let mut st = c.prepare(&format!("SELECT {COLS} FROM servers ORDER BY ns, name"))?;
        let rows = st.query_map([], row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

/// One server of `ns`. A server of another namespace is "not found", never shown.
pub fn get(db: &Db, ns: &str, id: &str) -> Result<Server> {
    list(db, ns)?.into_iter().find(|s| s.id == id).ok_or_else(|| KalypsoError::NotFound(format!("server {id}")))
}

/// The vault key holding a server's login.
pub fn secret_key(id: &str, auth: &str) -> String {
    let id: String =
        id.trim_start_matches("srv_").chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' }).collect();
    format!("SERVER_{id}_{}", if auth == "password" { "PASSWORD" } else { "KEY" })
}

/// Its login, from the vault.
pub fn login(db: &Db, vault: &Vault, s: &Server) -> Result<zeroize::Zeroizing<String>> {
    vault
        .lookup(db, &s.ns, &secret_key(&s.id, &s.auth))?
        .map(zeroize::Zeroizing::new)
        .ok_or_else(|| KalypsoError::Invalid(format!("{}'s login isn't in the vault any more: edit the server and add it again", s.name)))
}

fn clean_tags(tags: &[String]) -> Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for t in tags.iter().map(|t| t.trim().to_ascii_lowercase()).filter(|t| !t.is_empty()) {
        if !t.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)) || t.len() > 40 {
            return Err(KalypsoError::Invalid(format!("tag {t:?}: use letters, digits, - _ and . only")));
        }
        if !out.contains(&t) {
            out.push(t);
        }
    }
    Ok(out)
}

fn check_input(db: &Db, ns: &str, input: &ServerInput) -> Result<()> {
    let name = input.name.trim();
    if name.is_empty() || name.len() > 60 {
        return Err(KalypsoError::Invalid("give the server a name (up to 60 characters)".into()));
    }
    let host = input.host.trim();
    if host.is_empty() || host.contains(char::is_whitespace) || host.starts_with('-') || host.contains('/') || host.contains('@') {
        return Err(KalypsoError::Invalid("the host is a name or IP address, without user@ or a path".into()));
    }
    let user = input.user.trim();
    if user.is_empty() || user.starts_with('-') || !user.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)) {
        return Err(KalypsoError::Invalid("the user is a login name such as ubuntu or deploy".into()));
    }
    if !["key", "password"].contains(&input.auth.as_str()) {
        return Err(KalypsoError::Invalid(format!("unknown login kind {}", input.auth)));
    }
    if let Some(via) = input.via.as_deref().filter(|v| !v.is_empty()) {
        let jump = get(db, ns, via)?;
        if input.id.as_deref() == Some(via) {
            return Err(KalypsoError::Invalid("a server can't be its own jump host".into()));
        }
        // No loops: the jump host mustn't itself go through this server.
        let mut hop = jump.via.clone();
        let mut seen = 0;
        while let Some(h) = hop {
            if Some(h.as_str()) == input.id.as_deref() || seen > 8 {
                return Err(KalypsoError::Invalid("those jump hosts go round in a circle".into()));
            }
            hop = get(db, ns, &h).ok().and_then(|s| s.via);
            seen += 1;
        }
    }
    Ok(())
}

/// Add a server, or edit one (`input.id`). Its login goes to the vault; changing the host,
/// port or jump host forgets the pinned host key, since it's another machine.
pub fn save(db: &Db, vault: &Vault, ns: &str, input: ServerInput) -> Result<Server> {
    check_input(db, ns, &input)?;
    let tags = serde_json::to_string(&clean_tags(&input.tags)?).unwrap_or_else(|_| "[]".into());
    let secret = input.secret.as_deref().map(str::trim).filter(|s| !s.is_empty());
    if input.auth == "key" {
        if let Some(k) = secret {
            if !k.contains("PRIVATE KEY-----") {
                return Err(KalypsoError::Invalid("that isn't a private key: paste the whole file, from -----BEGIN to -----END".into()));
            }
        }
    }
    let via = input.via.clone().filter(|v| !v.is_empty());
    let port = input.port.unwrap_or(22);
    let (name, host, user) = (input.name.trim(), input.host.trim(), input.user.trim());
    let dup = |e: rusqlite::Error| match e {
        rusqlite::Error::SqliteFailure(f, _) if f.code == rusqlite::ErrorCode::ConstraintViolation => {
            KalypsoError::Conflict(format!("there's already a server called {name}"))
        }
        e => e.into(),
    };
    let id = match &input.id {
        Some(id) => {
            let old = get(db, ns, id)?;
            if secret.is_none() && old.auth != input.auth {
                return Err(KalypsoError::Invalid("a new login kind needs the new key or password".into()));
            }
            let moved = old.host != host || old.port != port || old.via != via;
            db.with(|c| {
                c.execute(
                    "UPDATE servers SET name = ?3, host = ?4, port = ?5, user = ?6, auth = ?7, via = ?8, tags = ?9, notes = ?10,
                       host_key = CASE WHEN ?11 THEN NULL ELSE host_key END,
                       status = CASE WHEN ?11 THEN 'unknown' ELSE status END
                     WHERE ns = ?1 AND id = ?2",
                    rusqlite::params![ns, id, name, host, port, user, input.auth, via, tags, input.notes, moved],
                )
                .map_err(dup)?;
                Ok(())
            })?;
            if secret.is_some() && old.auth != input.auth {
                forget_login(db, vault, &old)?;
            }
            id.clone()
        }
        None => {
            let Some(_) = secret else {
                return Err(KalypsoError::Invalid(format!("add the {}", if input.auth == "key" { "private key" } else { "password" })));
            };
            let id = new_id("srv");
            db.with(|c| {
                c.execute(
                    "INSERT INTO servers (id, ns, name, host, port, user, auth, via, tags, notes) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                    rusqlite::params![id, ns, name, host, port, user, input.auth, via, tags, input.notes],
                )
                .map_err(dup)?;
                Ok(())
            })?;
            id
        }
    };
    if let Some(s) = secret {
        vault.set(db, ns, &secret_key(&id, &input.auth), s, "gateway")?;
    }
    get(db, ns, &id)
}

fn forget_login(db: &Db, vault: &Vault, s: &Server) -> Result<()> {
    let key = secret_key(&s.id, &s.auth);
    if let Some(m) = vault.list(db, &s.ns)?.into_iter().find(|m| m.key == key) {
        vault.delete(db, &s.ns, &m.id)?;
    }
    Ok(())
}

/// Remove a server and its login. Servers reached through it lose their jump host.
pub fn delete(db: &Db, vault: &Vault, ns: &str, id: &str) -> Result<()> {
    let s = get(db, ns, id)?;
    forget_login(db, vault, &s)?;
    db.with(|c| {
        c.execute("DELETE FROM servers WHERE ns = ?1 AND id = ?2", (ns, id))?;
        Ok(())
    })
}

/// Trust the key the server shows now, after it changed (a reinstalled machine).
pub fn forget_host_key(db: &Db, ns: &str, id: &str) -> Result<Server> {
    get(db, ns, id)?;
    db.with(|c| {
        c.execute("UPDATE servers SET host_key = NULL, status = 'unknown', reason = '' WHERE ns = ?1 AND id = ?2", (ns, id))?;
        Ok(())
    })?;
    get(db, ns, id)
}

/// The result of connecting to a server.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Check {
    pub status: &'static str,
    pub reason: String,
    pub latency_ms: Option<u32>,
    /// The host key seen, to pin on first connect.
    pub host_key: Option<String>,
    pub os: Option<String>,
    pub arch: Option<String>,
    pub engines: Option<Vec<String>>,
}

/// Write a check. True when what the UI shows changed. Pins the host key on first connect.
pub fn record(db: &Db, s: &Server, c: &Check) -> Result<bool> {
    let changed = s.status != c.status
        || s.reason != c.reason
        || c.os.as_ref().is_some_and(|o| *o != s.os)
        || c.engines.as_ref().is_some_and(|e| *e != s.engines);
    let engines = c.engines.as_ref().map(|e| serde_json::to_string(e).unwrap_or_else(|_| "[]".into()));
    db.with(|conn| {
        conn.execute(
            "UPDATE servers SET status = ?2, reason = ?3, latency_ms = ?4, checked_at = CURRENT_TIMESTAMP,
               host_key = COALESCE(host_key, ?5), os = COALESCE(?6, os), arch = COALESCE(?7, arch), engines = COALESCE(?8, engines)
             WHERE id = ?1",
            rusqlite::params![s.id, c.status, c.reason, c.latency_ms, c.host_key, c.os, c.arch, engines],
        )?;
        conn.execute(
            "INSERT INTO server_checks (server_id, status, latency_ms, reason) VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![s.id, c.status, c.latency_ms, c.reason],
        )?;
        conn.execute(
            "DELETE FROM server_checks WHERE server_id = ?1 AND rowid NOT IN
               (SELECT rowid FROM server_checks WHERE server_id = ?1 ORDER BY rowid DESC LIMIT ?2)",
            rusqlite::params![s.id, HISTORY as i64],
        )?;
        Ok(())
    })?;
    Ok(changed)
}

pub fn history(db: &Db, ns: &str, id: &str) -> Result<Vec<ServerCheck>> {
    get(db, ns, id)?;
    db.with(|c| {
        let mut st = c.prepare("SELECT at, status, latency_ms, reason FROM server_checks WHERE server_id = ?1 ORDER BY rowid DESC")?;
        let rows = st
            .query_map([id], |r| {
                Ok(ServerCheck {
                    at: r.get(0)?,
                    status: r.get(1)?,
                    latency_ms: r.get::<_, Option<i64>>(2)?.map(|n| n.max(0) as u32),
                    reason: r.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

/// A server found in a file to import: what the form would send, without the login.
#[derive(Debug, Clone, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct Found {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    /// The jump host's name, when it is another server in the same file.
    pub via: Option<String>,
    /// The key file it names (`IdentityFile`), for the person to pick; never read here.
    pub identity_file: Option<String>,
    pub tags: Vec<String>,
}

/// Servers in an OpenSSH client config (`~/.ssh/config`). Patterns (`Host *`) are skipped; their
/// settings fill in the hosts below them the way ssh does, first value wins.
pub fn parse_ssh_config(text: &str) -> Vec<Found> {
    struct Block {
        patterns: Vec<String>,
        opts: Vec<(String, String)>,
    }
    let mut blocks: Vec<Block> = vec![Block { patterns: vec!["*".into()], opts: vec![] }];
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (k, v) = match line.split_once(|c: char| c.is_whitespace() || c == '=') {
            Some((k, v)) => (k.trim().to_ascii_lowercase(), v.trim().trim_start_matches('=').trim().trim_matches('"').to_string()),
            None => continue,
        };
        match k.as_str() {
            "host" => blocks.push(Block { patterns: v.split_whitespace().map(str::to_string).collect(), opts: vec![] }),
            "match" => blocks.push(Block { patterns: vec![], opts: vec![] }),
            _ => blocks.last_mut().expect("a block").opts.push((k, v)),
        }
    }
    let glob = |pat: &str, name: &str| -> bool {
        fn m(p: &[u8], n: &[u8]) -> bool {
            match (p.first(), n.first()) {
                (None, None) => true,
                (Some(b'*'), _) => m(&p[1..], n) || (!n.is_empty() && m(p, &n[1..])),
                (Some(b'?'), Some(_)) => m(&p[1..], &n[1..]),
                (Some(a), Some(b)) if a == b => m(&p[1..], &n[1..]),
                _ => false,
            }
        }
        m(pat.as_bytes(), name.as_bytes())
    };
    let names: Vec<String> =
        blocks.iter().flat_map(|b| b.patterns.iter()).filter(|p| !p.contains(['*', '?', '!'])).cloned().collect::<Vec<_>>();
    let mut out: Vec<Found> = Vec::new();
    for name in names {
        if out.iter().any(|f| f.name == name) {
            continue;
        }
        let opt = |key: &str| -> Option<String> {
            blocks
                .iter()
                .filter(|b| {
                    b.patterns.iter().any(|p| !p.starts_with('!') && glob(p, &name))
                        && !b.patterns.iter().any(|p| p.strip_prefix('!').is_some_and(|q| glob(q, &name)))
                })
                .flat_map(|b| b.opts.iter())
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone())
        };
        let host = opt("hostname").unwrap_or_else(|| name.clone());
        let via = opt("proxyjump").filter(|j| j != "none").map(|j| {
            // The first hop, without user@ or :port.
            let first = j.split(',').next().unwrap_or("").to_string();
            let first = first.rsplit('@').next().unwrap_or("").to_string();
            first.split(':').next().unwrap_or("").to_string()
        });
        out.push(Found {
            name: name.clone(),
            host,
            port: opt("port").and_then(|p| p.parse().ok()).unwrap_or(22),
            user: opt("user").unwrap_or_default(),
            via,
            identity_file: opt("identityfile"),
            tags: vec![],
        });
    }
    out
}

/// Servers in a CSV with a header row: `name,host,port,user,tags` (`port` and `tags` optional,
/// tags separated by spaces or `;`).
pub fn parse_csv(text: &str) -> Result<Vec<Found>> {
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#'));
    let header: Vec<String> = lines.next().unwrap_or("").split(',').map(|h| h.trim().to_ascii_lowercase()).collect();
    let col = |name: &str| header.iter().position(|h| h == name);
    let (Some(n), Some(h)) = (col("name"), col("host")) else {
        return Err(KalypsoError::Invalid("the first line must name the columns: name,host,port,user,tags".into()));
    };
    let (p, u, t) = (col("port"), col("user"), col("tags"));
    let mut out = Vec::new();
    for (i, line) in lines.enumerate() {
        let cells: Vec<&str> = line.split(',').map(|c| c.trim().trim_matches('"')).collect();
        let cell = |c: Option<usize>| c.and_then(|c| cells.get(c)).copied().unwrap_or("");
        let port = match cell(p) {
            "" => 22,
            v => v.parse().map_err(|_| KalypsoError::Invalid(format!("line {}: the port {v:?} isn't a number", i + 2)))?,
        };
        out.push(Found {
            name: cell(Some(n)).to_string(),
            host: cell(Some(h)).to_string(),
            port,
            user: cell(u).to_string(),
            via: None,
            identity_file: None,
            tags: cell(t).split([' ', ';']).filter(|s| !s.is_empty()).map(str::to_string).collect(),
        });
    }
    Ok(out)
}

/// A group of an Ansible inventory: its hosts with their variables, child groups and variables.
#[derive(Default)]
struct Group {
    hosts: Vec<(String, Vec<(String, String)>)>,
    children: Vec<String>,
    vars: Vec<(String, String)>,
}

/// Servers in an Ansible inventory, INI or YAML: `ansible_host`, `ansible_port`, `ansible_user`
/// and `ansible_ssh_private_key_file`, from the host or its groups; the groups become tags.
/// Numeric ranges (`web[01:03]`) are expanded.
pub fn parse_ansible(text: &str) -> Result<Vec<Found>> {
    let first = text.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with(['#', ';']));
    let yaml = first.is_some_and(|l| l == "---" || l.ends_with(':') || l.contains(": "));
    let groups = if yaml { ansible_yaml(text) } else { ansible_ini(text) };
    let mut names: Vec<&str> = Vec::new();
    for (_, g) in &groups {
        for (h, _) in &g.hosts {
            if !names.contains(&h.as_str()) {
                names.push(h);
            }
        }
    }
    let mut out = Vec::new();
    for name in names {
        // The groups holding it, then their parents, closest first, then `all`.
        let mut chain: Vec<&str> = groups.iter().filter(|(_, g)| g.hosts.iter().any(|(h, _)| h == name)).map(|(n, _)| n.as_str()).collect();
        let mut i = 0;
        while i < chain.len() {
            for (n, g) in &groups {
                if g.children.iter().any(|c| c == chain[i]) && !chain.contains(&n.as_str()) {
                    chain.push(n);
                }
            }
            i += 1;
        }
        chain.push("all");
        let host_vars = groups.iter().flat_map(|(_, g)| &g.hosts).filter(|(h, _)| h == name).flat_map(|(_, v)| v);
        let group_vars = chain.iter().filter_map(|c| groups.iter().find(|(n, _)| n == c)).flat_map(|(_, g)| &g.vars);
        let vars: Vec<&(String, String)> = host_vars.chain(group_vars).collect();
        let var = |keys: &[&str]| vars.iter().find(|(k, _)| keys.contains(&k.as_str())).map(|(_, v)| v.clone());
        // `host:port` in the name is ssh's port too.
        let (base, name_port) = match name.rsplit_once(':') {
            Some((b, p)) if p.parse::<u16>().is_ok() => (b, p.parse().ok()),
            _ => (name, None),
        };
        let port = match var(&["ansible_port", "ansible_ssh_port"]) {
            Some(v) => v.parse().map_err(|_| KalypsoError::Invalid(format!("{base}: the port {v:?} isn't a number")))?,
            None => name_port.unwrap_or(22),
        };
        out.push(Found {
            name: base.to_string(),
            host: var(&["ansible_host", "ansible_ssh_host"]).unwrap_or_else(|| base.to_string()),
            port,
            user: var(&["ansible_user", "ansible_ssh_user"]).unwrap_or_default(),
            via: None,
            identity_file: var(&["ansible_ssh_private_key_file", "ansible_private_key_file"]),
            tags: chain.iter().filter(|c| !matches!(**c, "all" | "ungrouped")).map(|c| c.to_string()).collect(),
        });
    }
    Ok(out)
}

/// `web[01:03].x` as `web01.x`, `web02.x`, `web03.x`, keeping the zero padding; also letters
/// (`[a:c]`) and a step (`[1:9:2]`), as Ansible does.
fn expand_range(pattern: &str) -> Vec<String> {
    let expanded = pattern.split_once('[').and_then(|(pre, rest)| {
        let (inner, post) = rest.split_once(']')?;
        let mut parts = inner.split(':');
        let (a, b) = (parts.next()?, parts.next()?);
        let step = parts.next().unwrap_or("1").parse::<usize>().ok().filter(|s| *s > 0)?;
        let letter = |x: &str| (x.len() == 1 && x.as_bytes()[0].is_ascii_alphabetic()).then(|| x.as_bytes()[0]);
        let items: Vec<String> = match (a.parse::<u32>(), b.parse::<u32>(), letter(a), letter(b)) {
            (Ok(from), Ok(to), ..) if from <= to && to - from < 1000 => {
                (from..=to).step_by(step).map(|n| format!("{n:0width$}", width = a.len())).collect()
            }
            (.., Some(from), Some(to)) if from <= to => (from..=to).step_by(step).map(|c| (c as char).to_string()).collect(),
            _ => return None,
        };
        Some(items.iter().flat_map(|x| expand_range(&format!("{pre}{x}{post}"))).collect())
    });
    expanded.unwrap_or_else(|| vec![pattern.to_string()])
}

fn unquote(v: &str) -> String {
    v.trim().trim_matches(|c| c == '"' || c == '\'').to_string()
}

fn ansible_ini(text: &str) -> Vec<(String, Group)> {
    let mut groups: Vec<(String, Group)> = vec![("ungrouped".into(), Group::default())];
    let (mut at, mut kind) = (0, "hosts");
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        if let Some(head) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            let (name, k) = head.split_once(':').unwrap_or((head, "hosts"));
            kind = if k == "children" || k == "vars" { k } else { "hosts" };
            at = groups.iter().position(|(n, _)| n == name).unwrap_or_else(|| {
                groups.push((name.to_string(), Group::default()));
                groups.len() - 1
            });
            continue;
        }
        let mut words = line.split_whitespace();
        let first = words.next().unwrap_or_default();
        let g = &mut groups[at].1;
        match kind {
            "children" => g.children.push(first.to_string()),
            "vars" => {
                if let Some((k, v)) = line.split_once('=') {
                    g.vars.push((k.trim().to_string(), unquote(v)));
                }
            }
            _ => {
                let vars: Vec<(String, String)> =
                    words.filter_map(|w| w.split_once('=')).map(|(k, v)| (k.to_string(), unquote(v))).collect();
                g.hosts.extend(expand_range(first).into_iter().map(|h| (h, vars.clone())));
            }
        }
    }
    groups
}

enum Yaml {
    Map(Vec<(String, Yaml)>),
    Scalar(String),
}

/// The block mapping starting at `lines[*i]`: the small part of YAML inventories use.
/// shortcut: no lists, anchors or multi-line strings (inventory vars rarely need them for what is
/// read here); use a YAML crate if inventories need more.
fn yaml_map(lines: &[(usize, &str)], i: &mut usize) -> Vec<(String, Yaml)> {
    let mut out = Vec::new();
    let Some(&(indent, _)) = lines.get(*i) else { return out };
    while let Some(&(d, line)) = lines.get(*i) {
        if d < indent {
            break;
        }
        *i += 1;
        let (k, v) = match line.strip_suffix(':') {
            Some(k) => (k, ""),
            None => match line.split_once(": ") {
                Some(kv) => kv,
                None => continue,
            },
        };
        if d > indent || k.starts_with("- ") {
            continue;
        }
        let v = v.trim();
        let value = if v.is_empty() || v == "~" || v == "null" {
            let deeper = lines.get(*i).is_some_and(|&(n, _)| n > indent);
            Yaml::Map(if deeper { yaml_map(lines, i) } else { vec![] })
        } else if let Some(flow) = v.strip_prefix('{').and_then(|f| f.strip_suffix('}')) {
            Yaml::Map(flow.split(',').filter_map(|kv| kv.split_once(':')).map(|(k, v)| (unquote(k), Yaml::Scalar(unquote(v)))).collect())
        } else {
            Yaml::Scalar(unquote(v))
        };
        out.push((unquote(k), value));
    }
    out
}

fn ansible_yaml(text: &str) -> Vec<(String, Group)> {
    let lines: Vec<(usize, &str)> = text
        .lines()
        .map(|l| match l.find(" #") {
            Some(c) => &l[..c],
            None => l,
        })
        .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#') && !matches!(l.trim(), "---" | "..."))
        .map(|l| (l.len() - l.trim_start().len(), l.trim()))
        .collect();
    fn scalars(m: &[(String, Yaml)]) -> Vec<(String, String)> {
        m.iter()
            .filter_map(|(k, v)| match v {
                Yaml::Scalar(s) => Some((k.clone(), s.clone())),
                Yaml::Map(_) => None,
            })
            .collect()
    }
    fn walk(name: &str, body: &[(String, Yaml)], groups: &mut Vec<(String, Group)>) {
        let mut g = Group::default();
        for (k, v) in body {
            let Yaml::Map(m) = v else { continue };
            match k.as_str() {
                "hosts" => {
                    for (h, vars) in m {
                        let vars = match vars {
                            Yaml::Map(v) => scalars(v),
                            Yaml::Scalar(_) => vec![],
                        };
                        g.hosts.extend(expand_range(h).into_iter().map(|h| (h, vars.clone())));
                    }
                }
                "vars" => g.vars = scalars(m),
                "children" => {
                    for (c, body) in m {
                        g.children.push(c.clone());
                        walk(c, if let Yaml::Map(b) = body { b } else { &[] }, groups);
                    }
                }
                _ => {}
            }
        }
        // A group named under several parents (or again at the top) is one group.
        match groups.iter_mut().find(|(n, _)| n == name) {
            Some((_, old)) => {
                old.hosts.extend(g.hosts);
                old.children.extend(g.children);
                old.vars.extend(g.vars);
            }
            None => groups.push((name.to_string(), g)),
        }
    }
    let mut groups = Vec::new();
    for (name, body) in yaml_map(&lines, &mut 0) {
        walk(&name, if let Yaml::Map(b) = &body { b } else { &[] }, &mut groups);
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (Db, Vault) {
        let db = Db::open_in_memory().unwrap();
        let vault = Vault::ephemeral();
        for ns in ["work", "home"] {
            db.with(|c| {
                c.execute("INSERT INTO namespaces (id, name) VALUES (?1, ?1)", [ns])?;
                Ok(())
            })
            .unwrap();
            vault.create_ns_key(&db, ns).unwrap();
        }
        (db, vault)
    }

    const KEY: &str = "-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n-----END OPENSSH PRIVATE KEY-----";

    fn input(name: &str) -> ServerInput {
        ServerInput {
            name: name.into(),
            host: "10.0.0.5".into(),
            user: "deploy".into(),
            auth: "key".into(),
            secret: Some(KEY.into()),
            tags: vec!["Prod".into(), "gpu".into(), "prod".into()],
            ..Default::default()
        }
    }

    #[test]
    fn servers_keep_their_login_in_the_vault_and_to_their_namespace() {
        let (db, vault) = setup();
        let s = save(&db, &vault, "work", input("db-1")).unwrap();
        assert_eq!(s.tags, vec!["prod", "gpu"]);
        assert_eq!(s.port, 22);
        assert_eq!(*login(&db, &vault, &s).unwrap(), KEY);
        let meta = vault.list(&db, "work").unwrap();
        assert_eq!(meta[0].scope, "gateway", "no sandbox gets a server login");

        assert!(list(&db, "home").unwrap().is_empty());
        assert!(get(&db, "home", &s.id).is_err(), "other namespaces can't see it");
        assert!(delete(&db, &vault, "home", &s.id).is_err());

        assert!(matches!(save(&db, &vault, "work", input("db-1")), Err(KalypsoError::Conflict(_))));
        delete(&db, &vault, "work", &s.id).unwrap();
        assert!(vault.list(&db, "work").unwrap().is_empty(), "its login goes with it");
    }

    #[test]
    fn bad_input_is_refused() {
        let (db, vault) = setup();
        for (field, bad) in [("host", "-oProxyCommand=x"), ("host", "root@x"), ("user", "-x"), ("user", "a b")] {
            let mut i = input("x");
            if field == "host" {
                i.host = bad.into();
            } else {
                i.user = bad.into();
            }
            assert!(save(&db, &vault, "work", i).is_err(), "{field} {bad}");
        }
        assert!(save(&db, &vault, "work", ServerInput { secret: Some("hunter2".into()), ..input("x") }).is_err(), "not a key");
        assert!(save(&db, &vault, "work", ServerInput { secret: None, ..input("x") }).is_err(), "no login");
    }

    #[test]
    fn jump_hosts_stay_in_the_namespace_and_never_loop() {
        let (db, vault) = setup();
        let a = save(&db, &vault, "work", input("a")).unwrap();
        let b = save(&db, &vault, "work", ServerInput { via: Some(a.id.clone()), ..input("b") }).unwrap();
        assert_eq!(b.via.as_deref(), Some(a.id.as_str()));
        let loop_back = ServerInput { id: Some(a.id.clone()), via: Some(b.id.clone()), secret: None, ..input("a") };
        assert!(save(&db, &vault, "work", loop_back).is_err());
        let other = save(&db, &vault, "home", input("c")).unwrap();
        assert!(save(&db, &vault, "work", ServerInput { via: Some(other.id), ..input("d") }).is_err());
    }

    #[test]
    fn the_host_key_is_pinned_and_moving_the_server_forgets_it() {
        let (db, vault) = setup();
        let s = save(&db, &vault, "work", input("a")).unwrap();
        let seen = Check { status: "up", host_key: Some("SHA256:one".into()), os: Some("Ubuntu 24.04".into()), ..Default::default() };
        assert!(record(&db, &s, &seen).unwrap());
        let s = get(&db, "work", &s.id).unwrap();
        assert_eq!(s.host_key.as_deref(), Some("SHA256:one"));
        record(&db, &s, &Check { status: "up", host_key: Some("SHA256:two".into()), ..Default::default() }).unwrap();
        assert_eq!(get(&db, "work", &s.id).unwrap().host_key.as_deref(), Some("SHA256:one"), "the first key stays");
        assert_eq!(history(&db, "work", &s.id).unwrap().len(), 2);

        let edit = ServerInput { id: Some(s.id.clone()), host: "10.0.0.9".into(), secret: None, ..input("a") };
        assert_eq!(save(&db, &vault, "work", edit).unwrap().host_key, None, "another machine");
    }

    #[test]
    fn ssh_config_hosts_are_found() {
        let cfg = "Host web-1 web-2\n  HostName 10.1.0.%h\n  Port 2222\n\nHost db\n  HostName db.internal\n  User postgres\n  ProxyJump admin@bastion:22\n  IdentityFile ~/.ssh/db_ed25519\n\nHost bastion\n  HostName 203.0.113.7\n\nHost *.corp !skip.corp\n  User corp\n\nHost *\n  User fallback\n";
        let found = parse_ssh_config(cfg);
        let names: Vec<&str> = found.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["web-1", "web-2", "db", "bastion"]);
        let db = &found[2];
        assert_eq!((db.host.as_str(), db.user.as_str(), db.port), ("db.internal", "postgres", 22));
        assert_eq!(db.via.as_deref(), Some("bastion"));
        assert_eq!(db.identity_file.as_deref(), Some("~/.ssh/db_ed25519"));
        assert_eq!((found[0].port, found[0].user.as_str()), (2222, "fallback"));
    }

    #[test]
    fn csv_rows_are_found() {
        let found = parse_csv("name,host,user,port,tags\ngpu-1,10.0.0.1,ubuntu,,gpu eu-west\n\nweb,web.example.com,deploy,2200,prod;web\n")
            .unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].tags, vec!["gpu", "eu-west"]);
        assert_eq!((found[1].port, found[1].tags.len()), (2200, 2));
        assert!(parse_csv("host,user\nx,y").is_err());
        assert!(parse_csv("name,host,port\nx,y,abc").is_err());
    }

    #[test]
    fn ansible_inventories_are_found() {
        let ini = "# comment\nbastion ansible_host=203.0.113.7\n\n[web]\nweb[01:02].example.com ansible_user=deploy\n\n[db]\ndb-1 ansible_host=10.0.0.5 ansible_port=2222 ansible_ssh_private_key_file=~/.ssh/db\n\n[prod:children]\nweb\ndb\n\n[prod:vars]\nansible_user=ops\n\n[all:vars]\nansible_user=root\n";
        let found = parse_ansible(ini).unwrap();
        let names: Vec<&str> = found.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["bastion", "web01.example.com", "web02.example.com", "db-1"]);
        assert_eq!((found[0].host.as_str(), found[0].user.as_str()), ("203.0.113.7", "root"));
        assert!(found[0].tags.is_empty());
        assert_eq!((found[1].user.as_str(), found[1].tags.clone()), ("deploy", vec!["web".to_string(), "prod".into()]));
        let db = &found[3];
        assert_eq!((db.host.as_str(), db.port, db.user.as_str()), ("10.0.0.5", 2222, "ops"));
        assert_eq!(db.identity_file.as_deref(), Some("~/.ssh/db"));

        let yaml = "---\nall:\n  vars:\n    ansible_user: root\n  hosts:\n    bastion:\n      ansible_host: 203.0.113.7  # the way in\n    \"jump:2200\":\n  children:\n    prod:\n      vars:\n        ansible_user: ops\n      children:\n        db:\n          hosts:\n            db-1: {ansible_host: 10.0.0.5, ansible_port: 2222}\n            db-2:\n              ansible_host: '10.0.0.6'\n              ntp:\n                - a\n                - b\n";
        let found = parse_ansible(yaml).unwrap();
        let names: Vec<&str> = found.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["db-1", "db-2", "bastion", "jump"]);
        assert_eq!((found[0].host.as_str(), found[0].port, found[0].user.as_str()), ("10.0.0.5", 2222, "ops"));
        assert_eq!(found[0].tags, vec!["db", "prod"]);
        assert_eq!(found[1].host, "10.0.0.6");
        assert_eq!((found[2].host.as_str(), found[2].user.as_str()), ("203.0.113.7", "root"));
        assert_eq!((found[3].host.as_str(), found[3].port), ("jump", 2200));

        // A group under two parents keeps its vars and gets both as tags.
        let twice = "all:\n  children:\n    eu:\n      children:\n        db:\n          vars:\n            ansible_user: pg\n          hosts:\n            db-1:\n    prod:\n      children:\n        db:\n";
        let found = parse_ansible(twice).unwrap();
        assert_eq!((found[0].user.as_str(), found[0].tags.clone()), ("pg", vec!["db".to_string(), "eu".into(), "prod".into()]));

        assert_eq!(expand_range("w[1:5:2]"), ["w1", "w3", "w5"]);
        assert_eq!(expand_range("db-[a:c]-[01:02]"), ["db-a-01", "db-a-02", "db-b-01", "db-b-02", "db-c-01", "db-c-02"]);
        assert_eq!(expand_range("x[3:1]"), ["x[3:1]"]);
        assert!(parse_ansible("[web]\nx ansible_port=abc\n").is_err());
        assert!(parse_ansible("").unwrap().is_empty());
    }
}
