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

mod chat;
mod commands;
mod pages;
mod shell;
mod status;
mod theme;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kalypso_lib::ipc::{self, AppState, Core};
use kalypso_lib::{events, server};
use ratatui::crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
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
const PAGES: [&str; 9] = ["Chat", "Crew", "Board", "Playbooks", "Inbox", "Sandboxes", "Spend", "Proofs", "Models"];
const PROOFS: usize = 7;
const MODELS: usize = 8;
const INBOX: usize = 4;

pub enum Msg {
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
    /// `g` pressed once: a second `g` goes to the top.
    pending_g: bool,
    frame: usize,
    busy_ops: usize,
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
            pending_g: false,
            frame: 0,
            busy_ops: 0,
            started: Instant::now(),
        }
    }

    /// Open a namespace: its chat history, approvals, and every page to reload.
    fn open(&mut self, ns: String) -> kalypso_lib::error::Result<()> {
        let st = self.state.clone();
        self.ns = ns.clone();
        self.chat = Chat::default();
        self.stale = [true; PAGES.len()];
        self.stats.stale = true;
        if let Some(m) = kalypso_lib::agent::master::get(&st.db, &ns)? {
            self.chat.status = m.status.clone();
            if let Some(run) = ipc::agent_runs(Core(&st), ns.clone(), m.id.clone(), Some(1))?.into_iter().next() {
                for e in ipc::agent_events(Core(&st), ns.clone(), run.id, None)? {
                    self.chat.after = e.id;
                    self.chat.lines.push((e.kind, e.text));
                }
            }
            self.chat.master = Some(m.id);
        }
        self.approvals = ipc::policy_pending(Core(&st), ns)?.into_iter().filter_map(|a| serde_json::to_value(a).ok()).collect();
        self.namespaces = ipc::ns_list(Core(&st))?.into_iter().map(|n| n.id).collect();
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

    fn toast(&mut self, text: String, error: bool) {
        self.toast = Some((text, error, Instant::now()));
    }

    /// Reload the open page if its data changed, and the status line's numbers.
    fn refresh(&mut self) {
        let (st, ns) = (self.state.clone(), self.ns.clone());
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
        let [header, body, shell, status, line] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Min(5),
            Constraint::Length(term),
            Constraint::Length(3),
            Constraint::Length(1),
        ])
        .areas(f.area());
        self.header(f, header);
        let body = Rect { x: body.x + 1, width: body.width.saturating_sub(2), ..body };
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
            running: self.crew.agents.iter().filter(|a| a.status == "running").count(),
            waiting: self.approvals.len(),
            engine: &self.engine,
            up: self.started.elapsed(),
            frame: self.frame,
        };
        self.stats.draw(f, status, &here);
        self.bottom_line(f, line);

        if self.mode == Mode::Command {
            self.suggestions(f, body);
        }
        match &self.overlay {
            Some(Overlay::Help) => help(f, &self.plugins),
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
                    Ask::SendBack { .. } => "Send back: what should change?".to_string(),
                    Ask::RunPlaybook { name, .. } => format!("Run {name}: what should it do?"),
                    Ask::ProviderKey { name, .. } => format!("{name}: paste the API key (kept in the vault)"),
                };
                // A key shows as dots.
                let text = if matches!(ask, Ask::ProviderKey { .. }) { "•".repeat(text.chars().count()) } else { text.clone() };
                let area = centered(f.area(), 72, 3);
                f.render_widget(Clear, area);
                let line = Line::from(vec![Span::styled("› ", Style::new().fg(th().accent)), Span::from(text.clone())]);
                f.render_widget(Paragraph::new(line).block(panel(&title, true)), area);
                f.set_cursor_position((area.x + 4 + text.chars().count() as u16, area.y + 1));
            }
            None => {}
        }
    }

    fn header(&self, f: &mut ratatui::Frame, area: Rect) {
        let [tabs_area, rule_area] = Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).areas(area);
        let name = " ✻ kalypso ";
        let n = name.chars().count() as f64;
        let mut tabs: Vec<Span> = name
            .chars()
            .enumerate()
            .map(|(i, c)| Span::styled(c.to_string(), Style::new().fg(Color::Black).bg(along(i as f64 / n)).bold()))
            .collect();
        tabs.push(Span::from("  "));
        for (i, page) in PAGES.iter().enumerate() {
            let num = if i < 9 { format!("{}", i + 1) } else { String::new() };
            let badge = if i == INBOX && !self.approvals.is_empty() { format!(" {}", self.approvals.len()) } else { String::new() };
            if i == self.page {
                tabs.push(Span::styled(format!(" {num} "), Style::new().fg(th().accent2)));
                tabs.push(Span::styled(page.to_string(), Style::new().fg(th().accent).bold()));
                tabs.push(Span::styled(format!("{badge} "), Style::new().fg(th().yellow).bold()));
            } else {
                tabs.push(Span::styled(format!(" {num} "), Style::new().fg(th().faint)));
                tabs.push(Span::styled(page.to_string(), Style::new().fg(th().dim)));
                tabs.push(Span::styled(format!("{badge} "), Style::new().fg(th().yellow).bold()));
            }
        }
        f.render_widget(Paragraph::new(Line::from(tabs)), tabs_area);
        let plugins = if self.plugins.is_empty() { String::new() } else { format!("{} plugins  ", self.plugins.len()) };
        f.render_widget(Paragraph::new(Line::from(dim(format!("{plugins}? help  ")))).alignment(Alignment::Right), tabs_area);
        // A faint rule, lit with the gradient under the open tab.
        let (a, b) = tab_spans(self).get(self.page).copied().unwrap_or((0, 0));
        let line: Vec<Span> = (0..rule_area.width)
            .map(|x| {
                if (a..b).contains(&x) {
                    Span::styled("━", Style::new().fg(along((x - a) as f64 / (b - a).max(2) as f64)))
                } else {
                    Span::styled("─", Style::new().fg(th().faint))
                }
            })
            .collect();
        f.render_widget(Paragraph::new(Line::from(line)), rule_area);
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
        let list = commands::suggest(
            self.cmdline.trim_start_matches(':'),
            &self.plugins,
            &self.books.names(),
            &self.namespaces,
            &self.models.names(),
        );
        if list.is_empty() || self.cmdline.starts_with('!') {
            return;
        }
        let rows = list.len().min(9) as u16;
        let area = Rect { x: body.x, y: body.bottom().saturating_sub(rows + 2), width: body.width.min(76), height: rows + 2 };
        f.render_widget(Clear, area);
        let lines: Vec<Line> = list
            .iter()
            .take(9)
            .enumerate()
            .map(|(i, (cmd, note))| {
                let style = if i == 0 { Style::new().fg(th().accent).bold() } else { Style::new() };
                Line::from(vec![Span::styled(format!(":{cmd:<22}"), style), dim(note.clone())])
            })
            .collect();
        f.render_widget(Paragraph::new(lines).block(panel("tab completes", false)), area);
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
            1 => vec![("j/k", "pick"), ("s", "start/stop"), ("p", "pause"), ("t", "task")],
            2 => self.board.hints(),
            3 => vec![("j/k", "pick"), ("r", "run"), ("A", "approve"), ("x", "stop")],
            4 => vec![("j/k", "pick"), ("y/n", "approve/deny"), ("m", "read")],
            5 => vec![("j/k", "pick"), ("s", "start/stop")],
            PROOFS => vec![("j/k", "pick")],
            MODELS => self.models.hints(),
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
        ("H L  tab", "previous / next page · 1 … 7 go to a page"),
        ("j k  g G", "move or scroll · top / bottom · ctrl-d ctrl-u half a page"),
        (":", "command line · tab completes · ↑↓ history"),
        ("!", "shell command in the terminal box · ctrl-t shows it"),
        ("ctrl-y ctrl-n", "approve / deny the oldest waiting call"),
        ("ctrl-p", "switch namespace"),
        ("ctrl-c", "stop the running command, or quit · q quits in normal mode"),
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

    let (tx, mut rx) = mpsc::unbounded_channel();
    {
        let tx = tx.clone();
        std::thread::spawn(move || loop {
            let msg = match event::read() {
                Ok(Event::Key(k)) if k.kind == KeyEventKind::Press => Msg::Key(k),
                Ok(Event::Resize(..)) => Msg::Redraw,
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
    let _ = ratatui::crossterm::execute!(std::io::stdout(), EnableMouseCapture);
    let result = run(&mut term, &mut app, &tx, &mut rx).await;
    app.shell.kill();
    let _ = ratatui::crossterm::execute!(std::io::stdout(), DisableMouseCapture);
    ratatui::restore();
    result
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
            Msg::Tick => {
                let expired = app.toast.as_ref().is_some_and(|t| t.2.elapsed() > Duration::from_secs(4));
                let moving = app.chat.busy || app.busy_ops > 0 || app.shell.busy() || (app.page == 0 && app.chat.lines.is_empty());
                if expired {
                    app.toast = None;
                } else if !moving {
                    continue; // Nothing moves: skip the redraw.
                }
                app.frame += 1;
            }
            Msg::Core(v) => app.apply(&v),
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
            Msg::Mouse(m) => {
                let size = term.size()?;
                if mouse(app, m, Rect::new(0, 0, size.width, size.height), tx) {
                    return Ok(());
                }
            }
            Msg::Models(id, got) => {
                app.busy_ops = app.busy_ops.saturating_sub(1);
                match got {
                    Ok(list) => {
                        app.toast(format!("{id}: {} models", list.len()), false);
                        app.models.models.insert(id, list);
                    }
                    Err(e) => app.toast(e, true),
                }
            }
        }
    }
}

/// Handle a key; true quits.
fn key(app: &mut App, k: KeyEvent, tx: &mpsc::UnboundedSender<Msg>) -> bool {
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    match k.code {
        KeyCode::Char('c') if ctrl => {
            if app.shell.kill() {
                return false;
            }
            return true;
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

    // An overlay takes every key until it closes.
    if let Some(overlay) = app.overlay.take() {
        overlay_key(app, overlay, k, tx);
        return false;
    }

    match k.code {
        KeyCode::Char('p') if ctrl => {
            pick(app, "ns");
            return false;
        }
        KeyCode::Char(c @ ('y' | 'n')) if ctrl => {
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
        Overlay::Help => {}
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
                KeyCode::Up => p.sel = p.sel.saturating_sub(1),
                KeyCode::Char('k') if ctrl => p.sel = p.sel.saturating_sub(1),
                KeyCode::Down => p.sel = (p.sel + 1).min(len.saturating_sub(1)),
                KeyCode::Char('j') if ctrl => p.sel = (p.sel + 1).min(len.saturating_sub(1)),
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
            KeyCode::Enter if !text.trim().is_empty() => {
                let op = match ask {
                    Ask::NewTask { agent } => Op::TaskCreate { agent, title: text },
                    Ask::SendBack { id } => Op::TaskReview { id, approve: false, note: text },
                    Ask::RunPlaybook { source, name } => Op::PlaybookStart { source, name, request: text },
                    Ask::ProviderKey { id, .. } => Op::ProviderKey { id, key: text.trim().to_string() },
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

fn command_key(app: &mut App, k: KeyEvent, tx: &mpsc::UnboundedSender<Msg>) -> bool {
    match k.code {
        KeyCode::Esc => app.mode = Mode::Normal,
        KeyCode::Enter => {
            app.mode = Mode::Normal;
            let line = std::mem::take(&mut app.cmdline);
            if !line.trim().is_empty() {
                app.history.retain(|h| *h != line);
                app.history.push(line.clone());
                app.hist = app.history.len();
                return command(app, line.trim(), tx);
            }
        }
        KeyCode::Tab => {
            let list = commands::suggest(&app.cmdline, &app.plugins, &app.books.names(), &app.namespaces, &app.models.names());
            if let Some((cmd, _)) = list.first() {
                app.cmdline = format!("{cmd} ");
            }
        }
        KeyCode::Up if app.hist > 0 => {
            app.hist -= 1;
            app.cmdline = app.history[app.hist].clone();
        }
        KeyCode::Down => {
            app.hist = (app.hist + 1).min(app.history.len());
            app.cmdline = app.history.get(app.hist).cloned().unwrap_or_default();
        }
        KeyCode::Backspace => {
            if app.cmdline.pop().is_none() {
                app.mode = Mode::Normal;
            }
        }
        KeyCode::Char('w') if k.modifiers.contains(KeyModifiers::CONTROL) => delete_word(&mut app.cmdline),
        KeyCode::Char(c) => app.cmdline.push(c),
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
            return command(app, &line, tx);
        }
        KeyCode::Enter if !c.input.trim().is_empty() => {
            let text = std::mem::take(&mut c.input);
            (c.back, c.busy, c.pending) = (0, true, Some(text.clone()));
            let (state, ns, tx) = (app.state.clone(), app.ns.clone(), tx.clone());
            tokio::spawn(async move {
                if let Err(e) = send(&state, &ns, text, &tx).await {
                    let _ = tx.send(Msg::Toast(e.to_string(), true));
                }
            });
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
        KeyCode::Char('q') => return true,
        KeyCode::Tab | KeyCode::Char('L') => app.page = (app.page + 1) % PAGES.len(),
        KeyCode::BackTab | KeyCode::Char('H') => app.page = (app.page + PAGES.len() - 1) % PAGES.len(),
        KeyCode::Char(c @ '1'..='9') => app.page = c as usize - '1' as usize,
        KeyCode::Char('i' | 'a') | KeyCode::Enter if app.page == 0 => app.mode = Mode::Insert,
        _ if app.page == 0 => {
            let c = &mut app.chat;
            match k.code {
                KeyCode::Char('j') | KeyCode::Down => c.back = c.back.saturating_sub(1),
                KeyCode::Char('k') | KeyCode::Up => c.back = c.back.saturating_add(1),
                KeyCode::Char('d') if ctrl => c.back = c.back.saturating_sub(12),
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
                _ => Out::None,
            };
            act(app, out, tx);
        }
    }
    false
}

/// Open the picker for `cmd`'s values, on the one in use.
fn pick(app: &mut App, cmd: &str) {
    let (cmd, items, now): (&'static str, Vec<String>, String) = match cmd {
        "theme" => ("theme", THEMES.iter().map(|t| t.name.to_string()).collect(), th().name.into()),
        "ns" => ("ns", app.namespaces.clone(), app.ns.clone()),
        "model" => ("model", app.models.names(), app.models.current.clone()),
        _ => ("run", app.books.names(), String::new()),
    };
    let sel = items.iter().position(|i| *i == now).unwrap_or(0);
    app.overlay = Some(Overlay::Pick(Pick { cmd, items, filter: String::new(), sel, was: th().name }));
}

/// A chat line that is one of this app's commands: `/name …` or `:name …`, without the mark.
fn local_command(input: &str, plugins: &[String]) -> Option<String> {
    let rest = input.strip_prefix('/').or_else(|| input.strip_prefix(':'))?.trim();
    let head = rest.split_whitespace().next()?;
    let known = commands::COMMANDS.iter().any(|c| c.name == head)
        || plugins.iter().any(|p| p == head)
        || matches!(head, "q" | "q!" | "qa" | "wq" | "h" | "keys");
    known.then(|| rest.to_string())
}

/// Where each tab sits on the top row: (first column, one past the last).
fn tab_spans(app: &App) -> Vec<(u16, u16)> {
    let mut x = " ✻ kalypso ".chars().count() as u16 + 2;
    PAGES
        .iter()
        .enumerate()
        .map(|(i, page)| {
            let badge = if i == INBOX && !app.approvals.is_empty() { format!(" {}", app.approvals.len()) } else { String::new() };
            let w = (format!(" {} {page}{badge} ", i + 1)).chars().count() as u16;
            x += w;
            (x - w, x)
        })
        .collect()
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
    let body = Rect { x: 1, y: 2, width: area.width.saturating_sub(2), height: area.height.saturating_sub(6 + term) };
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
            if y == 0 {
                if let Some(i) = tab_spans(app).iter().position(|(a, b)| (*a..*b).contains(&x)) {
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
                5 => app.boxes.click(row.saturating_sub(1)),
                PROOFS => app.proofs.click(row),
                MODELS => app.models.click(row),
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
        "q" | "q!" | "qa" | "quit" | "wq" => return true,
        "help" | "h" | "keys" => app.overlay = Some(Overlay::Help),
        "theme" | "ns" | "run" if rest.is_empty() => pick(app, head),
        "model" if rest.is_empty() && !app.models.names().is_empty() => pick(app, "model"),
        "model" if rest.is_empty() => {
            app.page = MODELS;
            app.toast("Pick a provider, press enter to list its models, then u to use one.".into(), false);
        }
        "model" => spawn_op(app, Op::UseModel { model: rest.to_string() }, tx),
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
        "new" => {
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
            Some(agent) => spawn_op(app, Op::TaskCreate { agent, title: rest.into() }, tx),
            None => app.toast("Add an agent first: tasks go to a crew member.".into(), true),
        },
        "run" if !rest.is_empty() => {
            if app.books.names().is_empty() {
                let _ = app.books.load(&app.state.clone(), &app.ns.clone());
            }
            let (name, request) = rest.split_once(' ').unwrap_or((rest, ""));
            match app.books.find(name) {
                Some((source, name)) if request.is_empty() => {
                    app.overlay = Some(Overlay::Prompt(Ask::RunPlaybook { source, name }, String::new()))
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
        "clear" => app.shell.clear(),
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
                        "pause" => ipc::agent_pause(c(), ns, id).await?,
                        _ => ipc::agent_resume(c(), ns, id).await?,
                    };
                    format!("{}: {}", a.name, a.status)
                }
                Op::Sandbox { id, start } => {
                    let b = if start { ipc::sandbox_start(c(), ns, id).await? } else { ipc::sandbox_stop(c(), ns, id).await? };
                    format!("{}: {}", b.name, b.status)
                }
                Op::TaskCreate { agent, title } => {
                    let task = serde_json::from_value(serde_json::json!({ "agent_id": agent, "title": title }))
                        .map_err(|e| kalypso_lib::error::KalypsoError::Invalid(e.to_string()))?;
                    format!("Added: {}", ipc::task_create(c(), ns, task).await?.title)
                }
                Op::TaskReview { id, approve, note } => {
                    let t = ipc::task_review(c(), ns, id, approve, note).await?;
                    format!("{}: {}", t.title, if approve { "approved" } else { "sent back" })
                }
                Op::PlaybookStart { source, name, request } => {
                    let r = ipc::playbook_start(c(), ns, source, name, request, None).await?;
                    format!("{}: started", r.name)
                }
                Op::PlaybookStop { id } => format!("{}: stopped", ipc::playbook_stop(c(), ns, id).await?.name),
                Op::ProviderKey { id, key } => {
                    let input = serde_json::from_value(serde_json::json!({ "id": id, "api_key": key }))
                        .map_err(|e| kalypso_lib::error::KalypsoError::Invalid(e.to_string()))?;
                    format!("{}: connected", ipc::provider_save(c(), ns, input)?.name)
                }
                Op::ProviderRemove { id } => {
                    ipc::provider_remove(c(), ns, id.clone())?;
                    format!("{id}: removed")
                }
                Op::UseModel { model } => {
                    let m = ipc::master_ensure(c(), ns.clone(), None).await?;
                    let patch = kalypso_lib::agent::AgentPatch { model: Some(model.clone()), ..Default::default() };
                    ipc::agent_update(c(), ns, m.id, patch).await?;
                    format!("kalypso now uses {model}")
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
async fn send(state: &AppState, ns: &str, text: String, tx: &mpsc::UnboundedSender<Msg>) -> kalypso_lib::error::Result<()> {
    let m = ipc::master_ensure(Core(state), ns.into(), None).await?;
    let _ = tx.send(Msg::Master(m.id.clone()));
    if m.status == "paused" {
        let _ = tx.send(Msg::Toast(format!("kalypso is paused ({}). Resume it on Crew.", m.status_reason), true));
        return Ok(());
    }
    if !matches!(m.status.as_str(), "running" | "starting" | "restarting") {
        ipc::agent_start(Core(state), ns.into(), m.id.clone()).await?;
    }
    ipc::agent_send(Core(state), ns.into(), m.id, text).await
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
        assert_eq!(text, [" ✻ kalypso", " ▎ Plan", " ▎ • one", " ▎   let x = 1;", " ▎ done", ""]);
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
