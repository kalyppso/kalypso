//! The inbox (#104): everything that needs the user, stored, shown on one page, and sent on to
//! the channels a namespace set up (Slack, Discord, Teams, ntfy, or a signed webhook).
//!
//! A channel's address is a credential, so it lives in the vault (gateway scope: sandboxes never
//! get it) and never appears in an error. Secret values are taken out of a notification before it
//! is stored or sent.
//!
//! Slack and Discord channels with a bot token can also answer approvals, with buttons on the
//! message (#206, `answer.rs` and `chat.rs`). Other channels only send.

mod answer;
mod chat;

pub use answer::Decide;
pub use chat::Endpoints;

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::error::{KalypsoError, Result};
use crate::store::Db;
use crate::vault::{new_id, Vault};

pub const KINDS: &[&str] = &["approval", "budget", "agent_failed", "agent_done", "engine", "server"];
const CHANNELS: &[&str] = &["slack", "discord", "teams", "ntfy", "webhook"];
/// Notifications kept per namespace.
const KEEP: i64 = 1000;
/// Characters of a body that are kept and sent. Discord takes 2000 in all.
const MAX_BODY: usize = 1500;
/// Waits before the second, third and fourth try.
const RETRIES: &[Duration] = &[Duration::from_secs(2), Duration::from_secs(10), Duration::from_secs(60)];

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct Notification {
    #[ts(type = "number")]
    pub id: i64,
    pub ns: String,
    pub ts: String,
    /// "approval", "budget", "agent_failed", "agent_done", "engine" or "server".
    pub kind: String,
    pub title: String,
    pub body: String,
    pub agent_id: Option<String>,
    /// The approval it is about, while that is still waiting for an answer.
    pub approval: Option<String>,
    pub read: bool,
}

#[derive(Debug, Clone, Default)]
pub struct New<'a> {
    pub kind: &'a str,
    pub title: String,
    pub body: String,
    pub agent_id: Option<&'a str>,
    pub approval: Option<&'a str>,
    /// An approval that can be answered with a button (not a request for a secret's value).
    pub answerable: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct Channel {
    pub id: String,
    pub ns: String,
    pub name: String,
    /// "slack", "discord", "teams", "ntfy" or "webhook".
    pub kind: String,
    pub kinds: Vec<String>,
    pub enabled: bool,
    pub last_ok: Option<String>,
    /// Why the last delivery failed; empty once one works.
    pub last_error: Option<String>,
    /// The secret a webhook's signature is made with, by name, for the receiver's side.
    pub signing_secret: Option<String>,
    /// Slack or Discord only: a bot token is saved, so approvals sent here carry buttons.
    pub answers: bool,
    /// Chat accounts (Slack member IDs, Discord user IDs) linked to this KALYPSO user: the only
    /// ones whose presses count.
    pub approvers: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, TS)]
#[ts(export)]
pub struct ChannelInput {
    #[serde(default)]
    #[ts(optional)]
    pub id: Option<String>,
    pub name: String,
    pub kind: String,
    /// Absent keeps the saved address.
    #[serde(default)]
    #[ts(optional)]
    pub url: Option<String>,
    pub kinds: Vec<String>,
    pub enabled: bool,
    /// Slack: an app-level token (`xapp-`); Discord: a bot token. Absent keeps the saved one,
    /// empty removes it.
    #[serde(default)]
    #[ts(optional)]
    pub bot_token: Option<String>,
    /// Absent keeps the saved list.
    #[serde(default)]
    #[ts(optional)]
    pub approvers: Option<Vec<String>>,
}

fn secret_key(id: &str, what: &str) -> String {
    format!("NOTIFY_{}_{what}", id.to_ascii_uppercase().replace('-', "_"))
}

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    s.chars().take(n - 1).chain(['…']).collect()
}

pub struct Inbox {
    db: Arc<Db>,
    vault: Arc<Vault>,
    http: reqwest::Client,
    /// The namespace whose inbox or channels changed.
    changed: tokio::sync::broadcast::Sender<String>,
    tickets: answer::Tickets,
    /// Answers a held call; set once the gateway is up.
    decide: OnceLock<Decide>,
    pub endpoints: Endpoints,
    /// Channels changed: open or close chat connections.
    reload: tokio::sync::Notify,
}

