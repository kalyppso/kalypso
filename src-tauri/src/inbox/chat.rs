//! KALYPSO's own connections to Slack (Socket Mode) and Discord (the gateway), over which
//! button presses on approval messages arrive (#206). See `answer.rs` for what is checked.

use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;

use super::answer::Press;
use super::{Channel, Inbox};

/// Where the services are. Tests point these at local fakes.
#[derive(Debug, Clone)]
pub struct Endpoints {
    pub slack: String,
    pub discord: String,
    pub discord_gateway: String,
    /// Only the services' own https and wss addresses are used. Off in tests only.
    pub strict: bool,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            slack: "https://slack.com/api".into(),
            discord: "https://discord.com/api/v10".into(),
            discord_gateway: "wss://gateway.discord.gg/?v=10&encoding=json".into(),
            strict: true,
        }
    }
}

impl Endpoints {
    /// An address the service handed over (a socket, a reply address) is one of its own.
    fn trusted(&self, url: &str, schemes: &[&str], domain: &str) -> bool {
        let Ok(u) = reqwest::Url::parse(url) else { return false };
        if !self.strict {
            return true;
        }
        let host = u.host_str().unwrap_or_default().to_ascii_lowercase();
        schemes.contains(&u.scheme()) && (host == domain || host.ends_with(&format!(".{domain}")))
    }
}

pub const APPROVE: &str = "kalypso_approve";
pub const DENY: &str = "kalypso_deny";

/// Why a connection ended: worth trying again, or not until the token changes.
enum Stop {
    Again(String),
    Fatal(String),
}

/// Keep a channel's connection up until it is aborted.
pub async fn listen(inbox: Arc<Inbox>, ch: Channel, token: String) {
    let mut wait = Duration::from_secs(2);
    loop {
        let started = std::time::Instant::now();
        let stop = match ch.kind.as_str() {
            "slack" => slack(&inbox, &ch, &token).await,
            "discord" => discord(&inbox, &ch, &token).await,
            _ => return,
        };
        if started.elapsed() > Duration::from_secs(60) {
            wait = Duration::from_secs(2);
        }
        match stop {
            Stop::Fatal(why) => {
                inbox.note_error(&ch.id, &format!("can't take answers: {why}"));
                return;
            }
            Stop::Again(why) => {
                tracing::info!(channel = %ch.name, why, "chat connection closed; reconnecting");
                tokio::time::sleep(wait).await;
                wait = (wait * 2).min(Duration::from_secs(300));
            }
        }
    }
}

// ---------- Slack ----------

async fn slack(inbox: &Arc<Inbox>, ch: &Channel, token: &str) -> Stop {
    let opened = inbox.http.post(format!("{}/apps.connections.open", inbox.endpoints.slack)).bearer_auth(token).send().await;
    let body: Value = match opened {
        Ok(r) => r.json().await.unwrap_or_default(),
        Err(_) => return Stop::Again("Slack couldn't be reached".into()),
    };
    let url = match (body["ok"].as_bool(), body["url"].as_str(), body["error"].as_str()) {
        (Some(true), Some(u), _) => u.to_string(),
        (_, _, Some(e @ ("invalid_auth" | "not_authed" | "account_inactive" | "token_revoked" | "not_allowed_token_type"))) => {
            return Stop::Fatal(format!("Slack refused the app token ({e}); it starts with xapp- and needs connections:write"))
        }
        (_, _, e) => return Stop::Again(format!("Slack answered {}", e.unwrap_or("something unexpected"))),
    };
    if !inbox.endpoints.trusted(&url, &["wss"], "slack.com") {
        return Stop::Fatal("Slack handed over an address that isn't Slack's".into());
    }
    let Ok((mut ws, _)) = tokio_tungstenite::connect_async(url.as_str()).await else {
        return Stop::Again("Slack's socket couldn't be reached".into());
    };
    inbox.note_ok(&ch.id);
    while let Some(msg) = ws.next().await {
        let text = match msg {
            Ok(Message::Text(t)) => t,
            Ok(Message::Close(_)) | Err(_) => break,
            Ok(_) => continue,
        };
        let Ok(env) = serde_json::from_str::<Value>(&text) else { continue };
        if env["type"] == "disconnect" {
            break;
        }
        // Every envelope is acknowledged, or Slack sends it again.
        if let Some(id) = env["envelope_id"].as_str() {
            if ws.send(Message::text(json!({ "envelope_id": id }).to_string())).await.is_err() {
                break;
            }
        }
        if env["type"] == "interactive" && env["payload"]["type"] == "block_actions" {
            slack_press(inbox, ch, &env["payload"]).await;
        }
    }
    Stop::Again("Slack closed the socket".into())
}

