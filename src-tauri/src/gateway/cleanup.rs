//! Tool output cleanup (#131 §2): fewer tokens for the same information, for every runtime.
//!
//! The gateway tidies **tool results only** in each model request, never the system prompt, tool
//! definitions or anything a person wrote. Every rule is deterministic, so the same output always
//! becomes the same bytes and cached prefixes survive from one request to the next. Results of
//! tools that read files are left exactly as they are, so code never changes.
//!
//! Rules, each of which can be turned off per namespace (setting `cleanup.<ns>`):
//! - `ansi`: colour and cursor codes.
//! - `redraw`: progress bars and spinners that redraw a line with a bare carriage return keep
//!   only what the line finally said (`\r\n` line endings are untouched).
//! - `repeats`: six or more identical non-blank lines in a row become one, with a count.
//! - `blobs`: base64 runs of 1,000+ characters become a placeholder with their size.
//! - `bundles`: binary-looking output, lockfiles and minified code lines become a placeholder.
//! - `json`: a result that is all JSON loses the whitespace between its tokens (not shell output).
//! - `html`: a whole fetched HTML page becomes its text, without scripts, styles or tags.
//! - `cap`: an output over 40,000 characters keeps its first and last 15,000, with a note.
//! - `unchanged`: a result of 200+ characters that is the same as an earlier one in the
//!   conversation (a file read again unchanged, say) becomes `[unchanged since turn N]`. This one
//!   applies to file reads too: the earlier copy is still in the conversation.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const RULES: &[&str] = &["ansi", "redraw", "repeats", "blobs", "bundles", "json", "html", "cap", "unchanged"];
const REPEAT_MIN: usize = 6;
const BLOB_MIN: usize = 1_000;
/// Output shorter than this is never swapped for a placeholder.
const BUNDLE_MIN: usize = 2_000;
/// A line this long with almost no spaces is minified code.
const MINIFIED_LINE: usize = 5_000;
const UNCHANGED_MIN: usize = 200;
const CAP: usize = 40_000;
const KEEP: usize = 15_000;

/// Shell tools: their output is often a file (`cat package.json`), so `json` skips it.
fn shell(tool: &str) -> bool {
    let t = tool.to_ascii_lowercase();
    t.contains("bash") || t.contains("shell") || matches!(t.as_str(), "exec_command" | "run_command" | "terminal")
}

/// Tools that fetch web pages: the only ones `html` applies to.
fn fetches(tool: &str) -> bool {
    tool.to_ascii_lowercase().contains("fetch")
}

/// Tools whose results are file contents: never changed.
fn reads_files(tool: &str) -> bool {
    matches!(tool.to_ascii_lowercase().as_str(), "read" | "read_file" | "view" | "notebookread" | "file_read")
}

/// The rules a namespace has turned off (setting `cleanup.<ns>`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CleanupSettings {
    #[serde(default)]
    pub off: Vec<String>,
}

impl CleanupSettings {
    fn on(&self, rule: &str) -> bool {
        !self.off.iter().any(|r| r == rule)
    }
}

/// Characters removed per rule, for Analytics.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Saved(pub Vec<(&'static str, usize)>);

impl Saved {
    fn add(&mut self, rule: &'static str, n: usize) {
        if n == 0 {
            return;
        }
        match self.0.iter_mut().find(|(r, _)| *r == rule) {
            Some((_, c)) => *c += n,
            None => self.0.push((rule, n)),
        }
    }
    pub fn total(&self) -> usize {
        self.0.iter().map(|(_, n)| n).sum()
    }
}

// ---------- The rules ----------

/// Remove ANSI escape sequences: CSI (`ESC [ … final`), OSC (`ESC ] … BEL|ESC \`) and two-byte ones.
pub fn strip_ansi(s: &str) -> String {
    if !s.contains('\u{1b}') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        match it.peek() {
            Some('[') => {
                it.next();
                for c in it.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            Some(']') => {
                it.next();
                while let Some(c) = it.next() {
                    if c == '\u{7}' {
                        break;
                    }
                    if c == '\u{1b}' && it.peek() == Some(&'\\') {
                        it.next();
                        break;
                    }
                }
            }
            Some(_) => {
                it.next();
            }
            None => {}
        }
    }
    out
}

