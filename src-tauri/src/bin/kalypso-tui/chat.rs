//! Chat with kalypso: the transcript, the reply as it's written, and the message box.

use kalypso_lib::events;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Padding, Paragraph, Wrap};
use serde_json::Value;

use crate::theme::*;

/// The desktop chat's starters.
const STARS: [&str; 6] = ["·", "✢", "✳", "✶", "✻", "✽"];

/// What kalypso is doing, as the sea would say it.
const WORDS: &[&str] = &[
    "Charting",
    "Diving",
    "Sounding the depths",
    "Reading the tide",
    "Weaving",
    "Mending nets",
    "Trimming the sails",
    "Combing the shore",
    "Following the current",
    "Casting lines",
    "Pearl hunting",
    "Drifting",
    "Steering",
    "Spinning",
    "Navigating",
    "Shell sorting",
];

pub const TIPS: &[&str] = &[
    ":theme opens a picker, and the colours change as you move",
    "ctrl-t opens a terminal in this window; type commands straight in",
    "agents can prove work with kx-proof; see it on the Proofs page (8)",
    "ctrl-y and ctrl-n answer the oldest approval from any page",
    "Connect any provider with a key on the Models page (9)",
    ":model switches kalypso's model",
    ":export saves this conversation as Markdown",
    "A file in the plugins folder becomes a : command",
    "Click a page in the sidebar, or press its number",
    "Give a task a check command, and it only counts as done when that passes",
    ":run starts a playbook: phases with gates, from spec to pull request",
    "/usage and other slash commands go to kalypso as they are",
];

/// For the welcome screen: one, picked when the app starts.
pub const QUOTES: &[(&str, &str)] = &[
    ("The sea, once it casts its spell, holds one in its net of wonder forever.", "Jacques Cousteau"),
    ("The sea is everything. It covers seven tenths of the terrestrial globe.", "Jules Verne"),
    ("A smooth sea never made a skilled sailor.", "proverb"),
    ("We cannot direct the wind, but we can adjust the sails.", "proverb"),
    ("Simplicity is prerequisite for reliability.", "Edsger Dijkstra"),
    ("Make it work, make it right, make it fast.", "Kent Beck"),
    ("Debugging is twice as hard as writing the code in the first place.", "Brian Kernighan"),
    ("Trust, but verify.", "proverb"),
];

pub const STARTERS: [&str; 4] = [
    "Find out why the tests fail on main and fix them",
    "Review my open pull requests and summarize what needs attention",
    "Research how other tools handle prompt caching and write up the options",
    "Set up an agent that watches the deploy and tells me when it breaks",
];

#[derive(Default)]
pub struct Chat {
    /// The agent chat talks to: kalypso, or one picked with :talk or c on Crew.
    pub master: Option<String>,
    /// That agent's name when it isn't kalypso.
    pub with: Option<String>,
    /// (kind, text): stored transcript events, as the desktop chat gets them.
    pub lines: Vec<(String, String)>,
    /// The reply being written, and the stored event it follows.
    pub partial: String,
    pub after: i64,
    /// Sent, not stored yet: shown until its `input` event arrives.
    pub pending: Option<String>,
    /// Written while the agent works: sent together, as one message, when its turn ends.
    pub queued: Vec<String>,
    /// Pictures pasted from the clipboard: `[image N]` in a message is `images[N-1]`.
    pub images: Vec<std::path::PathBuf>,
    /// Set when a turn ends, so the queue goes out.
    pub turn_done: bool,
    pub status: String,
    /// Sent, and no reply yet.
    pub busy: bool,
    /// When the message now being answered was sent.
    pub since: Option<std::time::Instant>,
    pub input: String,
    /// Lines scrolled up from the bottom.
    pub back: u16,
}

pub fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}

