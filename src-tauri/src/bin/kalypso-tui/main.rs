//! kalypso-tui: KALYPSO in a terminal. It runs the core itself, like kalypso-server, so it
//! works on a machine with no desktop (over SSH, say): chat with kalypso, the crew, the Board,
//! playbooks, the inbox and approvals, sandboxes and spend, and a terminal box for shell
//! commands and plugins.
//!
//! Vim-style: Normal mode moves and acts, `i` writes to kalypso, `:` runs a command
//! (`:help` lists them), `!cmd` runs a shell command.
//!
//! Settings, from the environment:
//! - `KALYPSO_DATA_DIR`: the store, vault key, logs, theme and plugins (default
//!   `~/.local/share/kalypso-tui`). Not the desktop app's folder while the app runs: both
//!   would use one database.
//! - `KALYPSO_NS`: the namespace to open (default the first one)
//! - `ANTHROPIC_API_KEY`: connects Anthropic if it isn't yet
//! - `KALYPSO_PORT_BASE`: the first of its three ports (default 47831, ten above the desktop
//!   app's, so both run at once and microsandboxes find the ports they were made with)

mod chat;
mod code;
mod commands;
mod form;
mod pages;
mod settings;
mod shell;
mod status;
mod theme;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kalypso_lib::ipc::{self, AppState, Core};
use kalypso_lib::{events, server};
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph, Wrap};
use serde_json::Value;
use tokio::sync::mpsc;

use chat::{s, Chat, STARTERS};
use pages::{Ask, Op, Out};
use theme::*;

pub const SPIN: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const PAGES: [&str; 12] =
    ["Chat", "Crew", "Board", "Playbooks", "Inbox", "Sandboxes", "Spend", "Proofs", "Models", "Vault", "Servers", "Policies"];
/// After Vault, with no number key: H/L, a click or :servers.
const SERVERS: usize = 10;
const POLICIES: usize = 11;
const PROOFS: usize = 7;
/// The sidebar's width, its edge included, for a terminal `width` wide: narrower on medium
/// terminals, and none on narrow ones (pages still open with their number keys).
fn sidebar(width: u16) -> u16 {
    match settings::SIDEBAR.load(std::sync::atomic::Ordering::Relaxed) {
        1 => return 28.min(width / 2),
        2 => return 0,
        _ => {}
    }
    match width {
        120.. => 28,
        90.. => 24,
        _ => 0,
    }
}
/// The first page's row in the sidebar.
const NAV_TOP: u16 = 3;
const ICONS: [&str; 12] = ["✻", "◉", "▦", "⟳", "◐", "⎔", "$", "✓", "◇", "⚿", "⌂", "§"];
const MODELS: usize = 8;
const VAULT: usize = 9;
const INBOX: usize = 4;

pub enum Msg {
    /// A picture taken from the clipboard and saved, or why there was none.
    Image(Result<PathBuf, String>),
    /// Text pasted into the terminal (ctrl-v), whole.
    Paste(String),
    /// The terminal box now runs in this agent's sandbox.
    Inside(shell::Inside),
    /// Chat now talks to this agent directly: its record and its latest run's events.
    ChatWith(Box<kalypso_lib::agent::AgentRecord>, Vec<(i64, String, String)>),
    /// Hand the terminal to this command (a sandbox's shell) until it exits.
    RunShell(Vec<String>),
    Key(KeyEvent),
    Redraw,
    Tick,
    /// A core event, `{ event, payload }`.
    Core(Value),
    /// The master agent's id, once it exists.
    Master(String),
    Toast(String, bool),
    ShellLine(String, bool),
    ShellDone(Option<i32>),
    /// Load the namespace again (a new conversation started).
    Reopen,
    Mouse(MouseEvent),
    /// A provider's models, or why they couldn't be listed.
    Models(String, Result<Vec<String>, String>),
    /// What `:skill-add` found at its source.
    Skills(Result<Box<kalypso_lib::skills::SkillLookup>, String>),
    /// Installed skills with a newer version.
    SkillUpdates(Result<Vec<kalypso_lib::skills::SkillUpdate>, String>),
}

#[derive(PartialEq, Clone, Copy)]
enum Mode {
    Normal,
    Insert,
    Command,
    /// Typing in the terminal box.
    Term,
}

struct Pick {
    cmd: &'static str,
    items: Vec<String>,
    filter: String,
    sel: usize,
    /// The theme before a preview, to go back to on esc.
    was: &'static str,
}

impl Pick {
    fn shown(&self) -> Vec<&String> {
        let f = self.filter.to_lowercase();
        self.items.iter().filter(|i| i.to_lowercase().contains(&f)).collect()
    }
}

enum Overlay {
    Help,
    /// Leave kalypso? Asked on ctrl-c, ctrl-d or :q.
    Quit,
    /// The settings list: what's typed to search it, and the row picked.
    Settings(String, usize),
    /// Namespace picker: the ids and the one picked.
    /// Pick a value for a command (`:theme`, `:ns`, `:model`, `:run`): typing filters.
    Pick(Pick),
    /// A line of text for `Ask`.
    Prompt(Ask, String),
}

struct App {
    state: Arc<AppState>,
    dir: PathBuf,
    ns: String,
    engine: String,
    page: usize,
    mode: Mode,
    chat: Chat,
    crew: pages::Crew,
    board: pages::Board,
    books: pages::Playbooks,
    inbox: pages::Inbox,
    boxes: pages::Sandboxes,
    spend: pages::Spend,
    proofs: pages::Proofs,
    vault: pages::Vault,
    servers: pages::Servers,
    policies: pages::Policies,
    /// The `n` form on Policies, while it is open.
    policy_form: Option<form::Form>,
    /// An agent's questions, as a form, while one waits for you.
    form: Option<form::Form>,
    models: pages::Models,
    /// The page drawn last: a page reloads when you open it.
    last_page: usize,
    shell: shell::Shell,
    stats: status::Stats,
    /// Pages whose data changed since they last loaded.
    stale: [bool; PAGES.len()],
    /// Calls waiting for the user, oldest first: `ApprovalRequest`s as JSON.
    approvals: Vec<Value>,
    overlay: Option<Overlay>,
    toast: Option<(String, bool, Instant)>,
    /// The `:` line, what was run before, and where Up/Down is in it.
    cmdline: String,
    history: Vec<String>,
    hist: usize,
    plugins: Vec<String>,
    namespaces: Vec<String>,
    /// The agent the model picker is choosing for.
    model_for: Option<String>,
    /// The agent the `:fork` picker forks.
    fork_of: Option<String>,
    /// What a playbook started from the Board is asked to do.
    prefill: Option<String>,
    /// Servers found in a file, not picked yet.
    found: Vec<kalypso_lib::servers::Found>,
    /// Skills found by `:skill-add`, not installed yet.
    lookup: Option<kalypso_lib::skills::SkillLookup>,
    /// What `:skill-updates` found.
    updates: Vec<kalypso_lib::skills::SkillUpdate>,
    /// A picker to open once the model lists being fetched are in.
    pick_after: Option<&'static str>,
    /// `g` pressed once: a second `g` goes to the top.
    pending_g: bool,
    /// The highlighted suggestion under the `:` line.
    csel: usize,
    frame: usize,
    busy_ops: usize,
    ticks: usize,
    started: Instant,
}

impl App {
    fn new(state: Arc<AppState>, dir: PathBuf, ns: String) -> Self {
        Self {
            engine: state.rt.kind().to_string(),
            plugins: commands::plugins(&dir.join("plugins")),
            state,
            dir,
            ns,
            page: 0,
            mode: Mode::Insert,
            chat: Chat::default(),
            crew: Default::default(),
            board: Default::default(),
            books: Default::default(),
            inbox: Default::default(),
            boxes: Default::default(),
            spend: Default::default(),
            proofs: Default::default(),
            vault: Default::default(),
            servers: Default::default(),
            policies: Default::default(),
            policy_form: None,
            form: None,
            models: Default::default(),
            last_page: 0,
            shell: Default::default(),
            stats: Default::default(),
            stale: [true; PAGES.len()],
            approvals: Vec::new(),
            overlay: None,
            toast: None,
            cmdline: String::new(),
            history: Vec::new(),
            hist: 0,
            namespaces: Vec::new(),
            model_for: None,
            fork_of: None,
            prefill: None,
            found: Vec::new(),
            lookup: None,
            updates: Vec::new(),
            pick_after: None,
            pending_g: false,
            csel: 0,
            frame: 0,
            busy_ops: 0,
            ticks: 0,
            started: Instant::now(),
        }
    }

    /// Open a namespace: its chat history, approvals, and every page to reload.
    fn open(&mut self, ns: String) -> kalypso_lib::error::Result<()> {
        let st = self.state.clone();
        self.ns = ns.clone();
        self.chat = Chat::default();
        self.models = Default::default();
        self.stale = [true; PAGES.len()];
        self.stats.stale = true;
        if let Some(m) = kalypso_lib::agent::master::get(&st.db, &ns)? {
            self.chat.status = m.status.clone();
            for (id, kind, text) in history(&st, &ns, &m.id)? {
                self.chat.after = id;
                self.chat.lines.push((kind, text));
            }
            self.chat.master = Some(m.id);
        }
        self.approvals = ipc::policy_pending(Core(&st), ns)?.into_iter().filter_map(|a| serde_json::to_value(a).ok()).collect();
        self.namespaces = ipc::ns_list(Core(&st))?.into_iter().map(|n| n.id).collect();
        self.form = None;
        self.questions_changed();
        Ok(())
    }

    fn apply(&mut self, frame: &Value) {
        let p = &frame["payload"];
        let event = s(frame, "event");
        match event {
            events::POLICY_APPROVAL if s(p, "ns") == self.ns => {
                self.approvals.push(p.clone());
                self.toast(format!("{} needs your approval", s(p, "source")), false);
            }
            events::POLICY_SETTLED => self.approvals.retain(|a| a["id"] != *p),
            _ => {}
        }
        // The rest is per namespace (the payload's `ns`, or the payload itself).
        if s(p, "ns") != self.ns && p.as_str() != Some(self.ns.as_str()) {
            return;
        }
        match event {
            events::AGENT_UPDATE | events::AGENT_DELTA => {
                self.chat.apply(frame);
                if p["status"].is_string() {
                    (self.stale[1], self.stale[2], self.stale[3]) = (true, true, true);
                    self.stats.stale = true;
                } else if self.crew.selected().is_some_and(|a| a.id == s(p, "agent_id")) && p["event"].is_object() {
                    self.stale[1] = true;
                }
            }
            events::QUESTION => self.questions_changed(),
            events::TASK_CHANGED => (self.stale[2], self.stale[3], self.stale[PROOFS]) = (true, true, true),
            events::INBOX => self.stale[INBOX] = true,
            events::SANDBOX_STATUS => self.stale[5] = true,
            events::USAGE | events::BUDGET_ALERT => {
                self.stale[6] = true;
                self.stats.stale = true;
            }
            _ => {}
        }
    }

    /// Show the oldest waiting question, unless one is already up; drop a settled one.
    fn questions_changed(&mut self) {
        let waiting = kalypso_lib::questions::list(&self.ns);
        if self.form.as_ref().is_some_and(|f| !waiting.iter().any(|q| q.id == f.asked.id)) {
            self.form = None;
        }
        if self.form.is_none() {
            if let Some(q) = waiting.into_iter().next() {
                let who = if q.from.is_empty() { "kalypso".to_string() } else { q.from.clone() };
                let mut form = form::Form::new(q);
                // Keys already on their way somewhere else must not answer it.
                form.hidden = self.mode == Mode::Term || (self.mode == Mode::Insert && !self.chat.input.is_empty());
                let how = if form.hidden { " · :answer to reply" } else { "" };
                self.form = Some(form);
                self.toast(format!("{who} has a question for you{how}"), false);
            }
        }
    }

    fn toast(&mut self, text: String, error: bool) {
        self.toast = Some((text, error, Instant::now()));
    }

    /// Reload the open page if its data changed, and the status line's numbers.
    fn refresh(&mut self) {
        let (st, ns) = (self.state.clone(), self.ns.clone());
        let agent = self.chat.with.as_ref().and(self.chat.master.clone());
        if agent != self.stats.agent {
            (self.stats.agent, self.stats.stale) = (agent, true);
        }
        self.stats.refresh(&st, &ns);
        if self.page != self.last_page {
            (self.last_page, self.stale[self.page]) = (self.page, true);
        }
        if !self.stale[self.page] {
            return;
        }
        self.stale[self.page] = false;
        let loaded = match self.page {
            1 => self.crew.load(&st, &ns),
            2 => self.board.load(&st, &ns),
            3 => self.books.load(&st, &ns),
            4 => self.inbox.load(&st, &ns),
            5 => self.boxes.load(&st, &ns),
            6 => self.spend.load(&st, &ns),
            PROOFS => self.proofs.load(&st, &ns),
            MODELS => self.models.load(&st, &ns),
            VAULT => self.vault.load(&st, &ns),
            SERVERS => self.servers.load(&st, &ns),
            POLICIES => self.policies.load(&st, &ns),
            _ => Ok(()),
        };
        if let Err(e) = loaded {
            self.toast(e.to_string(), true);
        }
    }