/// Keep what each line finally showed: text after the last bare `\r` (not part of `\r\n`).
pub fn redraws(s: &str) -> String {
    if !s.contains('\r') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    for (i, line) in s.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let (body, crlf) = match line.strip_suffix('\r') {
            Some(b) => (b, true),
            None => (line, false),
        };
        // A redrawn line: keep the last non-empty frame.
        let last = body.rsplit('\r').find(|f| !f.is_empty()).unwrap_or("");
        out.push_str(if body.contains('\r') { last } else { body });
        if crlf {
            out.push('\r');
        }
    }
    out
}

/// Collapse runs of identical non-blank lines.
pub fn repeats(s: &str) -> String {
    let lines: Vec<&str> = s.split('\n').collect();
    if lines.len() < REPEAT_MIN {
        return s.to_string();
    }
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    let mut i = 0;
    while i < lines.len() {
        let mut j = i + 1;
        while j < lines.len() && lines[j] == lines[i] {
            j += 1;
        }
        let n = j - i;
        if n >= REPEAT_MIN && !lines[i].trim().is_empty() {
            out.push(lines[i].to_string());
            out.push(format!("(the line above repeated {} more times)", n - 1));
        } else {
            out.extend(lines[i..j].iter().map(|l| l.to_string()));
        }
        i = j;
    }
    out.join("\n")
}

fn b64(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '-' | '_')
}

/// Replace long base64 runs with a placeholder.
pub fn blobs(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut run = String::new();
    let flush = |run: &mut String, out: &mut String| {
        if run.len() >= BLOB_MIN && run.chars().any(|c| c.is_ascii_digit()) && run.chars().any(|c| c.is_ascii_uppercase()) {
            out.push_str(&format!("[base64 data, {} KB]", (run.len() * 3 / 4).div_ceil(1024)));
        } else {
            out.push_str(run);
        }
        run.clear();
    };
    for c in s.chars() {
        if b64(c) {
            run.push(c);
        } else {
            flush(&mut run, &mut out);
            out.push(c);
        }
    }
    flush(&mut run, &mut out);
    out
}

fn kb(n: usize) -> usize {
    n.div_ceil(1024)
}

