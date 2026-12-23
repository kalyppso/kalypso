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

/// A scallop shell (Pecten), by hand, two pixels to a cell: `#` shell, `-` the grooves
/// between its ribs, `e` the ears at its hinge.
const SHELL: [&str; 10] = [
    "..#.#.#.#.#.#..",
    ".#############.",
    "#-#-#-#-#-#-#-#",
    "#-#-#-#-#-#-#-#",
    ".#-#-#-#-#-#-#.",
    "..#-#-#-#-#-#..",
    "...#-#-#-#-#...",
    "....#-#-#-#....",
    "..eee#-#-#eee..",
    "..eeeee#eeeee..",
];
pub const SHELL_W: u16 = 15;

/// The shell as five rows of half blocks: lit from above and from the middle so it looks
/// rounded, its grooves dark, and a glint sweeping across it as `frame` moves.
pub fn sprite(frame: usize) -> Vec<Line<'static>> {
    let w = SHELL_W as f64;
    let glint = if crate::settings::on(&crate::settings::STILL) { -100.0 } else { (frame % 60) as f64 / 60.0 * (w + 16.0) - 8.0 };
    let color = |x: usize, y: usize| -> Option<Color> {
        let c = SHELL[y].as_bytes()[x];
        let (fx, fy) = (x as f64, y as f64);
        // Rounded: brighter toward the top and the middle column.
        let round = 1.0 - ((fx - (w - 1.0) / 2.0).abs() / w) * 0.9 - fy / 10.0 * 0.45;
        let base = along(fx / (w - 1.0));
        let lit = match c {
            b'#' => round,
            b'-' => round * 0.42,
            b'e' => 0.38 + 0.1 * (fx - 7.0).abs() / 7.0,
            _ => return None,
        };
        let mut col = mix(base, Color::Black, (1.0 - lit).clamp(0.0, 0.9));
        // The glint runs diagonally, on the shell's face only.
        let d = (fx + fy * 0.8 - glint).abs();
        if c == b'#' && d < 1.6 {
            col = mix(col, Color::White, 0.55 * (1.0 - d / 1.6));
        }
        Some(col)
    };
    (0..SHELL.len() / 2)
        .map(|row| {
            Line::from(
                (0..SHELL_W as usize)
                    .map(|x| match (color(x, row * 2), color(x, row * 2 + 1)) {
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
        let [face, who, rest] = ratatui::layout::Layout::vertical([
            ratatui::layout::Constraint::Length(5),
            ratatui::layout::Constraint::Length(4),
            ratatui::layout::Constraint::Min(0),
        ])
        .areas(area);
        let x = face.x + face.width.saturating_sub(SHELL_W) / 2;
        f.render_widget(Paragraph::new(sprite(h.frame)), Rect { x, width: SHELL_W.min(face.width), ..face });
        let who = Rect { x: who.x + 2, width: who.width.saturating_sub(2), ..who };
        let w = who.width as usize;
        let who_lines = vec![
            Line::default(),
            Line::from(Span::styled(short(&model, w), Style::new().fg(t.accent).bold())),
            Line::from(vec![
                Span::styled(short(&format!("◆ {}", h.ns), w / 2), Style::new().fg(t.accent2)),
                dim(format!("  {}", h.engine)),
            ]),
            Line::from(dim(if self.effort.is_empty() { String::new() } else { format!("effort {}", self.effort) })),
        ];
        f.render_widget(Paragraph::new(who_lines), who);

        let u = self.today.clone().unwrap_or_default();
        let read = u.input_tokens + u.cache_read + u.cache_write;
        let width = area.width.saturating_sub(4) as usize;
        let mut lines = Vec::new();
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