    fn mode_name(&self) -> &'static str {
        match self.mode {
            Mode::Normal => "NORMAL",
            Mode::Insert => "INSERT",
            Mode::Term => "TERMINAL",
            Mode::Command => "COMMAND",
        }
    }

    fn draw(&self, f: &mut ratatui::Frame) {
        let term = if self.shell.open { (f.area().height / 3).clamp(6, 14) } else { 0 };
        let [side, main] = Layout::horizontal([Constraint::Length(sidebar(f.area().width)), Constraint::Min(20)]).areas(f.area());
        let [body, shell, line] = Layout::vertical([Constraint::Min(5), Constraint::Length(term), Constraint::Length(1)]).areas(main);
        let [nav, status] = Layout::vertical([Constraint::Min(12), Constraint::Length(18)]).areas(side);
        if side.width > 0 {
            self.sidebar(f, nav);
        }
        let body = Rect { x: body.x + 1, width: body.width.saturating_sub(2), y: body.y + 1, height: body.height.saturating_sub(1) };
        match self.page {
            0 => {
                let asks = self.approvals.len().min(2) as u16;
                let [chat, waiting] =
                    Layout::vertical([Constraint::Min(5), Constraint::Length(if asks == 0 { 0 } else { asks * 2 + 2 })]).areas(body);
                self.chat.draw(f, chat, self.frame, self.mode == Mode::Insert && self.overlay.is_none());
                if asks > 0 {
                    self.waiting(f, waiting);
                }
            }
            1 => self.crew.draw(f, body),
            2 => self.board.draw(f, body),
            3 => self.books.draw(f, body),
            4 => self.inbox.draw(f, body, &self.approvals),
            5 => self.boxes.draw(f, body),
            6 => self.spend.draw(f, body),
            PROOFS => self.proofs.draw(f, body),
            VAULT => self.vault.draw(f, body),
            SERVERS => self.servers.draw(f, body),
            POLICIES => self.policies.draw(f, body, &self.approvals),
            _ => self.models.draw(f, body),
        }
        if self.shell.open {
            self.shell.draw(
                f,
                Rect { x: shell.x + 1, width: shell.width.saturating_sub(2), ..shell },
                self.frame,
                self.mode == Mode::Term && self.overlay.is_none(),
            );
        }
        let here = status::Here {
            mode: self.mode_name(),
            ns: &self.ns,
            waiting: self.approvals.len(),
            engine: &self.engine,
            up: self.started.elapsed(),
            frame: self.frame,
        };
        if side.width > 0 {
            self.stats.draw(f, Rect { width: status.width.saturating_sub(2), ..status }, &here);
            // The sidebar's edge.
            for y in side.top()..side.bottom() {
                f.buffer_mut()[(side.right() - 1, y)].set_symbol("│").set_fg(th().faint);
            }
        }
        self.bottom_line(f, line);

        if let Some(form) = self.policy_form.as_ref().or(self.form.as_ref().filter(|f| !f.hidden)) {
            let h = form.height(body.width).min(body.height);
            form.draw(f, Rect { y: body.bottom() - h, height: h, ..body });
        }
        if self.mode == Mode::Command {
            self.suggestions(f, body);
        }
        match &self.overlay {
            Some(Overlay::Help) => help(f, &self.plugins),
            Some(Overlay::Settings(filter, sel)) => {
                let rows = settings_rows(self, filter);
                let a = f.area();
                let area = Rect { x: a.x + a.width / 10, y: a.y + 2, width: a.width - a.width / 5, height: a.height.saturating_sub(4) };
                settings::draw(f, area, &rows, filter, (*sel).min(rows.len().saturating_sub(1)));
            }
            Some(Overlay::Quit) => {
                let area = centered(f.area(), 46, 5);
                f.render_widget(Clear, area);
                let lines = vec![
                    Line::from(Span::from("Leave kalypso?").bold()),
                    Line::default(),
                    Line::from(vec![accent("enter"), dim(" or "), accent("y"), dim(" leave  ·  any other key stays")]),
                ];
                f.render_widget(Paragraph::new(lines).block(panel("", true)), area);
            }
            Some(Overlay::Pick(p)) => {
                let shown = p.shown();
                let rows = shown.len().clamp(1, 12);
                let area = centered(f.area(), 50, rows as u16 + 4);
                f.render_widget(Clear, area);
                let current = |n: &str| match p.cmd {
                    "theme" => n == p.was,
                    "ns" => n == self.ns,
                    "model" => n == self.models.current,
                    _ => false,
                };
                let mut lines = vec![Line::from(vec![
                    Span::styled("› ", Style::new().fg(th().accent)),
                    if p.filter.is_empty() { dim("type to filter") } else { Span::from(p.filter.clone()) },
                ])];
                lines.push(Line::from(Span::styled("─".repeat(46), Style::new().fg(th().faint))));
                let skip = p.sel.saturating_sub(rows - 1);
                for (i, n) in shown.iter().enumerate().skip(skip).take(rows) {
                    let picked = i == p.sel;
                    let mut l = vec![Span::styled(if picked { "▌ " } else { "  " }, Style::new().fg(th().accent))];
                    l.push(if picked {
                        Span::styled(n.to_string(), Style::new().fg(th().accent).bold())
                    } else {
                        Span::from(n.to_string())
                    });
                    if current(n) {
                        l.push(Span::styled("  ✓", Style::new().fg(th().green)));
                    }
                    lines.push(Line::from(l));
                }
                if shown.is_empty() {
                    lines.push(Line::from(dim("  nothing matches")));
                }
                let block = panel(&format!(":{}", p.cmd), true).title_bottom(Line::from(dim(" ↑↓ pick · enter · esc ")).right_aligned());
                f.render_widget(Paragraph::new(lines).block(block), area);
            }
            Some(Overlay::Prompt(ask, text)) => {
                let title = match ask {
                    Ask::NewTask { .. } => "New task".to_string(),
                    Ask::TaskCheck { .. } => "How do we know it worked? A command that exits 0 (enter to skip)".to_string(),
                    Ask::SendBack { .. } => "Send back: what should change?".to_string(),
                    Ask::RunPlaybook { name, .. } => format!("Run {name}: what should it do?"),
                    Ask::ProviderKey { name, .. } => format!("{name}: paste the API key (kept in the vault)"),
                    Ask::SecretName => "The secret's name, like GITHUB_TOKEN".to_string(),
                    Ask::SecretValue { name } => format!("{name}: paste its value (encrypted, never shown again)"),
                    Ask::Budget => "Monthly budget in dollars (0 for no limit)".to_string(),
                    Ask::ForkCap { .. } => "The fork's own monthly cap in dollars (enter for none)".to_string(),
                    Ask::Turns => "Model turns per attempt at a Board task (0 for each agent's own limit)".to_string(),
                    Ask::ImportFile => "Path of an Ansible inventory, a CSV or an ssh config".to_string(),
                    Ask::ImportKey { hosts } => format!("Key file in ~/.ssh for {} host(s) that name none", hosts.len()),
                    Ask::SkillSource => "Skills from: a folder, a git URL or owner/repo".to_string(),
                    Ask::SkillRef { .. } => "Branch, tag or commit (enter for the default branch)".to_string(),
                };
                // A key shows as dots.
                let text = if matches!(ask, Ask::ProviderKey { .. } | Ask::SecretValue { .. }) {
                    "•".repeat(text.chars().count())
                } else {
                    text.clone()
                };
                let area = centered(f.area(), 72, 3);
                f.render_widget(Clear, area);
                let line = Line::from(vec![Span::styled("› ", Style::new().fg(th().accent)), Span::from(text.clone())]);
                f.render_widget(Paragraph::new(line).block(panel(&title, true)), area);
                f.set_cursor_position((area.x + 4 + text.chars().count() as u16, area.y + 1));
            }
            None => {}
        }
    }

    /// The sidebar: the name, then a row for each page.
    fn sidebar(&self, f: &mut ratatui::Frame, area: Rect) {
        let t = th();
        let mut lines = vec![Line::default(); 3]; // the rows above the pages (clicks count from them)
        let running = self.crew.agents.iter().filter(|a| a.status == "running").count();
        for (i, page) in PAGES.iter().enumerate() {
            let open = i == self.page;
            let count = match i {
                0 if self.form.is_some() => Span::styled("? ", Style::new().fg(Color::Black).bg(t.yellow).bold()),
                1 if running > 0 => Span::styled(format!("● {running}"), Style::new().fg(t.accent)),
                INBOX if !self.approvals.is_empty() => {
                    Span::styled(format!("{} ", self.approvals.len()), Style::new().fg(Color::Black).bg(t.yellow).bold())
                }
                PROOFS if !self.proofs.is_empty() => dim(self.proofs.len().to_string()),
                VAULT if self.vault.len() > 0 => dim(self.vault.len().to_string()),
                SERVERS if self.servers.len() > 0 => dim(self.servers.len().to_string()),
                _ => Span::from(""),
            };
            let (bar, icon, name) = if open {
                (
                    Span::styled("▌", Style::new().fg(along(i as f64 / 8.0))),
                    Span::styled(ICONS[i], Style::new().fg(t.accent)),
                    Span::from(page.to_string()).bold(),
                )
            } else {
                (Span::from(" "), Span::styled(ICONS[i], Style::new().fg(t.faint)), Span::styled(page.to_string(), Style::new().fg(t.dim)))
            };
            let label = vec![bar, Span::from(" "), icon, Span::from("  "), name];
            let used: usize = label.iter().map(|s| s.content.chars().count()).sum::<usize>() + count.content.chars().count();
            let pad = (area.width as usize).saturating_sub(used + 6);
            let mut row = label;
            row.push(Span::from(" ".repeat(pad)));
            row.push(count);
            row.push(Span::styled(if i < 10 { format!(" {}", (i + 1) % 10) } else { "  ".into() }, Style::new().fg(t.faint)));
            let line = Line::from(row);
            lines.push(if open { line.style(Style::new().bg(t.raised)) } else { line });
        }
        let inner = Rect { width: area.width.saturating_sub(1), ..area };
        f.render_widget(Paragraph::new(lines), inner);
    }

    fn waiting(&self, f: &mut ratatui::Frame, area: Rect) {
        let mut lines = Vec::new();
        for a in self.approvals.iter().take(2) {
            lines.push(Line::from(vec![Span::from(s(a, "source").to_string()).bold(), Span::from(format!("  {}", s(a, "action")))]));
            lines.push(Line::from(dim(format!("{} · {}", s(a, "policy"), s(a, "reason")))));
        }
        let block = panel(&format!("{} waiting for you · ctrl-y approve · ctrl-n deny", self.approvals.len()), true)
            .border_style(Style::new().fg(th().yellow));
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }).block(block), area);
    }

    /// The `:` line while typing a command; otherwise a toast, or the keys for this page.
    fn bottom_line(&self, f: &mut ratatui::Frame, area: Rect) {
        if self.mode == Mode::Command {
            let line = Line::from(vec![Span::styled(":", Style::new().fg(th().yellow).bold()), Span::from(self.cmdline.clone())]);
            f.render_widget(Paragraph::new(line), area);
            f.set_cursor_position((area.x + 1 + self.cmdline.chars().count() as u16, area.y));
            return;
        }
        f.render_widget(Paragraph::new(keys(&self.hints())), area);
        if let Some((text, error, _)) = &self.toast {
            let color = if *error { th().red } else { th().accent };
            let line =
                Line::from(vec![Span::styled(" ● ", Style::new().fg(color)), Span::from(format!("{text} "))]).alignment(Alignment::Right);
            f.render_widget(Clear, Rect { x: area.x + area.width / 3, width: area.width - area.width / 3, ..area });
            f.render_widget(Paragraph::new(line), area);
        } else if self.busy_ops > 0 {
            let line = Line::from(vec![Span::styled(SPIN[self.frame % SPIN.len()], Style::new().fg(th().accent)), dim(" working ")])
                .alignment(Alignment::Right);
            f.render_widget(Paragraph::new(line), area);
        }
    }

    fn suggestions(&self, f: &mut ratatui::Frame, body: Rect) {
        let list = suggested(self);
        if list.is_empty() {
            return;
        }
        let rows = list.len().min(10);
        let sel = self.csel.min(list.len() - 1);
        let skip = sel.saturating_sub(rows - 1);
        let area = Rect { x: body.x, y: body.bottom().saturating_sub(rows as u16 + 2), width: body.width.min(84), height: rows as u16 + 2 };
        f.render_widget(Clear, area);
        let lines: Vec<Line> = list
            .iter()
            .enumerate()
            .skip(skip)
            .take(rows)
            .map(|(i, (cmd, note))| {
                let here = i == sel;
                let line = Line::from(vec![
                    Span::styled(if here { "❯ " } else { "  " }, Style::new().fg(th().accent).bold()),
                    Span::styled(format!(":{cmd:<22}"), if here { Style::new().fg(th().accent).bold() } else { Style::new() }),
                    dim(note.clone()),
                ]);
                if here {
                    line.style(Style::new().bg(th().raised))
                } else {
                    line
                }
            })
            .collect();
        let title = format!("{} of {}", sel + 1, list.len());
        let block = panel(&title, true).title_bottom(Line::from(dim(" ↑↓ ctrl-j/k pick · enter run · → complete · esc ")).right_aligned());
        f.render_widget(Paragraph::new(lines).block(block), area);
    }

    fn hints(&self) -> Vec<(&'static str, &'static str)> {
        if self.mode == Mode::Insert {
            return vec![("enter", "send"), ("esc", "normal mode"), ("ctrl-w", "delete word")];
        }
        if self.mode == Mode::Term {
            return vec![
                ("enter", "run"),
                ("↑/↓", "earlier"),
                ("ctrl-c", "stop"),
                ("ctrl-l", "clear"),
                ("esc", "leave"),
                ("ctrl-t", "hide"),
            ];
        }
        let mut k = match self.page {
            0 => vec![("i", "write"), ("j/k", "scroll"), ("G", "latest")],
            1 => vec![
                ("j/k", "pick"),
                ("enter", "chat"),
                ("s", "start/stop"),
                ("r", "restart"),
                ("p", "pause"),
                ("t", "task"),
                ("m", "model"),
                ("f", "fork"),
                ("v", "compare fork"),
                ("P P", "promote fork"),
            ],
            2 => self.board.hints(),
            3 => vec![("j/k", "pick"), ("enter", "run"), ("y", "approve"), ("x", "stop"), ("s s", "skip phase")],
            4 => vec![("j/k", "pick"), ("y/n", "approve/deny"), ("m", "read")],
            5 => self.boxes.hints(),
            PROOFS => vec![("j/k", "pick"), ("enter", "open"), ("h", "up"), ("J/K", "scroll"), ("f", "full width"), ("a", "older")],
            MODELS => self.models.hints(),
            VAULT => vec![("j/k", "pick"), ("n", "add"), ("d d", "delete")],
            SERVERS => {
                vec![
                    ("j/k", "pick"),
                    ("enter", "check"),
                    ("n", "add from ~/.ssh/config"),
                    ("i", "import a file"),
                    ("T", "trust new key"),
                    ("d d", "remove"),
                ]
            }
            POLICIES => vec![("j/k", "pick"), ("enter", "open"), ("n", "new server policy"), ("d d", "delete"), ("y/x", "approve/reject")],
            _ => vec![],
        };
        k.extend([("H/L", "page"), (":", "command"), ("!", "shell"), ("ctrl-t", "terminal")]);
        k
    }
}