impl Chat {
    /// Follow kalypso's events (`frame` is `{ event, payload }`, already this namespace's).
    pub fn apply(&mut self, frame: &Value) {
        let p = &frame["payload"];
        if self.master.as_deref() != Some(s(p, "agent_id")) {
            return;
        }
        match s(frame, "event") {
            events::AGENT_UPDATE => {
                if let Some(st) = p["status"].as_str() {
                    self.status = st.to_string();
                    if matches!(st, "failed" | "stopped" | "paused") {
                        self.busy = false;
                        self.turn_done = true;
                    }
                }
                let e = &p["event"];
                if e.is_object() {
                    match s(e, "kind") {
                        "text" | "result" | "error" => {
                            self.partial.clear();
                            self.busy = false;
                            self.turn_done |= s(e, "kind") != "text";
                        }
                        "input" if self.pending.as_deref() == Some(s(e, "text")) => self.pending = None,
                        _ => {}
                    }
                    self.after = e["id"].as_i64().unwrap_or(self.after);
                    self.lines.push((s(e, "kind").into(), s(e, "text").into()));
                }
            }
            events::AGENT_DELTA if p["after"].as_i64() == Some(self.after) => {
                self.partial.push_str(s(p, "text")); // Others arrived after their full text.
            }
            _ => {}
        }
    }

