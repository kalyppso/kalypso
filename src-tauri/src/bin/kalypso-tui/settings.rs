//! Settings, as a searchable list: this app's own (kept in `<data>/tui-settings.json`) and
//! kalypso's (its model, effort, replies, what it may manage, memory) and the budget.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use kalypso_lib::ipc::{self, Core};
use ratatui::layout::Rect;
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};
use serde::{Deserialize, Serialize};

use crate::theme::*;

pub static TIPS: AtomicBool = AtomicBool::new(true);
pub static QUOTES: AtomicBool = AtomicBool::new(true);
pub static STILL: AtomicBool = AtomicBool::new(false);
pub static ASK_TO_LEAVE: AtomicBool = AtomicBool::new(true);
/// 0 auto (by width), 1 always, 2 hidden.
pub static SIDEBAR: AtomicU8 = AtomicU8::new(0);
/// Clicks go to kalypso. Off by default: then the terminal keeps the mouse, so dragging selects
/// and ctrl-c / ctrl-v copy and paste as anywhere else.
pub static MOUSE: AtomicBool = AtomicBool::new(true);
/// Start the namespace's stopped sandboxes when the app opens.
pub static AUTOSTART: AtomicBool = AtomicBool::new(false);

pub fn on(flag: &AtomicBool) -> bool {
    flag.load(Ordering::Relaxed)
}

#[derive(Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    tips: bool,
    quotes: bool,
    reduce_motion: bool,
    ask_to_leave: bool,
    sidebar: u8,
    /// Was `mouse`, then `mouse_clicks` (off); renamed so clicks start on again. Shift-drag selects.
    clicks: bool,
    start_sandboxes: bool,
}

impl Default for Saved {
    fn default() -> Self {
        Saved { tips: true, quotes: true, reduce_motion: false, ask_to_leave: true, sidebar: 0, clicks: true, start_sandboxes: false }
    }
}