fn help(f: &mut ratatui::Frame, plugins: &[String]) {
    let mut lines: Vec<Line> = vec![Line::from(accent("Keys"))];
    let keys_list: &[(&str, &str)] = &[
        ("i  a  enter", "write to kalypso (Chat) · esc back to normal"),
        ("H L  tab", "previous / next page · 1 … 9 go to a page"),
        ("j k  g G", "move or scroll · top / bottom · ctrl-u pgup pgdn a page"),
        (":", "command line · tab completes · ↑↓ history"),
        ("!", "shell command in the terminal box · ctrl-t shows it"),
        ("ctrl-y ctrl-n", "approve / deny the oldest waiting call"),
        ("", ""),
        ("on every page", "enter open · n new · d d delete · s start/stop · r restart/run · y approve · x reject/stop · esc h back"),
        ("ctrl-p", "switch namespace"),
        ("ctrl-c ctrl-d", "ctrl-c stops what runs (a command, kalypso); then either leaves, after asking"),
    ];
    for (k, v) in keys_list {
        lines.push(Line::from(vec![Span::from(format!("{k:<16}")).bold(), dim(v.to_string())]));
    }
    lines.push(Line::default());
    lines.push(Line::from(accent("Commands")));
    for c in commands::COMMANDS {
        lines.push(Line::from(vec![
            Span::from(format!(":{:<10}", c.name)).bold(),
            Span::styled(format!("{:<22}", c.args), Style::new().fg(th().accent2)),
            dim(c.help),
        ]));
    }
    lines.push(Line::default());
    let p = if plugins.is_empty() { "none yet: :plugins says how to add one".to_string() } else { plugins.join("  ") };
    lines.push(Line::from(vec![accent("Plugins  "), dim(p)]));
    let area = centered(f.area(), 92, lines.len() as u16 + 3);
    f.render_widget(Clear, area);
    f.render_widget(
        Paragraph::new(lines).block(panel("help · esc closes", true).padding(ratatui::widgets::Padding::new(2, 2, 1, 0))),
        area,
    );
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tauri::async_runtime::set(tokio::runtime::Handle::current());
    if std::env::var_os("KALYPSO_PORT_BASE").is_none() {
        // SAFETY: first thing in main, before the core starts the threads that read it.
        unsafe { std::env::set_var("KALYPSO_PORT_BASE", "47831") };
    }
    let dir = data_dir();
    log_to_file(&dir.join("logs")); // Before boot: its stderr log would draw over the screen.
    println!("Starting KALYPSO ({})…", dir.display());
    let state = Arc::new(kalypso_lib::boot(&dir).await?);
    let hub = server::Hub::new(state.clone());
    events::spawn_forwarders(hub.clone());
    events::spawn_watchers(hub.clone());
    if let Ok(name) = std::fs::read_to_string(dir.join("tui-theme")) {
        set_theme(name.trim());
    }
    let _ = std::fs::create_dir_all(dir.join("plugins"));
    settings::load(&dir);

    let ns = match env("KALYPSO_NS") {
        Some(ns) => ns,
        None => ipc::ns_list(Core(&state))?.into_iter().next().map(|n| n.id).ok_or("no namespace")?,
    };
    if let Some(key) = env("ANTHROPIC_API_KEY") {
        if !ipc::provider_list(Core(&state), ns.clone())?.iter().any(|p| p.id == "anthropic" && p.connected) {
            let input = serde_json::from_value(serde_json::json!({ "id": "anthropic", "api_key": key }))?;
            ipc::provider_save(Core(&state), ns.clone(), input)?;
        }
    }
    let mut app = App::new(state.clone(), dir, ns.clone());
    app.open(ns)?;
    if settings::on(&settings::AUTOSTART) {
        let (st, ns) = (state.clone(), app.ns.clone());
        tokio::spawn(async move {
            for b in ipc::sandbox_list(Core(&st), ns.clone()).unwrap_or_default() {
                if b.status != "running" {
                    if let Err(e) = ipc::sandbox_start(Core(&st), ns.clone(), b.id).await {
                        tracing::warn!(sandbox = %b.name, error = %e, "could not start at open");
                    }
                }
            }
        });
    }

    let (tx, mut rx) = mpsc::unbounded_channel();
    {
        let tx = tx.clone();
        std::thread::spawn(move || loop {
            // Paused while a sandbox's shell has the terminal, so its keys reach the shell.
            if PAUSED.load(Ordering::SeqCst) || !event::poll(Duration::from_millis(100)).unwrap_or(false) || PAUSED.load(Ordering::SeqCst) {
                if PAUSED.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(50));
                }
                continue;
            }
            let msg = match event::read() {
                // Keys already queued behind this one came faster than anyone types: a paste
                // from a terminal without bracketed paste. Its line breaks mustn't send.
                Ok(Event::Key(k)) if k.kind == KeyEventKind::Press && event::poll(Duration::ZERO).unwrap_or(false) => {
                    let (text, rest) = burst(k);
                    let msgs =
                        // One Enter at the end is a typed command (:servers⏎), not a paste.
                        if text.trim_end_matches('\n').contains('\n') { vec![Msg::Paste(text)] } else { text.chars().map(|c| Msg::Key(typed(c))).collect() };
                    if msgs.into_iter().chain(rest.map(Msg::Key)).any(|m| tx.send(m).is_err()) {
                        return;
                    }
                    continue;
                }
                Ok(Event::Key(k)) if k.kind == KeyEventKind::Press => Msg::Key(k),
                Ok(Event::Resize(..)) => Msg::Redraw,
                Ok(Event::Paste(text)) => Msg::Paste(text),
                Ok(Event::Mouse(m)) if !matches!(m.kind, MouseEventKind::Moved | MouseEventKind::Drag(_)) => Msg::Mouse(m),
                Ok(_) => continue,
                Err(_) => return,
            };
            if tx.send(msg).is_err() {
                return;
            }
        });
    }
    {
        let tx = tx.clone();
        let mut events = hub.subscribe();
        tokio::spawn(async move {
            loop {
                match events.recv().await {
                    Ok(frame) => {
                        if let Ok(v) = serde_json::from_str(&frame) {
                            let _ = tx.send(Msg::Core(v));
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(_) => return,
                }
            }
        });
    }
    {
        let tx = tx.clone();
        tokio::spawn(async move {
            let mut every = tokio::time::interval(Duration::from_millis(90));
            while tx.send(Msg::Tick).is_ok() {
                every.tick().await;
            }
        });
    }

    let mut term = ratatui::init();
    // A paste arrives whole, so its newlines don't send it line by line.
    let _ = ratatui::crossterm::execute!(std::io::stdout(), EnableBracketedPaste);
    if settings::on(&settings::MOUSE) {
        let _ = ratatui::crossterm::execute!(std::io::stdout(), EnableMouseCapture);
    }
    let result = run(&mut term, &mut app, &tx, &mut rx).await;
    app.shell.kill();
    let _ = ratatui::crossterm::execute!(std::io::stdout(), DisableMouseCapture, DisableBracketedPaste);
    ratatui::restore();
    result
}

static PAUSED: AtomicBool = AtomicBool::new(false);

/// Leave the screen to `cmd`, wait for it, and come back. Its exit, as text.
fn hand_over(term: &mut ratatui::DefaultTerminal, cmd: &[String]) -> String {
    PAUSED.store(true, Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(120)); // let the input thread's poll run out
    let _ = ratatui::crossterm::execute!(std::io::stdout(), DisableMouseCapture);
    ratatui::restore();
    println!("\x1b[2mA shell in the sandbox. exit (or ctrl-d) brings you back to kalypso.\x1b[0m");
    let done = std::process::Command::new(&cmd[0]).args(&cmd[1..]).status();
    *term = ratatui::init();
    if settings::on(&settings::MOUSE) {
        let _ = ratatui::crossterm::execute!(std::io::stdout(), EnableMouseCapture);
    }
    let _ = term.clear();
    PAUSED.store(false, Ordering::SeqCst);
    match done {
        Ok(s) => s.code().map_or("ended".into(), |c| format!("exit {c}")),
        Err(e) => e.to_string(),
    }
}

async fn run(
    term: &mut ratatui::DefaultTerminal,
    app: &mut App,
    tx: &mpsc::UnboundedSender<Msg>,
    rx: &mut mpsc::UnboundedReceiver<Msg>,
) -> Result<(), Box<dyn std::error::Error>> {
    loop {
        app.refresh();
        term.draw(|f| app.draw(f))?;
        let Some(msg) = rx.recv().await else { return Ok(()) };
        match msg {
            Msg::Redraw => {}
            Msg::Inside(inside) => {
                app.toast(format!("The terminal box runs in {}'s sandbox now. ctrl-o again: this machine.", inside.name), false);
                app.shell.inside = Some(inside);
                (app.shell.open, app.mode) = (true, Mode::Term);
            }
            Msg::ChatWith(agent, events) => {
                app.chat = Chat::default();
                for (id, kind, text) in events {
                    app.chat.after = id;
                    app.chat.lines.push((kind, text));
                }
                (app.chat.master, app.chat.status, app.chat.with) =
                    (Some(agent.id.clone()), agent.status.clone(), Some(agent.name.clone()));
                (app.page, app.mode) = (0, Mode::Insert);
                app.toast(format!("Talking to {} directly. :kalypso goes back.", agent.name), false);
            }
            Msg::RunShell(cmd) => {
                let code = hand_over(term, &cmd);
                app.toast(format!("Back from the sandbox ({code})"), false);
            }
            Msg::Tick => {
                let expired = app.toast.as_ref().is_some_and(|t| t.2.elapsed() > Duration::from_secs(4));
                let moving = app.chat.busy || app.busy_ops > 0 || app.shell.busy() || (app.page == 0 && app.chat.lines.is_empty());
                app.ticks += 1;
                if expired {
                    app.toast = None;
                } else if !moving && (settings::on(&settings::STILL) || !app.ticks.is_multiple_of(3)) {
                    continue; // Only the shell's glint moves: a frame every ~270 ms is enough.
                }
                app.frame += 1;
            }
            Msg::Core(v) => {
                app.apply(&v);
                if std::mem::take(&mut app.chat.turn_done) && !app.chat.queued.is_empty() {
                    let text = std::mem::take(&mut app.chat.queued).join("\n\n");
                    send_now(app, text, tx);
                }
            }
            Msg::Master(id) => app.chat.master = Some(id),
            Msg::Toast(text, error) => {
                app.busy_ops = app.busy_ops.saturating_sub(1);
                if error {
                    app.chat.busy = false;
                }
                app.stale = [true; PAGES.len()];
                app.toast(text, error);
            }
            Msg::ShellLine(l, err) => app.shell.push(l, err),
            Msg::ShellDone(code) => {
                app.shell.done(code);
                app.plugins = commands::plugins(&app.dir.join("plugins"));
            }
            Msg::Reopen => {
                let ns = app.ns.clone();
                if let Err(e) = app.open(ns) {
                    app.toast(e.to_string(), true);
                }
            }
            Msg::Key(k) => {
                if key(app, k, tx) {
                    return Ok(());
                }
            }
            // Typed into whatever has the keys, one character at a time; line breaks become
            // spaces so a paste never sends before you press enter.
            Msg::Image(Ok(path)) => {
                app.chat.images.push(path);
                let n = app.chat.images.len();
                let c = &mut app.chat.input;
                if !c.is_empty() && !c.ends_with(' ') {
                    c.push(' ');
                }
                c.push_str(&format!("[image {n}] "));
                (app.page, app.mode) = (0, Mode::Insert);
            }
            Msg::Image(Err(e)) => app.toast(e, true),
            Msg::Paste(text) => {
                // Not typing anywhere: a paste is for the chat, as a message.
                if matches!(app.mode, Mode::Normal) && app.overlay.is_none() {
                    (app.page, app.mode) = (0, Mode::Insert);
                }
                for ch in text.replace("\r\n", " ").replace(['\n', '\r'], " ").chars() {
                    let _ = key(app, KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE), tx);
                }
            }
            Msg::Mouse(m) => {
                let size = term.size()?;
                if mouse(app, m, Rect::new(0, 0, size.width, size.height), tx) {
                    return Ok(());
                }
            }
            Msg::Skills(got) => {
                app.busy_ops = app.busy_ops.saturating_sub(1);
                match got {
                    Err(e) => app.toast(e, true),
                    Ok(l) => {
                        let sh = &mut app.shell;
                        sh.open = true;
                        sh.push(format!("── {} {}", l.source, l.sha.get(..8).unwrap_or(&l.sha)), false);
                        let readme: Vec<&str> = l.readme.lines().collect();
                        for line in readme.iter().take(30) {
                            sh.push(line.to_string(), false);
                        }
                        if readme.len() > 30 {
                            sh.push(format!("… {} more lines of README", readme.len() - 30), false);
                        }
                        for k in &l.skills {
                            sh.push(format!("• {}  {}  ({} files)", k.name, short(&k.description, 80), k.files.len() + 1), false);
                        }
                        for why in &l.skipped {
                            sh.push(format!("✗ {why}"), true);
                        }
                        let none = l.skills.is_empty();
                        app.lookup = Some(*l);
                        if none {
                            app.toast("No skill to install there.".into(), true);
                        } else {
                            pick(app, "skill-pick");
                        }
                    }
                }
            }
            Msg::SkillUpdates(got) => {
                app.busy_ops = app.busy_ops.saturating_sub(1);
                match got {
                    Err(e) => app.toast(e, true),
                    Ok(list) => {
                        let sh = &mut app.shell;
                        sh.open = true;
                        sh.push(
                            format!("── {} skill(s) with a newer version", list.iter().filter(|u| u.problem.is_empty()).count()),
                            false,
                        );
                        for u in &list {
                            if !u.problem.is_empty() {
                                sh.push(format!("✗ {}: {}", u.name, u.problem), true);
                                continue;
                            }
                            let (gone, new) = changed_lines(&u.content, &u.next);
                            let files = if u.files.is_empty() { String::new() } else { format!(", files: {}", u.files.join(" ")) };
                            sh.push(format!("• {}  SKILL.md +{new} −{gone} lines{files}", u.name), false);
                        }
                        if list.iter().any(|u| u.problem.is_empty()) {
                            sh.push(":skill-update picks one or all".into(), false);
                        }
                        app.updates = list;
                    }
                }
            }
            Msg::Models(id, got) => {
                app.busy_ops = app.busy_ops.saturating_sub(1);
                match got {
                    Ok(list) => {
                        app.models.models.insert(id, list);
                    }
                    Err(e) => app.toast(e, true),
                }
                // A picker waiting on these lists opens once the last one is in.
                if app.busy_ops == 0 && app.overlay.is_none() && !app.models.names().is_empty() {
                    if let Some(cmd) = app.pick_after.take() {
                        pick(app, cmd);
                    }
                }
            }
        }
    }
}

