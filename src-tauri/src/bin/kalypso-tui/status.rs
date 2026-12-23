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

    /// The foot of the sidebar: Kalypso and who answers, then the money, then what waits.
    pub fn draw(&self, f: &mut ratatui::Frame, area: Rect, h: &Here) {
        let t = th();
        let model = if self.model.is_empty() { "kalypso".to_string() } else { self.model.clone() };
        let [face, rest] =
            ratatui::layout::Layout::vertical([ratatui::layout::Constraint::Length(4), ratatui::layout::Constraint::Min(0)]).areas(area);
        // Kalypso, and beside her the model, the namespace and the engine.
        let [me, who] =
            ratatui::layout::Layout::horizontal([ratatui::layout::Constraint::Length(11), ratatui::layout::Constraint::Min(0)]).areas(face);
        f.render_widget(Paragraph::new(sprite(h.frame)), Rect { x: me.x + 2, y: me.y + 1, width: 8, height: 3 });
        let w = who.width as usize;
        let who_lines = vec![
            Line::default(),
            Line::from(Span::styled(short(&model, w), Style::new().fg(t.accent).bold())),
            Line::from(Span::styled(short(&format!("◆ {}", h.ns), w), Style::new().fg(t.accent2))),
            Line::from(dim(short(
                &format!("{}{}", h.engine, if self.effort.is_empty() { String::new() } else { format!(" · {}", self.effort) }),
                w,
            ))),
        ];
        f.render_widget(Paragraph::new(who_lines), who);

        let u = self.today.clone().unwrap_or_default();
        let read = u.input_tokens + u.cache_read + u.cache_write;
        let width = area.width.saturating_sub(4) as usize;
        let mut lines = vec![Line::default()];
        lines.push(Line::from(vec![Span::styled(money(u.cost_micros), Style::new().fg(t.green).bold()), dim(" today")]));
        lines.push(Line::from(vec![Span::from(format!("↑{} ↓{}", tokens(read), tokens(u.output_tokens))), dim(" tokens")]));
        if self.limit > 0 {
            let ratio = self.month_spent as f64 / self.limit as f64;
            lines.push(Line::from(gauge(ratio, width, self.alert_at)));
            lines.push(Line::from(dim(format!("{} of {} · {:.0}%", money(self.month_spent), money(self.limit), ratio * 100.0))));
        } else {
            lines.push(Line::from(dim(format!("{} this month", money(self.month_spent)))));
        }
        lines.push(Line::default());
        lines.push(if h.waiting > 0 {
            Line::from(Span::styled(format!("◆ {} need you", h.waiting), Style::new().fg(t.yellow).bold()))
        } else {
            Line::from(Span::styled("✓ nothing waiting", Style::new().fg(t.green)))
        });
        let mode_color = match h.mode {
            "INSERT" => t.green,
            "COMMAND" | "TERMINAL" => t.yellow,
            _ => t.accent,
        };
        let m = h.up.as_secs() / 60;
        lines.push(Line::from(vec![
            Span::styled(h.mode.to_lowercase(), Style::new().fg(mode_color).bold()),
            dim(format!("  ◷ {}h{:02}m", m / 60, m % 60)),
        ]));
        let rest = Rect { x: rest.x + 2, width: rest.width.saturating_sub(2), ..rest };
        f.render_widget(Paragraph::new(lines), rest);
    }
}
