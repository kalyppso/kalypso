//! Cache keep-alive (#131 §1): a Claude conversation's prompt cache lives 5 minutes after it was
//! last read. An agent that waits longer than that in the middle of a run (an approval, a long
//! command, another agent) would come back to a full re-write at 1.25x the input price.
//!
//! While a run waits, the gateway replays its last request with `max_tokens: 0` (not streamed,
//! same thinking and effort, so the same cache entry) every 4.5 minutes. That bills a cache read
//! (0.05x on current Opus and Sonnet) and refreshes the entry. It stops when the run sends its next
//! request, after the namespace's cap (an hour by default), or when the key is revoked or paused.
//!
//! Only runs that are waiting are kept warm: the last response asked for a tool (`tool_use`). A
//! conversation that ended its turn may never come back, so it is left to lapse.
//!
//! Conversations are told apart by their opening (model, system, tools, first message), so a
//! sub-agent working under the same key doesn't stop its parent's cache from being kept warm.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// How long a 5-minute cache entry is safe to leave before the next read.
pub const INTERVAL: Duration = Duration::from_secs(270);
/// A cache entry's life after its last read.
pub const TTL: Duration = Duration::from_secs(300);
/// Conversations kept warm per key at once; more is not a waiting run but a burst.
const PER_KEY: usize = 4;

/// A namespace's keep-alive setting (`warm.<ns>`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export)]
pub struct WarmSettings {
    pub on: bool,
    /// Longest wait to keep a cache warm through, in minutes.
    pub minutes: u32,
}

impl Default for WarmSettings {
    fn default() -> Self {
        Self { on: true, minutes: 60 }
    }
}

pub const MINUTES: std::ops::RangeInclusive<u32> = 5..=240;

fn key(ns: &str) -> String {
    format!("warm.{ns}")
}

pub fn settings(db: &crate::store::Db, ns: &str) -> WarmSettings {
    db.setting(&key(ns)).ok().flatten().and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default()
}

pub fn set_settings(db: &crate::store::Db, ns: &str, s: &WarmSettings) -> crate::error::Result<()> {
    if !MINUTES.contains(&s.minutes) {
        return Err(crate::error::KalypsoError::Invalid(format!("keep caches warm for 5 to 240 minutes, not {}", s.minutes)));
    }
    db.set_setting(&key(ns), &serde_json::to_value(s).unwrap_or_default())
}

/// Which conversation a request belongs to: a hash of what opens it.
pub fn conversation(json: &Value) -> Vec<u8> {
    let mut h = Sha256::new();
    for part in [json.get("model"), json.get("system"), json.get("tools"), json.pointer("/messages/0")] {
        h.update(part.map(|v| v.to_string()).unwrap_or_default());
        h.update([0]);
    }
    h.finalize().to_vec()
}

/// The keep-alive form of an Anthropic Messages request, or None when it can't have one: nothing
/// cached, or a setting `max_tokens: 0` rejects (structured output, forced tool, compaction,
/// fixed thinking budgets).
pub fn ping_body(json: &Value) -> Option<Vec<u8>> {
    let cached = json.get("cache_control").is_some() || json.to_string().contains("\"cache_control\"");
    let rejected = json.pointer("/output_config/format").is_some()
        || matches!(json.pointer("/tool_choice/type").and_then(Value::as_str), Some("any" | "tool"))
        || json.get("compaction").is_some()
        || json.pointer("/thinking/type").and_then(Value::as_str) == Some("enabled");
    if !cached || rejected || json.get("messages").and_then(Value::as_array).is_none_or(|m| m.is_empty()) {
        return None;
    }
    let mut ping = json.clone();
    let obj = ping.as_object_mut()?;
    obj.remove("stream");
    obj.insert("max_tokens".into(), Value::from(0));
    serde_json::to_vec(&ping).ok()
}

/// A run waiting with a warm cache.
#[derive(Clone)]
pub struct Entry {
    pub key_id: String,
    pub ns: String,
    pub source: String,
    pub provider: String,
    pub model: String,
    pub url: String,
    pub headers: reqwest::header::HeaderMap,
    pub body: Vec<u8>,
    /// When the run's last real request started.
    pub since: Instant,
    /// When the cache was last read (the real request or a keep-alive).
    pub read_at: Instant,
    pub pings: u32,
}

/// What a request found when it came back to a run that was kept warm.
pub struct Returned {
    pub model: String,
    /// The wait was longer than the cache would have lived without keep-alives.
    pub rescued: bool,
}

#[derive(Default)]
pub struct Warmth {
    entries: Mutex<HashMap<(String, Vec<u8>), Entry>>,
    pub(crate) started: std::sync::OnceLock<()>,
}

