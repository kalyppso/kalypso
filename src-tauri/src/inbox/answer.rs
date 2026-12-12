//! Answering a held tool call from Slack or Discord (#206).
//!
//! KALYPSO never takes a request from the internet for this. It opens the connection itself, to
//! Slack (Socket Mode) or Discord (the gateway), with the channel's bot token, and the service
//! tells it who pressed a button on that connection. So it works on a desktop with no public
//! address, and in server mode just the same. Nothing listens.
//!
//! A press is taken only when all of these hold, checked here:
//! - it came over the connection of the channel the message was sent to;
//! - the person who pressed it is one of that channel's approvers (chat accounts linked to
//!   this KALYPSO user); anyone else in the chat is told no, and the button keeps working;
//! - its ticket is one KALYPSO issued: 32 random bytes, kept only as a SHA-256 hash, for one
//!   approval on one channel. It is used once, and dies when the approval stops waiting
//!   (answered anywhere, timed out or KALYPSO restarted) or after [`crate::policy::APPROVAL_TIMEOUT`].
//!
//! A ticket is in the message, so people in the chat could read it. It is not what grants the
//! answer: the approver check is. The ticket makes sure a press is for a call that is waiting
//! now, on this channel, and only counts once.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

/// Who pressed the button, as the chat service says over KALYPSO's own connection.
#[derive(Debug, Clone)]
pub struct Press<'a> {
    pub channel: &'a str,
    pub ticket: &'a str,
    pub user_id: &'a str,
    pub user_name: &'a str,
    pub approve: bool,
}

/// Why a press was not taken. Shown only to the person who pressed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// Not one of the channel's approvers.
    NotLinked,
    /// Unknown ticket, or one issued for another channel.
    Unknown,
    /// The approval stopped waiting, or the ticket was already used.
    Gone,
}

impl Refused {
    pub fn message(&self) -> &'static str {
        match self {
            Refused::NotLinked => {
                "Only chat accounts linked to KALYPSO can answer. Add your member ID to this channel's approvers in KALYPSO."
            }
            Refused::Unknown => "KALYPSO doesn't know this button.",
            Refused::Gone => "This call isn't waiting any more.",
        }
    }
}

struct Ticket {
    ns: String,
    approval: String,
    channel: String,
    expires: Instant,
    /// The Discord message (channel id, message id) it was sent in, to take its buttons away later.
    message: Option<(String, String)>,
}

#[derive(Default)]
pub struct Tickets {
    by_hash: Mutex<HashMap<[u8; 32], Ticket>>,
}

fn digest(ticket: &str) -> [u8; 32] {
    Sha256::digest(ticket.as_bytes()).into()
}

impl Tickets {
    /// A new ticket for `approval` on `channel`, good for `ttl`.
    pub fn issue(&self, ns: &str, approval: &str, channel: &str, ttl: Duration) -> String {
        use base64::Engine;
        use rand::RngCore;
        let mut b = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut b);
        let ticket = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b);
        let t = Ticket { ns: ns.into(), approval: approval.into(), channel: channel.into(), expires: Instant::now() + ttl, message: None };
        let mut all = self.by_hash.lock().unwrap();
        let now = Instant::now();
        all.retain(|_, t| t.expires > now);
        all.insert(digest(&ticket), t);
        ticket
    }

    /// Remember the Discord message a ticket went out in.
    pub fn sent_in(&self, ticket: &str, channel_id: String, message_id: String) {
        if let Some(t) = self.by_hash.lock().unwrap().get_mut(&digest(ticket)) {
            t.message = Some((channel_id, message_id));
        }
    }

    /// Use a ticket: the namespace and approval it is for. A refused ticket stays usable unless
    /// it has expired, so a stranger pressing a button can't use it up.
    pub fn redeem(&self, channel: &str, ticket: &str) -> Result<(String, String), Refused> {
        let mut all = self.by_hash.lock().unwrap();
        let key = digest(ticket);
        match all.get(&key) {
            None => Err(Refused::Gone),
            Some(t) if t.channel != channel => Err(Refused::Unknown),
            Some(t) if t.expires <= Instant::now() => {
                all.remove(&key);
                Err(Refused::Gone)
            }
            Some(_) => {
                let t = all.remove(&key).expect("checked above");
                Ok((t.ns, t.approval))
            }
        }
    }

    /// The approval stopped waiting: drop its tickets, and say which Discord messages still show buttons.
    pub fn forget(&self, approval: &str) -> Vec<(String, (String, String))> {
        let mut gone = Vec::new();
        self.by_hash.lock().unwrap().retain(|_, t| {
            if t.approval != approval {
                return true;
            }
            if let Some(m) = t.message.take() {
                gone.push((t.channel.clone(), m));
            }
            false
        });
        gone
    }

    pub fn forget_all(&self) {
        self.by_hash.lock().unwrap().clear();
    }
}

/// Decide a held call: `(ns, approval id, approve, who)`. Fails when it is no longer waiting.
pub type Decide = std::sync::Arc<dyn Fn(&str, &str, bool, &str) -> crate::error::Result<()> + Send + Sync>;