pub fn load(dir: &std::path::Path) {
    let s: Saved = std::fs::read(dir.join("tui-settings.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    TIPS.store(s.tips, Ordering::Relaxed);
    QUOTES.store(s.quotes, Ordering::Relaxed);
    STILL.store(s.reduce_motion, Ordering::Relaxed);
    ASK_TO_LEAVE.store(s.ask_to_leave, Ordering::Relaxed);
    SIDEBAR.store(s.sidebar.min(2), Ordering::Relaxed);
    MOUSE.store(s.clicks, Ordering::Relaxed);
    AUTOSTART.store(s.start_sandboxes, Ordering::Relaxed);
}

fn save(dir: &std::path::Path) {
    let s = Saved {
        tips: on(&TIPS),
        quotes: on(&QUOTES),
        reduce_motion: on(&STILL),
        ask_to_leave: on(&ASK_TO_LEAVE),
        sidebar: SIDEBAR.load(Ordering::Relaxed),
        clicks: on(&MOUSE),
        start_sandboxes: on(&AUTOSTART),
    };
    let _ = std::fs::write(dir.join("tui-settings.json"), serde_json::to_vec_pretty(&s).unwrap_or_default());
}

/// What Enter does on a row.
#[derive(Clone, Copy, PartialEq)]
pub enum Change {
    Flip,
    Next,
    /// Open this command's picker (`:theme`, `:model`, `:ns`).
    Pick(&'static str),
    /// Ask for the monthly limit.
    Budget,
    /// Ask for the task harness's turns per attempt.
    Turns,
}

/// The planner picker's row for "the attempt's own model", and the escalation picker's for off.
pub const OWN_MODEL: &str = "the agent's model";
pub const NO_ESCALATION: &str = "off (keep the agent's)";

/// Change the task harness's settings (`harness.<ns>`), the same JSON the desktop app saves.
pub fn set_harness(app: &crate::App, change: impl FnOnce(&mut kalypso_lib::task::HarnessSettings)) -> Result<(), String> {
    let mut h = kalypso_lib::task::harness_settings(&app.state.db, &app.ns);
    change(&mut h);
    let value = serde_json::to_value(&h).map_err(|e| e.to_string())?;
    ipc::settings_set(Core(&app.state), format!("harness.{}", app.ns), value).map_err(|e| e.to_string())
}

pub struct Row {
    pub key: &'static str,
    pub label: &'static str,
    pub value: String,
    pub change: Change,
}

/// Every setting with its value now.
pub fn rows(app: &crate::App) -> Vec<Row> {
    let st = &app.state;
    let chat = ipc::chat_settings_get(Core(st), app.ns.clone()).unwrap_or_default();
    let master = kalypso_lib::agent::master::get(&st.db, &app.ns).ok().flatten();
    let limit = ipc::budget_overview(Core(st), app.ns.clone()).map(|o| o.budget.monthly_limit).unwrap_or(0);
    let harness = kalypso_lib::task::harness_settings(&st.db, &app.ns);
    let or = |v: &str, empty: &str| if v.is_empty() { empty.to_string() } else { v.to_string() };
    let yes = |b: bool| if b { "on" } else { "off" }.to_string();
    let row = |key, label, value: String, change| Row { key, label, value, change };
    vec![
        row("theme", "Theme", th().name.into(), Change::Pick("theme")),
        row("tips", "Show tips while kalypso works", yes(on(&TIPS)), Change::Flip),
        row("quotes", "Show a quote on the welcome screen", yes(on(&QUOTES)), Change::Flip),
        row("still", "Reduce motion", yes(on(&STILL)), Change::Flip),
        row("mouse", "Clicks go to kalypso (shift-drag still selects text)", yes(on(&MOUSE)), Change::Flip),
        row("sidebar", "Sidebar", ["auto (by width)", "always", "hidden"][SIDEBAR.load(Ordering::Relaxed) as usize].into(), Change::Next),
        row("leave", "Ask before leaving", yes(on(&ASK_TO_LEAVE)), Change::Flip),
        row("autostart", "Start sandboxes when kalypso opens", yes(on(&AUTOSTART)), Change::Flip),
        row(
            "model",
            "kalypso's model",
            master.as_ref().map(|m| m.model.clone()).filter(|m| !m.is_empty()).unwrap_or_else(|| "default".into()),
            Change::Pick("model"),
        ),
        row(
            "effort",
            "kalypso's effort",
            master.as_ref().map(|m| m.effort.clone()).filter(|e| !e.is_empty()).unwrap_or_else(|| "auto".into()),
            Change::Next,
        ),
        row("style", "Reply style", chat.style.clone(), Change::Next),
        row("manage", "kalypso may manage KALYPSO", chat.manage.clone(), Change::Next),
        row("memory", "kalypso's memory", yes(chat.memory), Change::Flip),
        row("stop_when_done", "Stop agents when their work is done", yes(chat.stop_when_done), Change::Flip),
        row("stop_crew", "Stopping kalypso stops its crew", yes(chat.stop_crew), Change::Flip),
        row(
            "embeddings",
            "Memory recall model",
            if chat.embeddings.is_empty() { crate::LOCAL_EMBED.into() } else { chat.embeddings.clone() },
            Change::Pick("embeddings"),
        ),
        row(
            "decisions",
            "Quick decisions (the judge's model sizes tasks, spots stuck agents)",
            yes(ipc::decisions_enabled(Core(st), app.ns.clone()).unwrap_or(true)),
            Change::Flip,
        ),
        row("planner", "Task planner (plans each attempt at a Board task)", or(&harness.planner_model, OWN_MODEL), Change::Pick("planner")),
        row(
            "escalation",
            "Escalation model (after two failed attempts)",
            or(&harness.escalation_model, NO_ESCALATION),
            Change::Pick("escalation"),
        ),
        row(
            "turns",
            "Turns per attempt",
            if harness.max_turns == 0 { "agent's own limit".into() } else { harness.max_turns.to_string() },
            Change::Turns,
        ),
        row("budget", "Monthly budget", if limit > 0 { money(limit) } else { "no limit".into() }, Change::Budget),
        row("ns", "Namespace", app.ns.clone(), Change::Pick("ns")),
    ]
}

fn next<'a>(list: &[&'a str], now: &str) -> &'a str {
    list[(list.iter().position(|v| *v == now).map(|i| i + 1).unwrap_or(0)) % list.len()]
}