/// What one press on a Slack message does. Not a KALYPSO button: ignored.
pub(super) fn slack_reply(inbox: &Inbox, ch: &Channel, p: &Value) -> Option<Value> {
    let action = p["actions"].as_array()?.iter().find(|a| a["action_id"] == APPROVE || a["action_id"] == DENY)?;
    let user = &p["user"];
    let name = user["name"].as_str().or(user["username"].as_str()).unwrap_or("someone");
    let press = Press {
        channel: &ch.id,
        ticket: action["value"].as_str().unwrap_or_default(),
        user_id: user["id"].as_str().unwrap_or_default(),
        user_name: name,
        approve: action["action_id"] == APPROVE,
    };
    let plain = |s: &str| json!({ "type": "plain_text", "text": s, "emoji": false });
    Some(match inbox.answer_press("Slack", &ch.approvers, &press) {
        Ok(done) => {
            let mut blocks: Vec<Value> =
                p["message"]["blocks"].as_array().cloned().unwrap_or_default().into_iter().filter(|b| b["type"] != "actions").collect();
            blocks.push(json!({ "type": "context", "elements": [plain(&done)] }));
            json!({ "replace_original": true, "text": done, "blocks": blocks })
        }
        Err(why) => json!({ "response_type": "ephemeral", "replace_original": false, "text": why.message() }),
    })
}

async fn slack_press(inbox: &Arc<Inbox>, ch: &Channel, p: &Value) {
    let Some(reply) = slack_reply(inbox, ch, p) else { return };
    let Some(to) = p["response_url"].as_str().filter(|u| inbox.endpoints.trusted(u, &["https"], "slack.com")) else { return };
    if let Err(e) = inbox.http.post(to).json(&reply).send().await {
        tracing::warn!(channel = %ch.name, error = %e.without_url(), "could not update the Slack message");
    }
}

// ---------- Discord ----------

async fn discord(inbox: &Arc<Inbox>, ch: &Channel, token: &str) -> Stop {
    let Ok((ws, _)) = tokio_tungstenite::connect_async(inbox.endpoints.discord_gateway.as_str()).await else {
        return Stop::Again("Discord couldn't be reached".into());
    };
    let (mut tx, mut rx) = ws.split();
    let mut seq = Value::Null;
    let mut beat = tokio::time::interval(Duration::from_secs(3600));
    beat.tick().await;
    loop {
        tokio::select! {
            _ = beat.tick() => {
                if tx.send(Message::text(json!({ "op": 1, "d": seq }).to_string())).await.is_err() {
                    return Stop::Again("Discord's connection dropped".into());
                }
            }
            msg = rx.next() => {
                let text = match msg {
                    Some(Ok(Message::Text(t))) => t,
                    Some(Ok(Message::Close(f))) => {
                        let code = f.map(|f| u16::from(f.code)).unwrap_or(0);
                        // Authentication failed, bad intents, or a disallowed one: trying again won't help.
                        return match code {
                            4004 | 4013 | 4014 => Stop::Fatal(format!("Discord refused the bot token ({code})")),
                            _ => Stop::Again(format!("Discord closed the connection ({code})")),
                        };
                    }
                    None | Some(Err(_)) => return Stop::Again("Discord's connection dropped".into()),
                    Some(Ok(_)) => continue,
                };
                let Ok(ev) = serde_json::from_str::<Value>(&text) else { continue };
                if !ev["s"].is_null() {
                    seq = ev["s"].clone();
                }
                match ev["op"].as_u64() {
                    // Hello: identify, and beat as often as asked.
                    Some(10) => {
                        let every = ev["d"]["heartbeat_interval"].as_u64().unwrap_or(41_250).max(1000);
                        beat = tokio::time::interval(Duration::from_millis(every));
                        beat.tick().await;
                        let hello = json!({ "op": 2, "d": { "token": token, "intents": 0, "properties": { "os": std::env::consts::OS, "browser": "kalypso", "device": "kalypso" } } });
                        if tx.send(Message::text(hello.to_string())).await.is_err() {
                            return Stop::Again("Discord's connection dropped".into());
                        }
                    }
                    Some(1) => {
                        let _ = tx.send(Message::text(json!({ "op": 1, "d": seq }).to_string())).await;
                    }
                    Some(7) | Some(9) => return Stop::Again("Discord asked to reconnect".into()),
                    Some(0) if ev["t"] == "READY" => inbox.note_ok(&ch.id),
                    Some(0) if ev["t"] == "INTERACTION_CREATE" => discord_press(inbox, ch, &ev["d"]).await,
                    _ => {}
                }
            }
        }
    }
}

