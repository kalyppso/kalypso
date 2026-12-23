//! Proofs: evidence, from the agents' own work, that something works.
//!
//! - `check`: a task's check (`verify`), which KALYPSO runs in the agent's sandbox when the
//!   agent says it's done.
//! - `run`: a command the agent asked KALYPSO to run as proof (`kx-proof run`). KALYPSO runs it
//!   itself, so the exit code and output are what KALYPSO saw, not what the agent says.
//! - `note`: what the agent says, with a link (a pull request, a deploy). Not checked.

use rusqlite::OptionalExtension;
use serde::Serialize;

use crate::error::{KalypsoError, Result};
use crate::store::Db;

/// Output kept per proof: the end, where results are.
pub const MAX_OUTPUT: usize = 8000;
const MAX_TITLE: usize = 200;
const MAX_LINK: usize = 500;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Proof {
    pub id: i64,
    pub ns: String,
    pub agent_id: String,
    /// The agent's name ("" if it's gone).
    pub agent: String,
    pub task_id: String,
    /// The task's title ("" for none).
    pub task: String,
    pub kind: String,
    pub title: String,
    pub command: String,
    /// None for a note, or a command that ran out of time.
    pub exit_code: Option<i64>,
    pub output: String,
    pub link: String,
    pub created_at: String,
}

impl Proof {
    /// Checked by KALYPSO and exited 0.
    pub fn passed(&self) -> bool {
        self.kind != "note" && self.exit_code == Some(0)
    }

    /// Passed a check someone other than the agent set: a task's check, run when it said done.
    /// What an agent runs with kx-proof it chose and titled itself, so it shows but isn't verified.
    pub fn verified(&self) -> bool {
        self.kind == "check" && self.passed()
    }
}

#[derive(Clone, Copy)]
pub struct NewProof<'a> {
    pub ns: &'a str,
    pub agent_id: &'a str,
    pub task_id: &'a str,
    pub kind: &'a str,
    pub title: &'a str,
    pub command: &'a str,
    pub exit_code: Option<i64>,
    pub output: &'a str,
    pub link: &'a str,
}

/// Check a proof's title and link, before anything is run for it.
pub fn check(title: &str, link: &str) -> Result<()> {
    let title = title.trim();
    if title.is_empty() || title.chars().count() > MAX_TITLE {
        return Err(KalypsoError::Invalid(format!("a proof needs a title of 1 to {MAX_TITLE} characters")));
    }
    let link = link.trim();
    if !link.is_empty() && (link.len() > MAX_LINK || !(link.starts_with("https://") || link.starts_with("http://"))) {
        return Err(KalypsoError::Invalid("a proof's link must be an http(s) address".into()));
    }
    Ok(())
}

pub fn add(db: &Db, p: NewProof) -> Result<i64> {
    check(p.title, p.link)?;
    let (title, link) = (p.title.trim(), p.link.trim());
    let output = tail(p.output, MAX_OUTPUT);
    db.with(|c| {
        c.execute(
            "INSERT INTO proofs (ns, agent_id, task_id, kind, title, command, exit_code, output, link) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            rusqlite::params![p.ns, p.agent_id, p.task_id, p.kind, title, p.command, p.exit_code, output, link],
        )?;
        Ok(c.last_insert_rowid())
    })
}

/// The namespace's newest proofs first.
pub fn list(db: &Db, ns: &str, limit: u32) -> Result<Vec<Proof>> {
    db.with(|c| {
        let mut st = c.prepare(
            "SELECT p.id, p.ns, p.agent_id, COALESCE(a.name, ''), p.task_id, COALESCE(t.title, ''), p.kind, p.title, p.command,
                    p.exit_code, p.output, p.link, p.created_at
               FROM proofs p LEFT JOIN agents a ON a.id = p.agent_id LEFT JOIN tasks t ON t.id = p.task_id
              WHERE p.ns = ?1 ORDER BY p.id DESC LIMIT ?2",
        )?;
        let rows = st.query_map(rusqlite::params![ns, limit], |r| {
            Ok(Proof {
                id: r.get(0)?,
                ns: r.get(1)?,
                agent_id: r.get(2)?,
                agent: r.get(3)?,
                task_id: r.get(4)?,
                task: r.get(5)?,
                kind: r.get(6)?,
                title: r.get(7)?,
                command: r.get(8)?,
                exit_code: r.get(9)?,
                output: r.get(10)?,
                link: r.get(11)?,
                created_at: r.get(12)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    })
}

/// The task an agent is working on now, if any: a proof it gives belongs to it.
pub fn current_task(db: &Db, ns: &str, agent_id: &str) -> Result<String> {
    db.with(|c| {
        Ok(c.query_row(
            "SELECT id FROM tasks WHERE ns = ?1 AND agent_id = ?2 AND status = 'running' ORDER BY started_at DESC LIMIT 1",
            (ns, agent_id),
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_default())
    })
}

fn tail(s: &str, max: usize) -> String {
    let s = s.trim_end();
    if s.len() <= max {
        return s.to_string();
    }
    let mut start = s.len() - max;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    format!("…{}", &s[start..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_proofs_newest_first_with_their_agent_and_task() {
        let db = Db::open_in_memory().unwrap();
        db.with(|c| {
            c.execute_batch(
                "INSERT INTO namespaces (id, name) VALUES ('w', 'w');
                 INSERT INTO agents (id, ns, name, runtime) VALUES ('a1', 'w', 'tester', 'command');
                 INSERT INTO tasks (id, ns, agent_id, title, status) VALUES ('t1', 'w', 'a1', 'Fix the tests', 'running');",
            )?;
            Ok(())
        })
        .unwrap();
        assert_eq!(current_task(&db, "w", "a1").unwrap(), "t1");
        let run = NewProof {
            ns: "w",
            agent_id: "a1",
            task_id: "t1",
            kind: "run",
            title: "tests pass",
            command: "npm test",
            exit_code: Some(0),
            output: "12 passed",
            link: "",
        };
        add(&db, run).unwrap();
        let note = NewProof {
            kind: "note",
            title: "PR open",
            command: "",
            exit_code: None,
            output: "",
            link: "https://github.com/o/r/pull/1",
            task_id: "",
            ..run
        };
        add(&db, note).unwrap();

        let all = list(&db, "w", 10).unwrap();
        assert_eq!(all.iter().map(|p| p.title.as_str()).collect::<Vec<_>>(), ["PR open", "tests pass"]);
        assert_eq!(
            (all[1].agent.as_str(), all[1].task.as_str(), all[1].passed(), all[0].passed()),
            ("tester", "Fix the tests", true, false)
        );
        // Passing isn't verified unless it was a task's check, set by someone other than the agent.
        assert!(!all[1].verified());
        add(&db, NewProof { kind: "check", title: "check", ..run }).unwrap();
        assert!(list(&db, "w", 10).unwrap()[0].verified());

        let bad = NewProof { link: "javascript:alert(1)", ..note };
        assert_eq!(add(&db, bad).unwrap_err().code(), "invalid");
        assert_eq!(add(&db, NewProof { title: " ", ..run }).unwrap_err().code(), "invalid");
        assert!(list(&db, "other", 10).unwrap().is_empty());
    }
}