    /// While kalypso works: a turning ✻, a word with a glint running through it, how long and
    /// how much it has written; and under it, a tip that changes now and then.
    fn working(&self, frame: usize) -> Vec<Line<'static>> {
        let t = th();
        let secs = self.since.map(|s| s.elapsed().as_secs()).unwrap_or(0);
        let starting = matches!(self.status.as_str(), "" | "created" | "stopped" | "starting");
        let word = if starting { "Waking kalypso" } else { WORDS[(secs / 6) as usize % WORDS.len()] };
        let word = format!("{word}…");
        let n = word.chars().count();
        let glint = if crate::settings::on(&crate::settings::STILL) { usize::MAX / 2 } else { (frame / 2) % (n + 8) };
        let mut line = vec![Span::styled(format!(" {} ", STARS[frame / 2 % STARS.len()]), Style::new().fg(t.accent).bold())];
        for (i, c) in word.chars().enumerate() {
            let near = (i as f64 - glint as f64).abs();
            let color = if near < 2.5 { mix(Color::White, t.accent, near / 2.5) } else { along(i as f64 / n as f64) };
            line.push(Span::styled(c.to_string(), Style::new().fg(color).bold()));
        }
        let time = if secs >= 60 { format!("{}m {}s", secs / 60, secs % 60) } else { format!("{secs}s") };
        let tokens = self.partial.chars().count() / 4;
        let mut meta = format!(" ({time}");
        if tokens > 0 {
            meta.push_str(&format!(" · ↓ {} tokens", crate::theme::tokens(tokens as i64)));
        }
        meta.push(')');
        line.push(dim(meta));
        let tip = TIPS[(secs / 12) as usize % TIPS.len()];
        vec![
            Line::from(line),
            Line::from(vec![Span::styled("   ⎿ ", Style::new().fg(t.faint)), dim(format!("Tip: {tip}"))]),
            Line::default(),
        ]
    }

    fn transcript(&self, frame: usize) -> Vec<Line<'_>> {
        let mut out = Vec::new();
        for (kind, text) in &self.lines {
            match kind.as_str() {
                // "Done · 2 turns · about $0.01": a quiet line, not a message.
                "result" | "error" if text.starts_with("Done ·") => {
                    let (mark, color) = if kind == "error" { ("✗", th().red) } else { ("✓", th().green) };
                    out.push(Line::from(vec![Span::styled(format!("   {mark} "), Style::new().fg(color)), dim(text.clone())]));
                    out.push(Line::default());
                }
                "input" => message(&mut out, "you", th().accent2, text),
                "text" | "result" => message(&mut out, self.with.as_deref().unwrap_or("kalypso"), th().accent, text),
                "error" => message(&mut out, "error", th().red, text),
                // The runner's notes: a stuck agent, a retry, a summary. Start-up lines stay quiet.
                "status" => {
                    let quiet = matches!(text.trim(), "started" | "resumed") || text.contains(" tools");
                    let color = if quiet { th().faint } else { th().yellow };
                    out.push(Line::from(vec![
                        Span::styled("   ── ", Style::new().fg(th().faint)),
                        Span::styled(text.clone(), Style::new().fg(color)),
                    ]));
                }
                // Tool calls and the like: one quiet line each, and under a file write or edit
                // the code it puts in place, coloured, with a diff for an edit.
                _ => {
                    let (head, body) = text.split_once("\n```").map_or((text.as_str(), None), |(h, b)| (h, Some(b)));
                    out.push(Line::from(vec![
                        Span::styled("   › ", Style::new().fg(th().faint)),
                        Span::styled(format!("{kind}  "), Style::new().fg(th().dim).italic()),
                        dim(short(head, 200)),
                    ]));
                    if let Some(body) = body {
                        let mut lines = body.lines();
                        let mut code = crate::code::Block::start(lines.next().unwrap_or(""));
                        for l in lines.take_while(|l| !l.starts_with("```")) {
                            let line = code.line(l);
                            let style = line.style;
                            out.push(Line::from([vec![Span::from("     ")], line.spans].concat()).style(style));
                        }
                        out.push(Line::default());
                    }
                }
            }
        }
        if let Some(p) = &self.pending {
            message(&mut out, "you", th().accent2, p);
        }
        if !self.partial.is_empty() {
            message(&mut out, self.with.as_deref().unwrap_or("kalypso"), th().accent, &self.partial);
        }
        if self.busy {
            out.extend(self.working(frame));
        }
        for q in &self.queued {
            out.push(Line::from(vec![Span::styled("   ⧗ queued  ", Style::new().fg(th().faint).italic()), dim(short(q, 200))]));
        }
        out
    }

    pub fn draw(&self, f: &mut ratatui::Frame, area: Rect, frame: usize, insert: bool) {
        let [chat, input] = Layout::vertical([Constraint::Min(3), Constraint::Length(3)]).areas(area);
        if self.lines.is_empty() && self.pending.is_none() && !self.busy && self.with.is_none() {
            welcome(f, chat, frame);
        } else {
            let text = Paragraph::new(self.transcript(frame))
                .wrap(Wrap { trim: false })
                .block(ratatui::widgets::Block::new().padding(Padding::horizontal(1)));
            let total = text.line_count(chat.width.saturating_sub(2)) as u16;
            let bottom = total.saturating_sub(chat.height);
            f.render_widget(text.scroll((bottom.saturating_sub(self.back.min(bottom)), 0)), chat);
        }
        let mut prompt = vec![Span::styled("› ", Style::new().fg(th().accent))];
        if self.input.is_empty() {
            prompt.push(dim(match (&self.with, insert) {
                (Some(w), true) => format!("Ask {w}…  (:kalypso goes back)"),
                (Some(w), false) => format!("Press i to write to {w}, :talk to pick another"),
                (None, true) => "Ask kalypso…".into(),
                (None, false) => "Press i to write to kalypso, :talk to talk to another agent".into(),
            }));
        } else {
            prompt.push(Span::from(self.input.as_str()));
        }
        f.render_widget(Paragraph::new(Line::from(prompt)).block(panel("", insert)), input);
        if insert {
            f.set_cursor_position((input.x + 4 + self.input.chars().count() as u16, input.y + 1));
        }
    }
}

