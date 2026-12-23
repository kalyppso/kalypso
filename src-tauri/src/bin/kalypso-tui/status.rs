//! The status line, one calm row: the mode, where you are and kalypso's model on the left;
//! the crew, what waits, and the money on the right.

use std::time::{Duration, Instant};

use kalypso_lib::gateway::UsageTotals;
use kalypso_lib::ipc::{self, AppState, Core};
use ratatui::layout::{Alignment, Rect};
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
    pub running: usize,
    pub waiting: usize,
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
        aura(f.buffer_mut(), area, 0.22, true);
        let gap = || Span::from("   ");
        let mode_color = match h.mode {
            "INSERT" => t.green,
            "COMMAND" => t.yellow,
            _ => t.accent,
        };
        let mut left = vec![Span::styled(format!(" {} ", h.mode), Style::new().fg(Color::Black).bg(mode_color).bold()), Span::from("  ")];
        left.push(Span::styled(h.ns.to_string(), Style::new().fg(t.accent2).bold()));
        left.push(gap());
        left.push(Span::styled("✻ ", Style::new().fg(t.accent)));
        left.push(Span::from(if self.model.is_empty() { "kalypso".to_string() } else { self.model.clone() }));
        if !self.effort.is_empty() {
            left.push(dim(format!(" · {}", self.effort)));
        }
        f.render_widget(Paragraph::new(Line::from(left)), area);

        let mut right = Vec::new();
        if h.running > 0 {
            right.push(Span::styled(format!("● {} running", h.running), Style::new().fg(t.accent)));
            right.push(gap());
        }
        if h.waiting > 0 {
            right.push(Span::styled(format!("◐ {} waiting", h.waiting), Style::new().fg(t.yellow).bold()));
            right.push(gap());
        }
        if let Some(u) = self.today.as_ref().filter(|u| u.requests > 0) {
            let read = u.input_tokens + u.cache_read + u.cache_write;
            right.push(dim(format!("↑{} ↓{}", tokens(read), tokens(u.output_tokens))));
            right.push(gap());
            right.push(Span::from(money(u.cost_micros)).bold());
            right.push(dim(" today"));
            right.push(gap());
        }
        if self.limit > 0 {
            let ratio = self.month_spent as f64 / self.limit as f64;
            right.extend(gauge(ratio, 10, self.alert_at));
            right.push(dim(format!(" {} of {}", money(self.month_spent), money(self.limit))));
        } else {
            right.push(dim(format!("{} this month", money(self.month_spent))));
        }
        right.push(Span::from(" "));
        f.render_widget(Paragraph::new(Line::from(right)).alignment(Alignment::Right), area);
    }
}
