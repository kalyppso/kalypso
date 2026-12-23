//! Chat with kalypso: the transcript, the reply as it's written, and the message box.

use kalypso_lib::events;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Padding, Paragraph, Wrap};
use serde_json::Value;

use crate::theme::*;

/// The desktop chat's starters.
pub const STARTERS: [&str; 4] = [
    "Find out why the tests fail on main and fix them",
    "Review my open pull requests and summarize what needs attention",
    "Research how other tools handle prompt caching and write up the options",
    "Set up an agent that watches the deploy and tells me when it breaks",
];

#[derive(Default)]
pub struct Chat {
    pub master: Option<String>,
    /// (kind, text): stored transcript events, as the desktop chat gets them.
    pub lines: Vec<(String, String)>,
    /// The reply being written, and the stored event it follows.
    pub partial: String,
    pub after: i64,
    /// Sent, not stored yet: shown until its `input` event arrives.
    pub pending: Option<String>,
    pub status: String,
    /// Sent, and no reply yet.
    pub busy: bool,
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
                    }
                }
                let e = &p["event"];
                if e.is_object() {
                    match s(e, "kind") {
                        "text" | "result" | "error" => {
                            self.partial.clear();
                            self.busy = false;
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

    fn transcript(&self, frame: usize) -> Vec<Line<'_>> {
        let mut out = Vec::new();
        for (kind, text) in &self.lines {
            match kind.as_str() {
                "input" => message(&mut out, "you", Color::White, text),
                "text" | "result" => message(&mut out, "kalypso", ACCENT, text),
                "error" => message(&mut out, "error", RED, text),
                // Tool calls and the like: one quiet line each.
                _ => out.push(Line::from(vec![
                    Span::styled("   › ", Style::new().fg(FAINT)),
                    Span::styled(format!("{kind}  "), Style::new().fg(DIM).italic()),
                    dim(short(text, 200)),
                ])),
            }
        }
        if let Some(p) = &self.pending {
            message(&mut out, "you", Color::White, p);
        }
        if !self.partial.is_empty() {
            message(&mut out, "kalypso", ACCENT, &self.partial);
        } else if self.busy {
            let what = match self.status.as_str() {
                "" | "created" | "stopped" | "starting" => "Starting kalypso",
                _ => "Thinking",
            };
            out.push(Line::from(vec![Span::styled(format!("   {} ", SPIN[frame % SPIN.len()]), Style::new().fg(ACCENT)), dim(what)]));
        }
        out
    }

    pub fn draw(&self, f: &mut ratatui::Frame, area: Rect, frame: usize, approvals_open: bool) {
        let [chat, input] = Layout::vertical([Constraint::Min(3), Constraint::Length(3)]).areas(area);
        if self.lines.is_empty() && self.pending.is_none() && !self.busy {
            welcome(f, chat);
        } else {
            let text = Paragraph::new(self.transcript(frame))
                .wrap(Wrap { trim: false })
                .block(ratatui::widgets::Block::new().padding(Padding::horizontal(1)));
            let total = text.line_count(chat.width.saturating_sub(2)) as u16;
            let bottom = total.saturating_sub(chat.height);
            f.render_widget(text.scroll((bottom.saturating_sub(self.back), 0)), chat);
        }
        let prompt = if self.input.is_empty() {
            Line::from(vec![Span::styled("› ", Style::new().fg(ACCENT)), dim("Ask kalypso…")])
        } else {
            Line::from(vec![Span::styled("› ", Style::new().fg(ACCENT)), Span::from(self.input.as_str())])
        };
        f.render_widget(Paragraph::new(prompt).block(panel("", !approvals_open)), input);
        if !approvals_open {
            f.set_cursor_position((input.x + 4 + self.input.chars().count() as u16, input.y + 1));
        }
    }
}

fn welcome(f: &mut ratatui::Frame, area: Rect) {
    let mut lines = vec![
        Line::from(accent("kalypso")),
        Line::from(dim("Ask for something. It plans, starts agents and reports back.")),
        Line::default(),
    ];
    for (i, s) in STARTERS.iter().enumerate() {
        lines.push(Line::from(vec![
            Span::styled(format!(" {} ", i + 1), Style::new().fg(Color::Black).bg(ACCENT).bold()),
            Span::from(format!("  {s}")),
        ]));
        lines.push(Line::default());
    }
    lines.push(Line::from(dim("Press a number to use one, or type your own.")));
    let h = lines.len() as u16;
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), centered(area, 78, h));
}

/// One message: a coloured name, then its text with a little Markdown (headings, bullets, code).
pub fn message<'a>(out: &mut Vec<Line<'a>>, who: &'a str, color: Color, text: &'a str) {
    out.push(Line::from(Span::styled(format!(" {who}"), Style::new().fg(color).bold())));
    let bar = Span::styled(" ▎ ", Style::new().fg(color));
    let mut code = false;
    for l in text.lines() {
        if l.trim_start().starts_with("```") {
            code = !code;
            continue;
        }
        let body = if code {
            Span::styled(format!("  {l}"), Style::new().fg(Color::Gray))
        } else if let Some(h) = l.strip_prefix("# ").or_else(|| l.strip_prefix("## ")).or_else(|| l.strip_prefix("### ")) {
            Span::styled(h, Style::new().add_modifier(Modifier::BOLD))
        } else if let Some(b) = l.strip_prefix("- ").or_else(|| l.strip_prefix("* ")) {
            Span::from(format!("• {b}"))
        } else {
            Span::from(l)
        };
        out.push(Line::from(vec![bar.clone(), body]));
    }
    out.push(Line::default());
}
