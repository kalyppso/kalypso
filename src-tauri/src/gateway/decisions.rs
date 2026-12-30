//! Cheap decisions (#132): one interface for the small, bounded questions the core asks while
//! agents work (a yes/no, a level on a scale, or a pick from fixed options), answered with how
//! sure the backend is. Today the namespace's cheap model answers them (the policy judge's,
//! #30); a calibrated backend such as Jev can answer the same questions later, behind [`decide`].
//!
//! Every answer is kept in `decisions` with its confidence, cost and the task or key it was for,
//! so thresholds can be tuned against what really happened. A namespace can turn them off for
//! privacy: then each use falls back to what it does without one. The second opinion, which the
//! user turns on by itself, still runs.

use std::sync::Arc;
use std::time::Instant;

use super::{unpriced, Call, Format, Gateway, Meter};
use crate::error::{KalypsoError, Result};
use crate::store::Db;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    /// `options` are the words for yes and no, in that order.
    YesNo,
    /// `options` are levels, lowest first.
    Scale,
    /// `options` are the choices.
    Choice,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::YesNo => "yes_no",
            Kind::Scale => "scale",
            Kind::Choice => "choice",
        }
    }
}

pub struct Question<'a> {
    pub kind: Kind,
    /// The words an answer can be, lowercase.
    pub options: &'a [&'static str],
    /// Who asks, as on the Spend page: "task router", "loop guard", "second opinion".
    pub source: &'a str,
    /// What it's about, in short, for the log.
    pub about: &'a str,
    /// The instructions; they must ask for one of `options` as a single word.
    pub system: &'a str,
    /// What is judged, fenced.
    pub data: &'a str,
    /// The gateway key it's metered and budgeted under; "" for the namespace.
    pub key_id: &'a str,
    /// The Board task it's for, if any.
    pub task_id: &'a str,
    /// A check the user turned on by itself (the second opinion): asked even with decisions off.
    pub explicit: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    /// One of the question's options.
    pub answer: &'static str,
    /// How sure the backend is, 0 to 1. The cheap model's is its own word for it, not calibrated.
    pub confidence: Option<f64>,
    /// Who answered, `provider/model`.
    pub by: String,
}

/// The backend that answered: only the cheap model today.
const BACKEND: &str = "model";

const SURE: &str = " After that word, add a space and how sure you are, as a whole number from 0 to 100.";

fn enabled_key(ns: &str) -> String {
    format!("decisions.{ns}")
}

/// Whether cheap decisions are on in `ns`. On by default; off stops all but the second opinion.
pub fn enabled(db: &Db, ns: &str) -> bool {
    db.setting(&enabled_key(ns)).ok().flatten().and_then(|v| v.as_bool()).unwrap_or(true)
}

pub fn set_enabled(db: &Db, ns: &str, on: bool) -> Result<()> {
    db.set_setting(&enabled_key(ns), &serde_json::Value::Bool(on))?;
    db.audit(Some(ns), "user", "decisions.enabled", if on { "on" } else { "off" })
}

/// A logged decision, for the terminal app's log.
#[derive(Debug, Clone)]
pub struct Logged {
    pub ts: String,
    pub source: String,
    pub about: String,
    /// "" when the reply was unclear.
    pub answer: String,
    pub confidence: Option<f64>,
    pub model: String,
    pub cost_micros: Option<i64>,
}

