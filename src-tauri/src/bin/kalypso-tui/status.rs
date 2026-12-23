//! The status line: kalypso's model, where you are, the month's budget as a gauge, today's
//! spend and tokens, the crew, and the editing mode.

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

/// What the line shows besides the numbers.
pub struct Here<'a> {
    pub mode: &'a str,
    pub ns: &'a str,
    pub engine: &'a str,
    pub running: usize,
    pub waiting: usize,
    pub up: Duration,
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

        // Line one: model, where, the month, today.
        let model = if self.model.is_empty() { "kalypso".to_string() } else { self.model.clone() };
        let mut one = vec![Span::styled(format!(" ✻ {model} "), Style::new().fg(Color::Black).bg(t.accent).bold()), Span::from(" ")];
        one.push(Span::styled(format!("◆ {}", h.ns), Style::new().fg(t.accent2).bold()));
        one.push(dim(format!("  ⎔ {}", h.engine)));
        one.push(sep());
        if self.limit > 0 {
            let ratio = self.month_spent as f64 / self.limit as f64;
            one.extend(gauge(ratio, 14, self.alert_at));
            let color = if ratio >= self.alert_at { t.yellow } else { t.accent };
            one.push(Span::styled(format!(" {:.0}% ", ratio * 100.0), Style::new().fg(color).bold()));
            one.push(dim(format!("{}/{}", money(self.month_spent), money(self.limit))));
        } else {
            one.push(dim(format!("{} this month · no limit", money(self.month_spent))));
        }
        if let Some(u) = &self.today {
            one.push(sep());
            one.push(Span::styled(money(u.cost_micros), Style::new().fg(t.green).bold()));
            one.push(dim(" today  "));
            one.push(Span::from(format!("↑{} ↓{}", tokens(u.input_tokens + u.cache_read + u.cache_write), tokens(u.output_tokens))));
            let read = u.input_tokens + u.cache_read + u.cache_write;
            if read > 0 {
                one.push(dim(format!("  cache {:.0}%", u.cache_read as f64 * 100.0 / read as f64)));
            }
            one.push(dim(format!("  {} calls", u.requests)));
        }
        one.push(sep());
        let m = h.up.as_secs() / 60;
        one.push(dim(format!("◷ {}h{:02}m", m / 60, m % 60)));

        // Line two: the mode, the crew, what waits.
        let mode_bg = match h.mode {
            "INSERT" => t.green,
            "COMMAND" => t.yellow,
            _ => t.accent,
        };
        let mut two = vec![pill(h.mode, mode_bg), Span::from(" ")];
        two.push(Span::styled(format!("● {} running", h.running), Style::new().fg(if h.running > 0 { t.accent } else { t.dim })));
        two.push(sep());
        if h.waiting > 0 {
            two.push(Span::styled(format!("◐ {} waiting", h.waiting), Style::new().fg(t.yellow).bold()));
            two.push(dim("  ctrl-y / ctrl-n"));
        } else {
            two.push(Span::styled("✓ nothing waiting", Style::new().fg(t.green)));
        }
        if !self.effort.is_empty() {
            two.push(sep());
            two.push(Span::styled(format!("◆ {}", self.effort), Style::new().fg(t.accent2)));
        }
        two.push(sep());
        two.push(dim(format!("theme {}", t.name)));

        f.render_widget(Paragraph::new(vec![Line::from(one), Line::from(two)]), area);
    }
}
