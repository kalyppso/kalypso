//! The look: themes with a two-colour gradient, rounded borders, the kalypso figure.

use std::sync::atomic::{AtomicUsize, Ordering};

use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Padding};

#[derive(Clone, Copy)]
pub struct Theme {
    pub name: &'static str,
    /// The gradient runs from `accent` to `accent2`.
    pub accent: Color,
    pub accent2: Color,
    pub dim: Color,
    pub faint: Color,
    pub red: Color,
    pub green: Color,
    pub yellow: Color,
    /// Behind the selected tab.
    pub raised: Color,
}

const fn theme(name: &'static str, a: (u8, u8, u8), b: (u8, u8, u8), raised: (u8, u8, u8)) -> Theme {
    Theme {
        name,
        accent: Color::Rgb(a.0, a.1, a.2),
        accent2: Color::Rgb(b.0, b.1, b.2),
        dim: Color::Rgb(115, 115, 128),
        faint: Color::Rgb(58, 58, 68),
        red: Color::Rgb(248, 113, 113),
        green: Color::Rgb(134, 239, 172),
        yellow: Color::Rgb(253, 224, 71),
        raised: Color::Rgb(raised.0, raised.1, raised.2),
    }
}

pub const THEMES: [Theme; 7] = [
    theme("kalypso", (167, 139, 250), (244, 114, 182), (42, 36, 58)),
    theme("ocean", (56, 189, 248), (45, 212, 191), (20, 42, 56)),
    theme("forest", (74, 222, 128), (190, 242, 100), (24, 46, 32)),
    theme("ember", (251, 146, 60), (248, 113, 113), (56, 34, 26)),
    theme("dusk", (129, 140, 248), (192, 132, 252), (34, 34, 60)),
    theme("rose", (251, 113, 133), (253, 186, 116), (58, 30, 38)),
    theme("mono", (230, 230, 235), (120, 120, 130), (44, 44, 50)),
];

static CURRENT: AtomicUsize = AtomicUsize::new(0);

pub fn th() -> &'static Theme {
    &THEMES[CURRENT.load(Ordering::Relaxed) % THEMES.len()]
}

/// Switch theme by name; false if there's none.
pub fn set_theme(name: &str) -> bool {
    match THEMES.iter().position(|t| t.name == name) {
        Some(i) => {
            CURRENT.store(i, Ordering::Relaxed);
            true
        }
        None => false,
    }
}

/// The colour `t` (0..1) of the way along the theme's gradient.
pub fn along(t: f64) -> Color {
    mix(th().accent, th().accent2, t)
}

pub fn mix(a: Color, b: Color, t: f64) -> Color {
    match (a, b) {
        (Color::Rgb(r1, g1, b1), Color::Rgb(r2, g2, b2)) => {
            let l = |x: u8, y: u8| (x as f64 + (y as f64 - x as f64) * t.clamp(0.0, 1.0)).round() as u8;
            Color::Rgb(l(r1, r2), l(g1, g2), l(b1, b2))
        }
        _ => a,
    }
}

/// `text` with each character a step along the gradient.
pub fn gradient(text: &str, bold: bool) -> Vec<Span<'static>> {
    let n = text.chars().count().max(2) - 1;
    text.chars()
        .enumerate()
        .map(|(i, c)| {
            let style = Style::new().fg(along(i as f64 / n as f64));
            Span::styled(c.to_string(), if bold { style.bold() } else { style })
        })
        .collect()
}

/// A gauge `width` cells wide: the filled part runs along the gradient, warning colours
/// past `warn`.
pub fn gauge(ratio: f64, width: usize, warn: f64) -> Vec<Span<'static>> {
    let filled = (ratio.clamp(0.0, 1.0) * width as f64).round() as usize;
    (0..width)
        .map(|i| {
            if i < filled {
                let t = i as f64 / width.max(2) as f64;
                let c = if ratio >= warn { mix(th().yellow, th().red, t) } else { along(t) };
                Span::styled("━", Style::new().fg(c))
            } else {
                Span::styled("━", Style::new().fg(th().faint))
            }
        })
        .collect()
}

/// A rule across `width`, fading from the accent into the faint colour.
pub fn rule(width: u16) -> Line<'static> {
    let w = width.max(2) as f64;
    Line::from(
        (0..width)
            .map(|i| Span::styled("─", Style::new().fg(mix(th().accent, th().faint, (i as f64 / w * 2.5).min(1.0)))))
            .collect::<Vec<_>>(),
    )
}

/// kalypso, the sea nymph, over waves that move with `frame`.
pub fn figure(frame: usize) -> Vec<Line<'static>> {
    const ART: [&str; 6] =
        ["   ▄▄▀▀▀▀▀▄▄   ", "  █ ▄▀▀▀▀▀▄ █  ", " ▐▌ █ ◕ ◕ █ ▐▌ ", " ▐▌ █  ‿  █ ▐▌ ", "  ▀▄▀▄▄▄▄▄▀▄▀  ", " ▄▀▀  ▐█▌  ▀▀▄ "];
    let mut out: Vec<Line> = ART.iter().enumerate().map(|(i, l)| Line::from(gradient_offset(l, i as f64 / 8.0))).collect();
    let waves: String = (0..15).map(|i| if (i + frame / 3) % 4 < 2 { '∿' } else { '~' }).collect();
    out.push(Line::from(gradient_offset(&waves, 0.6)));
    out
}

fn gradient_offset(text: &str, start: f64) -> Vec<Span<'static>> {
    let n = text.chars().count().max(2) as f64;
    text.chars()
        .enumerate()
        .map(|(i, c)| Span::styled(c.to_string(), Style::new().fg(along(start + (1.0 - start) * i as f64 / n)).bold()))
        .collect()
}

pub fn dim(s: impl Into<String>) -> Span<'static> {
    Span::styled(s.into(), Style::new().fg(th().dim))
}

pub fn accent(s: impl Into<String>) -> Span<'static> {
    Span::styled(s.into(), Style::new().fg(th().accent).bold())
}

/// A rounded panel; `focused` gets the accent border.
pub fn panel(title: &str, focused: bool) -> Block<'static> {
    let color = if focused { th().accent } else { th().faint };
    let mut b = Block::bordered().border_type(BorderType::Rounded).border_style(Style::new().fg(color)).padding(Padding::horizontal(1));
    if !title.is_empty() {
        b = b.title(Span::styled(format!(" {title} "), Style::new().fg(if focused { th().accent } else { th().dim }).bold()));
    }
    b
}

/// A status as a coloured dot and its word.
pub fn status(st: &str) -> Vec<Span<'static>> {
    let t = th();
    let (dot, color) = match st {
        "running" | "starting" | "restarting" => ("●", t.accent),
        "done" | "succeeded" | "connected" | "approved" => ("●", t.green),
        "failed" | "error" | "crashed" => ("●", t.red),
        "paused" | "review" | "waiting" => ("◐", t.yellow),
        "queued" | "creating" => ("◌", t.dim),
        _ => ("○", t.dim),
    };
    vec![Span::styled(format!("{dot} "), Style::new().fg(color)), Span::styled(st.to_string(), Style::new().fg(color))]
}

/// A small pill: `text` on a coloured background.
pub fn pill(text: &str, bg: Color) -> Span<'static> {
    Span::styled(format!(" {text} "), Style::new().fg(Color::Black).bg(bg).bold())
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