impl Warmth {
    /// A real request arrived for this conversation: whatever was being kept warm stops.
    pub fn back(&self, key_id: &str, conv: &[u8], now: Instant) -> Option<Returned> {
        let e = self.entries.lock().unwrap().remove(&(key_id.to_string(), conv.to_vec()))?;
        Some(Returned { model: e.model, rescued: e.pings > 0 && now.duration_since(e.since) > TTL })
    }

    /// The run asked for a tool and is now waiting on it.
    pub fn wait(&self, conv: Vec<u8>, e: Entry) {
        let mut entries = self.entries.lock().unwrap();
        let mine: Vec<_> = entries.iter().filter(|((k, _), _)| *k == e.key_id).map(|(k, v)| (k.clone(), v.since)).collect();
        if mine.len() >= PER_KEY {
            if let Some((oldest, _)) = mine.into_iter().min_by_key(|(_, since)| *since) {
                entries.remove(&oldest);
            }
        }
        entries.insert((e.key_id.clone(), conv), e);
    }

    /// Entries due a keep-alive at `now`; ones past their cap are dropped.
    pub fn due(&self, now: Instant, cap: impl Fn(&str) -> Option<Duration>) -> Vec<((String, Vec<u8>), Entry)> {
        let mut entries = self.entries.lock().unwrap();
        entries.retain(|_, e| cap(&e.ns).is_some_and(|c| now.duration_since(e.since) < c));
        entries.iter().filter(|(_, e)| now.duration_since(e.read_at) >= INTERVAL).map(|(k, e)| (k.clone(), e.clone())).collect()
    }

    /// A keep-alive was sent; `ok` false stops keeping this one warm.
    pub fn pinged(&self, k: &(String, Vec<u8>), at: Instant, ok: bool) {
        let mut entries = self.entries.lock().unwrap();
        if !ok {
            entries.remove(k);
        } else if let Some(e) = entries.get_mut(k) {
            e.read_at = at;
            e.pings += 1;
        }
    }

    pub fn waiting(&self) -> usize {
        self.entries.lock().unwrap().len()
    }
}

// ---------- What it cost and saved ----------