/// Handle a key; true quits.
fn key(app: &mut App, k: KeyEvent, tx: &mpsc::UnboundedSender<Msg>) -> bool {
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    match k.code {
        // ctrl-c first stops what's running (the terminal box's command, then kalypso's work);
        // after that, ctrl-c or ctrl-d asks before leaving, and the same key again leaves.
        KeyCode::Char('c' | 'd') if ctrl => {
            let quitting = matches!(app.overlay, Some(Overlay::Quit));
            if k.code == KeyCode::Char('c') && !quitting && app.shell.kill() {
                return false;
            }
            if k.code == KeyCode::Char('c') && !quitting && app.chat.busy {
                if let Some(id) = app.chat.master.clone() {
                    let (st, ns, tx) = (app.state.clone(), app.ns.clone(), tx.clone());
                    tokio::spawn(async move {
                        if let Err(e) = ipc::agent_interrupt(Core(&st), ns, id).await {
                            let _ = tx.send(Msg::Toast(e.to_string(), true));
                        }
                    });
                }
                (app.chat.busy, app.chat.since) = (false, None);
                app.toast("Stopped kalypso. ctrl-c again to leave.".into(), false);
                return false;
            }
            if matches!(app.overlay, Some(Overlay::Quit)) || !settings::on(&settings::ASK_TO_LEAVE) {
                return true;
            }
            app.overlay = Some(Overlay::Quit);
            return false;
        }
        KeyCode::Char('o') if ctrl => {
            if app.shell.inside.take().is_some() {
                app.toast("The terminal box runs on this machine again.".into(), false);
                return false;
            }
            // The sandbox of whoever chat talks to: kalypso, or the agent picked with c on Crew.
            let (st, ns, tx, who) = (app.state.clone(), app.ns.clone(), tx.clone(), app.chat.master.clone());
            app.toast("Opening the sandbox…".into(), false);
            tokio::spawn(async move {
                let got = async {
                    let a = match who {
                        Some(id) => kalypso_lib::agent::get(&st.db, &ns, &id)?,
                        None => ipc::master_ensure(Core(&st), ns.clone(), None).await?,
                    };
                    let sb = a
                        .sandbox_id
                        .clone()
                        .ok_or_else(|| kalypso_lib::error::KalypsoError::Invalid(format!("{} has no sandbox", a.name)))?;
                    if kalypso_lib::sandbox::get(&st.db, &ns, &sb)?.status != "running" {
                        ipc::sandbox_start(Core(&st), ns.clone(), sb.clone()).await?;
                    }
                    let run = ipc::sandbox_shell_command(Core(&st), ns.clone(), sb.clone(), shell::SCRIPT.into(), false).await?;
                    let tty = ipc::sandbox_shell_command(Core(&st), ns, sb, shell::SCRIPT.into(), true).await?;
                    Ok::<_, kalypso_lib::error::KalypsoError>(shell::Inside { name: a.name, run, tty, cwd: "/work".into() })
                }
                .await;
                let _ = tx.send(match got {
                    Ok(i) => Msg::Inside(i),
                    Err(e) => Msg::Toast(e.to_string(), true),
                });
            });
            return false;
        }
        KeyCode::Char('t') if ctrl => {
            // Closed: open it and type there. Typing there: hide it. Open: type there.
            if app.shell.open && app.mode == Mode::Term {
                app.shell.open = false;
                app.mode = Mode::Normal;
            } else {
                app.shell.open = true;
                app.mode = Mode::Term;
            }
            return false;
        }
        _ => {}
    }

    // The new-policy form takes the keys while it's up; esc drops it.
    if app.overlay.is_none() && app.mode != Mode::Command {
        if let Some(form) = app.policy_form.as_mut() {
            let done = form.key(&k);
            match done {
                form::Done::Nothing if !form.hidden => {}
                form::Done::Submit(a) => {
                    app.policy_form = None;
                    act(app, pages::Policies::submitted(&a), tx);
                }
                _ => app.policy_form = None,
            }
            return false;
        }
    }

    // A question takes the keys while it's up.
    if app.overlay.is_none() && app.mode != Mode::Command && app.form.as_ref().is_some_and(|f| !f.hidden) {
        let form = app.form.as_mut().unwrap();
        let reply = match form.key(&k) {
            form::Done::Nothing => return false,
            form::Done::Submit(a) => Some(a),
            form::Done::Cancel => None,
        };
        let id = form.asked.id.clone();
        app.form = None;
        if let Err(e) = kalypso_lib::questions::answer(&app.ns, &id, reply) {
            app.toast(e.to_string(), true);
        }
        app.questions_changed();
        return false;
    }

    if matches!(app.overlay, Some(Overlay::Quit)) {
        app.overlay = None;
        return matches!(k.code, KeyCode::Enter | KeyCode::Char('y' | 'Y'));
    }

    // An overlay takes every key until it closes.
    if let Some(overlay) = app.overlay.take() {
        overlay_key(app, overlay, k, tx);
        return false;
    }

    match k.code {
        KeyCode::Char('p') if ctrl && app.mode != Mode::Command && app.overlay.is_none() => {
            pick(app, "ns");
            return false;
        }
        KeyCode::Char(c @ ('y' | 'n')) if ctrl && app.mode != Mode::Command => {
            if let Some(a) = app.approvals.first() {
                let id = s(a, "id").to_string();
                decide(app, id, c == 'y', false);
            }
            return false;
        }
        _ => {}
    }

    match app.mode {
        Mode::Command => command_key(app, k, tx),
        Mode::Insert => insert_key(app, k, tx),
        Mode::Normal => normal_key(app, k, tx),
        Mode::Term => {
            let sh = &mut app.shell;
            match k.code {
                KeyCode::Esc => app.mode = Mode::Normal,
                KeyCode::Enter => sh.submit(tx),
                KeyCode::Backspace => {
                    sh.input.pop();
                }
                KeyCode::Up => sh.recall(true),
                KeyCode::Down => sh.recall(false),
                KeyCode::PageUp => sh.back = sh.back.saturating_add(5),
                KeyCode::PageDown => sh.back = sh.back.saturating_sub(5),
                KeyCode::Char('w') if k.modifiers.contains(KeyModifiers::CONTROL) => delete_word(&mut sh.input),
                KeyCode::Char('u') if k.modifiers.contains(KeyModifiers::CONTROL) => sh.input.clear(),
                KeyCode::Char('l') if k.modifiers.contains(KeyModifiers::CONTROL) => sh.clear(),
                KeyCode::Char(c) if !k.modifiers.contains(KeyModifiers::CONTROL) => sh.input.push(c),
                _ => {}
            }
            false
        }
    }
}

fn overlay_key(app: &mut App, overlay: Overlay, k: KeyEvent, tx: &mpsc::UnboundedSender<Msg>) {
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    match overlay {
        Overlay::Help | Overlay::Quit => {}
        Overlay::Settings(mut filter, mut sel) => {
            let rows = settings_rows(app, &filter);
            let n = rows.len().max(1);
            match k.code {
                KeyCode::Esc => return,
                KeyCode::Up | KeyCode::BackTab => sel = (sel + n - 1) % n,
                KeyCode::Char('k' | 'p') if ctrl => sel = (sel + n - 1) % n,
                KeyCode::Down | KeyCode::Tab => sel = (sel + 1) % n,
                KeyCode::Char('j' | 'n') if ctrl => sel = (sel + 1) % n,
                KeyCode::Char('u') if ctrl => (filter, sel) = (String::new(), 0),
                KeyCode::Backspace => {
                    filter.pop();
                    sel = 0;
                }
                KeyCode::Enter => {
                    let Some(row) = rows.get(sel) else { return app.overlay = Some(Overlay::Settings(filter, sel)) };
                    match row.change {
                        settings::Change::Pick(cmd @ ("embeddings" | "planner" | "escalation")) => return pick_model(app, cmd, tx),
                        settings::Change::Turns => {
                            let now = kalypso_lib::task::harness_settings(&app.state.db, &app.ns).max_turns.to_string();
                            return app.overlay = Some(Overlay::Prompt(Ask::Turns, now));
                        }
                        settings::Change::Pick(cmd) => return pick(app, cmd),
                        settings::Change::Budget => return app.overlay = Some(Overlay::Prompt(Ask::Budget, String::new())),
                        _ => {
                            let key = row.key;
                            if let Err(e) = settings::apply(app, key) {
                                app.toast(e, true);
                            }
                            app.stats.stale = true;
                        }
                    }
                }
                KeyCode::Char(c) if !ctrl => {
                    filter.push(c);
                    sel = 0;
                }
                _ => {}
            }
            app.overlay = Some(Overlay::Settings(filter, sel));
        }
        Overlay::Pick(mut p) => {
            let len = p.shown().len();
            match k.code {
                KeyCode::Esc => {
                    set_theme(p.was);
                    return;
                }
                KeyCode::Enter => {
                    let Some(v) = p.shown().get(p.sel).map(|v| v.to_string()) else { return };
                    set_theme(p.was); // :theme saves the pick itself.
                    command(app, &format!("{} {v}", p.cmd), tx);
                    return;
                }
                KeyCode::Up | KeyCode::BackTab => p.sel = (p.sel + len.max(1) - 1) % len.max(1),
                KeyCode::Char('k' | 'p') if ctrl => p.sel = (p.sel + len.max(1) - 1) % len.max(1),
                KeyCode::Down | KeyCode::Tab => p.sel = (p.sel + 1) % len.max(1),
                KeyCode::Char('j' | 'n') if ctrl => p.sel = (p.sel + 1) % len.max(1),
                KeyCode::Char('u') if ctrl => {
                    p.filter.clear();
                    p.sel = 0;
                }
                KeyCode::Backspace => {
                    p.filter.pop();
                    p.sel = 0;
                }
                KeyCode::Char(c) if !ctrl => {
                    p.filter.push(c);
                    p.sel = 0;
                }
                _ => {}
            }
            // Themes show as you move.
            if p.cmd == "theme" {
                if let Some(v) = p.shown().get(p.sel) {
                    set_theme(v);
                }
            }
            app.overlay = Some(Overlay::Pick(p));
        }
        Overlay::Prompt(ask, mut text) => match k.code {
            KeyCode::Esc => {}
            // The check is optional: an empty one adds the task without it.
            KeyCode::Enter if matches!(ask, Ask::TaskCheck { .. }) => {
                let Ask::TaskCheck { agent, title } = ask else { unreachable!() };
                let verify = Some(text.trim().to_string()).filter(|v| !v.is_empty());
                spawn_op(app, Op::TaskCreate { agent, title, verify }, tx);
            }
            KeyCode::Enter if matches!(ask, Ask::ForkCap { .. }) => {
                let Ask::ForkCap { agent, at } = ask else { unreachable!() };
                let typed = text.trim().trim_start_matches('$');
                let budget = match typed.parse::<f64>() {
                    _ if typed.is_empty() => None,
                    Ok(d) if d > 0.0 => Some((d * 1_000_000.0).round() as i64),
                    _ => {
                        app.toast("Type a cap in dollars, more than 0, or leave it empty.".into(), true);
                        app.overlay = Some(Overlay::Prompt(Ask::ForkCap { agent, at }, text));
                        return;
                    }
                };
                spawn_op(app, Op::Fork { agent, at, budget }, tx);
            }
            // The ref is optional: empty is the default branch.
            KeyCode::Enter if matches!(ask, Ask::SkillRef { .. }) => {
                let Ask::SkillRef { source } = ask else { unreachable!() };
                app.busy_ops += 1;
                app.toast(format!("Looking in {source}…"), false);
                let tx = tx.clone();
                tokio::spawn(async move {
                    let got = ipc::skill_lookup(source, text.trim().to_string()).await.map(Box::new).map_err(|e| e.to_string());
                    let _ = tx.send(Msg::Skills(got));
                });
            }
            KeyCode::Enter if !text.trim().is_empty() => {
                let op = match ask {
                    Ask::NewTask { agent } => {
                        app.overlay = Some(Overlay::Prompt(Ask::TaskCheck { agent, title: text }, String::new()));
                        return;
                    }
                    Ask::TaskCheck { .. } | Ask::ForkCap { .. } | Ask::SkillRef { .. } => unreachable!("handled above"),
                    Ask::SkillSource => {
                        app.overlay = Some(Overlay::Prompt(Ask::SkillRef { source: text.trim().to_string() }, String::new()));
                        return;
                    }
                    Ask::ImportKey { hosts } => Op::ServerAdd { hosts, key: Some(text.trim().to_string()) },
                    Ask::ImportFile => {
                        let path = text.trim();
                        let path = match path.strip_prefix("~/") {
                            Some(rest) => std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default().join(rest),
                            None => PathBuf::from(path),
                        };
                        let found = std::fs::read_to_string(&path).map_err(|e| e.to_string()).and_then(|t| {
                            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                            if name.ends_with(".csv") {
                                kalypso_lib::servers::parse_csv(&t).map_err(|e| e.to_string())
                            } else if name == "config" {
                                Ok(kalypso_lib::servers::parse_ssh_config(&t))
                            } else {
                                kalypso_lib::servers::parse_ansible(&t).map_err(|e| e.to_string())
                            }
                        });
                        match found {
                            Ok(f) if f.is_empty() => app.toast(format!("{} names no hosts", path.display()), true),
                            Ok(f) => {
                                let have: Vec<String> = ipc::server_list(Core(&app.state), app.ns.clone())
                                    .unwrap_or_default()
                                    .into_iter()
                                    .map(|s| s.name)
                                    .collect();
                                app.found = f.into_iter().filter(|h| !have.contains(&h.name)).collect();
                                if app.found.is_empty() {
                                    app.toast("Every host in it is already added.".into(), false);
                                } else {
                                    pick(app, "import");
                                }
                            }
                            Err(e) => app.toast(e, true),
                        }
                        return;
                    }
                    Ask::SendBack { id } => Op::TaskReview { id, approve: false, note: text },
                    Ask::RunPlaybook { source, name } => Op::PlaybookStart { source, name, request: text },
                    Ask::ProviderKey { id, .. } => Op::ProviderKey { id, key: text.trim().to_string() },
                    Ask::SecretName => {
                        let name = text.trim().to_string();
                        if !name.is_empty() {
                            app.overlay = Some(Overlay::Prompt(Ask::SecretValue { name }, String::new()));
                        }
                        return;
                    }
                    Ask::SecretValue { name } => Op::SecretSet { key: name, value: text },
                    Ask::Turns => {
                        let set = match text.trim().parse::<u32>() {
                            Ok(n) if n <= 1000 => settings::set_harness(app, |h| h.max_turns = n).map(|_| n),
                            _ => Err("Type a whole number of turns, 0 to 1000.".to_string()),
                        };
                        match set {
                            Ok(0) => app.toast("Each agent keeps its own turn limit".into(), false),
                            Ok(n) => app.toast(format!("An attempt may take {n} turns"), false),
                            Err(e) => app.toast(e, true),
                        }
                        return;
                    }
                    Ask::Budget => {
                        match settings::set_budget(app, &text) {
                            Ok(m) => app.toast(m, false),
                            Err(e) => app.toast(e, true),
                        }
                        app.stats.stale = true;
                        return;
                    }
                };
                spawn_op(app, op, tx);
            }
            KeyCode::Backspace => {
                text.pop();
                app.overlay = Some(Overlay::Prompt(ask, text));
            }
            KeyCode::Char(c) if !ctrl => {
                text.push(c);
                app.overlay = Some(Overlay::Prompt(ask, text));
            }
            _ => app.overlay = Some(Overlay::Prompt(ask, text)),
        },
    }
}