/// Replace binary-looking output and lockfiles with a placeholder, and minified code lines too.
pub fn bundles(s: &str) -> String {
    if s.len() < BUNDLE_MIN {
        return s.to_string();
    }
    let odd = s.chars().filter(|&c| c == '\u{fffd}' || (c.is_control() && !matches!(c, '\n' | '\r' | '\t' | '\u{1b}'))).count();
    if odd * 10 > s.chars().count() {
        return format!("[binary output, {} KB]", kb(s.len()));
    }
    let head: String = s.trim_start().chars().take(500).collect();
    let lockfile = head.starts_with("# yarn lockfile")
        || head.starts_with("lockfileVersion:")
        || head.contains("This file is automatically @generated by Cargo")
        || head.contains("This file is automatically @generated by Poetry")
        || (head.starts_with('{') && head.contains("\"lockfileVersion\""));
    if lockfile {
        return format!("[lockfile, {} KB, {} lines]", kb(s.len()), s.lines().count());
    }
    if !s.split('\n').any(|l| l.len() >= MINIFIED_LINE) {
        return s.to_string();
    }
    let minified = |l: &str| {
        let t = l.trim_start();
        // JSON is data, kept (and minified by `json`); a one-line page is left to `html`.
        l.len() >= MINIFIED_LINE && !t.starts_with(['{', '[', '<']) && l.bytes().filter(u8::is_ascii_whitespace).count() * 10 < l.len()
    };
    s.split('\n')
        .map(|l| if minified(l) { format!("[minified code, {} KB]", kb(l.len())) } else { l.to_string() })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Drop the whitespace between JSON tokens when the whole output is JSON. Strings, numbers and
/// key order stay exactly as they were.
pub fn json(s: &str) -> String {
    let t = s.trim();
    if !(t.starts_with('{') || t.starts_with('[')) || serde_json::from_str::<serde::de::IgnoredAny>(t).is_err() {
        return s.to_string();
    }
    let mut out = String::with_capacity(t.len());
    let (mut quoted, mut escaped) = (false, false);
    for c in t.chars() {
        if quoted {
            out.push(c);
            match c {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => quoted = false,
                _ => {}
            }
        } else if c == '"' {
            quoted = true;
            out.push(c);
        } else if !c.is_whitespace() {
            out.push(c);
        }
    }
    out
}

/// Tags whose end starts a new line in the text.
const BLOCKS: &[&str] = &[
    "p",
    "div",
    "br",
    "li",
    "tr",
    "td",
    "th",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "ul",
    "ol",
    "table",
    "pre",
    "section",
    "article",
    "header",
    "footer",
    "nav",
    "main",
    "title",
    "blockquote",
    "hr",
    "dt",
    "dd",
];

/// A whole HTML page as its text: scripts, styles, comments and tags go, entities are decoded and
/// blank space and empty lines go.
pub fn html(s: &str) -> String {
    let lower = s.trim_start().get(..15).unwrap_or("").to_ascii_lowercase();
    if !(lower.starts_with("<!doctype html") || lower.starts_with("<html")) {
        return s.to_string();
    }
    let mut text = String::with_capacity(s.len() / 2);
    // Lowercased once; ASCII lowercasing keeps byte offsets, so `rest` maps onto it.
    let lower_all = s.to_ascii_lowercase();
    let mut rest = s;
    while let Some(open) = rest.find('<') {
        text.push_str(&rest[..open]);
        rest = &rest[open..];
        if let Some(body) = rest.strip_prefix("<!--") {
            rest = body.find("-->").map_or("", |i| &body[i + 3..]);
            continue;
        }
        let end = rest.find('>').map_or(rest.len(), |i| i + 1);
        let closing = rest[1..end].starts_with('/');
        let name: String =
            rest[1..end].trim_start_matches('/').chars().take_while(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
        rest = &rest[end..];
        if matches!(name.as_str(), "script" | "style" | "svg" | "noscript" | "template") {
            // Skip to the matching close tag.
            let close = format!("</{name}");
            let at = lower_all[s.len() - rest.len()..].find(&close);
            rest = at.map_or("", |i| rest[i..].find('>').map_or("", |j| &rest[i + j + 1..]));
        } else if name == "li" && !closing {
            text.push_str("\n- ");
        } else if BLOCKS.contains(&name.as_str()) {
            text.push('\n');
        }
    }
    text.push_str(rest);
    let text = format!("[HTML page as text]\n{text}")
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&");
    let lines = text.lines().map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "));
    lines.filter(|l| !l.is_empty() && l != "-").collect::<Vec<_>>().join("\n")
}

/// Keep the head and tail of a very long output, saying what was left out.
pub fn cap(s: &str) -> String {
    if s.len() <= CAP {
        return s.to_string();
    }
    let mut head = KEEP;
    while !s.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = s.len() - KEEP;
    while !s.is_char_boundary(tail) {
        tail += 1;
    }
    let cut = &s[head..tail];
    format!("{}\n… [{} characters, {} lines left out] …\n{}", &s[..head], cut.len(), cut.matches('\n').count(), &s[tail..])
}

/// A rule's name and what it does to an output.
type Step = (&'static str, fn(&str) -> String);

/// Tidy one tool result; `tool` is the tool's name.
pub fn clean(text: &str, tool: &str, settings: &CleanupSettings, saved: &mut Saved) -> String {
    if reads_files(tool) {
        return text.to_string();
    }
    let mut s = text.to_string();
    let steps: [Step; 8] = [
        ("ansi", strip_ansi),
        ("redraw", redraws),
        ("repeats", repeats),
        ("blobs", blobs),
        ("bundles", bundles),
        ("json", json),
        ("html", html),
        ("cap", cap),
    ];
    for (rule, f) in steps {
        let skip = match rule {
            "json" => shell(tool),
            "html" => !fetches(tool),
            _ => false,
        };
        if settings.on(rule) && !skip {
            let next = f(&s);
            saved.add(rule, s.len().saturating_sub(next.len()));
            s = next;
        }
    }
    s
}

// ---------- Settings and savings ----------

fn key(ns: &str) -> String {
    format!("cleanup.{ns}")
}

/// A namespace's cleanup settings; all rules on unless turned off.
pub fn settings(db: &crate::store::Db, ns: &str) -> CleanupSettings {
    db.setting(&key(ns)).ok().flatten().and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default()
}

pub fn set_settings(db: &crate::store::Db, ns: &str, s: &CleanupSettings) -> crate::error::Result<()> {
    if let Some(bad) = s.off.iter().find(|r| !RULES.contains(&r.as_str())) {
        return Err(crate::error::KalypsoError::Invalid(format!("unknown cleanup rule {bad}")));
    }
    db.set_setting(&key(ns), &serde_json::to_value(s).unwrap_or_default())
}

/// Add what one request saved to today's totals.
pub fn record(db: &crate::store::Db, ns: &str, saved: &Saved) {
    let res = db.with(|c| {
        for (rule, n) in &saved.0 {
            c.execute(
                "INSERT INTO cleanup_savings (ns, day, rule, chars) VALUES (?1, date('now'), ?2, ?3)
                 ON CONFLICT (ns, day, rule) DO UPDATE SET chars = chars + excluded.chars",
                rusqlite::params![ns, rule, *n as i64],
            )?;
        }
        Ok(())
    });
    if let Err(e) = res {
        tracing::warn!(error = %e, "could not record cleanup savings");
    }
}

/// The cleanup settings and what each rule saved over the last `days` days, in tokens.
#[derive(Debug, Clone, Serialize, ts_rs::TS)]
#[ts(export)]
pub struct CleanupReport {
    pub off: Vec<String>,
    pub days: u32,
    /// (rule, tokens saved), every rule listed.
    #[ts(type = "Array<[string, number]>")]
    pub saved: Vec<(String, u64)>,
}

pub fn report(db: &crate::store::Db, ns: &str, days: u32) -> crate::error::Result<CleanupReport> {
    let rows: Vec<(String, i64)> = db.with(|c| {
        let mut st = c.prepare("SELECT rule, SUM(chars) FROM cleanup_savings WHERE ns = ?1 AND day >= date('now', ?2) GROUP BY rule")?;
        let rows = st
            .query_map(rusqlite::params![ns, format!("-{days} days")], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })?;
    let saved = RULES
        .iter()
        .map(|r| (r.to_string(), rows.iter().find(|(x, _)| x == r).map(|(_, n)| (*n).max(0) as u64 / 4).unwrap_or(0)))
        .collect();
    Ok(CleanupReport { off: settings(db, ns).off, days, saved })
}

// ---------- Requests ----------

/// Tidy the tool results in a model request (Anthropic Messages or OpenAI Chat Completions).
/// Returns what it saved; the request is changed in place only where something was removed.
pub fn clean_request(json: &mut Value, settings: &CleanupSettings) -> Saved {
    let mut saved = Saved::default();
    if RULES.iter().all(|r| !settings.on(r)) {
        return saved;
    }
    // The Responses API calls them `input`.
    let key = if json.get("messages").is_some() { "messages" } else { "input" };
    let Some(messages) = json.get_mut(key).and_then(|m| m.as_array_mut()) else { return saved };
    // Tool names by call id, from the assistant turns.
    let mut names = HashMap::new();
    for m in messages.iter() {
        if m.get("type").and_then(|t| t.as_str()) == Some("function_call") {
            if let (Some(id), Some(n)) = (m.get("call_id").and_then(|v| v.as_str()), m.get("name").and_then(|v| v.as_str())) {
                names.insert(id.to_string(), n.to_string());
            }
        }
        for b in m.get("content").and_then(|c| c.as_array()).into_iter().flatten() {
            if b.get("type").and_then(|t| t.as_str()) == Some("tool_use") {
                if let (Some(id), Some(n)) = (b.get("id").and_then(|v| v.as_str()), b.get("name").and_then(|v| v.as_str())) {
                    names.insert(id.to_string(), n.to_string());
                }
            }
        }
        for c in m.get("tool_calls").and_then(|c| c.as_array()).into_iter().flatten() {
            if let (Some(id), Some(n)) = (c.get("id").and_then(|v| v.as_str()), c.pointer("/function/name").and_then(|v| v.as_str())) {
                names.insert(id.to_string(), n.to_string());
            }
        }
    }
    let name_of = |id: Option<&str>| id.and_then(|i| names.get(i)).cloned().unwrap_or_default();
    // Each output seen so far, with the turn it came in, for `unchanged`.
    let mut seen: HashMap<String, usize> = HashMap::new();
    let (mut turn, mut replying) = (0, false);
    let mut tidy = |v: &mut Value, tool: &str, turn: usize, saved: &mut Saved| {
        let Some(t) = v.as_str() else { return };
        if settings.on("unchanged") && t.len() >= UNCHANGED_MIN {
            if let Some(n) = seen.get(t) {
                let c = format!("[unchanged since turn {n}]");
                saved.add("unchanged", t.len().saturating_sub(c.len()));
                *v = Value::String(c);
                return;
            }
            seen.insert(t.to_string(), turn);
        }
        let c = clean(t, tool, settings, saved);
        if c.len() != t.len() {
            *v = Value::String(c);
        }
    };
    for m in messages.iter_mut() {
        // A turn is the model's reply: an assistant message, or Responses items in a row.
        let kind = m.get("type").and_then(|t| t.as_str());
        let assistant = m.get("role").and_then(|r| r.as_str()) == Some("assistant") || matches!(kind, Some("function_call" | "reasoning"));
        if assistant && !replying {
            turn += 1;
        }
        replying = assistant;
        // Responses: {"type":"function_call_output","call_id":…,"output":"…"}
        if m.get("type").and_then(|t| t.as_str()) == Some("function_call_output") {
            let tool = name_of(m.get("call_id").and_then(|v| v.as_str()));
            if let Some(out) = m.get_mut("output") {
                tidy(out, &tool, turn, &mut saved);
            }
            continue;
        }
        // OpenAI: {"role":"tool","tool_call_id":…,"content":"…" | [{"type":"text","text":…}]}
        if m.get("role").and_then(|r| r.as_str()) == Some("tool") {
            let tool = name_of(m.get("tool_call_id").and_then(|v| v.as_str()));
            match m.get_mut("content") {
                Some(c @ Value::String(_)) => tidy(c, &tool, turn, &mut saved),
                Some(Value::Array(parts)) => {
                    for p in parts.iter_mut() {
                        if let Some(t) = p.get_mut("text") {
                            tidy(t, &tool, turn, &mut saved);
                        }
                    }
                }
                _ => {}
            }
            continue;
        }
        // Anthropic: user content blocks {"type":"tool_result","tool_use_id":…,"content":"…" | [blocks]}
        let Some(blocks) = m.get_mut("content").and_then(|c| c.as_array_mut()) else { continue };
        for b in blocks.iter_mut() {
            if b.get("type").and_then(|t| t.as_str()) != Some("tool_result") {
                continue;
            }
            let tool = name_of(b.get("tool_use_id").and_then(|v| v.as_str()));
            match b.get_mut("content") {
                Some(c @ Value::String(_)) => tidy(c, &tool, turn, &mut saved),
                Some(Value::Array(parts)) => {
                    for p in parts.iter_mut() {
                        if p.get("type").and_then(|t| t.as_str()) == Some("text") {
                            if let Some(t) = p.get_mut("text") {
                                tidy(t, &tool, turn, &mut saved);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    saved
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const PYTHON: &str = "def f(x):\r\n    if x:\r\n        return 1\n\n\n\n\n\n\n    return 0\n# ====\n# ====\n# ====\n";
    const YAML: &str =
        "steps:\n  - run: npm ci\n  - run: npm ci\n  - run: npm ci\n  - run: npm ci\n  - run: npm ci\n  - run: npm ci\nkey: |\n  line\n";

    #[test]
    fn npm_install_noise_goes_and_the_result_stays() {
        let out = "\u{1b}[32m⠋\u{1b}[0m fetching\r\u{1b}[32m⠙\u{1b}[0m fetching\r⠹ done\nadded 312 packages\nnpm warn deprecated x\nnpm warn deprecated x\nnpm warn deprecated x\nnpm warn deprecated x\nnpm warn deprecated x\nnpm warn deprecated x\nnpm warn deprecated x\n";
        let mut saved = Saved::default();
        let c = clean(out, "bash", &CleanupSettings::default(), &mut saved);
        assert_eq!(c, "⠹ done\nadded 312 packages\nnpm warn deprecated x\n(the line above repeated 6 more times)\n");
        assert!(saved.total() > 100);
        assert!(saved.0.iter().any(|(r, _)| *r == "ansi") && saved.0.iter().any(|(r, _)| *r == "repeats"));
        // Deterministic: the same output, the same bytes.
        assert_eq!(clean(out, "bash", &CleanupSettings::default(), &mut Saved::default()), c);
    }

    #[test]
    fn code_files_are_never_changed() {
        for code in [PYTHON, YAML] {
            for tool in ["Read", "read_file"] {
                assert_eq!(clean(code, tool, &CleanupSettings::default(), &mut Saved::default()), code, "{tool}");
            }
        }
        // Printed by a command, the CRLF endings, blank lines and short repeats survive too.
        assert_eq!(clean(PYTHON, "bash", &CleanupSettings::default(), &mut Saved::default()), PYTHON);
    }

    #[test]
    fn blobs_and_huge_outputs_shrink_and_say_so() {
        let blob = format!("img: {}Q9 end", "QUJD".repeat(600));
        let c = blobs(&blob);
        assert!(c.starts_with("img: [base64 data, 2 KB]") && c.ends_with(" end"), "{c}");
        assert_eq!(blobs("a short sha256 abcDEF123 stays"), "a short sha256 abcDEF123 stays");
        let long = "x\n".repeat(30_000);
        let c = cap(&long);
        assert!(c.len() < 31_000 && c.contains("lines left out"));
    }

    #[test]
    fn binaries_lockfiles_and_minified_code_become_placeholders() {
        let bin = format!("PNG{}", "\u{0}\u{1}\u{2}abc".repeat(600));
        assert_eq!(bundles(&bin), "[binary output, 4 KB]");
        let lock = format!("# yarn lockfile v1\n\n{}", "left-pad@^1.0.0:\n  version \"1.3.0\"\n".repeat(100));
        assert!(bundles(&lock).starts_with("[lockfile, 4 KB, "), "{}", bundles(&lock));
        let npm = format!("{{\n  \"name\": \"x\",\n  \"lockfileVersion\": 3,\n{}}}", "  \"a\": 1,\n".repeat(300));
        assert!(bundles(&npm).starts_with("[lockfile, "));
        let js = format!("$ cat dist/app.js\n{}\n$ echo done", "var a=1;function b(c){return c+1}".repeat(200));
        assert_eq!(bundles(&js), "$ cat dist/app.js\n[minified code, 7 KB]\n$ echo done");
        // Ordinary output, long JSON lines and short output stay.
        let data = format!("[{}]", "{\"id\":1,\"name\":\"a\"},".repeat(300).trim_end_matches(','));
        let listing = "src/main.rs\u{0}src/lib.rs\u{0}".repeat(200);
        for keep in ["\u{0} tiny", PYTHON, data.as_str(), listing.as_str()] {
            assert_eq!(bundles(keep), keep);
        }
        let mut saved = Saved::default();
        clean(&js, "bash", &CleanupSettings::default(), &mut saved);
        assert!(saved.0.iter().any(|(r, n)| *r == "bundles" && *n > 6_000));
    }

    #[test]
    fn json_loses_only_whitespace_between_tokens() {
        let pretty = "{\n  \"b\": \"keep  these   spaces\\\" }\",\n  \"a\": [1, 2.50, 123456789012345678901234]\n}\n";
        assert_eq!(json(pretty), r#"{"b":"keep  these   spaces\" }","a":[1,2.50,123456789012345678901234]}"#);
        for keep in ["not json { at all", "{ broken: json }", "42"] {
            assert_eq!(json(keep), keep);
        }
        let mut saved = Saved::default();
        clean(pretty, "mcp__api__get", &CleanupSettings::default(), &mut saved);
        assert!(saved.0.iter().any(|(r, _)| *r == "json"));
        // `cat package.json` is a file the agent may edit: kept as printed.
        assert_eq!(clean(pretty, "Bash", &CleanupSettings::default(), &mut Saved::default()), pretty);
    }

    #[test]
    fn html_pages_become_their_text() {
        let page = "<!DOCTYPE html>\n<html><head><title>Docs</title><style>body { color: red }</style>\n<script>var x = '</div>';</script></head>\n<body><!-- nav -->\n<h1>Install</h1><p>Run   <code>npm i</code> &amp; wait.</p><ul><li>One</li><li>Two &lt;3</li></ul>\n</body></html>";
        assert_eq!(html(page), "[HTML page as text]\nDocs\nInstall\nRun npm i & wait.\n- One\n- Two <3");
        assert_eq!(html("<div>a fragment</div>"), "<div>a fragment</div>", "only whole pages");
        let mut saved = Saved::default();
        clean(page, "WebFetch", &CleanupSettings::default(), &mut saved);
        assert!(saved.0.iter().any(|(r, _)| *r == "html"));
        // The agent's own markup, printed by a command, stays as it is.
        assert_eq!(clean(page, "bash", &CleanupSettings::default(), &mut Saved::default()), page);
    }

    #[test]
    fn the_same_output_again_points_back_to_its_turn() {
        let file = "fn main() {\n    println!(\"hello\");\n}\n".repeat(10);
        let mut req = json!({"messages": [
            {"role":"user","content":"go"},
            {"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Read","input":{}}]},
            {"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content": file}]},
            {"role":"assistant","content":[{"type":"tool_use","id":"t2","name":"Bash","input":{}}]},
            {"role":"user","content":[{"type":"tool_result","tool_use_id":"t2","content":"ok"}]},
            {"role":"assistant","content":[{"type":"tool_use","id":"t3","name":"Read","input":{}}]},
            {"role":"user","content":[{"type":"tool_result","tool_use_id":"t3","content": file}]},
            {"role":"assistant","content":[{"type":"tool_use","id":"t4","name":"Bash","input":{}}]},
            {"role":"user","content":[{"type":"tool_result","tool_use_id":"t4","content":"ok"}]}
        ]});
        let saved = clean_request(&mut req, &CleanupSettings::default());
        assert_eq!(req["messages"][2]["content"][0]["content"], json!(file), "the first copy stays");
        assert_eq!(req["messages"][6]["content"][0]["content"], "[unchanged since turn 1]");
        assert_eq!(req["messages"][8]["content"][0]["content"], "ok", "short outputs repeat as they are");
        assert!(saved.0.iter().any(|(r, n)| *r == "unchanged" && *n > 300));
        // The next request (the same history, one more turn) gives the same bytes.
        let mut again = req.clone();
        clean_request(&mut again, &CleanupSettings::default());
        assert_eq!(again, req);

        let mut responses = json!({"input": [
            {"type":"function_call","call_id":"c1","name":"bash","arguments":"{}"},
            {"type":"function_call_output","call_id":"c1","output": file},
            {"type":"reasoning","summary":[]},
            {"type":"function_call","call_id":"c2","name":"bash","arguments":"{}"},
            {"type":"function_call_output","call_id":"c2","output": file}
        ]});
        clean_request(&mut responses, &CleanupSettings::default());
        assert_eq!(responses["input"][4]["output"], "[unchanged since turn 1]");
        let off = CleanupSettings { off: vec!["unchanged".into()] };
        let mut req =
            json!({"messages":[{"role":"tool","tool_call_id":"a","content": file},{"role":"tool","tool_call_id":"b","content": file}]});
        clean_request(&mut req, &off);
        assert_eq!(req["messages"][1]["content"], json!(file));
    }

    #[test]
    fn savings_add_up_per_rule_and_settings_are_checked() {
        let db = crate::store::Db::open_in_memory().unwrap();
        db.with(|c| Ok(c.execute_batch("INSERT INTO namespaces (id, name) VALUES ('work','work');")?)).unwrap();
        record(&db, "work", &Saved(vec![("ansi", 400), ("repeats", 4000)]));
        record(&db, "work", &Saved(vec![("ansi", 400)]));
        let r = report(&db, "work", 30).unwrap();
        assert_eq!(r.saved.iter().find(|(k, _)| k == "ansi").unwrap().1, 200);
        assert_eq!(r.saved.iter().find(|(k, _)| k == "repeats").unwrap().1, 1000);
        assert_eq!(r.saved.len(), RULES.len());
        set_settings(&db, "work", &CleanupSettings { off: vec!["cap".into()] }).unwrap();
        assert_eq!(settings(&db, "work").off, ["cap"]);
        assert!(set_settings(&db, "work", &CleanupSettings { off: vec!["nope".into()] }).is_err());
    }

    #[test]
    fn a_rule_turned_off_leaves_its_part_alone() {
        let out = "\u{1b}[1mbold\u{1b}[0m";
        let off = CleanupSettings { off: vec!["ansi".into()] };
        assert_eq!(clean(out, "bash", &off, &mut Saved::default()), out);
        let all_off = CleanupSettings { off: RULES.iter().map(|r| r.to_string()).collect() };
        let mut req = json!({"messages":[{"role":"tool","tool_call_id":"c1","content":out}]});
        assert_eq!(clean_request(&mut req, &all_off).total(), 0);
        assert_eq!(req["messages"][0]["content"], out);
    }

    /// Claude Code loads MCP tools on demand (#131 §3): `defer_loading` on the definitions and
    /// `tool_reference` blocks in tool search results must reach the provider exactly as sent.
    #[test]
    fn tool_search_passes_through_untouched() {
        let mut req = json!({
            "tools": [{"name":"mcp__jira__create_issue","description":"x","input_schema":{"type":"object"},"defer_loading":true}],
            "messages": [
                {"role":"assistant","content":[{"type":"server_tool_use","id":"s1","name":"tool_search_tool_bm25","input":{"query":"jira"}}]},
                {"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":[{"type":"tool_reference","tool_name":"mcp__jira__create_issue"}]}]}
            ]
        });
        let before = req.clone();
        clean_request(&mut req, &CleanupSettings::default());
        assert_eq!(req, before);
    }

    #[test]
    fn only_tool_results_in_both_request_formats() {
        let noisy = "\u{1b}[31mFAIL\u{1b}[0m";
        let mut anthropic = json!({"system": noisy, "messages": [
            {"role":"user","content": noisy},
            {"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{}},{"type":"tool_use","id":"t2","name":"Read","input":{}}]},
            {"role":"user","content":[
                {"type":"tool_result","tool_use_id":"t1","content": noisy},
                {"type":"tool_result","tool_use_id":"t2","content":[{"type":"text","text": noisy}]}
            ]}
        ]});
        let saved = clean_request(&mut anthropic, &CleanupSettings::default());
        assert_eq!(anthropic["messages"][2]["content"][0]["content"], "FAIL");
        assert_eq!(anthropic["messages"][2]["content"][1]["content"][0]["text"], noisy, "a file read is left alone");
        assert_eq!(anthropic["system"], noisy);
        assert_eq!(anthropic["messages"][0]["content"], noisy, "what a person wrote is left alone");
        assert!(saved.total() > 0);

        let mut openai = json!({"messages": [
            {"role":"assistant","content":"","tool_calls":[{"id":"c1","type":"function","function":{"name":"bash","arguments":"{}"}}]},
            {"role":"tool","tool_call_id":"c1","content": noisy}
        ]});
        clean_request(&mut openai, &CleanupSettings::default());
        assert_eq!(openai["messages"][1]["content"], "FAIL");

        let mut responses = json!({"instructions": noisy, "input": [
            {"role":"user","content": noisy},
            {"type":"function_call","call_id":"c1","name":"bash","arguments":"{}"},
            {"type":"function_call_output","call_id":"c1","output": noisy},
            {"type":"function_call","call_id":"c2","name":"read_file","arguments":"{}"},
            {"type":"function_call_output","call_id":"c2","output": noisy}
        ]});
        clean_request(&mut responses, &CleanupSettings::default());
        assert_eq!(responses["input"][2]["output"], "FAIL");
        assert_eq!(responses["input"][4]["output"], noisy, "a file read is left alone");
        assert_eq!((&responses["input"][0]["content"], &responses["instructions"]), (&json!(noisy), &json!(noisy)));
    }
}