fn welcome(f: &mut ratatui::Frame, area: Rect, frame: usize) {
    // The figure only when she fits with the rest.
    let mut lines = if area.height >= 30 { crate::status::sprite(frame) } else { Vec::new() };
    let top = lines.len() + 3;
    lines.push(Line::default());
    lines.push(Line::from(gradient("kalypso", true)));
    lines.push(Line::from(dim("Ask for something. It plans, starts agents and reports back.")));
    lines.push(Line::default());
    for (i, s) in STARTERS.iter().enumerate() {
        lines.push(Line::from(vec![
            Span::styled(format!(" {} ", i + 1), Style::new().fg(Color::Black).bg(along(i as f64 / 3.0)).bold()),
            Span::from(format!("  {s}")),
        ]));
    }
    lines.push(Line::default());
    lines.push(Line::from(dim("Press a number to use one, type your own, or : for commands.")));
    lines.push(Line::default());
    if crate::settings::on(&crate::settings::QUOTES) {
        let (quote, who) = QUOTES[std::process::id() as usize % QUOTES.len()];
        lines.push(Line::from(Span::styled(format!("“{quote}”"), Style::new().fg(th().dim).italic())));
        lines.push(Line::from(Span::styled(format!("— {who}"), Style::new().fg(th().faint))));
    } else {
        lines.push(Line::default());
        lines.push(Line::default());
    }
    let h = lines.len() as u16;
    // The figure and title centred; the starters line up on the left.
    let n = lines.len();
    let lines: Vec<Line> = lines.into_iter().enumerate().map(|(i, l)| if i < top || i >= n - 4 { l.centered() } else { l }).collect();
    f.render_widget(Paragraph::new(lines), centered(area, 80, h));
}

/// One message: a coloured name, then its text with a little Markdown (headings, bullets, code).
pub fn message<'a>(out: &mut Vec<Line<'a>>, who: &'a str, color: Color, text: &'a str) {
    let you = who == "you";
    let head = match who {
        "you" => Line::from(Span::styled(" › you", Style::new().fg(color).bold())),
        "kalypso" => Line::from([vec![Span::styled(" ✻ ", Style::new().fg(color))], gradient("kalypso", true)].concat()),
        "error" => Line::from(Span::styled(format!(" ✗ {who}"), Style::new().fg(color).bold())),
        _ => Line::from(vec![Span::styled(" ✻ ", Style::new().fg(color)), Span::styled(who, Style::new().fg(color).bold())]),
    };
    out.push(head);
    let bar = Span::styled(" ▎ ", Style::new().fg(color));
    // Your messages sit on a raised band, as in a chat; kalypso's on the page.
    let band = if you { Style::new().bg(th().raised) } else { Style::new() };
    let mut code: Option<crate::code::Block> = None;
    let mut table: Vec<&str> = Vec::new();
    let lines: Vec<&str> = text.lines().collect();
    for (i, l) in lines.iter().copied().enumerate() {
        // A Markdown table, gathered and drawn when it ends: a terminal is too narrow for its
        // columns, so each row becomes a small block of "column: value" lines.
        if code.is_none() && l.trim_start().starts_with('|') {
            table.push(l);
            if lines.get(i + 1).is_some_and(|n| n.trim_start().starts_with('|')) {
                continue;
            }
            for line in table_rows(&std::mem::take(&mut table)) {
                out.push(Line::from([vec![bar.clone()], line].concat()).style(band));
            }
            continue;
        }
        if l.trim_start().starts_with("```") {
            code = if code.is_some() { None } else { Some(crate::code::Block::start(l)) };
            continue;
        }
        if let Some(b) = code.as_mut() {
            let line = b.line(l);
            let style = line.style;
            let mut spans = vec![bar.clone()];
            spans.extend(line.spans);
            out.push(Line::from(spans).style(style));
            continue;
        }
        let indent = &l[..l.len() - l.trim_start().len()];
        let t = l.trim_start();
        let mut spans = vec![bar.clone(), Span::from(indent.to_string())];
        if let Some(h) = t.strip_prefix("# ").or_else(|| t.strip_prefix("## ")).or_else(|| t.strip_prefix("### ")) {
            spans.extend(inline(h).into_iter().map(|s| s.bold()));
        } else if let Some(b) = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")) {
            spans.push(Span::styled("• ", Style::new().fg(th().dim)));
            spans.extend(inline(b));
        } else {
            spans.extend(inline(t));
        }
        out.push(Line::from(spans).style(band));
    }
    out.push(Line::default());
}