impl Inbox {
    pub fn new(db: Arc<Db>, vault: Arc<Vault>) -> Arc<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            // An address is used as it was given; it can't hand the message on elsewhere.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("HTTP client builds");
        Arc::new(Self {
            db,
            vault,
            http,
            changed: tokio::sync::broadcast::channel(64).0,
            tickets: Default::default(),
            decide: OnceLock::new(),
            endpoints: Endpoints::default(),
            reload: tokio::sync::Notify::new(),
        })
    }

    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<String> {
        self.changed.subscribe()
    }

    /// Store a notification and send it to the channels that take its kind.
    pub fn notify(self: &Arc<Self>, ns: &str, new: New<'_>) {
        let answerable = new.answerable && self.decide.get().is_some();
        let n = match self.store(ns, new) {
            Ok(n) => n,
            Err(e) => return tracing::error!(error = %e, ns, "could not store a notification"),
        };
        let _ = self.changed.send(ns.into());
        if n.read {
            return; // muted
        }
        let channels = self.channels(ns).unwrap_or_default();
        for c in channels.into_iter().filter(|c| c.enabled && c.kinds.contains(&n.kind)) {
            let ticket = match &n.approval {
                Some(a) if answerable && c.answers && !c.approvers.is_empty() => {
                    Some(self.tickets.issue(ns, a, &c.id, crate::policy::APPROVAL_TIMEOUT))
                }
                _ => None,
            };
            let (me, n) = (self.clone(), n.clone());
            tokio::spawn(async move {
                let _ = me.deliver(&c, &n, ticket.as_deref(), RETRIES).await;
            });
        }
    }

    fn store(&self, ns: &str, new: New<'_>) -> Result<Notification> {
        let (mut title, mut body) = (new.title, new.body);
        match self.vault.values_for_scan(&self.db, ns) {
            Ok(secrets) => {
                title = crate::policy::hide_secrets(&title, &secrets);
                body = crate::policy::hide_secrets(&body, &secrets);
            }
            // Can't tell whether it holds one, so leave the text out.
            Err(_) => (title, body) = ("KALYPSO needs you".into(), "Open KALYPSO to see why.".into()),
        }
        // A muted agent still shows in the inbox, as read. Approvals always get through: the
        // agent is standing still until they are answered.
        let muted = new.kind != "approval" && new.agent_id.is_some_and(|a| self.muted_until(a).is_some());
        let id = self.db.with(|c| {
            c.execute(
                "INSERT INTO notifications (ns, kind, title, body, agent_id, approval, read_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, CASE WHEN ?7 THEN CURRENT_TIMESTAMP END)",
                rusqlite::params![ns, new.kind, clip(&title, 200), clip(&body, MAX_BODY), new.agent_id, new.approval, muted],
            )?;
            let id = c.last_insert_rowid();
            c.execute(
                "DELETE FROM notifications WHERE ns = ?1 AND id <= (SELECT id FROM notifications WHERE ns = ?1 ORDER BY id DESC LIMIT 1 OFFSET ?2)",
                (ns, KEEP),
            )?;
            Ok(id)
        })?;
        self.db.with(|c| Ok(c.query_row(&format!("{SELECT} WHERE id = ?1"), [id], row)?))
    }

    pub fn list(&self, ns: &str, limit: u32) -> Result<Vec<Notification>> {
        self.db.with(|c| {
            let mut st = c.prepare(&format!("{SELECT} WHERE ns = ?1 ORDER BY id DESC LIMIT ?2"))?;
            let rows = st.query_map((ns, limit.min(KEEP as u32)), row)?.collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        })
    }

    pub fn unread(&self, ns: &str) -> Result<u32> {
        self.db.with(|c| Ok(c.query_row("SELECT count(*) FROM notifications WHERE ns = ?1 AND read_at IS NULL", [ns], |r| r.get(0))?))
    }

    /// Mark one notification read or unread, or all of them read.
    pub fn mark(&self, ns: &str, id: Option<i64>, read: bool) -> Result<()> {
        self.db.with(|c| {
            c.execute(
                "UPDATE notifications SET read_at = CASE WHEN ?3 THEN COALESCE(read_at, CURRENT_TIMESTAMP) END WHERE ns = ?1 AND (?2 IS NULL OR id = ?2)",
                (ns, id, read),
            )?;
            Ok(())
        })?;
        let _ = self.changed.send(ns.into());
        Ok(())
    }

    /// An approval stopped waiting: its notification is done with, its buttons stop working,
    /// and Discord messages still showing them lose them.
    pub fn settled(self: &Arc<Self>, approval: &str) {
        self.settle("approval = ?1", approval);
        for (channel, (to, message)) in self.tickets.forget(approval) {
            let me = self.clone();
            tokio::spawn(async move {
                let Some(ch) = me.all_channels().ok().and_then(|all| all.into_iter().find(|c| c.id == channel)) else { return };
                if let Ok(Some(token)) = me.vault.lookup(&me.db, &ch.ns, &secret_key(&ch.id, "BOT")) {
                    chat::discord_close(&me, &token, &to, &message).await;
                }
            });
        }
    }

    /// Approvals don't outlive KALYPSO, so none from the last session is still waiting.
    pub fn reset_after_restart(&self) {
        self.tickets.forget_all();
        self.settle("approval IS NOT NULL AND ?1 = ''", "");
    }

    // ---------- Answering from chat (#206) ----------

    /// Start taking answers from Slack and Discord, and keep the connections in step with the
    /// channels: one per enabled channel with a bot token and at least one approver.
    pub fn start_answering(self: &Arc<Self>, decide: Decide) {
        if self.decide.set(decide).is_err() {
            return;
        }
        let me = self.clone();
        tokio::spawn(async move {
            let mut open: HashMap<String, ([u8; 32], tokio::task::JoinHandle<()>)> = HashMap::new();
            loop {
                let mut want = HashMap::new();
                for c in me.all_channels().unwrap_or_default() {
                    if !(c.enabled && c.answers && !c.approvers.is_empty()) {
                        continue;
                    }
                    if let Ok(Some(token)) = me.vault.lookup(&me.db, &c.ns, &secret_key(&c.id, "BOT")) {
                        use sha2::Digest;
                        let print: [u8; 32] = sha2::Sha256::digest(format!("{token}\n{}", c.approvers.join(",")).as_bytes()).into();
                        want.insert(c.id.clone(), (print, c, token));
                    }
                }
                open.retain(|id, (print, task)| {
                    let keep = want.get(id).is_some_and(|(p, _, _)| p == print) && !task.is_finished();
                    if !keep {
                        task.abort();
                    }
                    keep
                });
                for (id, (print, c, token)) in want {
                    open.entry(id).or_insert_with(|| (print, tokio::spawn(chat::listen(me.clone(), c, token))));
                }
                // A connection that gave up is tried again when a channel is saved, or after an hour.
                let _ = tokio::time::timeout(Duration::from_secs(3600), me.reload.notified()).await;
            }
        });
    }

    /// Check a button press and answer the call it is for.
    fn answer_press(&self, service: &str, approvers: &[String], press: &answer::Press<'_>) -> std::result::Result<String, answer::Refused> {
        let Some(decide) = self.decide.get() else { return Err(answer::Refused::Gone) };
        let done = answer::answer(&self.tickets, approvers, service, press, decide);
        if let Err(why) = &done {
            tracing::info!(service, user = press.user_id, ?why, "a chat answer was refused");
        }
        done
    }

    fn note_ok(&self, id: &str) {
        let _ = self.db.with(|c| {
            Ok(c.execute("UPDATE notify_channels SET last_error = NULL WHERE id = ?1 AND last_error LIKE 'can''t take answers%'", [id])?)
        });
    }

    fn note_error(&self, id: &str, why: &str) {
        let ns = self.db.with(|c| {
            Ok(c.query_row("UPDATE notify_channels SET last_error = ?2 WHERE id = ?1 RETURNING ns", [id, why], |r| r.get::<_, String>(0))?)
        });
        if let Ok(ns) = ns {
            let _ = self.changed.send(ns);
        }
    }

    fn settle(&self, which: &str, arg: &str) {
        let done = self.db.with(|c| {
            let mut st = c.prepare(&format!(
                "UPDATE notifications SET approval = NULL, read_at = COALESCE(read_at, CURRENT_TIMESTAMP) WHERE {which} RETURNING ns"
            ))?;
            let ns = st.query_map([arg], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(ns)
        });
        match done {
            Ok(all) => all.into_iter().for_each(|ns| drop(self.changed.send(ns))),
            Err(e) => tracing::warn!(error = %e, "could not settle a notification"),
        }
    }

    // ---------- Muting ----------

    /// Until when an agent is muted, in seconds since 1970; `None` when it isn't.
    pub fn muted_until(&self, agent_id: &str) -> Option<i64> {
        let until = self.db.setting(&format!("mute.{agent_id}")).ok()??.as_i64()?;
        (until > chrono::Utc::now().timestamp()).then_some(until)
    }

    /// Mute an agent for a while; 0 minutes unmutes it.
    pub fn mute(&self, ns: &str, agent_id: &str, minutes: u32) -> Result<()> {
        crate::agent::get(&self.db, ns, agent_id)?;
        let until = chrono::Utc::now().timestamp() + i64::from(minutes.min(7 * 24 * 60)) * 60;
        self.db.set_setting(&format!("mute.{agent_id}"), &until.into())
    }

    // ---------- Channels ----------

    pub fn channels(&self, ns: &str) -> Result<Vec<Channel>> {
        self.query_channels(Some(ns))
    }

    /// Every namespace's channels.
    fn all_channels(&self) -> Result<Vec<Channel>> {
        self.query_channels(None)
    }

    fn query_channels(&self, ns: Option<&str>) -> Result<Vec<Channel>> {
        let mut found = self.db.with(|c| {
            let mut st = c.prepare(
                "SELECT id, ns, name, kind, kinds, enabled, last_ok, last_error, approvers FROM notify_channels
                 WHERE ?1 IS NULL OR ns = ?1 ORDER BY name, id",
            )?;
            let rows = st.query_map([ns], |r| {
                let (id, kind): (String, String) = (r.get(0)?, r.get(3)?);
                Ok(Channel {
                    signing_secret: (kind == "webhook").then(|| secret_key(&id, "SIGNING")),
                    answers: false,
                    approvers: serde_json::from_str(&r.get::<_, String>(8)?).unwrap_or_default(),
                    id,
                    ns: r.get(1)?,
                    name: r.get(2)?,
                    kind,
                    kinds: serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or_default(),
                    enabled: r.get(5)?,
                    last_ok: r.get(6)?,
                    last_error: r.get(7)?,
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })?;
        let mut keys: HashMap<String, Vec<String>> = HashMap::new();
        for c in found.iter_mut().filter(|c| ANSWERS.contains(&c.kind.as_str())) {
            if !keys.contains_key(&c.ns) {
                let saved = self.vault.list(&self.db, &c.ns)?.into_iter().map(|s| s.key).collect();
                keys.insert(c.ns.clone(), saved);
            }
            c.answers = keys[&c.ns].contains(&secret_key(&c.id, "BOT"));
        }
        Ok(found)
    }

    fn channel(&self, ns: &str, id: &str) -> Result<Channel> {
        self.channels(ns)?.into_iter().find(|c| c.id == id).ok_or_else(|| KalypsoError::NotFound(format!("channel {id}")))
    }

    pub fn save_channel(&self, ns: &str, input: ChannelInput) -> Result<Channel> {
        let name = input.name.trim();
        if name.is_empty() || name.chars().count() > 60 {
            return Err(KalypsoError::Invalid("name the channel (at most 60 characters)".into()));
        }
        if !CHANNELS.contains(&input.kind.as_str()) {
            return Err(KalypsoError::Invalid(format!("unknown channel {}", input.kind)));
        }
        if let Some(k) = input.kinds.iter().find(|k| !KINDS.contains(&k.as_str())) {
            return Err(KalypsoError::Invalid(format!("unknown notification kind {k}")));
        }
        let saved = input.id.as_deref().map(|id| self.channel(ns, id)).transpose()?;
        if saved.as_ref().is_some_and(|s| s.kind != input.kind) {
            return Err(KalypsoError::Invalid("add a new channel to send somewhere else".into()));
        }
        let url = input.url.as_deref().map(str::trim).filter(|u| !u.is_empty());
        match url {
            Some(u) => check_url(&input.kind, u)?,
            None if saved.is_none() => return Err(KalypsoError::Invalid("paste the channel's address".into())),
            None => {}
        }
        let token = input.bot_token.as_deref().map(str::trim);
        let approvers = match input.approvers {
            Some(list) => check_approvers(&input.kind, list)?,
            None => saved.as_ref().map(|s| s.approvers.clone()).unwrap_or_default(),
        };
        if let Some(t) = token.filter(|t| !t.is_empty()) {
            check_token(&input.kind, t)?;
        }
        let will_answer = match token {
            Some(t) => !t.is_empty(),
            None => saved.as_ref().is_some_and(|s| s.answers),
        };
        if will_answer && approvers.is_empty() {
            return Err(KalypsoError::Invalid("add your member ID as an approver, so only you can answer".into()));
        }
        let id = saved.map(|s| s.id).unwrap_or_else(|| new_id("ch"));
        if let Some(u) = url {
            self.vault.set(&self.db, ns, &secret_key(&id, "URL"), u, "gateway")?;
        }
        match token {
            Some("") => self.forget_secret(ns, &secret_key(&id, "BOT"))?,
            Some(t) => drop(self.vault.set(&self.db, ns, &secret_key(&id, "BOT"), t, "gateway")?),
            None => {}
        }
        if input.kind == "webhook" && input.id.is_none() {
            use rand::RngCore;
            let mut b = [0u8; 32];
            rand::rngs::OsRng.fill_bytes(&mut b);
            self.vault.set(&self.db, ns, &secret_key(&id, "SIGNING"), &hex(&b), "gateway")?;
        }
        self.db.with(|c| {
            c.execute(
                "INSERT INTO notify_channels (id, ns, name, kind, kinds, enabled, approvers) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT (id) DO UPDATE SET name = excluded.name, kinds = excluded.kinds, enabled = excluded.enabled,
                   approvers = excluded.approvers, last_error = NULL",
                (
                    &id,
                    ns,
                    name,
                    &input.kind,
                    serde_json::json!(input.kinds).to_string(),
                    input.enabled,
                    serde_json::json!(approvers).to_string(),
                ),
            )?;
            Ok(())
        })?;
        self.db.audit(Some(ns), "user", "notify.channel.save", name)?;
        self.reload.notify_one();
        self.channel(ns, &id)
    }

    fn forget_secret(&self, ns: &str, key: &str) -> Result<()> {
        if let Some(s) = self.vault.list(&self.db, ns)?.into_iter().find(|s| s.key == key) {
            self.vault.delete(&self.db, ns, &s.id)?;
        }
        Ok(())
    }

    pub fn delete_channel(&self, ns: &str, id: &str) -> Result<()> {
        let ch = self.channel(ns, id)?;
        for what in ["URL", "SIGNING", "BOT"] {
            self.forget_secret(ns, &secret_key(id, what))?;
        }
        self.db.with(|c| Ok(c.execute("DELETE FROM notify_channels WHERE id = ?1", [id])?))?;
        self.reload.notify_one();
        self.db.audit(Some(ns), "user", "notify.channel.delete", &ch.name)
    }

    /// Send a test message now, once, and say how it went.
    pub async fn test_channel(&self, ns: &str, id: &str) -> Result<()> {
        let n = Notification {
            id: 0,
            ns: ns.into(),
            ts: chrono::Utc::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            kind: "test".into(),
            title: "KALYPSO is connected".into(),
            body: format!("Notifications from {ns} will show up here."),
            agent_id: None,
            approval: None,
            read: false,
        };
        self.deliver(&self.channel(ns, id)?, &n, None, &[]).await
    }

    async fn deliver(&self, ch: &Channel, n: &Notification, ticket: Option<&str>, retries: &[Duration]) -> Result<()> {
        let mut waits = retries.iter();
        let sent = loop {
            match self.send(ch, n, ticket).await {
                Ok(()) => break Ok(()),
                Err((why, again)) => match waits.next().filter(|_| again) {
                    Some(w) => tokio::time::sleep(*w).await,
                    None => break Err(why),
                },
            }
        };
        let noted = self.db.with(|c| {
            match &sent {
                Ok(()) => c.execute("UPDATE notify_channels SET last_ok = CURRENT_TIMESTAMP, last_error = NULL WHERE id = ?1", [&ch.id])?,
                Err(e) => c.execute("UPDATE notify_channels SET last_error = ?2 WHERE id = ?1", [&ch.id, e])?,
            };
            Ok(())
        });
        if let Err(e) = noted {
            tracing::warn!(error = %e, "could not record a delivery");
        }
        let _ = self.changed.send(ch.ns.clone());
        sent.map_err(|e| {
            tracing::warn!(channel = %ch.name, error = %e, "could not deliver a notification");
            KalypsoError::Runtime(format!("{}: {e}", ch.name))
        })
    }

    /// One try. An error says why, without the address, and whether trying again could help.
    async fn send(&self, ch: &Channel, n: &Notification, ticket: Option<&str>) -> std::result::Result<(), (String, bool)> {
        let secret = |what: &str| {
            let found = self.vault.lookup(&self.db, &ch.ns, &secret_key(&ch.id, what)).map_err(|e| (e.to_string(), false))?;
            found.ok_or_else(|| ("its address is no longer in the vault; edit the channel and paste it again".to_string(), false))
        };
        // Discord buttons only work on a message the bot sent.
        let mut no_buttons = None;
        if let (Some(t), "discord") = (ticket, ch.kind.as_str()) {
            match chat::discord_send(self, &secret("URL")?, &secret("BOT")?, payload(&ch.kind, n, None), t).await {
                Ok((to, message)) => {
                    self.tickets.sent_in(t, to, message);
                    return Ok(());
                }
                Err(e @ (_, true)) => return Err(e),
                // The bot can't post: still say it through the webhook, and why the buttons are missing.
                Err((why, false)) => no_buttons = Some(why),
            }
        }
        let req = self.http.post(secret("URL")?);
        let req = match ch.kind.as_str() {
            "ntfy" => req.body(format!("{}\n{}", n.title, n.body)),
            "webhook" => {
                let body = payload(&ch.kind, n, None).to_string();
                let at = chrono::Utc::now().timestamp().to_string();
                let sig = crate::egress::hmac(secret("SIGNING")?.as_bytes(), format!("{at}.{body}").as_bytes());
                req.header("content-type", "application/json")
                    .header("x-kalypso-timestamp", at)
                    .header("x-kalypso-signature", format!("sha256={}", hex(&sig)))
                    .body(body)
            }
            kind => req.json(&payload(kind, n, ticket)),
        };
        let res = req
            .send()
            .await
            .map_err(|e| (if e.is_timeout() { "no answer within 15 seconds" } else { "couldn't be reached" }.to_string(), true))?;
        match res.status().as_u16() {
            200..=299 => no_buttons.map_or(Ok(()), |why| Err((format!("sent without buttons: {why}"), false))),
            s @ (401 | 403 | 404 | 410) => Err((format!("refused it ({s}); its address may have been revoked"), false)),
            s => Err((format!("answered {s}"), s == 429 || s >= 500)),
        }
    }
}

/// Channels that can take answers.
const ANSWERS: &[&str] = &["slack", "discord"];

const SELECT: &str = "SELECT id, ns, ts, kind, title, body, agent_id, approval, read_at IS NOT NULL FROM notifications";

fn row(r: &rusqlite::Row) -> rusqlite::Result<Notification> {
    Ok(Notification {
        id: r.get(0)?,
        ns: r.get(1)?,
        ts: r.get(2)?,
        kind: r.get(3)?,
        title: r.get(4)?,
        body: r.get(5)?,
        agent_id: r.get(6)?,
        approval: r.get(7)?,
        read: r.get(8)?,
    })
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Slack member IDs (`U…` or `W…`) or Discord user IDs (numbers).
fn check_approvers(kind: &str, list: Vec<String>) -> Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for a in list.iter().map(|a| a.trim()).filter(|a| !a.is_empty()) {
        let ok = match kind {
            "slack" => a.len() <= 24 && a.starts_with(['U', 'W']) && a.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()),
            "discord" => (15..=21).contains(&a.len()) && a.chars().all(|c| c.is_ascii_digit()),
            _ => return Err(KalypsoError::Invalid("only Slack and Discord channels take answers".into())),
        };
        if !ok {
            let want = if kind == "slack" { "a Slack member ID, like U0123ABCD" } else { "a Discord user ID, a long number" };
            return Err(KalypsoError::Invalid(format!("{a} isn't {want}")));
        }
        if !out.iter().any(|x| x == a) {
            out.push(a.to_string());
        }
    }
    if out.len() > 20 {
        return Err(KalypsoError::Invalid("at most 20 approvers".into()));
    }
    Ok(out)
}

fn check_token(kind: &str, t: &str) -> Result<()> {
    let printable = t.len() <= 200 && t.chars().all(|c| c.is_ascii_graphic());
    match kind {
        "slack" if printable && t.starts_with("xapp-") => Ok(()),
        "slack" => Err(KalypsoError::Invalid("paste the app-level token: it starts with xapp-".into())),
        "discord" if printable && t.len() > 50 => Ok(()),
        "discord" => Err(KalypsoError::Invalid("that isn't a Discord bot token".into())),
        _ => Err(KalypsoError::Invalid("only Slack and Discord channels take answers".into())),
    }
}

/// The hosted services are https only. A webhook or ntfy server may be on your own network.
fn check_url(kind: &str, url: &str) -> Result<()> {
    let own = ["webhook", "ntfy"].contains(&kind);
    let Ok(u) = reqwest::Url::parse(url) else { return Err(KalypsoError::Invalid("that isn't a web address".into())) };
    if u.host_str().is_none() || !(u.scheme() == "https" || (own && u.scheme() == "http")) {
        return Err(KalypsoError::Invalid(format!("the address must start with https://{}", if own { " or http://" } else { "" })));
    }
    // Hosted services only at their own domains.
    let host = u.host_str().unwrap_or_default().to_ascii_lowercase();
    let under = |d: &str| host == d || host.ends_with(&format!(".{d}"));
    let service = match kind {
        "slack" => Some(("Slack", under("slack.com"))),
        "discord" => Some(("Discord", under("discord.com") || under("discordapp.com"))),
        "teams" => Some(("Teams", under("office.com") || under("office365.com") || under("logic.azure.com") || under("powerplatform.com"))),
        _ => None,
    };
    if let Some((name, false)) = service {
        return Err(KalypsoError::Invalid(format!("that isn't a {name} address")));
    }
    // Never cloud metadata or other link-local addresses: nothing to notify there, and they
    // can hand out credentials. Loopback and private addresses stay allowed for your own receiver.
    let link_local = match host.trim_start_matches('[').trim_end_matches(']').parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => ip.is_link_local(),
        Ok(std::net::IpAddr::V6(ip)) => (ip.segments()[0] & 0xffc0) == 0xfe80 || ip.to_ipv4_mapped().is_some_and(|v4| v4.is_link_local()),
        Err(_) => host == "metadata.google.internal",
    };
    if link_local {
        return Err(KalypsoError::Invalid("notifications can't go to link-local or cloud metadata addresses".into()));
    }
    Ok(())
}

/// What each service expects. An agent can choose the words in a notification, so they are never
/// read as markup that could mention people or disguise a link.
/// With a ticket, a Slack message gets Approve and Deny buttons (Discord's go on in `chat.rs`).
fn payload(kind: &str, n: &Notification, ticket: Option<&str>) -> serde_json::Value {
    use serde_json::json;
    match kind {
        "slack" => {
            let plain = |s: &str| json!({ "type": "plain_text", "text": s, "emoji": false });
            let mut blocks = vec![
                json!({ "type": "section", "text": plain(&n.title) }),
                json!({ "type": "section", "text": plain(if n.body.is_empty() { "-" } else { &n.body }) }),
                json!({ "type": "context", "elements": [plain(&format!("KALYPSO, {}", n.ns))] }),
            ];
            if let Some(t) = ticket {
                let button = |label: &str, id: &str, style: &str| json!({ "type": "button", "action_id": id, "style": style, "text": plain(label), "value": t });
                blocks.push(json!({ "type": "actions", "elements": [button("Approve", chat::APPROVE, "primary"), button("Deny", chat::DENY, "danger")] }));
            }
            json!({ "text": n.title.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;"), "blocks": blocks })
        }
        "discord" => {
            // Nothing can end this code block early.
            let body = n.body.replace("```", "'''");
            json!({ "content": format!("{} ({})\n```\n{body}\n```", n.title.replace('`', "'"), n.ns), "allowed_mentions": { "parse": [] }, "flags": 4 })
        }
        "teams" => {
            let text =
                |s: &str, weight: &str| json!({ "type": "RichTextBlock", "inlines": [{ "type": "TextRun", "text": s, "weight": weight }] });
            json!({ "type": "message", "attachments": [{
                "contentType": "application/vnd.microsoft.card.adaptive",
                "content": {
                    "$schema": "http://adaptivecards.io/schemas/adaptive-card.json", "type": "AdaptiveCard", "version": "1.4",
                    "body": [text(&n.title, "Bolder"), text(&n.body, "Default"), text(&format!("KALYPSO, {}", n.ns), "Lighter")],
                },
            }] })
        }
        _ => json!({ "id": n.id, "namespace": n.ns, "kind": n.kind, "title": n.title, "body": n.body, "agent": n.agent_id, "time": n.ts }),
    }
}

/// The agent a gateway key's sandbox runs, when there is exactly one.
pub fn agent_named(db: &Db, ns: &str, sandbox_name: &str) -> Option<String> {
    let id: Option<String> = db
        .with(|c| Ok(c.query_row("SELECT id FROM sandboxes WHERE ns = ?1 AND name = ?2", (ns, sandbox_name), |r| r.get(0)).optional()?))
        .ok()??;
    let agents = crate::agent::in_sandbox(db, &id?).ok()?;
    (agents.len() == 1).then(|| agents[0].id.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{HeaderMap, StatusCode};
    use std::sync::Mutex;

    type Got = Arc<Mutex<Vec<(HeaderMap, String)>>>;

    fn inbox() -> Arc<Inbox> {
        let db = Arc::new(Db::open_in_memory().unwrap());
        db.with(|c| Ok(c.execute_batch("INSERT INTO namespaces (id, name) VALUES ('work','work'), ('lab','lab');")?)).unwrap();
        let vault = Arc::new(Vault::ephemeral());
        vault.create_ns_key(&db, "work").unwrap();
        vault.create_ns_key(&db, "lab").unwrap();
        Inbox::new(db, vault)
    }

    /// Answers with each of `answers` in turn, then 200.
    async fn receiver(answers: &[u16]) -> (String, Got) {
        let got: Got = Default::default();
        let (seen, answers) = (got.clone(), answers.to_vec());
        let app = axum::Router::new().fallback(move |headers: HeaderMap, body: String| {
            let mut s = seen.lock().unwrap();
            let code = answers.get(s.len()).copied().unwrap_or(200);
            s.push((headers, body));
            async move { StatusCode::from_u16(code).unwrap() }
        });
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/hook/s3cret-path", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        (url, got)
    }

    fn webhook(url: &str, kinds: &[&str]) -> ChannelInput {
        ChannelInput {
            id: None,
            name: "hook".into(),
            kind: "webhook".into(),
            url: Some(url.into()),
            kinds: kinds.iter().map(|k| k.to_string()).collect(),
            enabled: true,
            bot_token: None,
            approvers: None,
        }
    }

    async fn until(what: impl Fn() -> bool) {
        for _ in 0..200 {
            if what() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("never happened");
    }

    #[tokio::test]
    async fn kept_per_namespace_read_and_settled() {
        let i = inbox();
        i.notify("work", New { kind: "approval", title: "Approve?".into(), approval: Some("ap-1"), ..Default::default() });
        i.notify("work", New { kind: "budget", title: "80%".into(), ..Default::default() });
        assert_eq!((i.unread("work").unwrap(), i.unread("lab").unwrap()), (2, 0));
        i.settled("ap-1");
        let all = i.list("work", 10).unwrap();
        assert_eq!((all[1].approval.as_deref(), all[1].read, all[0].read), (None, true, false));
        i.mark("lab", None, true).unwrap();
        assert_eq!(i.unread("work").unwrap(), 1, "another namespace's inbox is its own");
        i.mark("work", Some(all[0].id), true).unwrap();
        assert_eq!(i.unread("work").unwrap(), 0);
        i.notify("work", New { kind: "approval", title: "Old".into(), approval: Some("ap-2"), ..Default::default() });
        i.reset_after_restart();
        assert!(i.list("work", 10).unwrap().iter().all(|n| n.approval.is_none() && n.read));
    }

    #[tokio::test]
    async fn a_webhook_gets_signed_json_for_its_kinds_only_and_no_secret() {
        let i = inbox();
        let (url, got) = receiver(&[]).await;
        i.vault.set(&i.db, "work", "API", "hunter2-value", "namespace").unwrap();
        let ch = i.save_channel("work", webhook(&url, &["agent_failed"])).unwrap();
        i.notify("work", New { kind: "budget", title: "not this one".into(), ..Default::default() });
        i.notify("lab", New { kind: "agent_failed", title: "nor another namespace's".into(), ..Default::default() });
        i.notify(
            "work",
            New { kind: "agent_failed", title: "scout failed".into(), body: "curl -H hunter2-value".into(), ..Default::default() },
        );
        until(|| i.channels("work").unwrap()[0].last_ok.is_some()).await;
        let got = got.lock().unwrap();
        assert_eq!(got.len(), 1);
        let (headers, body) = &got[0];
        assert!(body.contains("scout failed") && !body.contains("hunter2"), "{body}");
        assert!(!i.list("work", 1).unwrap()[0].body.contains("hunter2"));
        let key = i.vault.lookup(&i.db, "work", ch.signing_secret.as_deref().unwrap()).unwrap().unwrap();
        let at = headers["x-kalypso-timestamp"].to_str().unwrap();
        let want = format!("sha256={}", hex(&crate::egress::hmac(key.as_bytes(), format!("{at}.{body}").as_bytes())));
        assert_eq!(headers["x-kalypso-signature"].to_str().unwrap(), want);
    }

    #[tokio::test]
    async fn deliveries_are_retried_and_failures_shown_without_the_address() {
        let i = inbox();
        let n = New { kind: "budget", title: "t".into(), ..Default::default() };
        let n = i.store("work", n).unwrap();
        let (url, got) = receiver(&[500, 429]).await;
        let ch = i.save_channel("work", webhook(&url, &[])).unwrap();
        i.deliver(&ch, &n, None, &[Duration::ZERO; 3]).await.unwrap();
        assert_eq!(got.lock().unwrap().len(), 3);

        let (url, got) = receiver(&[404]).await;
        i.save_channel("work", ChannelInput { id: Some(ch.id.clone()), ..webhook(&url, &[]) }).unwrap();
        let e = i.deliver(&ch, &n, None, &[Duration::ZERO; 3]).await.unwrap_err().to_string();
        assert!(e.contains("revoked") && !e.contains("s3cret"), "{e}");
        assert_eq!(got.lock().unwrap().len(), 1, "a revoked address isn't tried again");
        assert!(i.channels("work").unwrap()[0].last_error.is_some());

        i.save_channel("work", ChannelInput { id: Some(ch.id.clone()), ..webhook("http://127.0.0.1:1/s3cret", &[]) }).unwrap();
        let e = i.test_channel("work", &ch.id).await.unwrap_err().to_string();
        assert!(e.contains("couldn't be reached") && !e.contains("s3cret"), "{e}");

        i.delete_channel("work", &ch.id).unwrap();
        assert!(i.vault.list(&i.db, "work").unwrap().is_empty(), "its secrets go with it");
    }

    #[test]
    fn addresses_and_channels_are_checked() {
        for (kind, url, ok) in [
            ("slack", "https://hooks.slack.com/x", true),
            ("slack", "http://hooks.slack.com/x", false),
            ("ntfy", "http://192.168.1.5/topic", true),
            ("webhook", "file:///etc/passwd", false),
            ("slack", "https://evil.example/hooks.slack.com", false),
            ("discord", "https://discord.com/api/webhooks/1/x", true),
            ("webhook", "http://169.254.169.254/latest/meta-data", false),
            ("webhook", "http://[fe80::1]/x", false),
            ("webhook", "http://metadata.google.internal/x", false),
            ("webhook", "http://127.0.0.1:9000/hook", true),
        ] {
            assert_eq!(check_url(kind, url).is_ok(), ok, "{kind} {url}");
        }
        let i = inbox();
        assert!(i.save_channel("work", ChannelInput { url: None, ..webhook("", &[]) }).is_err());
        assert!(i.save_channel("work", webhook("https://x.example", &["nope"])).is_err());
    }

    #[test]
    fn an_agents_words_stay_words() {
        let n = Notification {
            id: 1,
            ns: "work".into(),
            ts: String::new(),
            kind: "approval".into(),
            title: "<!channel> @everyone".into(),
            body: "``` @here [x](https://evil.example)".into(),
            agent_id: None,
            approval: None,
            read: false,
        };
        let slack = payload("slack", &n, None);
        assert_eq!(slack["text"], "&lt;!channel&gt; @everyone");
        assert_eq!(slack["blocks"][0]["text"]["type"], "plain_text");
        let discord = payload("discord", &n, None);
        assert_eq!(discord["allowed_mentions"]["parse"], serde_json::json!([]));
        assert_eq!(discord["content"].as_str().unwrap().matches("```").count(), 2);
    }

    type Decided = Arc<Mutex<Vec<(String, bool, String)>>>;

    /// Answering on, with `waiting` the calls still held.
    fn answering(i: &Arc<Inbox>, waiting: &[&str]) -> Decided {
        let log: Decided = Default::default();
        let (l, waiting) = (log.clone(), Arc::new(Mutex::new(waiting.iter().map(|s| s.to_string()).collect::<Vec<_>>())));
        i.start_answering(Arc::new(move |_ns: &str, id: &str, ok: bool, who: &str| {
            let mut w = waiting.lock().unwrap();
            let at = w.iter().position(|x| x == id).ok_or_else(|| KalypsoError::NotFound(id.into()))?;
            w.remove(at);
            l.lock().unwrap().push((id.into(), ok, who.into()));
            Ok(())
        }));
        log
    }

    fn chat_channel(kind: &str, url: &str, token: &str, approvers: &[&str]) -> ChannelInput {
        ChannelInput {
            kind: kind.into(),
            url: Some(url.into()),
            kinds: vec!["approval".into()],
            bot_token: Some(token.into()),
            approvers: Some(approvers.iter().map(|a| a.to_string()).collect()),
            ..webhook("", &[])
        }
    }

    /// A pretend Slack: `apps.connections.open` hands out a socket that sends each press it is
    /// given as a block_actions envelope and waits for the acknowledgement.
    async fn fake_slack() -> (String, tokio::sync::mpsc::UnboundedSender<serde_json::Value>, Arc<Mutex<Vec<String>>>) {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;
        let ws = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ws_url = format!("ws://{}/socket", ws.local_addr().unwrap());
        let (tx, mut presses) = tokio::sync::mpsc::unbounded_channel::<serde_json::Value>();
        let acks: Arc<Mutex<Vec<String>>> = Default::default();
        let seen = acks.clone();
        tokio::spawn(async move {
            let (tcp, _) = ws.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            ws.send(Message::text(r#"{"type":"hello"}"#)).await.unwrap();
            let mut n = 0;
            while let Some(p) = presses.recv().await {
                n += 1;
                let env = serde_json::json!({ "envelope_id": format!("e{n}"), "type": "interactive", "payload": p });
                ws.send(Message::text(env.to_string())).await.unwrap();
                while let Some(Ok(m)) = ws.next().await {
                    if let Message::Text(t) = m {
                        seen.lock().unwrap().push(t.to_string());
                        break;
                    }
                }
            }
        });
        let app = axum::Router::new().fallback(move |headers: HeaderMap| {
            let u = ws_url.clone();
            async move {
                let authed = headers.get("authorization").is_some_and(|h| h == "Bearer xapp-1-test");
                axum::Json(if authed {
                    serde_json::json!({ "ok": true, "url": u })
                } else {
                    serde_json::json!({ "ok": false, "error": "invalid_auth" })
                })
            }
        });
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        (base, tx, acks)
    }

    #[tokio::test]
    async fn a_linked_slack_account_answers_once_and_others_are_refused() {
        let (api, presses, acks) = fake_slack().await;
        let mut i = inbox();
        Arc::get_mut(&mut i).unwrap().endpoints = Endpoints { slack: api, strict: false, ..Endpoints::default() };
        // Where the message, and the replies to presses, go.
        let (hook, posted) = receiver(&[]).await;
        let ch = i.save_channel("work", chat_channel("slack", "https://hooks.slack.com/services/x", "xapp-1-test", &["U01"])).unwrap();
        assert!(ch.answers && ch.approvers == ["U01"]);
        i.vault.set(&i.db, "work", &secret_key(&ch.id, "URL"), &hook, "gateway").unwrap();
        let decided = answering(&i, &["ap-1"]);

        i.notify(
            "work",
            New {
                kind: "approval",
                title: "scout needs your approval".into(),
                approval: Some("ap-1"),
                answerable: true,
                ..Default::default()
            },
        );
        until(|| posted.lock().unwrap().len() == 1).await;
        let msg: serde_json::Value = serde_json::from_str(&posted.lock().unwrap()[0].1).unwrap();
        let buttons = &msg["blocks"][3]["elements"];
        let ticket = buttons[0]["value"].as_str().unwrap().to_string();
        assert_eq!((buttons[0]["action_id"].as_str(), buttons[1]["value"].as_str()), (Some(chat::APPROVE), Some(ticket.as_str())));

        let press = |user: &str, action: &str, ticket: &str| {
            serde_json::json!({
                "type": "block_actions",
                "user": { "id": user, "name": "ana" },
                "actions": [{ "action_id": action, "value": ticket }],
                "response_url": hook,
                "message": { "blocks": [{ "type": "section" }, { "type": "actions" }] },
            })
        };
        let reply = |n: usize| -> serde_json::Value { serde_json::from_str(&posted.lock().unwrap()[n].1).unwrap() };
        // Someone else in the channel, then a made-up ticket: told no, nothing decided.
        presses.send(press("U99", chat::APPROVE, &ticket)).unwrap();
        until(|| posted.lock().unwrap().len() == 2).await;
        assert_eq!(reply(1)["response_type"], "ephemeral");
        presses.send(press("U01", chat::APPROVE, "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA")).unwrap();
        until(|| posted.lock().unwrap().len() == 3).await;
        assert_eq!(reply(2)["response_type"], "ephemeral");
        assert!(decided.lock().unwrap().is_empty());
        // The approver denies it: the message loses its buttons and says who answered.
        presses.send(press("U01", chat::DENY, &ticket)).unwrap();
        until(|| posted.lock().unwrap().len() == 4).await;
        assert_eq!(*decided.lock().unwrap(), vec![("ap-1".to_string(), false, "Slack:U01".to_string())]);
        let done = reply(3);
        assert_eq!((done["replace_original"].as_bool(), done["text"].as_str()), (Some(true), Some("Denied in Slack by ana")));
        assert!(done["blocks"].as_array().unwrap().iter().all(|b| b["type"] != "actions"));
        // Replayed: refused.
        presses.send(press("U01", chat::APPROVE, &ticket)).unwrap();
        until(|| posted.lock().unwrap().len() == 5).await;
        assert_eq!(reply(4)["response_type"], "ephemeral");
        assert_eq!(decided.lock().unwrap().len(), 1);
        // Every envelope was acknowledged.
        assert_eq!(acks.lock().unwrap().iter().filter(|a| a.contains("envelope_id")).count(), 4);
    }

    #[tokio::test]
    async fn discord_presses_are_checked_the_same_way() {
        let mut i = inbox();
        // Nothing reaches the real Discord from a test.
        let nowhere = Endpoints {
            discord: "http://127.0.0.1:1".into(),
            discord_gateway: "ws://127.0.0.1:1/".into(),
            strict: false,
            ..Endpoints::default()
        };
        Arc::get_mut(&mut i).unwrap().endpoints = nowhere;
        let ch = i
            .save_channel("work", chat_channel("discord", "https://discord.com/api/webhooks/1/x", &"t".repeat(70), &["123456789012345678"]))
            .unwrap();
        let decided = answering(&i, &["ap-1"]);
        let ticket = i.tickets.issue("work", "ap-1", &ch.id, Duration::from_secs(60));
        let press = |user: &str, custom: &str| {
            serde_json::json!({
                "id": "1", "token": "x", "type": 3,
                "data": { "custom_id": custom },
                "member": { "user": { "id": user, "username": "ana" } },
                "message": { "content": "scout needs your approval" },
            })
        };
        let approve = format!("{}:{ticket}", chat::APPROVE);
        let r = chat::discord_reply(&i, &ch, &press("999999999999999999", &approve)).unwrap();
        assert_eq!((r["type"].as_u64(), r["data"]["flags"].as_u64()), (Some(4), Some(64)), "only the presser sees the refusal");
        let r = chat::discord_reply(&i, &ch, &press("123456789012345678", &format!("{}:forged", chat::APPROVE))).unwrap();
        assert_eq!(r["type"], 4);
        assert!(chat::discord_reply(&i, &ch, &press("123456789012345678", "someone_elses_button:x")).is_none());
        // Another channel's connection can't use this channel's ticket.
        let other = Channel { id: "ch-other".into(), ..ch.clone() };
        assert_eq!(chat::discord_reply(&i, &other, &press("123456789012345678", &approve)).unwrap()["type"], 4);
        assert!(decided.lock().unwrap().is_empty());
        let r = chat::discord_reply(&i, &ch, &press("123456789012345678", &approve)).unwrap();
        assert_eq!(r["type"], 7);
        assert_eq!(r["data"]["content"], "scout needs your approval\nApproved in Discord by ana");
        assert_eq!(r["data"]["components"], serde_json::json!([]));
        assert_eq!(chat::discord_reply(&i, &ch, &press("123456789012345678", &approve)).unwrap()["type"], 4, "replayed");
        assert_eq!(decided.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_discord_bot_sends_buttons_and_takes_a_press_over_the_gateway() {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;
        let token = "b".repeat(70);
        // A pretend Discord API: the webhook names its channel, the bot posts, presses are answered.
        let calls: Got = Default::default();
        let seen = calls.clone();
        let app =
            axum::Router::new().fallback(move |method: axum::http::Method, uri: axum::http::Uri, headers: HeaderMap, body: String| {
                seen.lock().unwrap().push((headers, format!("{method} {} {body}", uri.path())));
                let answer = match uri.path() {
                    "/hook" => serde_json::json!({ "channel_id": "c1" }),
                    "/channels/c1/messages" => serde_json::json!({ "id": "m1" }),
                    _ => serde_json::json!({}),
                };
                async move { axum::Json(answer) }
            });
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        // A pretend gateway: hello, then READY once identified, then whatever it is given.
        let ws = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gateway = format!("ws://{}/", ws.local_addr().unwrap());
        let (tx, mut events) = tokio::sync::mpsc::unbounded_channel::<serde_json::Value>();
        let identified: Arc<Mutex<Option<serde_json::Value>>> = Default::default();
        let id2 = identified.clone();
        tokio::spawn(async move {
            let (tcp, _) = ws.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            ws.send(Message::text(r#"{"op":10,"d":{"heartbeat_interval":45000}}"#)).await.unwrap();
            while let Some(Ok(m)) = ws.next().await {
                let v: serde_json::Value = serde_json::from_str(m.to_text().unwrap_or("{}")).unwrap_or_default();
                if v["op"] == 2 {
                    *id2.lock().unwrap() = Some(v);
                    break;
                }
            }
            ws.send(Message::text(r#"{"op":0,"s":1,"t":"READY","d":{}}"#)).await.unwrap();
            while let Some(e) = events.recv().await {
                ws.send(Message::text(serde_json::json!({ "op": 0, "s": 2, "t": "INTERACTION_CREATE", "d": e }).to_string()))
                    .await
                    .unwrap();
            }
        });

        let mut i = inbox();
        Arc::get_mut(&mut i).unwrap().endpoints =
            Endpoints { discord: api.clone(), discord_gateway: gateway, strict: false, ..Endpoints::default() };
        let ch = i
            .save_channel("work", chat_channel("discord", "https://discord.com/api/webhooks/1/x", &token, &["123456789012345678"]))
            .unwrap();
        i.vault.set(&i.db, "work", &secret_key(&ch.id, "URL"), &format!("{api}/hook"), "gateway").unwrap();
        let decided = answering(&i, &["ap-1"]);
        until(|| identified.lock().unwrap().is_some()).await;
        assert_eq!(identified.lock().unwrap().as_ref().unwrap()["d"]["token"], token.as_str());

        i.notify(
            "work",
            New {
                kind: "approval",
                title: "scout needs your approval".into(),
                approval: Some("ap-1"),
                answerable: true,
                ..Default::default()
            },
        );
        until(|| calls.lock().unwrap().iter().any(|(_, c)| c.starts_with("POST /channels/c1/messages"))).await;
        let (headers, sent) = calls.lock().unwrap().iter().find(|(_, c)| c.starts_with("POST /channels")).cloned().unwrap();
        assert_eq!(headers["authorization"].to_str().unwrap(), format!("Bot {token}"));
        let sent: serde_json::Value = serde_json::from_str(sent.splitn(3, ' ').nth(2).unwrap()).unwrap();
        let custom = sent["components"][0]["components"][0]["custom_id"].as_str().unwrap().to_string();
        assert!(custom.starts_with(chat::APPROVE) && custom.len() < 100, "{custom}");
        assert_eq!(sent["allowed_mentions"]["parse"], serde_json::json!([]));

        tx.send(serde_json::json!({
            "id": "i1", "token": "itok", "type": 3, "data": { "custom_id": custom },
            "member": { "user": { "id": "123456789012345678", "username": "ana" } }, "message": { "content": "x" },
        }))
        .unwrap();
        until(|| calls.lock().unwrap().iter().any(|(_, c)| c.starts_with("POST /interactions/i1/itok/callback"))).await;
        assert_eq!(*decided.lock().unwrap(), vec![("ap-1".to_string(), true, "Discord:123456789012345678".to_string())]);
    }

    #[test]
    fn answering_needs_a_good_token_and_an_approver() {
        let i = inbox();
        let slack = |token: &str, who: &[&str]| chat_channel("slack", "https://hooks.slack.com/services/x", token, who);
        assert!(i.save_channel("work", slack("xoxb-wrong-kind", &["U01"])).is_err(), "a bot token isn't an app token");
        assert!(i.save_channel("work", slack("xapp-1", &[])).is_err(), "nobody to answer");
        assert!(i.save_channel("work", slack("xapp-1", &["someone"])).is_err());
        assert!(i
            .save_channel(
                "work",
                ChannelInput { kind: "teams".into(), url: Some("https://x.logic.azure.com/y".into()), ..slack("xapp-1", &["U01"]) }
            )
            .is_err());
        let ch = i.save_channel("work", slack("xapp-1", &["U01", "U01", " W02 "])).unwrap();
        assert_eq!((ch.answers, ch.approvers.clone()), (true, vec!["U01".to_string(), "W02".to_string()]));
        let key = secret_key(&ch.id, "BOT");
        assert_eq!(i.vault.list(&i.db, "work").unwrap().iter().find(|s| s.key == key).unwrap().scope, "gateway");
        // Editing without the token keeps it; can't drop the last approver while it answers.
        let keep = ChannelInput { id: Some(ch.id.clone()), url: None, bot_token: None, approvers: None, ..slack("", &[]) };
        assert!(i.save_channel("work", keep.clone()).unwrap().answers);
        assert!(i.save_channel("work", ChannelInput { approvers: Some(vec![]), ..keep.clone() }).is_err());
        let off = i.save_channel("work", ChannelInput { bot_token: Some(String::new()), ..keep }).unwrap();
        assert!(!off.answers && !i.vault.list(&i.db, "work").unwrap().iter().any(|s| s.key == key));
        // Without a token, approval messages carry no buttons.
        let n = i.store("work", New { kind: "approval", title: "t".into(), approval: Some("a"), ..Default::default() }).unwrap();
        assert!(payload("slack", &n, None)["blocks"].as_array().unwrap().iter().all(|b| b["type"] != "actions"));
    }

    #[tokio::test]
    async fn a_muted_agent_is_quiet_except_for_approvals() {
        let i = inbox();
        i.db.set_setting("mute.a1", &(chrono::Utc::now().timestamp() + 60).into()).unwrap();
        i.notify("work", New { kind: "agent_failed", title: "x".into(), agent_id: Some("a1"), ..Default::default() });
        assert_eq!(i.unread("work").unwrap(), 0);
        i.notify("work", New { kind: "approval", title: "x".into(), agent_id: Some("a1"), approval: Some("p"), ..Default::default() });
        assert_eq!(i.unread("work").unwrap(), 1);
        i.db.set_setting("mute.a1", &0.into()).unwrap();
        assert!(i.muted_until("a1").is_none());
    }
}