/// What the `:` line suggests now: (completion, its arguments and help).
fn suggested(app: &App) -> Vec<(String, String)> {
    if app.cmdline.starts_with('!') {
        return Vec::new();
    }
    commands::suggest(app.cmdline.trim_start_matches(':'), &app.plugins, &app.books.names(), &app.namespaces, &app.models.names())
}

fn command_key(app: &mut App, k: KeyEvent, tx: &mpsc::UnboundedSender<Msg>) -> bool {
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    let list = suggested(app);
    let n = list.len();
    match k.code {
        KeyCode::Esc => app.mode = Mode::Normal,
        // Move through the suggestions; with none, Up and Down walk the history.
        KeyCode::Down | KeyCode::Tab if n > 0 => app.csel = (app.csel + 1) % n,
        KeyCode::Char('j' | 'n') if ctrl && n > 0 => app.csel = (app.csel + 1) % n,
        KeyCode::Up | KeyCode::BackTab if n > 0 => app.csel = (app.csel + n - 1) % n,
        KeyCode::Char('k' | 'p') if ctrl && n > 0 => app.csel = (app.csel + n - 1) % n,
        KeyCode::Up if app.hist > 0 => {
            app.hist -= 1;
            app.cmdline = app.history[app.hist].clone();
        }
        KeyCode::Down => {
            app.hist = (app.hist + 1).min(app.history.len());
            app.cmdline = app.history.get(app.hist).cloned().unwrap_or_default();
        }
        // Take the highlighted suggestion into the line, to add to it.
        KeyCode::Right => {
            if let Some((cmd, _)) = list.get(app.csel) {
                app.cmdline = format!("{cmd} ");
                app.csel = 0;
            }
        }
        KeyCode::Enter => {
            let typed = app.cmdline.trim().to_string();
            let mut line = match list.get(app.csel.min(n.saturating_sub(1))) {
                Some((cmd, _)) if n > 0 => cmd.clone(),
                _ => typed.clone(),
            };
            // What's typed wins when it's a whole command itself (`:model`, not `models`), or goes
            // further than the suggestion (`:task fix the tests`).
            if list.iter().any(|(c, _)| *c == typed) || (typed.len() > line.len() && typed.starts_with(&line)) {
                line = typed;
            }
            // A command that needs words of its own waits for them.
            let wants_words = commands::COMMANDS
                .iter()
                .any(|c| c.name == line && c.args.starts_with('<') && !matches!(c.name, "theme" | "ns" | "model" | "run"));
            if wants_words {
                app.cmdline = format!("{line} ");
                app.csel = 0;
                return false;
            }
            app.mode = Mode::Normal;
            app.cmdline.clear();
            app.csel = 0;
            if !line.is_empty() {
                app.history.retain(|h| *h != line);
                app.history.push(line.clone());
                app.hist = app.history.len();
                return command(app, &line, tx);
            }
        }
        KeyCode::Backspace => {
            app.csel = 0;
            if app.cmdline.pop().is_none() {
                app.mode = Mode::Normal;
            }
        }
        KeyCode::Char('w') if ctrl => delete_word(&mut app.cmdline),
        KeyCode::Char('u') if ctrl => app.cmdline.clear(),
        KeyCode::Char(c) if !ctrl => {
            app.cmdline.push(c);
            app.csel = 0;
        }
        _ => {}
    }
    false
}

fn insert_key(app: &mut App, k: KeyEvent, tx: &mpsc::UnboundedSender<Msg>) -> bool {
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    let c = &mut app.chat;
    match k.code {
        KeyCode::Esc => app.mode = Mode::Normal,
        KeyCode::Backspace => {
            c.input.pop();
        }
        KeyCode::Char('w') if ctrl => delete_word(&mut c.input),
        KeyCode::Char('u') if ctrl => c.input.clear(),
        // `/theme ocean` or `:theme ocean` runs here; other /commands (/usage) go to kalypso.
        KeyCode::Enter if local_command(&c.input, &app.plugins).is_some() => {
            let line = local_command(&std::mem::take(&mut c.input), &app.plugins).unwrap_or_default();
            let quit = command(app, &line, tx);
            if app.page != 0 {
                app.mode = Mode::Normal;
            }
            return quit;
        }
        KeyCode::Enter if !c.input.trim().is_empty() => {
            let text = std::mem::take(&mut c.input);
            // While it works, hold the message: what piles up goes in as one when the turn ends.
            if c.busy {
                c.queued.push(text);
                c.back = 0;
                return false;
            }
            send_now(app, text, tx);
        }
        // A picture on the clipboard (a screenshot): Alt+V as in Claude Code, or Ctrl+V when the
        // terminal passes it on because there's no text to paste.
        KeyCode::Char('v') if ctrl || k.modifiers.contains(KeyModifiers::ALT) => {
            let (dir, tx) = (data_dir().join("pastes"), tx.clone());
            tokio::task::spawn_blocking(move || {
                let _ = tx.send(Msg::Image(clipboard_image(&dir)));
            });
            app.toast("Taking the picture from the clipboard…".into(), false);
        }
        KeyCode::Char(n @ '1'..='4') if c.input.is_empty() && c.lines.is_empty() && c.pending.is_none() => {
            c.input = STARTERS[n as usize - '1' as usize].to_string();
        }
        KeyCode::Char(ch) if !ctrl => c.input.push(ch),
        _ => {}
    }
    false
}

fn normal_key(app: &mut App, k: KeyEvent, tx: &mpsc::UnboundedSender<Msg>) -> bool {
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    let g = std::mem::take(&mut app.pending_g);
    match k.code {
        KeyCode::Char(':') => {
            app.mode = Mode::Command;
            app.cmdline.clear();
        }
        KeyCode::Char('!') => {
            app.mode = Mode::Command;
            app.cmdline = "!".into();
        }
        KeyCode::Char('?') => app.overlay = Some(Overlay::Help),
        KeyCode::Char(',') => app.overlay = Some(Overlay::Settings(String::new(), 0)),
        KeyCode::Tab | KeyCode::Char('L') => app.page = (app.page + 1) % PAGES.len(),
        KeyCode::BackTab | KeyCode::Char('H') => app.page = (app.page + PAGES.len() - 1) % PAGES.len(),
        KeyCode::Char(c @ '1'..='9') => app.page = c as usize - '1' as usize,
        KeyCode::Char('0') => app.page = VAULT,
        KeyCode::Char('i' | 'a') | KeyCode::Enter if app.page == 0 => app.mode = Mode::Insert,
        _ if app.page == 0 => {
            let c = &mut app.chat;
            match k.code {
                KeyCode::Char('j') | KeyCode::Down => c.back = c.back.saturating_sub(1),
                KeyCode::Char('k') | KeyCode::Up => c.back = c.back.saturating_add(1),
                KeyCode::Char('u') if ctrl => c.back = c.back.saturating_add(12),
                KeyCode::PageDown => c.back = c.back.saturating_sub(24),
                KeyCode::PageUp => c.back = c.back.saturating_add(24),
                KeyCode::Char('G') => c.back = 0,
                KeyCode::Char('g') if g => c.back = u16::MAX,
                KeyCode::Char('g') => app.pending_g = true,
                _ => {}
            }
        }
        _ => {
            let (st, ns) = (app.state.clone(), app.ns.clone());
            let out = match app.page {
                1 => app.crew.key(&k, &st, &ns),
                2 => app.board.key(&k, first_worker(app)),
                3 => app.books.key(&k, &st, &ns),
                4 => app.inbox.key(&k, &app.approvals, &st, &ns),
                5 => app.boxes.key(&k),
                PROOFS => app.proofs.key(&k),
                MODELS => app.models.key(&k),
                VAULT => app.vault.key(&k),
                SERVERS => app.servers.key(&k),
                POLICIES => app.policies.key(&k, &app.approvals),
                _ => Out::None,
            };
            act(app, out, tx);
        }
    }
    false
}

/// The settings whose label has `filter` in it.
fn settings_rows(app: &App, filter: &str) -> Vec<settings::Row> {
    let f = filter.to_lowercase();
    settings::rows(app).into_iter().filter(|r| r.label.to_lowercase().contains(&f) || r.value.to_lowercase().contains(&f)).collect()
}

/// Open the picker for `cmd`'s values, on the one in use.
fn pick(app: &mut App, cmd: &str) {
    let (cmd, items, now): (&'static str, Vec<String>, String) = match cmd {
        "theme" => ("theme", THEMES.iter().map(|t| t.name.to_string()).collect(), th().name.into()),
        "ns" => ("ns", app.namespaces.clone(), app.ns.clone()),
        "model" => ("model", app.models.names(), app.models.current.clone()),
        "agent-model" => ("agent-model", app.models.names(), String::new()),
        "talk" => {
            let agents = kalypso_lib::agent::list(&app.state.db, &app.ns).unwrap_or_default();
            let names = std::iter::once("kalypso".to_string()).chain(agents.into_iter().filter(|a| !a.master).map(|a| a.name)).collect();
            ("talk", names, app.chat.with.clone().unwrap_or_else(|| "kalypso".into()))
        }
        "planner" | "escalation" => {
            let h = kalypso_lib::task::harness_settings(&app.state.db, &app.ns);
            let (cmd, empty, now) = if cmd == "planner" {
                ("planner", settings::OWN_MODEL, h.planner_model)
            } else {
                ("escalation", settings::NO_ESCALATION, h.escalation_model)
            };
            let mut items = vec![empty.to_string()];
            items.extend(app.models.names());
            if !now.is_empty() && !items.contains(&now) {
                items.push(now.clone());
            }
            (cmd, items, if now.is_empty() { empty.into() } else { now })
        }
        "import" => {
            let mut items = vec![format!("{ALL} {} hosts", app.found.len())];
            items.extend(app.found.iter().map(|h| {
                let user = if h.user.is_empty() { "?" } else { h.user.as_str() };
                let tags = if h.tags.is_empty() { String::new() } else { format!("  [{}]", h.tags.join(" ")) };
                format!("{}  {user}@{}:{}{tags}", h.name, h.host, h.port)
            }));
            ("import", items, String::new())
        }
        "skill-pick" => {
            let skills = app.lookup.as_ref().map(|l| l.skills.as_slice()).unwrap_or_default();
            let mut items = vec![format!("{ALL} {} skills", skills.len())];
            items.extend(skills.iter().map(|k| format!("{}  {}", k.name, short(&k.description, 50))));
            ("skill-pick", items, String::new())
        }
        "skill-update" => {
            let ok: Vec<String> = app.updates.iter().filter(|u| u.problem.is_empty()).map(|u| u.name.clone()).collect();
            let items = std::iter::once(format!("{ALL} {} skills", ok.len())).chain(ok).collect();
            ("skill-update", items, String::new())
        }
        "embeddings" => {
            let mut items: Vec<String> = app
                .models
                .models
                .iter()
                .filter(|(p, _)| p.as_str() != "anthropic")
                .flat_map(|(p, ms)| ms.iter().filter(|m| m.to_lowercase().contains("embed")).map(move |m| format!("{p}/{m}")))
                .collect();
            items.sort();
            items.insert(0, LOCAL_EMBED.into());
            let now = ipc::chat_settings_get(Core(&app.state), app.ns.clone()).map(|c| c.embeddings).unwrap_or_default();
            if !now.is_empty() && !items.contains(&now) {
                items.push(now.clone());
            }
            ("embeddings", items, if now.is_empty() { LOCAL_EMBED.into() } else { now })
        }
        _ => ("run", app.books.names(), String::new()),
    };
    let sel = items.iter().position(|i| *i == now).unwrap_or(0);
    app.overlay = Some(Overlay::Pick(Pick { cmd, items, filter: String::new(), sel, was: th().name }));
}

/// The picker row that takes every item.
const ALL: &str = "* all";

/// Lines only in `old` and only in `new`: a short diff summary.
fn changed_lines(old: &str, new: &str) -> (usize, usize) {
    let (a, b): (std::collections::HashSet<&str>, std::collections::HashSet<&str>) = (old.lines().collect(), new.lines().collect());
    (a.difference(&b).count(), b.difference(&a).count())
}

/// The memory recall model that runs on this computer, in the picker.
const LOCAL_EMBED: &str = "on this computer";

/// Pick the user message an agent's fork ends with: the whole conversation first, then the latest.
fn fork_pick(app: &mut App, id: String) {
    let turns = match ipc::agent_session_turns(Core(&app.state), app.ns.clone(), id.clone()) {
        Ok(t) => t,
        Err(e) => return app.toast(e.to_string(), true),
    };
    let mut items = vec!["whole conversation".to_string()];
    items.extend(turns.iter().rev().map(|t| format!("#{} {}", t.seq, short(&t.text.replace('\n', " "), 70))));
    app.fork_of = Some(id);
    app.overlay = Some(Overlay::Pick(Pick { cmd: "fork", items, filter: String::new(), sel: 0, was: th().name }));
}

/// An agent's conversation over its last runs, oldest first. Each start or restart is a new run,
/// so the latest alone comes up empty after a restart; runs that only crashed (no message in or
/// out) are skipped, except the latest, so a crash loop doesn't push the conversation away.
fn history(st: &AppState, ns: &str, id: &str) -> kalypso_lib::error::Result<Vec<(i64, String, String)>> {
    let mut runs = Vec::new();
    let mut shown = 0;
    for (i, run) in ipc::agent_runs(Core(st), ns.into(), id.into(), Some(200))?.into_iter().enumerate() {
        let events: Vec<_> = ipc::agent_events(Core(st), ns.into(), run.id, None)?.into_iter().map(|e| (e.id, e.kind, e.text)).collect();
        if i > 0 && !events.iter().any(|(_, k, _)| matches!(k.as_str(), "input" | "text" | "result")) {
            continue;
        }
        shown += events.len();
        runs.push(events);
        if runs.len() >= 10 || shown >= 400 {
            break;
        }
    }
    Ok(runs.into_iter().rev().flatten().collect())
}

