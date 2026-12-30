//! Runaway-loop guard (#131 §5): an agent that sends the exact same tool call again and again,
//! with nothing else in between, is stuck. On the sixth time in a row the call is refused and the
//! agents behind that key are paused, with the reason in their transcript and a notification.
//! On the third, the call still runs but comes back with a warning that the agent is repeating
//! itself (OpenHands' stuck detector does the same): a cheap nudge before the pause.
//!
//! Waiting on purpose doesn't count: `kx agent wait`, `plan-wait`, `task-wait` and `sleep`.
//!
//! Loops the fixed rule misses (#132): every [`WINDOW`] calls, the namespace's cheap model reads
//! them and says whether the agent is getting anywhere (`router::progress`).

use std::collections::HashMap;
use std::sync::Mutex;

/// Identical calls in a row that count as stuck.
pub const LIMIT: u32 = 6;
/// Identical calls in a row that get a warning first.
pub const WARN: u32 = 3;
/// Calls the cheap model reads at a time to judge progress.
pub const WINDOW: usize = 30;
/// The most of one call it reads.
const STEP_CHARS: usize = 200;

#[derive(Default)]
pub struct LoopGuard {
    /// Per gateway key: the last call's fingerprint and how many times in a row it came.
    last: Mutex<HashMap<String, (String, u32)>>,
    /// Per gateway key: the calls since the last progress check, in short.
    recent: Mutex<HashMap<String, Vec<String>>>,
}

/// Commands that wait on purpose and may repeat.
fn waits(call: &serde_json::Value) -> bool {
    let cmd = call.get("command").and_then(|c| c.as_str()).unwrap_or("").trim_start();
    cmd.starts_with("sleep ")
        || ["kx agent wait", "kx-agent wait", "kx wait", "kx plan-wait", "kx-agent plan-wait", "kx task-wait", "kx-agent task-wait"]
            .iter()
            .any(|w| cmd.starts_with(w))
}

/// What a tool call amounts to, counted against the calls before it.
#[derive(Debug, PartialEq)]
pub enum Seen {
    Fine,
    /// The [`WARN`]th identical call in a row: let it run, with a warning.
    Repeating(u32),
    /// The [`LIMIT`]th: refuse it and pause.
    Stuck(u32),
}

impl LoopGuard {
    /// Note a tool call from `key`. At [`LIMIT`] identical calls in a row it is stuck (and
    /// counting starts again); at [`WARN`] it is repeating.
    pub fn see(&self, key: &str, call: &serde_json::Value) -> Seen {
        if waits(call) {
            return Seen::Fine;
        }
        // serde_json orders object keys, so equal calls give equal strings.
        let fp = call.to_string();
        let mut last = self.last.lock().unwrap();
        let entry = last.entry(key.to_string()).or_insert_with(|| (String::new(), 0));
        if entry.0 == fp {
            entry.1 += 1;
        } else {
            *entry = (fp, 1);
        }
        if entry.1 >= LIMIT {
            let n = entry.1;
            entry.1 = 0;
            return Seen::Stuck(n);
        }
        if entry.1 == WARN {
            return Seen::Repeating(WARN);
        }
        Seen::Fine
    }
}

impl LoopGuard {
    /// Note a call for the progress check. Returns the last [`WINDOW`] calls, in short, when
    /// it's time to check them (and starts collecting again).
    pub fn window(&self, key: &str, call: &serde_json::Value) -> Option<Vec<String>> {
        if waits(call) {
            return None;
        }
        let step: String = call.to_string().chars().take(STEP_CHARS).collect();
        let mut recent = self.recent.lock().unwrap();
        let steps = recent.entry(key.to_string()).or_default();
        steps.push(step);
        (steps.len() >= WINDOW).then(|| std::mem::take(steps))
    }
}

/// What the agent and the user are told when the cheap model sees no progress.
pub fn no_progress(by: &str) -> String {
    format!("stuck: {by} read its last {WINDOW} steps and saw no progress. Paused so it doesn't keep spending; look at its last steps, then resume or give it new instructions")
}

