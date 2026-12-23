//! The status block at the bottom: a small Kalypso on the left, and three rows beside her:
//! kalypso's model, the namespace, the engine and the crew; the month's budget and today's
//! spend and tokens; what waits for you, the mode and the effort.

use std::time::{Duration, Instant};

use kalypso_lib::gateway::UsageTotals;
use kalypso_lib::ipc::{self, AppState, Core};
use ratatui::layout::Rect;
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::theme::*;

#[derive(Default)]
pub struct Stats {
    model: String,
    effort: String,
    today: Option<UsageTotals>,
    month_spent: i64,
    limit: i64,
    alert_at: f64,
    loaded: Option<Instant>,
    pub stale: bool,
}

/// What the block shows besides the numbers.
pub struct Here<'a> {
    pub mode: &'a str,
    pub ns: &'a str,
    pub engine: &'a str,
    pub running: usize,
    pub waiting: usize,
    pub up: Duration,
    pub frame: usize,
}

/// Kalypso in pixels, two to a cell: c crown, h hair, f face, e eyes.
const SPRITE: [&str; 6] = [".c.c.c..", "hhhhhhh.", "hffffffh", "hefffefh", "hhffffhh", ".h.ff.h."];

/// The sprite as three rows of half blocks; she blinks now and then.
pub fn sprite(frame: usize) -> Vec<Line<'static>> {
    let t = th();
    let blink = frame % 70 < 2;
    let color = |c: u8, x: usize| match c {
        b'c' => Some(t.yellow),
        b'h' => Some(mix(t.accent2, t.accent, x as f64 / 7.0)),
        b'f' => Some(mix(Color::White, t.accent, 0.12)),
        b'e' if blink => Some(mix(Color::White, t.accent, 0.12)),
        b'e' => Some(t.bg),
        _ => None,
    };
    (0..3)
        .map(|row| {
            let (top, bottom) = (SPRITE[row * 2].as_bytes(), SPRITE[row * 2 + 1].as_bytes());
            Line::from(
                (0..top.len())
                    .map(|x| match (color(top[x], x), color(bottom[x], x)) {
                        (Some(a), Some(b)) => Span::styled("▀", Style::new().fg(a).bg(b)),
                        (Some(a), None) => Span::styled("▀", Style::new().fg(a)),
                        (None, Some(b)) => Span::styled("▄", Style::new().fg(b)),
                        (None, None) => Span::from(" "),
                    })
                    .collect::<Vec<_>>(),
            )
        })
        .collect()
}

impl Stats {
    /// Reload when stale, at most every two seconds (usage events come in bursts).
    pub fn refresh(&mut self, st: &AppState, ns: &str) {
        if !self.stale && self.loaded.is_some() || self.loaded.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
            return;
        }
        self.stale = false;
        self.loaded = Some(Instant::now());
        if let Ok(Some(m)) = kalypso_lib::agent::master::get(&st.db, ns) {
            self.model = m.model;
            self.effort = if m.effort_now.is_empty() { m.effort } else { m.effort_now };
        }
        self.today = ipc::usage_summary(Core(st), Some(ns.into()), Some(1)).ok().map(|u| u.totals);
        if let Ok(o) = ipc::budget_overview(Core(st), ns.into()) {
            (self.month_spent, self.limit, self.alert_at) = (o.month_spent, o.budget.monthly_limit, o.budget.alert_at);
        }
    }

    pub fn draw(&self, f: &mut ratatui::Frame, area: Rect, h: &Here) {
        let t = th();
        let sep = || Span::styled("  │  ", Style::new().fg(t.faint));
        let sprite_area = Rect { x: area.x + 2, width: 8.min(area.width), ..area };
        f.render_widget(Paragraph::new(sprite(h.frame)), sprite_area);
        let area = Rect { x: area.x + 12, width: area.width.saturating_sub(12), ..area };

        // One: who answers, where, on what, and the crew.
        let model = if self.model.is_empty() { "kalypso".to_string() } else { self.model.clone() };
        let mut one = vec![Span::styled(format!(" ✻ {model} "), Style::new().fg(Color::Black).bg(t.accent).bold()), Span::from(" ")];
        one.push(Span::styled(format!(" ◆ {} ", h.ns), Style::new().fg(t.accent2).bg(t.raised).bold()));
        one.push(Span::styled(format!(" ⎔ {} ", h.engine), Style::new().fg(t.dim).bg(t.raised)));
        if h.running > 0 {
            one.push(Span::styled(format!("  ● {} running", h.running), Style::new().fg(t.accent)));
        }

        // Two: the month against the budget, today's money and tokens, how long it's been up.
        let mut two = Vec::new();
        if self.limit > 0 {
            let ratio = self.month_spent as f64 / self.limit as f64;
            two.extend(gauge(ratio, 16, self.alert_at));
            let color = if ratio >= self.alert_at { t.yellow } else { t.accent };
            two.push(Span::styled(format!(" {:.0}% ", ratio * 100.0), Style::new().fg(color).bold()));
            two.push(dim(format!("{}/{}", money(self.month_spent), money(self.limit))));
        } else {
            two.push(dim(format!("{} this month · no limit", money(self.month_spent))));
        }
        two.push(sep());
        let u = self.today.clone().unwrap_or_default();
        two.push(Span::styled(money(u.cost_micros), Style::new().fg(t.green).bold()));
        two.push(dim(" today"));
        let read = u.input_tokens + u.cache_read + u.cache_write;
        two.push(Span::from(format!("  ↑{} ↓{}", tokens(read), tokens(u.output_tokens))));
        if read > 0 {
            two.push(dim(format!("  cache {:.0}%", u.cache_read as f64 * 100.0 / read as f64)));
        }
        two.push(sep());
        let m = h.up.as_secs() / 60;
        two.push(dim(format!("◷ {}h{:02}m", m / 60, m % 60)));

        // Three: what waits for you, the mode, the effort.
        let mut three = if h.waiting > 0 {
            vec![Span::styled(format!("◆ needs you · {} waiting", h.waiting), Style::new().fg(t.yellow).bold()), dim("  ctrl-y / ctrl-n")]
        } else {
            vec![Span::styled("✓ nothing waiting", Style::new().fg(t.green))]
        };
        three.push(sep());
        let mode_color = match h.mode {
            "INSERT" => t.green,
            "COMMAND" | "TERMINAL" => t.yellow,
            _ => t.accent,
        };
        three.push(Span::styled(h.mode.to_lowercase(), Style::new().fg(mode_color).bold()));
        if !self.effort.is_empty() {
            three.push(sep());
            three.push(Span::styled(format!("◆ {}", self.effort), Style::new().fg(t.accent2)));
        }

        f.render_widget(Paragraph::new(vec![Line::from(one), Line::from(two), Line::from(three)]), area);
    }
}