/// Talk to an agent directly in Chat (`None`: kalypso again), with its latest run's transcript.
fn chat_with(app: &mut App, id: Option<String>, tx: &mpsc::UnboundedSender<Msg>) {
    let Some(id) = id else {
        let ns = app.ns.clone();
        if let Err(e) = app.open(ns) {
            return app.toast(e.to_string(), true);
        }
        (app.page, app.mode) = (0, Mode::Insert);
        return app.toast("Talking to kalypso.".into(), false);
    };
    let (st, ns, tx) = (app.state.clone(), app.ns.clone(), tx.clone());
    tokio::spawn(async move {
        let got = (|| {
            let a = kalypso_lib::agent::get(&st.db, &ns, &id)?;
            let events = history(&st, &ns, &id)?;
            Ok::<_, kalypso_lib::error::KalypsoError>(Msg::ChatWith(Box::new(a), events))
        })();
        let _ = tx.send(got.unwrap_or_else(|e| Msg::Toast(e.to_string(), true)));
    });
}

/// Open a model picker over every connected provider's models, listing them first if needed.
fn pick_model(app: &mut App, cmd: &'static str, tx: &mpsc::UnboundedSender<Msg>) {
    let (st, ns) = (app.state.clone(), app.ns.clone());
    if let Err(e) = app.models.load(&st, &ns) {
        return app.toast(e.to_string(), true);
    }
    let missing: Vec<String> = app.models.connected().into_iter().filter(|p| !app.models.models.contains_key(p)).collect();
    if missing.is_empty() {
        if app.models.names().is_empty() {
            app.page = MODELS;
            return app.toast("No provider is connected yet: pick one here and press n to add its key.".into(), true);
        }
        return pick(app, cmd);
    }
    app.pick_after = Some(cmd);
    app.toast("Listing the models…".into(), false);
    for id in missing {
        act(app, pages::Out::Models(id), tx);
    }
}

/// A chat line that is one of this app's commands: `/name …` or `:name …`, without the mark.
fn local_command(input: &str, plugins: &[String]) -> Option<String> {
    let rest = input.strip_prefix('/').or_else(|| input.strip_prefix(':'))?.trim();
    let head = rest.split_whitespace().next()?;
    let known = commands::COMMANDS.iter().any(|c| c.name == head)
        || plugins.iter().any(|p| p == head)
        || matches!(head, "q" | "q!" | "qa" | "wq" | "h" | "keys" | "set" | "config");
    known.then(|| rest.to_string())
}

/// The mouse: the wheel scrolls, a click picks a tab, a row, or starts writing. True quits.
fn mouse(app: &mut App, m: MouseEvent, area: Rect, tx: &mpsc::UnboundedSender<Msg>) -> bool {
    if app.overlay.is_some() || app.mode == Mode::Command {
        if matches!(m.kind, MouseEventKind::Down(_)) && matches!(app.overlay, Some(Overlay::Help)) {
            app.overlay = None;
        }
        return false;
    }
    let term = if app.shell.open { (area.height / 3).clamp(6, 14) } else { 0 };
    let side = sidebar(area.width);
    let body = Rect { x: side + 1, y: 1, width: area.width.saturating_sub(side + 2), height: area.height.saturating_sub(2 + term) };
    let (x, y) = (m.column, m.row);
    let arrow = |code| KeyEvent::new(code, KeyModifiers::NONE);
    match m.kind {
        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
            let up = m.kind == MouseEventKind::ScrollUp;
            if app.page == 0 {
                let c = &mut app.chat;
                c.back = if up { c.back.saturating_add(3) } else { c.back.saturating_sub(3) };
                return false;
            }
            let mode = std::mem::replace(&mut app.mode, Mode::Normal);
            let quit = normal_key(app, arrow(if up { KeyCode::Up } else { KeyCode::Down }), tx);
            app.mode = mode;
            quit
        }
        MouseEventKind::Down(MouseButton::Left) => {
            if x < side {
                if let Some(i) = y.checked_sub(NAV_TOP).map(usize::from).filter(|i| *i < PAGES.len()) {
                    app.page = i;
                    app.mode = if i == 0 { Mode::Insert } else { Mode::Normal };
                }
                return false;
            }
            if !(body.y..body.bottom()).contains(&y) {
                return false;
            }
            // Rows start under the panel's top border.
            let row = (y - body.y).saturating_sub(1) as usize;
            let (st, ns) = (app.state.clone(), app.ns.clone());
            match app.page {
                0 => app.mode = Mode::Insert,
                1 => app.crew.click(row, &st, &ns),
                2 => app.board.click(x.saturating_sub(body.x), body.width),
                3 => app.books.click(row),
                4 => app.inbox.click(row, app.approvals.len() + usize::MAX / 2),
                5 => app.boxes.click(row.saturating_sub(2)),
                PROOFS => app.proofs.click(row),
                MODELS => app.models.click(row),
                VAULT => app.vault.click(row),
                SERVERS => app.servers.click(row),
                POLICIES => app.policies.click(row),
                _ => {}
            }
            false
        }
        _ => false,
    }
}

fn act(app: &mut App, out: Out, tx: &mpsc::UnboundedSender<Msg>) {
    match out {
        Out::None => {}
        Out::Op(op) => spawn_op(app, op, tx),
        Out::Ask(ask) => app.overlay = Some(Overlay::Prompt(ask, String::new())),
        Out::Decide { id, approve, remember } => decide(app, id, approve, remember),
        Out::Toast(t) => app.toast(t, false),
        Out::SandboxShell { id, start } => {
            let (st, ns, tx) = (app.state.clone(), app.ns.clone(), tx.clone());
            app.toast("Opening the shell…".into(), false);
            tokio::spawn(async move {
                let got = async {
                    if start {
                        ipc::sandbox_start(Core(&st), ns.clone(), id.clone()).await?;
                    }
                    ipc::sandbox_shell_command(Core(&st), ns, id, kalypso_lib::sandbox::LOGIN_SHELL.into(), true).await
                }
                .await;
                let _ = tx.send(match got {
                    Ok(cmd) => Msg::RunShell(cmd),
                    Err(e) => Msg::Toast(e.to_string(), true),
                });
            });
        }
        Out::ChatWith(id) => chat_with(app, Some(id), tx),
        Out::Fork(id) => fork_pick(app, id),
        Out::Compare(id) => match ipc::agent_fork_transcripts(Core(&app.state), app.ns.clone(), id) {
            Ok(t) => {
                app.shell.open = true;
                for (who, lines) in [("parent", &t.parent), ("fork", &t.fork)] {
                    app.shell.push(format!("── {who}, since the fork ──"), false);
                    if lines.is_empty() {
                        app.shell.push("  nothing since the fork".into(), false);
                    }
                    for l in lines {
                        let by = if l.role == "user" { "you" } else { who };
                        app.shell.push(format!("{by}: {}", l.text.replace('\n', " ")), false);
                    }
                }
            }
            Err(e) => app.toast(e.to_string(), true),
        },
        Out::NewPolicy => app.policy_form = Some(pages::Policies::form(&app.ns)),
        Out::RunFor(request) => {
            if app.books.names().is_empty() {
                let _ = app.books.load(&app.state.clone(), &app.ns.clone());
            }
            app.prefill = Some(request);
            pick(app, "run");
        }
        Out::AgentModel(id) => {
            app.model_for = Some(id);
            pick_model(app, "agent-model", tx);
        }
        Out::Models(id) => {
            app.busy_ops += 1;
            let (st, ns, tx) = (app.state.clone(), app.ns.clone(), tx.clone());
            tokio::spawn(async move {
                let got = ipc::provider_models(Core(&st), ns, id.clone()).await.map_err(|e| e.to_string());
                let _ = tx.send(Msg::Models(id, got));
            });
        }
    }
}

/// The crew member new tasks go to: the one picked on Crew, else the first one.
fn first_worker(app: &App) -> Option<String> {
    if let Some(a) = app.crew.selected().filter(|a| !a.master) {
        return Some(a.id.clone());
    }
    ipc::agent_list(Core(&app.state), app.ns.clone()).ok()?.into_iter().find(|a| !a.master).map(|a| a.id)
}

/// Run a `:` command; true quits.
fn command(app: &mut App, line: &str, tx: &mpsc::UnboundedSender<Msg>) -> bool {
    if let Some(sh) = line.strip_prefix('!') {
        app.shell.sh(sh.trim(), tx);
        return false;
    }
    let (head, rest) = line.split_once(' ').map(|(h, r)| (h, r.trim())).unwrap_or((line, ""));
    if let Some(i) = PAGES.iter().position(|p| p.eq_ignore_ascii_case(head)) {
        app.page = i;
        return false;
    }
    match head {
        "q" | "q!" | "qa" | "quit" | "wq" => app.overlay = Some(Overlay::Quit),
        "help" | "h" | "keys" => app.overlay = Some(Overlay::Help),
        "settings" | "set" | "config" => app.overlay = Some(Overlay::Settings(String::new(), 0)),
        "answer" => match app.form.as_mut() {
            Some(f) => f.hidden = false,
            None => app.toast("No question is waiting.".into(), false),
        },
        "theme" | "ns" | "run" | "talk" if rest.is_empty() => {
            app.prefill = None;
            pick(app, head)
        }
        "fork" if !rest.is_empty() => match app.fork_of.take() {
            Some(agent) => {
                let at = rest.strip_prefix('#').and_then(|r| r.split(' ').next()).and_then(|n| n.parse().ok());
                app.overlay = Some(Overlay::Prompt(Ask::ForkCap { agent, at }, String::new()));
            }
            None => app.toast("Press f on Crew, or :talk to an agent and :fork.".into(), true),
        },
        "fork" => match app.chat.with.as_ref().and(app.chat.master.clone()) {
            Some(id) => fork_pick(app, id),
            None => app.toast("kalypso can't be forked: :talk to an agent first, or press f on Crew.".into(), true),
        },
        "embeddings" if !rest.is_empty() => {
            let model = if rest == LOCAL_EMBED { "" } else { rest };
            let (st, ns) = (app.state.clone(), app.ns.clone());
            let set = ipc::chat_settings_get(Core(&st), ns.clone()).and_then(|mut c| {
                c.embeddings = model.into();
                ipc::chat_settings_set(Core(&st), ns, c)
            });
            match set {
                Ok(_) if model.is_empty() => app.toast("Memory recall runs on this computer".into(), false),
                Ok(_) => app.toast(format!("Memories are embedded again with {model} on the next search"), false),
                Err(e) => app.toast(e.to_string(), true),
            }
        }
        "planner" | "escalation" if !rest.is_empty() => {
            let empty = rest == settings::OWN_MODEL || rest == settings::NO_ESCALATION;
            let model = if empty { String::new() } else { rest.to_string() };
            let planner = head == "planner";
            let shown = if empty { "off".to_string() } else { model.clone() };
            match settings::set_harness(app, |h| if planner { h.planner_model = model } else { h.escalation_model = model }) {
                Ok(()) => app.toast(format!("{}: {shown}", if planner { "Task planner" } else { "Escalation model" }), false),
                Err(e) => app.toast(e, true),
            }
        }
        "skill-add" => app.overlay = Some(Overlay::Prompt(Ask::SkillSource, String::new())),
        "skill-updates" => {
            app.busy_ops += 1;
            app.toast("Checking every skill's source…".into(), false);
            let (st, ns, tx) = (app.state.clone(), app.ns.clone(), tx.clone());
            tokio::spawn(async move {
                let got = ipc::skill_updates(Core(&st), ns, None).await.map_err(|e| e.to_string());
                let _ = tx.send(Msg::SkillUpdates(got));
            });
        }
        "skill-update" if rest.is_empty() && app.updates.iter().all(|u| !u.problem.is_empty()) => {
            app.toast("Nothing to update: :skill-updates checks first.".into(), false)
        }
        "skill-update" if rest.is_empty() => pick(app, "skill-update"),
        "skill-update" => {
            let name = rest.split("  ").next().unwrap_or(rest);
            let list: Vec<(String, String)> = app
                .updates
                .iter()
                .filter(|u| u.problem.is_empty() && (rest.starts_with(ALL) || u.name == name))
                .map(|u| (u.id.clone(), u.sha.clone()))
                .collect();
            if list.is_empty() {
                app.toast(format!("No update waiting for {name}"), true);
            } else {
                app.updates.retain(|u| !list.iter().any(|(id, _)| *id == u.id));
                spawn_op(app, Op::SkillUpdate { list }, tx);
            }
        }
        "skill-pick" if !rest.is_empty() => {
            let Some(l) = app.lookup.as_mut() else { return false };
            let name = rest.split("  ").next().unwrap_or(rest);
            let all = rest.starts_with(ALL);
            let paths: Vec<String> = l.skills.iter().filter(|k| all || k.name == name).map(|k| k.path.clone()).collect();
            l.skills.retain(|k| !paths.contains(&k.path));
            let (source, sha, more) = (l.source.clone(), l.sha.clone(), !l.skills.is_empty());
            spawn_op(app, Op::SkillInstall { source, sha, paths }, tx);
            // Pick another, or esc.
            if more {
                pick(app, "skill-pick");
            }
        }
        "import" if !rest.is_empty() => {
            let name = rest.split("  ").next().unwrap_or(rest);
            let all = rest.starts_with(ALL);
            let (hosts, left): (Vec<_>, Vec<_>) = std::mem::take(&mut app.found).into_iter().partition(|h| all || h.name == name);
            app.found = left;
            if hosts.iter().any(|h| h.identity_file.is_none()) {
                app.overlay = Some(Overlay::Prompt(Ask::ImportKey { hosts }, "~/.ssh/".into()));
                return false;
            }
            spawn_op(app, Op::ServerAdd { hosts, key: None }, tx);
            if !app.found.is_empty() {
                pick(app, "import");
            }
        }
        "decisions" => match kalypso_lib::gateway::decisions::recent(&app.state.db, &app.ns, 30) {
            Ok(list) => {
                let on = ipc::decisions_enabled(Core(&app.state), app.ns.clone()).unwrap_or(true);
                app.shell.open = true;
                app.shell.push(
                    format!("Quick decisions in {}, newest first (they are {}; , to change)", app.ns, if on { "on" } else { "off" }),
                    false,
                );
                if list.is_empty() {
                    app.shell.push("None yet.".into(), false);
                }
                for d in list {
                    let answer = if d.answer.is_empty() { "unclear".to_string() } else { d.answer };
                    let sure = d.confidence.map(|c| format!(" {:.0}%", c * 100.0)).unwrap_or_default();
                    let cost = d.cost_micros.map(money).unwrap_or_default();
                    app.shell.push(
                        format!("{}  {:<15} {} → {answer}{sure}  {} {cost}", d.ts, d.source, short(&d.about, 60), d.model),
                        answer == "unclear",
                    );
                }
            }
            Err(e) => app.toast(e.to_string(), true),
        },
        "kalypso" => chat_with(app, None, tx),
        "talk" => match kalypso_lib::agent::list(&app.state.db, &app.ns).ok().and_then(|l| l.into_iter().find(|a| a.name == rest)) {
            Some(a) if !a.master => chat_with(app, Some(a.id), tx),
            _ if rest == "kalypso" => chat_with(app, None, tx),
            _ => app.toast(format!("There is no agent called {rest}"), true),
        },
        // For the agent chat talks to: kalypso, or the one picked with :talk.
        "model" if rest.is_empty() && app.chat.with.is_some() => {
            app.model_for = app.chat.master.clone();
            pick_model(app, "agent-model", tx);
        }
        "model" if rest.is_empty() => pick_model(app, "model", tx),
        "model" => {
            let agent = app.chat.with.as_ref().and(app.chat.master.clone());
            spawn_op(app, Op::UseModel { agent, model: rest.to_string() }, tx);
        }
        "agent-model" if !rest.is_empty() => {
            let agent = app.model_for.take();
            spawn_op(app, Op::UseModel { agent, model: rest.to_string() }, tx)
        }
        "export" => {
            let path = app.dir.join("exports").join(format!("chat-{}.md", chrono::Local::now().format("%Y%m%d-%H%M%S")));
            let mut md = String::new();
            for (kind, text) in &app.chat.lines {
                match kind.as_str() {
                    "input" => md.push_str(&format!("## You\n\n{text}\n\n")),
                    "text" | "result" => md.push_str(&format!("## kalypso\n\n{text}\n\n")),
                    _ => {}
                }
            }
            let saved = std::fs::create_dir_all(path.parent().unwrap()).and_then(|_| std::fs::write(&path, md));
            match saved {
                Ok(()) => app.toast(format!("Saved {}", path.display()), false),
                Err(e) => app.toast(e.to_string(), true),
            }
        }
        // Like /clear elsewhere: a fresh conversation, the old one kept in the history.
        "new" | "clear" if !(head == "clear" && app.shell.open) => {
            let (st, ns, tx) = (app.state.clone(), app.ns.clone(), tx.clone());
            app.busy_ops += 1;
            tokio::spawn(async move {
                let msg = match ipc::master_new_chat(Core(&st), ns).await {
                    Ok(_) => {
                        let _ = tx.send(Msg::Reopen);
                        Msg::Toast("New conversation".into(), false)
                    }
                    Err(e) => Msg::Toast(e.to_string(), true),
                };
                let _ = tx.send(msg);
            });
            app.page = 0;
        }
        "task" if !rest.is_empty() => match first_worker(app) {
            Some(agent) => spawn_op(app, Op::TaskCreate { agent, title: rest.into(), verify: None }, tx),
            None => app.toast("Add an agent first: tasks go to a crew member.".into(), true),
        },
        "run" if !rest.is_empty() => {
            if app.books.names().is_empty() {
                let _ = app.books.load(&app.state.clone(), &app.ns.clone());
            }
            let (name, request) = rest.split_once(' ').unwrap_or((rest, ""));
            match app.books.find(name) {
                Some((source, name)) if request.is_empty() => {
                    let text = app.prefill.take().unwrap_or_default();
                    app.overlay = Some(Overlay::Prompt(Ask::RunPlaybook { source, name }, text))
                }
                Some((source, name)) => spawn_op(app, Op::PlaybookStart { source, name, request: request.into() }, tx),
                None => app.toast(format!("No playbook called {name}"), true),
            }
        }
        "approve" | "deny" => {
            let ids: Vec<String> =
                app.approvals.iter().take(if rest == "all" { usize::MAX } else { 1 }).map(|a| s(a, "id").to_string()).collect();
            if ids.is_empty() {
                app.toast("Nothing is waiting.".into(), false);
            }
            for id in ids {
                decide(app, id, head == "approve", false);
            }
        }
        "ns" if !rest.is_empty() && !app.namespaces.iter().any(|n| n == rest) => app.toast(format!("No namespace called {rest}"), true),
        "ns" if !rest.is_empty() => {
            if let Err(e) = app.open(rest.into()) {
                app.toast(e.to_string(), true);
            }
        }
        "theme" => {
            if set_theme(rest) {
                let _ = std::fs::write(app.dir.join("tui-theme"), rest);
                app.toast(format!("Theme: {rest}"), false);
            } else {
                let names: Vec<&str> = THEMES.iter().map(|t| t.name).collect();
                app.toast(format!("Themes: {}", names.join(", ")), false);
            }
        }
        "sh" if !rest.is_empty() => app.shell.sh(rest, tx),
        "term" => app.shell.open = !app.shell.open,
        "kill" => {
            if !app.shell.kill() {
                app.toast("Nothing is running.".into(), false);
            }
        }
        "clear" if app.shell.open => app.shell.clear(),
        "plugins" => {
            let dir = app.dir.join("plugins");
            app.plugins = commands::plugins(&dir);
            app.shell.open = true;
            app.shell.push(format!("Plugins live in {}", dir.display()), false);
            app.shell.push("Any executable file there is a command: `:name args` runs it here, with KALYPSO_NS, KALYPSO_DATA_DIR and KALYPSO_PAGE set.".into(), false);
            app.shell.push(if app.plugins.is_empty() { "None yet.".into() } else { format!("Found: {}", app.plugins.join(", ")) }, false);
        }
        _ if app.plugins.iter().any(|p| p == head) => {
            let mut cmd = tokio::process::Command::new(app.dir.join("plugins").join(head));
            cmd.args(rest.split_whitespace())
                .env("KALYPSO_NS", &app.ns)
                .env("KALYPSO_DATA_DIR", &app.dir)
                .env("KALYPSO_PAGE", PAGES[app.page].to_lowercase());
            app.shell.run(line.to_string(), cmd, tx);
        }
        _ => app.toast(format!("Not a command: {head} (:help lists them)"), true),
    }
    false
}