/// The namespace's latest decisions, newest first.
pub fn recent(db: &Db, ns: &str, limit: u32) -> Result<Vec<Logged>> {
    db.with(|c| {
        let mut q = c.prepare(
            "SELECT ts, source, about, answer, confidence, model, cost_micros FROM decisions WHERE ns = ?1 ORDER BY id DESC LIMIT ?2",
        )?;
        let rows = q.query_map(rusqlite::params![ns, limit], |r| {
            Ok(Logged {
                ts: r.get(0)?,
                source: r.get(1)?,
                about: r.get(2)?,
                answer: r.get(3)?,
                confidence: r.get(4)?,
                model: r.get(5)?,
                cost_micros: r.get(6)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })
}

/// The reply after any thinking.
fn after_thinking(reply: &str) -> &str {
    reply.rsplit_once("</think>").map_or(reply, |(_, a)| a).trim()
}

/// Read a reply: exactly one of `options`, optionally followed by a confidence from 0 to 100.
/// Anything else is unclear (None), so "safe, but it deletes the repo" is never "safe".
fn read(reply: &str, options: &[&'static str]) -> Option<(&'static str, Option<f64>)> {
    let text = after_thinking(reply).to_lowercase();
    let mut words = text.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty());
    let word = words.next()?;
    let answer = *options.iter().find(|o| **o == word)?;
    let confidence = match words.next() {
        None => None,
        Some(n) => Some(n.parse::<u8>().ok().filter(|n| *n <= 100)? as f64 / 100.0),
    };
    words.next().is_none().then_some((answer, confidence))
}

/// Ask `q` in `ns`. Metered and budget-checked like a model call, and logged, whatever the
/// answer. An error when decisions are off (unless `q.explicit`), no model can be asked, or the reply is unclear:
/// each caller falls back to what it does without one.
pub async fn decide(gw: &Arc<Gateway>, ns: &str, q: &Question<'_>) -> Result<Decision> {
    if !q.explicit && !enabled(&gw.db, ns) {
        return Err(KalypsoError::Runtime(format!("cheap decisions are off in {ns}")));
    }
    let judge = crate::policy::find_judge(&gw.db, &gw.vault, ns)?;
    let budget = crate::budget::check(&gw.db, ns, q.key_id)?;
    if let Some(why) = budget.block.or_else(|| unpriced(gw, ns, &judge.model)) {
        return Err(KalypsoError::Runtime(why));
    }
    let metered = Call {
        gw: gw.clone(),
        key_id: q.key_id.into(),
        ns: ns.into(),
        source: q.source.into(),
        provider: judge.provider.clone(),
        model: judge.model.clone(),
        stream: false,
        started: Instant::now(),
        parts: [0; 4],
    };
    let (mut status, mut body) = (502, Vec::new());
    let system = format!("{}{SURE}", q.system);
    let reply = crate::policy::ask_model(&system, q.data, q.source, &gw.http, &judge, &mut status, &mut body).await;
    let mut meter = Meter::new(if judge.provider == "anthropic" { Format::Anthropic } else { Format::OpenAi }, false);
    meter.feed(&body);
    let (usage, model) = meter.finish();
    let cost = metered.finish(status, usage, model);
    let (reply, by) = (reply?, format!("{}/{}", judge.provider, judge.model));
    let read = read(&reply, q.options);
    let (answer, confidence) = read.unwrap_or(("", None));
    let about: String = q.about.chars().take(160).collect();
    let logged = gw.db.with(|c| {
        c.execute(
            "INSERT INTO decisions (ns, kind, source, about, answer, confidence, backend, model, cost_micros, key_id, task_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            rusqlite::params![ns, q.kind.name(), q.source, about, answer, confidence, BACKEND, by, cost, q.key_id, q.task_id],
        )?;
        Ok(())
    });
    let said = if answer.is_empty() { after_thinking(&reply).chars().take(80).collect() } else { answer.to_string() };
    if let Err(e) = logged.and_then(|_| gw.db.audit(Some(ns), q.source, "decision", &format!("{about}: {said} ({by})"))) {
        tracing::warn!(error = %e, "could not log a decision");
    }
    let (answer, confidence) = read.ok_or_else(|| {
        KalypsoError::Runtime(format!("{} gave an unexpected reply: {}", q.source, reply.trim().lines().next().unwrap_or_default()))
    })?;
    Ok(Decision { answer, confidence, by })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_one_option_and_an_optional_confidence() {
        let levels = &["simple", "medium", "hard"];
        assert_eq!(read("simple", levels), Some(("simple", None)));
        assert_eq!(read("Hard.", levels), Some(("hard", None)));
        assert_eq!(read("<think>it is not simple</think>\nMedium 85", levels), Some(("medium", Some(0.85))));
        assert_eq!(read("hard 100%", levels), Some(("hard", Some(1.0))));
        assert_eq!(read("I can't tell", levels), None);
        assert_eq!(read("hard 300", levels), None, "not a confidence");
        let safe = &["risky", "safe"];
        assert_eq!(read("<think>looks risky? no</think> Safe.", safe), Some(("safe", None)));
        assert_eq!(read("safe, but it deletes the repo", safe), None);
        assert_eq!(read("", safe), None);
    }

    #[test]
    fn decisions_are_on_until_turned_off() {
        let db = Db::open_in_memory().unwrap();
        db.with(|c| Ok(c.execute("INSERT INTO namespaces (id, name) VALUES ('work','work')", [])?)).unwrap();
        assert!(enabled(&db, "work"));
        set_enabled(&db, "work", false).unwrap();
        assert!(!enabled(&db, "work"));
        assert!(enabled(&db, "lab"), "per namespace");
    }
}