/// Add a keep-alive's cost, or a rescued request's savings, to today's totals.
pub fn record(db: &crate::store::Db, ns: &str, pings: i64, ping_micros: i64, rescued_tokens: i64, saved_micros: i64) {
    let res = db.with(|c| {
        c.execute(
            "INSERT INTO cache_warmth (ns, day, pings, ping_micros, rescues, rescued_tokens, saved_micros)
             VALUES (?1, date('now'), ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT (ns, day) DO UPDATE SET pings = pings + excluded.pings, ping_micros = ping_micros + excluded.ping_micros,
               rescues = rescues + excluded.rescues, rescued_tokens = rescued_tokens + excluded.rescued_tokens,
               saved_micros = saved_micros + excluded.saved_micros",
            rusqlite::params![ns, pings, ping_micros, i64::from(rescued_tokens > 0), rescued_tokens, saved_micros],
        )?;
        Ok(())
    });
    if let Err(e) = res {
        tracing::warn!(error = %e, "could not record cache keep-alive");
    }
}

/// The keep-alive setting and what it cost and saved over the last `days` days.
#[derive(Debug, Clone, Serialize, ts_rs::TS)]
#[ts(export)]
pub struct WarmReport {
    pub settings: WarmSettings,
    pub days: u32,
    /// Keep-alive requests sent.
    pub pings: u32,
    /// What they cost, in millionths of a dollar.
    #[ts(type = "number")]
    pub ping_micros: i64,
    /// Runs that came back after a wait longer than the cache lives, to a warm cache.
    pub rescues: u32,
    /// Tokens those runs read from the cache instead of writing it again.
    #[ts(type = "number")]
    pub rescued_tokens: i64,
    /// What writing those tokens again would have cost, less the reads, in millionths of a dollar.
    #[ts(type = "number")]
    pub saved_micros: i64,
}

pub fn report(db: &crate::store::Db, ns: &str, days: u32) -> crate::error::Result<WarmReport> {
    let row: (i64, i64, i64, i64, i64) = db.with(|c| {
        Ok(c.query_row(
            "SELECT COALESCE(SUM(pings),0), COALESCE(SUM(ping_micros),0), COALESCE(SUM(rescues),0),
                    COALESCE(SUM(rescued_tokens),0), COALESCE(SUM(saved_micros),0)
             FROM cache_warmth WHERE ns = ?1 AND day >= date('now', ?2)",
            rusqlite::params![ns, format!("-{days} days")],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )?)
    })?;
    Ok(WarmReport {
        settings: settings(db, ns),
        days,
        pings: row.0.max(0) as u32,
        ping_micros: row.1,
        rescues: row.2.max(0) as u32,
        rescued_tokens: row.3,
        saved_micros: row.4,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_ping_is_the_same_request_without_output() {
        let req = json!({"model": "claude-opus-5-5", "max_tokens": 32000, "stream": true, "thinking": {"type": "adaptive"},
            "output_config": {"effort": "low"}, "system": [{"type": "text", "text": "sys", "cache_control": {"type": "ephemeral"}}],
            "messages": [{"role": "user", "content": "hi"}]});
        let ping: Value = serde_json::from_slice(&ping_body(&req).unwrap()).unwrap();
        assert_eq!(ping["max_tokens"], 0);
        assert!(ping.get("stream").is_none());
        assert_eq!(ping["thinking"], req["thinking"]);
        assert_eq!(ping["output_config"], req["output_config"]);
        assert_eq!(ping["system"], req["system"]);
        assert_eq!(ping["messages"], req["messages"]);
    }

    #[test]
    fn no_ping_where_nothing_is_cached_or_the_api_would_refuse_it() {
        let base = json!({"model": "m", "cache_control": {"type": "ephemeral"}, "messages": [{"role": "user", "content": "x"}]});
        assert!(ping_body(&base).is_some(), "top-level automatic caching counts");
        let mut uncached = base.clone();
        uncached.as_object_mut().unwrap().remove("cache_control");
        assert!(ping_body(&uncached).is_none());
        for (k, v) in [
            ("output_config", json!({"format": {"type": "json_schema"}})),
            ("tool_choice", json!({"type": "any"})),
            ("tool_choice", json!({"type": "tool", "name": "x"})),
            ("compaction", json!({})),
            ("thinking", json!({"type": "enabled", "budget_tokens": 2048})),
        ] {
            let mut r = base.clone();
            r[k] = v;
            assert!(ping_body(&r).is_none(), "{k}");
        }
    }

    #[test]
    fn conversations_are_told_apart_by_how_they_open() {
        let a = json!({"model": "m", "system": "s", "messages": [{"role": "user", "content": "task"}]});
        let mut a2 = a.clone();
        a2["messages"].as_array_mut().unwrap().push(json!({"role": "assistant", "content": "ok"}));
        let b = json!({"model": "m", "system": "s", "messages": [{"role": "user", "content": "sub-task"}]});
        assert_eq!(conversation(&a), conversation(&a2));
        assert_ne!(conversation(&a), conversation(&b));
    }

    fn entry(key: &str, since: Instant) -> Entry {
        Entry {
            key_id: key.into(),
            ns: "work".into(),
            source: "agent".into(),
            provider: "anthropic".into(),
            model: "claude-opus-5-5".into(),
            url: String::new(),
            headers: Default::default(),
            body: vec![],
            since,
            read_at: since,
            pings: 0,
        }
    }

    #[test]
    fn due_every_four_and_a_half_minutes_until_the_cap() {
        let w = Warmth::default();
        let t0 = Instant::now();
        w.wait(b"c".to_vec(), entry("k", t0));
        let hour = |_: &str| Some(Duration::from_secs(3600));
        assert!(w.due(t0 + Duration::from_secs(200), hour).is_empty());
        let due = w.due(t0 + INTERVAL, hour);
        assert_eq!(due.len(), 1);
        w.pinged(&due[0].0, t0 + INTERVAL, true);
        assert!(w.due(t0 + INTERVAL + Duration::from_secs(60), hour).is_empty());
        assert_eq!(w.due(t0 + INTERVAL * 2, hour).len(), 1);
        assert!(w.due(t0 + Duration::from_secs(3601), hour).is_empty());
        assert_eq!(w.waiting(), 0, "past the cap it lapses");

        w.wait(b"c".to_vec(), entry("k", t0));
        assert!(w.due(t0 + INTERVAL, |_| None).is_empty(), "turned off");
        assert_eq!(w.waiting(), 0);
    }

    #[test]
    fn coming_back_stops_it_and_says_whether_it_helped() {
        let w = Warmth::default();
        let t0 = Instant::now();
        w.wait(b"c".to_vec(), entry("k", t0));
        let r = w.back("k", b"c", t0 + Duration::from_secs(60)).unwrap();
        assert!(!r.rescued, "no keep-alive was needed");
        assert!(w.back("k", b"c", t0).is_none());

        w.wait(b"c".to_vec(), entry("k", t0));
        let k = ("k".to_string(), b"c".to_vec());
        w.pinged(&k, t0 + INTERVAL, true);
        assert!(w.back("k", b"other", t0).is_none(), "a sub-agent's request leaves its parent warm");
        assert!(w.back("k", b"c", t0 + Duration::from_secs(600)).unwrap().rescued);
    }

    #[test]
    fn a_failed_ping_stops_and_a_key_keeps_at_most_four() {
        let w = Warmth::default();
        let t0 = Instant::now();
        for i in 0..6u8 {
            w.wait(vec![i], entry("k", t0 + Duration::from_secs(i.into())));
        }
        assert_eq!(w.waiting(), PER_KEY);
        w.pinged(&("k".into(), vec![5]), t0, false);
        assert_eq!(w.waiting(), PER_KEY - 1);
    }
}