fn delete_word(s: &mut String) {
    let trimmed = s.trim_end().len();
    s.truncate(trimmed);
    let cut = s.rfind(' ').map(|i| i + 1).unwrap_or(0);
    s.truncate(cut);
}

fn decide(app: &mut App, id: String, approve: bool, remember: bool) {
    match ipc::policy_decide(Core(&app.state), app.ns.clone(), id, approve, Some(remember)) {
        Ok(()) => app.toast(if approve { "Approved".into() } else { "Denied".into() }, false),
        Err(e) => app.toast(e.to_string(), true),
    }
}

/// Run `op` on the core in the background; its result comes back as a toast.
fn spawn_op(app: &mut App, op: Op, tx: &mpsc::UnboundedSender<Msg>) {
    app.busy_ops += 1;
    let (st, ns, tx) = (app.state.clone(), app.ns.clone(), tx.clone());
    tokio::spawn(async move {
        let c = || Core(&st);
        let done: kalypso_lib::error::Result<String> = async {
            Ok(match op {
                Op::Agent { id, action } => {
                    let a = match action {
                        "start" => ipc::agent_start(c(), ns, id).await?,
                        "stop" => ipc::agent_stop(c(), ns, id).await?,
                        "restart" => {
                            let _ = ipc::agent_stop(c(), ns.clone(), id.clone()).await; // already stopped is fine
                            ipc::agent_start(c(), ns, id).await?
                        }
                        "pause" => ipc::agent_pause(c(), ns, id).await?,
                        _ => ipc::agent_resume(c(), ns, id).await?,
                    };
                    format!("{}: {}", a.name, a.status)
                }
                Op::SandboxNetwork { id, network } => {
                    let b = ipc::sandbox_set_network(c(), ns, id, network).await?;
                    format!("{} made again, internet {}; start its agent", b.name, pages::net_label(&b.network))
                }
                Op::SandboxProfile { id, profile } => {
                    let b = ipc::sandbox_set_profile(c(), ns, id, profile).await?;
                    format!("{} made again with the {} tools; start its agent", b.name, b.profile.as_str())
                }
                Op::SandboxRebuild { id } => {
                    let b = ipc::sandbox_rebuild(c(), ns, id).await?;
                    format!("{} made again; start its agent", b.name)
                }
                Op::SecretSet { key, value } => {
                    let m = ipc::secret_set(c(), ns, key, value, "namespace".into()).await?;
                    format!("{} is in the vault", m.key)
                }
                Op::SecretDelete { id, key } => {
                    ipc::secret_delete(c(), ns, id).await?;
                    format!("{key} deleted")
                }
                Op::ServerCheck { id } => {
                    let s = ipc::server_check(c(), ns, id).await?;
                    match s.status.as_str() {
                        "up" => format!("{} is up ({} ms)", s.name, s.latency_ms.unwrap_or(0)),
                        _ => format!("{}: {} {}", s.name, s.status.replace('_', " "), s.reason),
                    }
                }
                Op::PolicyCreate(p) => format!("{} added", ipc::policy_create(c(), ns, p)?.name),
                Op::PolicyDelete { id, name } => {
                    ipc::policy_delete(c(), ns, id)?;
                    format!("{name} deleted")
                }
                Op::ServerTrust { id } => format!("{}: new host key trusted", ipc::server_trust_key(c(), ns, id).await?.name),
                Op::ServerDelete { id, name } => {
                    ipc::server_delete(c(), ns, id)?;
                    format!("{name} removed")
                }
                Op::ServerImport => {
                    let have: Vec<String> = ipc::server_list(c(), ns.clone())?.into_iter().map(|s| s.name).collect();
                    let (mut added, mut skipped) = (0, Vec::new());
                    for h in ipc::server_import_ssh_config()? {
                        // A key file is needed to reach it; a jump host would have to be added first.
                        let (Some(key), None) = (h.identity_file.clone(), h.via.clone()) else {
                            skipped.push(h.name);
                            continue;
                        };
                        if have.contains(&h.name) {
                            continue;
                        }
                        let input = kalypso_lib::servers::ServerInput {
                            name: h.name.clone(),
                            host: h.host,
                            port: Some(h.port),
                            user: h.user,
                            auth: "key".into(),
                            secret: Some(ipc::server_read_key(key)?),
                            ..Default::default()
                        };
                        ipc::server_save(c(), ns.clone(), input).await?;
                        added += 1;
                    }
                    match skipped.len() {
                        0 => format!("Added {added} from ~/.ssh/config; c checks one"),
                        _ => format!(
                            "Added {added}; skipped {} with no key file or behind a jump host: {}",
                            skipped.len(),
                            skipped.join(", ")
                        ),
                    }
                }
                Op::Sandbox { id, start } => {
                    let b = if start { ipc::sandbox_start(c(), ns, id).await? } else { ipc::sandbox_stop(c(), ns, id).await? };
                    format!("{}: {}", b.name, b.status)
                }
                Op::TaskCreate { agent, title, verify } => {
                    let task = serde_json::from_value(serde_json::json!({ "agent_id": agent, "title": title, "verify": verify }))
                        .map_err(|e| kalypso_lib::error::KalypsoError::Invalid(e.to_string()))?;
                    format!("Added: {}", ipc::task_create(c(), ns, task).await?.title)
                }
                Op::TaskReview { id, approve, note } => {
                    let t = ipc::task_review(c(), ns, id, approve, note).await?;
                    format!("{}: {}", t.title, if approve { "approved" } else { "sent back" })
                }
                Op::PlaybookStart { source, name, request } => {
                    let r = ipc::playbook_start(c(), ns, source, name, request, None, None).await?;
                    format!("{}: started", r.name)
                }
                Op::PlaybookStop { id } => format!("{}: stopped", ipc::playbook_stop(c(), ns, id).await?.name),
                Op::ServerAdd { mut hosts, key } => {
                    let mut ids: std::collections::HashMap<String, String> =
                        ipc::server_list(c(), ns.clone())?.into_iter().map(|s| (s.name, s.id)).collect();
                    // Jump hosts first, so the servers behind them can point at them.
                    hosts.sort_by_key(|h| h.via.is_some());
                    let (mut added, mut failed) = (0, Vec::new());
                    for h in hosts {
                        let saved = async {
                            let file = h.identity_file.clone().or_else(|| key.clone()).unwrap_or_default();
                            let input = kalypso_lib::servers::ServerInput {
                                name: h.name.clone(),
                                host: h.host.clone(),
                                port: Some(h.port),
                                user: h.user.clone(),
                                auth: "key".into(),
                                secret: Some(ipc::server_read_key(file)?),
                                via: h.via.as_ref().and_then(|v| ids.get(v).cloned()),
                                tags: h.tags.clone(),
                                ..Default::default()
                            };
                            ipc::server_save(c(), ns.clone(), input).await
                        }
                        .await;
                        match saved {
                            Ok(s) => {
                                ids.insert(s.name, s.id);
                                added += 1;
                            }
                            Err(e) => failed.push(format!("{}: {e}", h.name)),
                        }
                    }
                    match failed.len() {
                        0 => format!("Added {added}; enter checks one"),
                        _ => format!("Added {added}; not added: {}", failed.join("; ")),
                    }
                }
                Op::SkillInstall { source, sha, paths } => {
                    let names: Vec<String> = ipc::skill_install(c(), ns, source, sha, paths).await?.into_iter().map(|k| k.name).collect();
                    format!("Installed {}", names.join(", "))
                }
                Op::SkillUpdate { list } => {
                    let mut names = Vec::new();
                    for (id, sha) in list {
                        names.push(ipc::skill_update(c(), ns.clone(), id, sha).await?.name);
                    }
                    format!("Updated {}", names.join(", "))
                }
                Op::PlaybookSkip { id } => {
                    let r = ipc::playbook_skip(c(), ns, id).await?;
                    format!("{}: skipped to {} ({})", r.name, r.phase, r.status)
                }
                Op::Fork { agent, at, budget } => {
                    let parent = kalypso_lib::agent::get(&st.db, &ns, &agent)?;
                    let names: Vec<String> = kalypso_lib::agent::list(&st.db, &ns)?.into_iter().map(|a| a.name).collect();
                    // Agent names are up to 40 characters.
                    let base = format!("{}-fork", parent.name.chars().take(32).collect::<String>());
                    let (mut name, mut n) = (base.clone(), 2);
                    while names.contains(&name) {
                        name = format!("{base}-{n}");
                        n += 1;
                    }
                    let fork = kalypso_lib::agent::fork::NewFork { name, at, workspace: None, settings: None, budget };
                    format!("{} made; it's on Crew", ipc::agent_fork(c(), ns, agent, fork).await?.name)
                }
                Op::Promote { id } => format!("{} took its parent's place", ipc::agent_fork_promote(c(), ns, id).await?.name),
                Op::ProviderKey { id, key } => {
                    let input = serde_json::from_value(serde_json::json!({ "id": id, "api_key": key }))
                        .map_err(|e| kalypso_lib::error::KalypsoError::Invalid(e.to_string()))?;
                    format!("{}: connected", ipc::provider_save(c(), ns, input)?.name)
                }
                Op::ProviderRemove { id } => {
                    ipc::provider_remove(c(), ns, id.clone())?;
                    format!("{id}: removed")
                }
                Op::UseModel { agent, model } => {
                    let (id, who) = match agent {
                        Some(id) => (id, "The agent"),
                        None => (ipc::master_ensure(c(), ns.clone(), None).await?.id, "kalypso"),
                    };
                    let patch = kalypso_lib::agent::AgentPatch { model: Some(model.clone()), ..Default::default() };
                    let a = ipc::agent_update(c(), ns, id, patch).await?;
                    format!("{} now uses {model}", if who == "kalypso" { who } else { a.name.as_str() })
                }
            })
        }
        .await;
        let _ = match done {
            Ok(m) => tx.send(Msg::Toast(m, false)),
            Err(e) => tx.send(Msg::Toast(e.to_string(), true)),
        };
    });
}