/// Change one setting; Err for a message to show.
pub fn apply(app: &mut crate::App, key: &str) -> Result<(), String> {
    let st = app.state.clone();
    let ns = app.ns.clone();
    let flip = |f: &AtomicBool| f.store(!on(f), Ordering::Relaxed);
    match key {
        "tips" => flip(&TIPS),
        "quotes" => flip(&QUOTES),
        "still" => flip(&STILL),
        "leave" => flip(&ASK_TO_LEAVE),
        "autostart" => flip(&AUTOSTART),
        "sidebar" => SIDEBAR.store((SIDEBAR.load(Ordering::Relaxed) + 1) % 3, Ordering::Relaxed),
        "mouse" => {
            flip(&MOUSE);
            let out = &mut std::io::stdout();
            let _ = if on(&MOUSE) {
                ratatui::crossterm::execute!(out, ratatui::crossterm::event::EnableMouseCapture)
            } else {
                ratatui::crossterm::execute!(out, ratatui::crossterm::event::DisableMouseCapture)
            };
        }
        "effort" => {
            let m =
                kalypso_lib::agent::master::get(&st.db, &ns).ok().flatten().ok_or("Talk to kalypso once first: it doesn't exist yet.")?;
            let to = next(&["", "low", "medium", "high", "xhigh", "max"], &m.effort).to_string();
            let patch = kalypso_lib::agent::AgentPatch { effort: Some(to), ..Default::default() };
            let (st2, ns2) = (st.clone(), ns.clone());
            tokio::spawn(async move { ipc::agent_update(Core(&st2), ns2, m.id, patch).await });
        }
        "decisions" => {
            let now = ipc::decisions_enabled(Core(&st), ns.clone()).map_err(|e| e.to_string())?;
            ipc::decisions_enabled_set(Core(&st), ns, !now).map_err(|e| e.to_string())?;
        }
        "style" | "manage" | "memory" | "stop_when_done" | "stop_crew" => {
            let mut c = ipc::chat_settings_get(Core(&st), ns.clone()).map_err(|e| e.to_string())?;
            match key {
                "style" => c.style = next(&["balanced", "concise", "detailed"], &c.style).into(),
                "manage" => c.manage = next(&["full", "read", "off"], &c.manage).into(),
                "memory" => c.memory = !c.memory,
                "stop_when_done" => c.stop_when_done = !c.stop_when_done,
                _ => c.stop_crew = !c.stop_crew,
            }
            ipc::chat_settings_set(Core(&st), ns, c).map_err(|e| e.to_string())?;
        }
        _ => return Ok(()),
    }
    save(&app.dir);
    Ok(())
}

/// Set the monthly budget from what was typed ("20", "$20", "0" for none).
pub fn set_budget(app: &crate::App, text: &str) -> Result<String, String> {
    let dollars: f64 = text.trim().trim_start_matches('$').parse().map_err(|_| "Type an amount in dollars, like 20.".to_string())?;
    if !(0.0..=1_000_000.0).contains(&dollars) {
        return Err("That's not a budget I can set.".into());
    }
    let alert = ipc::budget_overview(Core(&app.state), app.ns.clone()).map(|o| o.budget.alert_at).unwrap_or(0.8);
    let micros = (dollars * 1_000_000.0).round() as i64;
    ipc::budget_set(Core(&app.state), app.ns.clone(), micros, alert).map_err(|e| e.to_string())?;
    Ok(if micros == 0 { "No monthly limit".into() } else { format!("Monthly budget: {}", money(micros)) })
}

pub fn draw(f: &mut ratatui::Frame, area: Rect, rows: &[Row], filter: &str, sel: usize) {
    let t = th();
    f.render_widget(Clear, area);
    let mut lines = vec![Line::from(vec![
        Span::styled("⌕ ", Style::new().fg(t.accent)),
        if filter.is_empty() { dim("Search settings…") } else { Span::from(filter.to_string()) },
    ])];
    lines.push(Line::default());
    let height = area.height.saturating_sub(5) as usize;
    let skip = sel.saturating_sub(height.saturating_sub(1));
    let label_w = rows.iter().map(|r| r.label.chars().count()).max().unwrap_or(10) + 4;
    for (i, r) in rows.iter().enumerate().skip(skip).take(height) {
        let here = i == sel;
        let arrow = if matches!(r.change, Change::Pick(_) | Change::Budget | Change::Turns) { " ›" } else { "" };
        let line = Line::from(vec![
            Span::styled(if here { "❯ " } else { "  " }, Style::new().fg(t.accent).bold()),
            Span::styled(format!("{:<label_w$}", r.label), if here { Style::new().bold() } else { Style::new() }),
            Span::styled(format!("{}{arrow}", r.value), Style::new().fg(if here { t.accent } else { t.dim })),
        ]);
        lines.push(if here { line.style(Style::new().bg(t.raised)) } else { line });
    }
    if rows.is_empty() {
        lines.push(Line::from(dim("  nothing matches")));
    } else if skip + height < rows.len() {
        lines.push(Line::from(dim(format!("  ↓ {} more", rows.len() - skip - height))));
    }
    let block = panel("Settings", true).title_bottom(Line::from(dim(" ↑↓ ctrl-j/k move · enter change · esc close ")).right_aligned());
    f.render_widget(Paragraph::new(lines).block(block), area);
}