/// Check a press and, when it holds, answer the call. Returns what to show in the chat.
pub fn answer(tickets: &Tickets, approvers: &[String], service: &str, press: &Press<'_>, decide: &Decide) -> Result<String, Refused> {
    if press.user_id.is_empty() || !approvers.iter().any(|a| a == press.user_id) {
        return Err(Refused::NotLinked);
    }
    let (ns, approval) = tickets.redeem(press.channel, press.ticket)?;
    decide(&ns, &approval, press.approve, &format!("{service}:{}", press.user_id)).map_err(|_| Refused::Gone)?;
    Ok(format!("{} in {service} by {}", if press.approve { "Approved" } else { "Denied" }, press.user_name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    type Log = Arc<Mutex<Vec<(String, String, bool, String)>>>;

    fn decider(waiting: &[&str]) -> (Decide, Log) {
        let log: Log = Default::default();
        let waiting = Arc::new(Mutex::new(waiting.iter().map(|s| s.to_string()).collect::<Vec<_>>()));
        let l = log.clone();
        let d: Decide = Arc::new(move |ns: &str, id: &str, ok: bool, who: &str| {
            let mut w = waiting.lock().unwrap();
            let at = w.iter().position(|x| x == id).ok_or_else(|| crate::error::KalypsoError::NotFound(id.into()))?;
            w.remove(at);
            l.lock().unwrap().push((ns.into(), id.into(), ok, who.into()));
            Ok(())
        });
        (d, log)
    }

    fn press<'a>(channel: &'a str, ticket: &'a str, user: &'a str) -> Press<'a> {
        Press { channel, ticket, user_id: user, user_name: "Ana", approve: true }
    }

    #[test]
    fn a_linked_person_answers_once() {
        let t = Tickets::default();
        let (decide, log) = decider(&["ap-1"]);
        let me = vec!["U01".to_string()];
        let k = t.issue("work", "ap-1", "ch-1", Duration::from_secs(60));
        assert_eq!(k.len(), 43, "32 random bytes");
        assert_eq!(answer(&t, &me, "Slack", &press("ch-1", &k, "U01"), &decide).unwrap(), "Approved in Slack by Ana");
        assert_eq!(log.lock().unwrap()[0], ("work".into(), "ap-1".into(), true, "Slack:U01".into()));
        // Replayed: the same press again changes nothing.
        assert_eq!(answer(&t, &me, "Slack", &press("ch-1", &k, "U01"), &decide), Err(Refused::Gone));
        assert_eq!(log.lock().unwrap().len(), 1);
    }

    #[test]
    fn forged_presses_are_refused() {
        let t = Tickets::default();
        let (decide, log) = decider(&["ap-1"]);
        let me = vec!["U01".to_string()];
        let k = t.issue("work", "ap-1", "ch-1", Duration::from_secs(60));
        // Someone else in the chat, or no one named.
        assert_eq!(answer(&t, &me, "Slack", &press("ch-1", &k, "U99"), &decide), Err(Refused::NotLinked));
        assert_eq!(answer(&t, &me, "Slack", &press("ch-1", &k, ""), &decide), Err(Refused::NotLinked));
        assert_eq!(answer(&t, &[], "Slack", &press("ch-1", &k, "U01"), &decide), Err(Refused::NotLinked), "no approvers, no answers");
        // Made-up tickets, a ticket one character off, and a real one sent over another channel.
        // The last character swapped for a different one (an "A" alone would match 1 in 64 tickets).
        let off = format!("{}{}", &k[..42], if k.ends_with('A') { 'B' } else { 'A' });
        for bad in ["", "ap-1", "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA", off.as_str()] {
            assert!(answer(&t, &me, "Slack", &press("ch-1", bad, "U01"), &decide).is_err(), "{bad}");
        }
        assert_eq!(answer(&t, &me, "Slack", &press("ch-2", &k, "U01"), &decide), Err(Refused::Unknown));
        assert!(log.lock().unwrap().is_empty());
        // None of that used it up.
        assert!(answer(&t, &me, "Slack", &press("ch-1", &k, "U01"), &decide).is_ok());
    }

    #[test]
    fn expired_and_settled_tickets_are_refused() {
        let t = Tickets::default();
        let (decide, log) = decider(&["ap-1", "ap-2", "ap-3"]);
        let me = vec!["U01".to_string()];
        let old = t.issue("work", "ap-1", "ch-1", Duration::ZERO);
        assert_eq!(answer(&t, &me, "Slack", &press("ch-1", &old, "U01"), &decide), Err(Refused::Gone));
        // Answered in KALYPSO, or timed out: every ticket for it goes.
        let a = t.issue("work", "ap-2", "ch-1", Duration::from_secs(60));
        let b = t.issue("work", "ap-2", "ch-2", Duration::from_secs(60));
        t.sent_in(&b, "c9".into(), "m9".into());
        assert_eq!(t.forget("ap-2"), vec![("ch-2".to_string(), ("c9".to_string(), "m9".to_string()))]);
        assert_eq!(answer(&t, &me, "Slack", &press("ch-1", &a, "U01"), &decide), Err(Refused::Gone));
        // A ticket whose approval was answered another way, before it was forgotten.
        let c = t.issue("work", "ap-9", "ch-1", Duration::from_secs(60));
        assert_eq!(answer(&t, &me, "Slack", &press("ch-1", &c, "U01"), &decide), Err(Refused::Gone));
        let d = t.issue("work", "ap-3", "ch-1", Duration::from_secs(60));
        t.forget_all();
        assert_eq!(answer(&t, &me, "Slack", &press("ch-1", &d, "U01"), &decide), Err(Refused::Gone));
        assert!(log.lock().unwrap().is_empty());
    }
}