/// What the agent is told with the call that repeats: it still runs.
pub fn repeating(n: u32) -> String {
    format!(
        "you have made this exact call {n} times in a row. Repeating it will give the same result. Stop and try a different approach: \
         re-read the last output, question your assumption, and change the command, the input or the plan. At {LIMIT} in a row you will be paused."
    )
}

/// What the agent and the user are told.
pub fn reason(call: &serde_json::Value, n: u32) -> String {
    let what = call
        .get("command")
        .or_else(|| call.get("path"))
        .or_else(|| call.get("url"))
        .and_then(|v| v.as_str())
        .map(|s| if s.chars().count() > 80 { format!("{}…", s.chars().take(80).collect::<String>()) } else { s.to_string() })
        .unwrap_or_else(|| call.get("kind").and_then(|k| k.as_str()).unwrap_or("tool").to_string());
    format!("stuck: the same call {n} times in a row ({what}). Paused so it doesn't keep spending; look at its last steps, then resume or give it new instructions")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn six_identical_calls_in_a_row_are_stuck_and_anything_between_resets() {
        let g = LoopGuard::default();
        let test = json!({"kind": "bash", "command": "npm test"});
        let edit = json!({"kind": "file_write", "path": "src/a.ts"});
        let seen: Vec<Seen> = (0..5).map(|_| g.see("k1", &test)).collect();
        assert_eq!(seen, [Seen::Fine, Seen::Fine, Seen::Repeating(WARN), Seen::Fine, Seen::Fine], "a warning at the third");
        // An edit in between: fixing and re-running tests is normal work.
        assert_eq!(g.see("k1", &edit), Seen::Fine);
        for i in 1..LIMIT {
            assert_eq!(g.see("k1", &test) == Seen::Fine, i != WARN, "call {i}");
        }
        assert_eq!(g.see("k1", &test), Seen::Stuck(LIMIT));
        // Counting starts again, and other keys are separate.
        assert_eq!(g.see("k1", &test), Seen::Fine);
        assert_eq!(g.see("k2", &test), Seen::Fine);
        assert!(repeating(WARN).contains("3 times in a row") && repeating(WARN).contains("different approach"));
        // Same fields in another order are the same call.
        let a = json!({"kind": "bash", "command": "ls"});
        let b: serde_json::Value = serde_json::from_str(r#"{"command":"ls","kind":"bash"}"#).unwrap();
        assert_eq!(a.to_string(), b.to_string());
    }

    #[test]
    fn every_window_of_calls_goes_to_the_progress_check() {
        let g = LoopGuard::default();
        for i in 0..WINDOW - 1 {
            assert_eq!(g.window("k", &json!({"kind": "bash", "command": format!("cat f{i}")})), None);
        }
        assert_eq!(g.window("k", &json!({"kind": "bash", "command": "sleep 5"})), None, "waiting isn't a step");
        let steps = g.window("k", &json!({"kind": "file_read", "path": "x".repeat(500)})).unwrap();
        assert_eq!(steps.len(), WINDOW);
        assert!(steps[0].contains("cat f0") && steps[WINDOW - 1].chars().count() == STEP_CHARS);
        assert_eq!(g.window("k", &json!({"kind": "bash", "command": "ls"})), None, "starts again");
    }

    #[test]
    fn waiting_on_purpose_never_counts() {
        let g = LoopGuard::default();
        for cmd in ["kx agent wait scout --timeout 600", "kx-agent plan-wait plan-1", "sleep 30"] {
            for _ in 0..10 {
                assert_eq!(g.see("k", &json!({"kind": "bash", "command": cmd})), Seen::Fine, "{cmd}");
            }
        }
        assert!(reason(&json!({"kind":"bash","command":"npm test"}), 6).contains("6 times in a row (npm test)"));
    }
}