/// What one press on a Discord message does: the interaction callback. Not a KALYPSO button: ignored.
pub(super) fn discord_reply(inbox: &Inbox, ch: &Channel, d: &Value) -> Option<Value> {
    if d["type"] != 3 {
        return None;
    }
    let (what, ticket) = d["data"]["custom_id"].as_str()?.split_once(':')?;
    if what != APPROVE && what != DENY {
        return None;
    }
    // In a server the user is under `member`; in a DM, at the top.
    let user = if d["member"]["user"].is_object() { &d["member"]["user"] } else { &d["user"] };
    let name = user["global_name"].as_str().or(user["username"].as_str()).unwrap_or("someone");
    let press =
        Press { channel: &ch.id, ticket, user_id: user["id"].as_str().unwrap_or_default(), user_name: name, approve: what == APPROVE };
    Some(match inbox.answer_press("Discord", &ch.approvers, &press) {
        Ok(done) => {
            let before = d["message"]["content"].as_str().unwrap_or_default();
            json!({ "type": 7, "data": { "content": format!("{before}\n{done}"), "components": [], "allowed_mentions": { "parse": [] } } })
        }
        Err(why) => json!({ "type": 4, "data": { "content": why.message(), "flags": 64 } }),
    })
}

async fn discord_press(inbox: &Arc<Inbox>, ch: &Channel, d: &Value) {
    let Some(reply) = discord_reply(inbox, ch, d) else { return };
    let (Some(id), Some(token)) = (d["id"].as_str(), d["token"].as_str()) else { return };
    let url = format!("{}/interactions/{id}/{token}/callback", inbox.endpoints.discord);
    if let Err(e) = inbox.http.post(url).json(&reply).send().await {
        tracing::warn!(channel = %ch.name, error = %e.without_url(), "could not answer the Discord interaction");
    }
}

/// Send an approval through the bot, with buttons, to the channel the webhook posts to.
/// Returns where it went, so its buttons can be taken away once it stops waiting.
pub(super) async fn discord_send(
    inbox: &Inbox,
    webhook: &str,
    token: &str,
    mut message: Value,
    ticket: &str,
) -> std::result::Result<(String, String), (String, bool)> {
    let dropped = |_| ("couldn't be reached".to_string(), true);
    let hook: Value = inbox.http.get(webhook).send().await.map_err(dropped)?.json().await.unwrap_or_default();
    let Some(channel) = hook["channel_id"].as_str().map(str::to_string) else {
        return Err(("its webhook address no longer works".into(), false));
    };
    let button =
        |label: &str, style: u8, id: &str| json!({ "type": 2, "style": style, "label": label, "custom_id": format!("{id}:{ticket}") });
    message["components"] = json!([{ "type": 1, "components": [button("Approve", 3, APPROVE), button("Deny", 4, DENY)] }]);
    let res = inbox
        .http
        .post(format!("{}/channels/{channel}/messages", inbox.endpoints.discord))
        .header("authorization", format!("Bot {token}"))
        .json(&message)
        .send()
        .await
        .map_err(dropped)?;
    match res.status().as_u16() {
        200..=299 => {
            let sent: Value = res.json().await.unwrap_or_default();
            Ok((channel, sent["id"].as_str().unwrap_or_default().to_string()))
        }
        s @ (401 | 403) => Err((format!("the bot can't post there ({s}); invite it to the channel's server with Send Messages"), false)),
        s => Err((format!("answered {s}"), s == 429 || s >= 500)),
    }
}

/// Take the buttons off a Discord message whose call stopped waiting.
pub(super) async fn discord_close(inbox: &Inbox, token: &str, channel: &str, message: &str) {
    let url = format!("{}/channels/{channel}/messages/{message}", inbox.endpoints.discord);
    let edit = json!({ "components": [] });
    if let Err(e) = inbox.http.patch(url).header("authorization", format!("Bot {token}")).json(&edit).send().await {
        tracing::debug!(error = %e.without_url(), "could not take the buttons off a Discord message");
    }
}
