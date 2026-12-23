//! The look: one accent, dim for what matters less, rounded borders, nothing glowing.

use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Padding};

pub const ACCENT: Color = Color::Rgb(167, 139, 250);
pub const DIM: Color = Color::Rgb(110, 110, 120);
pub const FAINT: Color = Color::Rgb(60, 60, 68);
pub const RED: Color = Color::Rgb(248, 113, 113);
pub const GREEN: Color = Color::Rgb(134, 239, 172);
pub const YELLOW: Color = Color::Rgb(253, 224, 71);
pub const SPIN: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub fn dim(s: impl Into<String>) -> Span<'static> {
    Span::styled(s.into(), Style::new().fg(DIM))
}

pub fn accent(s: impl Into<String>) -> Span<'static> {
    Span::styled(s.into(), Style::new().fg(ACCENT).bold())
}

/// A rounded panel; `focused` gets the accent border.
pub fn panel(title: &str, focused: bool) -> Block<'static> {
    let color = if focused { ACCENT } else { FAINT };
    let mut b = Block::bordered().border_type(BorderType::Rounded).border_style(Style::new().fg(color)).padding(Padding::horizontal(1));
    if !title.is_empty() {
        b = b.title(Span::styled(format!(" {title} "), Style::new().fg(if focused { ACCENT } else { DIM }).bold()));
    }
    b
}

/// A status as a coloured dot and its word.
pub fn status(st: &str) -> Vec<Span<'static>> {
    let (dot, color) = match st {
        "running" | "starting" | "restarting" => ("●", ACCENT),
        "done" | "succeeded" | "connected" => ("●", GREEN),
        "failed" | "error" | "crashed" => ("●", RED),
        "paused" | "review" | "waiting" => ("◐", YELLOW),
        "queued" | "creating" => ("◌", DIM),
        _ => ("○", DIM),
    };
    vec![Span::styled(format!("{dot} "), Style::new().fg(color)), Span::styled(st.to_string(), Style::new().fg(color))]
}

pub fn money(micros: i64) -> String {
    let usd = micros as f64 / 1e6;
    if usd > 0.0 && usd < 0.01 {
        "<$0.01".into()
    } else {
        format!("${usd:.2}")
    }
}

pub fn tokens(n: i64) -> String {
    match n {
        n if n >= 1_000_000 => format!("{:.1}M", n as f64 / 1e6),
        n if n >= 1_000 => format!("{:.1}k", n as f64 / 1e3),
        n => n.to_string(),
    }
}

/// A box of `w` by `h` in the middle of `area`, for overlays.
pub fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let [_, v, _] = Layout::vertical([Constraint::Fill(1), Constraint::Length(h.min(area.height)), Constraint::Fill(1)]).areas(area);
    let [_, c, _] = Layout::horizontal([Constraint::Fill(1), Constraint::Length(w.min(area.width)), Constraint::Fill(1)]).areas(v);
    c
}

/// Key hints: `key` bold, what it does dim.
pub fn keys(list: &[(&str, &str)]) -> Line<'static> {
    let mut spans = vec![Span::from(" ")];
    for (k, what) in list {
        spans.push(Span::from(k.to_string()).bold());
        spans.push(dim(format!(" {what}   ")));
    }
    Line::from(spans)
}

/// First line, cut to `n` characters.
pub fn short(s: &str, n: usize) -> String {
    let line = s.lines().next().unwrap_or("");
    if line.chars().count() > n {
        format!("{}…", line.chars().take(n.saturating_sub(1)).collect::<String>())
    } else {
        line.to_string()
    }
}
