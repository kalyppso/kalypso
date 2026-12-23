//! Questions from agents: kalypso (or any agent) asks the user one to four multiple-choice
//! questions with `kx-ask` and waits for the answers, as a form in the app.
//!
//! Waiting questions live in memory: an agent's call holds the line open until the user
//! answers, cancels, or [`WAIT`] passes. A restart drops them, and the agent sees why.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use ts_rs::TS;

use crate::error::{KalypsoError, Result};

/// How long an agent waits for the user.
pub const WAIT: Duration = Duration::from_secs(30 * 60);

#[derive(Debug, Clone, Serialize, Deserialize, TS, PartialEq)]
#[ts(export)]
pub struct Choice {
    pub label: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS, PartialEq)]
#[ts(export)]
pub struct Question {
    /// A short tag, at most 16 characters ("Auth", "Database").
    pub header: String,
    pub question: String,
    /// Two to four; the user can always write their own answer instead.
    pub options: Vec<Choice>,
    #[serde(default)]
    pub multi: bool,
}

#[derive(Debug, Clone, Serialize, TS, PartialEq)]
#[ts(export)]
pub struct Asked {
    pub id: String,
    pub ns: String,
    /// The agent asking.
    pub from: String,
    pub questions: Vec<Question>,
    pub asked_at: String,
}

/// One answer per question: the labels picked, and what the user wrote instead, if anything.
#[derive(Debug, Clone, Serialize, Deserialize, TS, PartialEq, Default)]
#[ts(export)]
pub struct Answer {
    pub picked: Vec<String>,
    #[serde(default)]
    pub other: String,
}

/// The user's reply: the answers, or None when they cancelled.
pub type Reply = Option<Vec<Answer>>;

struct Waiting {
    asked: Asked,
    since: std::time::Instant,
    /// Set when the user answers (or cancels: Some(None)).
    reply: Option<Reply>,
}

#[derive(Default)]
struct Pending {
    by_id: Mutex<HashMap<String, Waiting>>,
}

static PENDING: LazyLock<Pending> = LazyLock::new(Pending::default);
/// A question was asked or settled; the payload is its namespace.
static CHANGED: LazyLock<broadcast::Sender<String>> = LazyLock::new(|| broadcast::channel(32).0);

pub fn subscribe() -> broadcast::Receiver<String> {
    CHANGED.subscribe()
}

pub fn check(questions: &[Question]) -> Result<()> {
    let bad = |m: &str| Err(KalypsoError::Invalid(m.into()));
    if questions.is_empty() || questions.len() > 4 {
        return bad("ask one to four questions");
    }
    for q in questions {
        if q.question.trim().is_empty() || q.header.trim().is_empty() || q.header.chars().count() > 16 {
            return bad("each question needs its text and a header of at most 16 characters");
        }
        if !(2..=4).contains(&q.options.len()) || q.options.iter().any(|o| o.label.trim().is_empty()) {
            return bad("each question needs two to four options, each with a label");
        }
        if q.question.chars().count() > 1000
            || q.options.iter().any(|o| o.label.chars().count() > 200 || o.description.chars().count() > 200)
        {
            return bad("keep a question under 1000 characters, and each option under 200");
        }
    }
    Ok(())
}

/// Put questions to the user; their id, to [`wait`] on.
pub fn open(ns: &str, from: &str, questions: Vec<Question>) -> Result<String> {
    check(&questions)?;
    if list(ns).len() >= 20 {
        return Err(KalypsoError::Invalid("20 questions are already waiting for an answer here".into()));
    }
    let id = crate::vault::new_id("q");
    let asked = Asked { id: id.clone(), ns: ns.into(), from: from.into(), questions, asked_at: chrono::Utc::now().to_rfc3339() };
    PENDING.by_id.lock().unwrap().insert(id.clone(), Waiting { asked, since: std::time::Instant::now(), reply: None });
    let _ = CHANGED.send(ns.into());
    Ok(id)
}

/// Wait up to `dur` for the answer: Some(reply) once the user settled it, None while it
/// still waits. A question nobody answered in [`WAIT`] is dropped, and says so.
pub async fn wait(ns: &str, id: &str, dur: Duration) -> Result<Option<Reply>> {
    let until = tokio::time::Instant::now() + dur;
    loop {
        {
            let mut p = PENDING.by_id.lock().unwrap();
            let w = p.get(id).filter(|w| w.asked.ns == ns).ok_or_else(|| KalypsoError::NotFound(format!("question {id}")))?;
            if w.reply.is_some() {
                return Ok(p.remove(id).and_then(|w| w.reply));
            }
            if w.since.elapsed() > WAIT {
                p.remove(id);
                drop(p);
                let _ = CHANGED.send(ns.into());
                return Err(KalypsoError::Invalid(format!("no answer in {} minutes", WAIT.as_secs() / 60)));
            }
        }
        if tokio::time::Instant::now() >= until {
            return Ok(None);
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// The namespace's questions waiting for the user, oldest first.
pub fn list(ns: &str) -> Vec<Asked> {
    let mut p = PENDING.by_id.lock().unwrap();
    // Nobody waits on a question past WAIT (the agent gave up or went away): drop it.
    p.retain(|_, w| w.since.elapsed() <= WAIT);
    let mut v: Vec<Asked> = p.values().filter(|w| w.asked.ns == ns && w.reply.is_none()).map(|w| w.asked.clone()).collect();
    v.sort_by(|a, b| a.asked_at.cmp(&b.asked_at));
    v
}

/// Answer (or, with None, cancel) a waiting question.
pub fn answer(ns: &str, id: &str, reply: Reply) -> Result<()> {
    {
        let mut p = PENDING.by_id.lock().unwrap();
        let w = p
            .get_mut(id)
            .filter(|w| w.asked.ns == ns && w.reply.is_none())
            .ok_or_else(|| KalypsoError::NotFound(format!("question {id}")))?;
        if reply.as_ref().is_some_and(|a| a.len() != w.asked.questions.len()) {
            return Err(KalypsoError::Invalid("one answer per question".into()));
        }
        w.reply = Some(reply);
    }
    let _ = CHANGED.send(ns.into());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(n: usize) -> Question {
        Question {
            header: "Auth".into(),
            question: "Which login?".into(),
            options: (0..n).map(|i| Choice { label: format!("o{i}"), description: String::new() }).collect(),
            multi: false,
        }
    }

    #[tokio::test]
    async fn an_agent_waits_for_the_users_answer() {
        assert!(check(&[q(1)]).is_err());
        assert!(check(&[]).is_err());
        let id = open("w", "kalypso", vec![q(2)]).unwrap();
        // Not answered yet: the agent hears it still waits, and can wait again.
        assert_eq!(wait("w", &id, Duration::from_millis(20)).await.unwrap(), None);
        assert_eq!(list("w").len(), 1);
        assert!(list("other").is_empty());
        assert!(answer("other", &id, None).is_err());
        assert!(answer("w", &id, Some(vec![])).is_err());
        let reply = vec![Answer { picked: vec!["o1".into()], other: String::new() }];
        answer("w", &id, Some(reply.clone())).unwrap();
        assert!(list("w").is_empty());
        assert_eq!(wait("w", &id, Duration::from_millis(20)).await.unwrap(), Some(Some(reply)));
        assert!(wait("w", &id, Duration::ZERO).await.is_err());
    }
}