/// As the desktop chat sends: make kalypso if needed, start it if it's stopped, then send.
/// Send a chat message now, to kalypso or the agent chat talks to.
fn send_now(app: &mut App, text: String, tx: &mpsc::UnboundedSender<Msg>) {
    let c = &mut app.chat;
    // `[image N]` becomes the saved picture's path, which `attach` puts in the sandbox.
    let mut text = text;
    for (i, p) in c.images.iter().enumerate() {
        text = text.replace(&format!("[image {}]", i + 1), &p.display().to_string());
    }
    (c.back, c.busy, c.pending, c.since) = (0, true, Some(text.clone()), Some(Instant::now()));
    let (state, ns, tx) = (app.state.clone(), app.ns.clone(), tx.clone());
    let to = c.with.is_some().then(|| c.master.clone()).flatten();
    tokio::spawn(async move {
        if let Err(e) = send(&state, &ns, to, text, &tx).await {
            let _ = tx.send(Msg::Toast(e.to_string(), true));
        }
    });
}

/// `to`: an agent talked to directly (c on Crew); None is kalypso.
async fn send(
    state: &AppState,
    ns: &str,
    to: Option<String>,
    text: String,
    tx: &mpsc::UnboundedSender<Msg>,
) -> kalypso_lib::error::Result<()> {
    let m = match to {
        Some(id) => kalypso_lib::agent::get(&state.db, ns, &id)?,
        None => {
            let m = ipc::master_ensure(Core(state), ns.into(), None).await?;
            let _ = tx.send(Msg::Master(m.id.clone()));
            m
        }
    };
    if m.status == "paused" {
        let _ = tx.send(Msg::Toast(format!("kalypso is paused ({}). Resume it on Crew.", m.status_reason), true));
        return Ok(());
    }
    if !matches!(m.status.as_str(), "running" | "starting" | "restarting") {
        ipc::agent_start(Core(state), ns.into(), m.id.clone()).await?;
    }
    let text = attach(state, ns, &m, text, tx).await?;
    ipc::agent_send(Core(state), ns.into(), m.id, text).await
}

/// Files named in the message (a path dragged into the terminal pastes as one) go into the
/// agent's sandbox, and the message points at them there, as the desktop app's attachments do.
async fn attach(
    state: &AppState,
    ns: &str,
    m: &kalypso_lib::agent::AgentRecord,
    text: String,
    tx: &mpsc::UnboundedSender<Msg>,
) -> kalypso_lib::error::Result<String> {
    let files = local_files(&text);
    if files.is_empty() {
        return Ok(text);
    }
    let sb = m
        .sandbox_id
        .clone()
        .ok_or_else(|| kalypso_lib::error::KalypsoError::Invalid(format!("{} has no sandbox to put files in", m.name)))?;
    let (mut rest, mut paths) = (text.clone(), Vec::new());
    for (token, path) in files {
        let bytes = std::fs::read(&path).map_err(|e| kalypso_lib::error::KalypsoError::Invalid(format!("{}: {e}", path.display())))?;
        if bytes.len() > kalypso_lib::sandbox::MAX_ATTACHMENT {
            return Err(kalypso_lib::error::KalypsoError::Invalid(format!("{} is over 25 MB", path.display())));
        }
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
        paths.push(kalypso_lib::sandbox::attach(&state.db, &state.rt, ns, &sb, &name, &bytes).await?);
        rest = rest.replacen(&token, "", 1);
        let _ = tx.send(Msg::Toast(format!("Attached {name}"), false));
    }
    let said = rest.trim();
    let said = if said.is_empty() { "Have a look at the attached files." } else { said };
    let list: Vec<String> = paths.iter().map(|p| format!("- {p}")).collect();
    Ok(format!("{said}{} (read them with your file tool; images and PDFs too):\n{}", kalypso_lib::chats::ATTACHED, list.join("\n")))
}

/// Words that are files on this machine: absolute or ~ paths, quoted or with escaped spaces
/// (as terminals paste them), file:// URLs, and Windows paths seen from WSL (C:\ becomes /mnt/c/).
fn local_files(text: &str) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    let mut chars = text.char_indices().peekable();
    while let Some((start, c)) = chars.next() {
        if c.is_whitespace() {
            continue;
        }
        // One word: to the closing quote, or to unescaped whitespace.
        let (mut word, mut end) = (String::new(), start + c.len_utf8());
        let quote = matches!(c, '\'' | '"').then_some(c);
        if quote.is_none() {
            word.push(c);
        }
        while let Some(&(i, ch)) = chars.peek() {
            end = i + ch.len_utf8();
            chars.next();
            match (quote, ch) {
                (Some(q), ch) if ch == q => break,
                (Some(_), ch) => word.push(ch),
                (None, '\\') if chars.peek().is_some_and(|(_, n)| *n == ' ') => {
                    word.push(' ');
                    end = chars.next().map_or(end, |(i, n)| i + n.len_utf8());
                }
                (None, ch) if ch.is_whitespace() => {
                    end = i;
                    break;
                }
                (None, ch) => word.push(ch),
            }
        }
        let path = word.strip_prefix("file://").unwrap_or(&word).to_string();
        let path = match path.as_bytes() {
            // A Windows path pasted into WSL: the same file under /mnt.
            [d, b':', b'\\', ..] if !cfg!(windows) && d.is_ascii_alphabetic() => {
                format!("/mnt/{}/{}", (*d as char).to_ascii_lowercase(), path[3..].replace('\\', "/"))
            }
            [b'~', b'/', ..] => format!("{}{}", std::env::var("HOME").unwrap_or_default(), &path[1..]),
            _ => path,
        };
        let path = PathBuf::from(path);
        if path.is_absolute() && path.is_file() {
            out.push((text[start..end].trim_end().to_string(), path));
        }
    }
    out
}

/// The key as a character of pasted text, or None for keys a paste doesn't hold.
fn pasted(k: &KeyEvent) -> Option<char> {
    match k.code {
        KeyCode::Enter => Some('\n'),
        KeyCode::Tab => Some('\t'),
        KeyCode::Char(c) if !k.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => Some(c),
        _ => None,
    }
}

fn typed(c: char) -> KeyEvent {
    match c {
        '\n' => KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        '\t' => KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
        c => KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE),
    }
}

/// Reads the keys queued right behind `first` as text; stops at the first that isn't text,
/// which comes back as `rest`.
fn burst(first: KeyEvent) -> (String, Option<KeyEvent>) {
    let Some(c) = pasted(&first) else { return (String::new(), Some(first)) };
    let mut text = String::from(c);
    while event::poll(Duration::from_millis(2)).unwrap_or(false) {
        match event::read() {
            Ok(Event::Key(k)) if k.kind != KeyEventKind::Press => {}
            Ok(Event::Key(k)) => match pasted(&k) {
                Some(c) => text.push(c),
                None => return (text, Some(k)),
            },
            _ => {}
        }
    }
    (text, None)
}

/// The picture on the clipboard, saved as a PNG in `dir`. On WSL it's Windows' clipboard,
/// read through PowerShell; elsewhere wl-paste, xclip or pngpaste, whichever is installed.
fn clipboard_image(dir: &std::path::Path) -> Result<PathBuf, String> {
    use std::process::Command;
    let none = "No picture on the clipboard: copy one (a screenshot, Win+Shift+S) and press Alt+V".to_string();
    let bytes = if Command::new("powershell.exe").arg("-?").output().is_ok() {
        let ps = "Add-Type -AssemblyName System.Windows.Forms; $i=[System.Windows.Forms.Clipboard]::GetImage(); \
                  if ($i) { $p=Join-Path $env:TEMP 'kalypso-paste.png'; $i.Save($p,[System.Drawing.Imaging.ImageFormat]::Png); $p }";
        let out = Command::new("powershell.exe").args(["-NoProfile", "-STA", "-Command", ps]).output().map_err(|e| e.to_string())?;
        let win = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if win.is_empty() {
            return Err(none);
        }
        let unix = Command::new("wslpath").args(["-u", &win]).output().map_err(|e| e.to_string())?;
        std::fs::read(String::from_utf8_lossy(&unix.stdout).trim()).map_err(|e| e.to_string())?
    } else {
        let tries: [&[&str]; 3] =
            [&["wl-paste", "--type", "image/png"], &["xclip", "-selection", "clipboard", "-t", "image/png", "-o"], &["pngpaste", "-"]];
        tries
            .iter()
            .find_map(|c| Command::new(c[0]).args(&c[1..]).output().ok().filter(|o| o.status.success() && !o.stdout.is_empty()))
            .map(|o| o.stdout)
            .ok_or(none)?
    };
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let path = dir.join(format!("paste-{at}.png"));
    std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
    Ok(path)
}

fn env(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.trim().is_empty())
}

fn data_dir() -> PathBuf {
    if let Some(dir) = env("KALYPSO_DATA_DIR") {
        return dir.into();
    }
    let base = env("XDG_DATA_HOME").map(PathBuf::from).or_else(|| env("HOME").map(|h| Path::new(&h).join(".local/share")));
    base.unwrap_or_else(|| ".".into()).join("kalypso-tui")
}

fn log_to_file(dir: &Path) {
    use tracing_subscriber::{fmt, layer::SubscriberExt, util::SubscriberInitExt, EnvFilter};
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| "kalypso_lib=info".into());
    if let Ok(file) =
        tracing_appender::rolling::Builder::new().filename_prefix("kalypso-tui").filename_suffix("log").max_log_files(7).build(dir)
    {
        let _ = tracing_subscriber::registry()
            .with(filter)
            .with(fmt::layer().with_ansi(false).with_writer(std::sync::Mutex::new(file)))
            .try_init();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn follows_the_reply() {
        let mut c = Chat { master: Some("m1".into()), after: 4, busy: true, pending: Some("hi".into()), ..Default::default() };
        let delta = |after: i64, text: &str| json!({ "event": events::AGENT_DELTA, "payload": { "ns": "work", "agent_id": "m1", "after": after, "text": text } });
        c.apply(&delta(4, "Hel"));
        c.apply(&delta(4, "lo"));
        c.apply(&delta(3, "stale"));
        c.apply(&json!({ "event": events::AGENT_DELTA, "payload": { "ns": "work", "agent_id": "a2", "after": 4, "text": "x" } }));
        assert_eq!(c.partial, "Hello");

        let stored = |id: i64, kind: &str, text: &str| {
            json!({ "event": events::AGENT_UPDATE, "payload": { "ns": "work", "agent_id": "m1", "status": null, "reason": null,
            "event": { "id": id, "run_id": "r", "ts": "", "kind": kind, "text": text } } })
        };
        c.apply(&stored(5, "input", "hi"));
        assert_eq!(c.pending, None);
        c.apply(&stored(6, "text", "Hello"));
        assert_eq!((c.partial.as_str(), c.after, c.lines.len(), c.busy), ("", 6, 2, false));
    }

    #[test]
    fn renders_a_little_markdown() {
        let mut out = Vec::new();
        chat::message(&mut out, "kalypso", th().accent, "# Plan\n- one\n```\nlet x = 1;\n```\ndone");
        let text: Vec<String> = out.iter().map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect()).collect();
        assert_eq!(text, [" ✻ kalypso", " ▎ Plan", " ▎ • one", " ▎    1   let x = 1;", " ▎ done", ""]);
    }

    #[test]
    fn numbers_and_words_read_well() {
        assert_eq!((money(0), money(4_000), money(1_234_567)), ("$0.00".into(), "<$0.01".into(), "$1.23".into()));
        assert_eq!((tokens(950), tokens(12_300), tokens(4_500_000)), ("950".into(), "12.3k".into(), "4.5M".into()));
        assert_eq!(short("abcdef\nnext", 4), "abc…");
        let mut line = "run the tests  ".to_string();
        delete_word(&mut line);
        assert_eq!(line, "run the ");
    }

    #[test]
    fn the_gradient_runs_between_the_theme_colours() {
        assert!(set_theme("ocean"));
        assert_eq!(along(0.0), th().accent);
        assert_eq!(along(1.0), th().accent2);
        assert_eq!(mix(Color::Rgb(0, 0, 0), Color::Rgb(200, 100, 50), 0.5), Color::Rgb(100, 50, 25));
        assert!(!set_theme("nope"));
        set_theme("kalypso");
    }
}

#[cfg(test)]
mod diff_tests {
    #[test]
    fn counts_lines_on_each_side() {
        assert_eq!(super::changed_lines("a\nb\nc", "a\nc\nd\ne"), (1, 2));
        assert_eq!(super::changed_lines("same", "same"), (0, 0));
    }
}

#[cfg(test)]
mod attach_tests {
    #[test]
    fn finds_files_pasted_into_a_message() {
        let dir = std::env::temp_dir().join("kx-attach-test");
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("shot.png"), dir.join("my shot.png"));
        std::fs::write(&a, b"x").unwrap();
        std::fs::write(&b, b"x").unwrap();
        let text = format!("look {} and '{}' and {} /nope.png", a.display(), b.display(), b.display().to_string().replace(' ', "\\ "));
        let found: Vec<_> = super::local_files(&text).into_iter().map(|(_, p)| p).collect();
        assert_eq!(found, [a.clone(), b.clone(), b.clone()]);
        assert!(super::local_files("just words, /etc, and ~").is_empty());
    }
}