/// Markdown inside a line: **bold**, *italic* or _italic_, and `code`. Marks that don't close
/// stay as they are.
pub fn inline(l: &str) -> Vec<Span<'static>> {
    let mut out = Vec::new();
    let mut rest = l;
    let mut plain = String::new();
    while let Some(c) = rest.chars().next() {
        let mark = if rest.starts_with("**") {
            "**"
        } else if matches!(c, '`' | '*' | '_') {
            &rest[..1]
        } else {
            ""
        };
        // `_` only at a word's edge, so snake_case names stay whole.
        let edge = mark != "_" || plain.is_empty() || plain.ends_with(|ch: char| !ch.is_alphanumeric());
        if let Some(end) = (!mark.is_empty() && edge).then(|| rest[mark.len()..].find(mark)).flatten().filter(|&e| e > 0) {
            let inner = &rest[mark.len()..mark.len() + end];
            if !plain.is_empty() {
                out.push(Span::from(std::mem::take(&mut plain)));
            }
            out.push(match mark {
                "**" => Span::styled(inner.to_string(), Style::new().bold()),
                "`" => Span::styled(inner.to_string(), Style::new().fg(th().accent2).bg(th().raised)),
                _ => Span::styled(inner.to_string(), Style::new().italic()),
            });
            rest = &rest[mark.len() * 2 + end..];
            continue;
        }
        plain.push(c);
        rest = &rest[c.len_utf8()..];
    }
    if !plain.is_empty() {
        out.push(Span::from(plain));
    }
    out
}

#[cfg(test)]
mod inline_tests {
    #[test]
    fn bold_italic_and_code() {
        let text = |l| super::inline(l).iter().map(|s| s.content.to_string()).collect::<Vec<_>>();
        assert_eq!(text("1. **Testing** window *now* in `scope.md`"), ["1. ", "Testing", " window ", "now", " in ", "scope.md"]);
        assert_eq!(text("snake_case_name and 2 * 3"), ["snake_case_name and 2 * 3"]);
        assert_eq!(text("an **open mark"), ["an **open mark"]);
    }
}

/// A Markdown table's rows as blocks: the first cell in bold, then the other cells under it as
/// "column: value", with a blank line between rows. `<br>` breaks become " · ".
fn table_rows(rows: &[&str]) -> Vec<Vec<Span<'static>>> {
    let cells = |l: &str| -> Vec<String> {
        let t = l.trim().trim_start_matches('|').trim_end_matches('|');
        t.split('|').map(|c| c.replace("<br/>", "<br>").split("<br>").map(str::trim).collect::<Vec<_>>().join(" · ")).collect()
    };
    let rule = |c: &[String]| c.iter().all(|c| !c.is_empty() && c.chars().all(|ch| matches!(ch, '-' | ':' | ' ')));
    let mut rows = rows.iter().map(|l| cells(l)).filter(|c| !rule(c));
    let head = rows.next().unwrap_or_default();
    let mut out = Vec::new();
    for row in rows {
        // The title: the first cell, after a row number if the table has one ("1. Time window").
        let numbered = row.first().is_some_and(|c| !c.is_empty() && c.chars().all(|ch| ch.is_ascii_digit() || ch == '.'));
        let skip = if numbered { 2 } else { 1 };
        let title = match numbered {
            true => format!("{}. {}", row[0].trim_end_matches('.'), row.get(1).map_or("", |c| c.as_str())),
            false => row.first().cloned().unwrap_or_default(),
        };
        out.push(inline(&title).into_iter().map(|s| s.bold()).collect());
        for (h, v) in head.iter().zip(&row).skip(skip) {
            if v.is_empty() {
                continue;
            }
            let mut line = vec![Span::styled(format!("  {h}: "), Style::new().fg(th().dim))];
            line.extend(inline(v));
            out.push(line);
        }
        out.push(Vec::new());
    }
    out
}

#[cfg(test)]
mod table_tests {
    #[test]
    fn a_table_becomes_blocks() {
        let rows = ["| # | Question | Options |", "|---|---|---|", "| 1 | Time window | Default <br> Custom |"];
        let text: Vec<String> = super::table_rows(&rows).iter().map(|l| l.iter().map(|s| s.content.to_string()).collect()).collect();
        assert_eq!(text, ["1. Time window", "  Options: Default · Custom", ""]);
    }
}
