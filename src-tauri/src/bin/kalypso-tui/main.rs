//! kalypso-tui: KALYPSO in a terminal. It runs the core itself, like kalypso-server, so it
//! works on a machine with no desktop (over SSH, say): chat with kalypso, the crew, the Board,
//! the inbox and approvals, sandboxes and spend.
//!
//! Settings, from the environment:
//! - `KALYPSO_DATA_DIR`: the store, vault key and logs (default `~/.local/share/kalypso-tui`).
//!   Not the desktop app's folder while the app runs: both would use one database.
//! - `KALYPSO_NS`: the namespace to open (default the first one; Ctrl-P switches)
//! - `ANTHROPIC_API_KEY`: connects Anthropic if it isn't yet
//!
//! Tab and Shift-Tab change page, `?` shows every key.

mod chat;
mod pages;
mod theme;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kalypso_lib::ipc::{self, AppState, Core};
use kalypso_lib::{events, server};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use serde_json::Value;
use tokio::sync::mpsc;

use chat::{s, Chat, STARTERS};
use pages::{Ask, Op, Out};
use theme::*;

const PAGES: [&str; 6] = ["Chat", "Crew", "Board", "Inbox", "Sandboxes", "Spend"];

enum Msg {
    Key(KeyEvent),
    Redraw,
    Tick,
    /// A core event, `{ event, payload }`.
    Core(Value),
    /// The master agent's id, once it exists.
    Master(String),
    Toast(String, bool),
}

enum Overlay {
    Help,
    /// Namespace picker: the ids and the one picked.
    Spaces(Vec<String>, usize),
    /// A line of text for `Ask`.
    Prompt(Ask, String),
}

struct App {
    state: Arc<AppState>,
    ns: String,
    engine: String,
    page: usize,
    chat: Chat,
    crew: pages::Crew,
    board: pages::Board,
    inbox: pages::Inbox,
    boxes: pages::Sandboxes,
    spend: pages::Spend,
    /// Pages whose data changed since they last loaded.
    stale: [bool; 6],
    /// Calls waiting for the user, oldest first: `ApprovalRequest`s as JSON.
    approvals: Vec<Value>,
    overlay: Option<Overlay>,
    toast: Option<(String, bool, Instant)>,
    frame: usize,
    busy_ops: usize,
}

impl App {
    fn new(state: Arc<AppState>, ns: String) -> Self {
        Self {
            engine: state.rt.kind().to_string(),
            state,
            ns,
            page: 0,
            chat: Chat::default(),
            crew: Default::default(),
            board: Default::default(),
            inbox: Default::default(),
            boxes: Default::default(),
            spend: Default::default(),
            stale: [true; 6],
            approvals: Vec::new(),
            overlay: None,
            toast: None,
            frame: 0,
            busy_ops: 0,
        }
    }

    /// Open a namespace: its chat history, approvals, and every page to reload.
    fn open(&mut self, ns: String) -> kalypso_lib::error::Result<()> {
        let st = self.state.clone();
        self.ns = ns.clone();
        self.chat = Chat::default();
        self.stale = [true; 6];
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
                    self.stale[1] = true;
                    self.stale[2] = true;
                } else if self.crew.selected().is_some_and(|a| a.id == s(p, "agent_id")) && p["event"].is_object() {
                    self.stale[1] = true;
                }
            }
            events::TASK_CHANGED => self.stale[2] = true,
            events::INBOX => self.stale[3] = true,
            events::SANDBOX_STATUS => self.stale[4] = true,
            events::USAGE | events::BUDGET_ALERT => self.stale[5] = true,
            _ => {}
        }
    }

    fn toast(&mut self, text: String, error: bool) {
        self.toast = Some((text, error, Instant::now()));
    }

    /// Reload the open page if its data changed.
    fn refresh(&mut self) {
        if !self.stale[self.page] {
            return;
        }
        self.stale[self.page] = false;
        let (st, ns) = (self.state.clone(), self.ns.clone());
        let loaded = match self.page {
            1 => self.crew.load(&st, &ns),
            2 => self.board.load(&st, &ns),
            3 => self.inbox.load(&st, &ns),
            4 => self.boxes.load(&st, &ns),
            5 => self.spend.load(&st, &ns),
            _ => Ok(()),
        };
        if let Err(e) = loaded {
            self.toast(e.to_string(), true);
        }
    }

    fn draw(&self, f: &mut ratatui::Frame) {
        let [header, body, footer] = Layout::vertical([Constraint::Length(2), Constraint::Min(5), Constraint::Length(1)]).areas(f.area());
        self.header(f, header);
        let body = Rect { x: body.x + 1, width: body.width.saturating_sub(2), ..body };
        match self.page {
            0 => {
                let asks = self.approvals.len().min(2) as u16;
                let [chat, waiting] =
                    Layout::vertical([Constraint::Min(5), Constraint::Length(if asks == 0 { 0 } else { asks * 2 + 2 })]).areas(body);
                self.chat.draw(f, chat, self.frame, false);
                if asks > 0 {
                    self.waiting(f, waiting);
                }
            }
            1 => self.crew.draw(f, body),
            2 => self.board.draw(f, body),
            3 => self.inbox.draw(f, body, &self.approvals),
            4 => self.boxes.draw(f, body),
            _ => self.spend.draw(f, body),
        }
        f.render_widget(Paragraph::new(keys(&self.hints())), footer);
        if let Some((text, error, _)) = &self.toast {
            let color = if *error { RED } else { ACCENT };
            let line =
                Line::from(vec![Span::styled(" ● ", Style::new().fg(color)), Span::from(format!("{text} "))]).alignment(Alignment::Right);
            f.render_widget(Paragraph::new(line), footer);
        } else if self.busy_ops > 0 {
            let line = Line::from(vec![Span::styled(SPIN[self.frame % SPIN.len()], Style::new().fg(ACCENT)), dim(" working ")])
                .alignment(Alignment::Right);
            f.render_widget(Paragraph::new(line), footer);
        }
        match &self.overlay {
            Some(Overlay::Help) => help(f),
            Some(Overlay::Spaces(list, sel)) => {
                let area = centered(f.area(), 44, list.len() as u16 + 2);
                f.render_widget(Clear, area);
                let lines: Vec<Line> = list
                    .iter()
                    .enumerate()
                    .map(|(i, n)| {
                        let picked = i == *sel;
                        let mark = if *n == self.ns { dim("  open") } else { Span::from("") };
                        Line::from(vec![
                            Span::styled(if picked { "▌ " } else { "  " }, Style::new().fg(ACCENT)),
                            if picked { Span::from(n.clone()).bold() } else { Span::from(n.clone()) },
                            mark,
                        ])
                    })
                    .collect();
                f.render_widget(Paragraph::new(lines).block(panel("Namespace", true)), area);
            }
            Some(Overlay::Prompt(ask, text)) => {
                let title = match ask {
                    Ask::NewTask { .. } => "New task",
                    Ask::SendBack { .. } => "Send back: what should change?",
                };
                let area = centered(f.area(), 70, 3);
                f.render_widget(Clear, area);
                let line = Line::from(vec![Span::styled("› ", Style::new().fg(ACCENT)), Span::from(text.clone())]);
                f.render_widget(Paragraph::new(line).block(panel(title, true)), area);
                f.set_cursor_position((area.x + 4 + text.chars().count() as u16, area.y + 1));
            }
            None => {}
        }
    }

    fn header(&self, f: &mut ratatui::Frame, area: Rect) {
        let mut tabs = vec![Span::styled(" kalypso ", Style::new().fg(Color::Black).bg(ACCENT).bold()), Span::from("  ")];
        for (i, name) in PAGES.iter().enumerate() {
            let badge = match i {
                3 if !self.approvals.is_empty() => format!(" {}", self.approvals.len()),
                _ => String::new(),
            };
            if i == self.page {
                tabs.push(Span::styled(format!(" {name}{badge} "), Style::new().fg(ACCENT).bg(Color::Rgb(40, 36, 56)).bold()));
            } else if !badge.is_empty() {
                tabs.push(Span::from(format!(" {name}")));
                tabs.push(Span::styled(format!("{badge} "), Style::new().fg(YELLOW).bold()));
            } else {
                tabs.push(Span::styled(format!(" {name} "), Style::new().fg(DIM)));
            }
            tabs.push(Span::from(" "));
        }
        let running = self.crew.agents.iter().filter(|a| a.status == "running").count();
        let right = Line::from(vec![
            Span::from(self.ns.clone()).bold(),
            dim(format!("  ·  {}", self.engine)),
            if running > 0 { dim(format!("  ·  {running} running ")) } else { Span::from(" ") },
        ])
        .alignment(Alignment::Right);
        let rule = Block::new().borders(Borders::BOTTOM).border_style(Style::new().fg(FAINT));
        f.render_widget(Paragraph::new(Line::from(tabs)).block(rule.clone()), area);
        f.render_widget(Paragraph::new(right).block(rule), area);
    }

    fn waiting(&self, f: &mut ratatui::Frame, area: Rect) {
        let mut lines = Vec::new();
        for a in self.approvals.iter().take(2) {
            lines.push(Line::from(vec![Span::from(s(a, "source").to_string()).bold(), Span::from(format!("  {}", s(a, "action")))]));
            lines.push(Line::from(dim(format!("{} · {}", s(a, "policy"), s(a, "reason")))));
        }
        let block = panel(&format!("{} waiting for you · ctrl-y approve · ctrl-n deny", self.approvals.len()), true)
            .border_style(Style::new().fg(YELLOW));
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }).block(block), area);
    }

    fn hints(&self) -> Vec<(&'static str, &'static str)> {
        let mut k = match self.page {
            0 => vec![("enter", "send"), ("pgup/pgdn", "scroll")],
            1 => vec![("↑↓", "pick"), ("s", "start/stop"), ("p", "pause"), ("t", "new task")],
            2 => self.board.hints(),
            3 => vec![("↑↓", "pick"), ("y/n", "approve/deny"), ("m", "mark read")],
            4 => vec![("↑↓", "pick"), ("s", "start/stop")],
            _ => vec![],
        };
        k.extend([("tab", "page"), ("ctrl-p", "namespace"), ("?", "keys")]);
        k
    }
}

fn help(f: &mut ratatui::Frame) {
    let rows: &[(&str, &str)] = &[
        ("tab / shift-tab", "next / previous page"),
        ("alt-1 … alt-6", "go to a page"),
        ("ctrl-p", "switch namespace"),
        ("ctrl-y / ctrl-n", "approve / deny the oldest waiting call"),
        ("", ""),
        ("Chat", ""),
        ("enter", "send to kalypso"),
        ("1 … 4", "use a starter (empty chat)"),
        ("pgup / pgdn", "scroll"),
        ("", ""),
        ("Crew", "s start/stop · p pause/resume · t new task"),
        ("Board", "←→↑↓ move · n new task · a approve · r send back"),
        ("Inbox", "y approve · Y approve for this run · n deny · m mark all read"),
        ("Sandboxes", "s start/stop"),
        ("", ""),
        ("esc", "close this · ctrl-c quits, q too outside Chat"),
    ];
    let lines: Vec<Line> = rows
        .iter()
        .map(|(k, v)| {
            if v.is_empty() && !k.is_empty() {
                Line::from(accent(k.to_string()))
            } else {
                Line::from(vec![Span::from(format!("{k:<18}")).bold(), dim(v.to_string())])
            }
        })
        .collect();
    let area = centered(f.area(), 90, lines.len() as u16 + 4);
    f.render_widget(Clear, area);
    f.render_widget(Paragraph::new(lines).block(panel("Keys", true).padding(ratatui::widgets::Padding::new(2, 2, 1, 0))), area);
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
    let mut app = App::new(state.clone(), ns.clone());
    app.open(ns)?;

    let (tx, mut rx) = mpsc::unbounded_channel();
    {
        let tx = tx.clone();
        std::thread::spawn(move || loop {
            let msg = match event::read() {
                Ok(Event::Key(k)) if k.kind == KeyEventKind::Press => Msg::Key(k),
                Ok(Event::Resize(..)) => Msg::Redraw,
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
    let result = run(&mut term, &mut app, &tx, &mut rx).await;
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
                if expired {
                    app.toast = None;
                } else if !app.chat.busy && app.busy_ops == 0 {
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
                app.stale = [true; 6];
                app.toast(text, error);
            }
            Msg::Key(k) => {
                if key(app, k, tx) {
                    return Ok(());
                }
            }
        }
    }
}

/// Handle a key; true quits.
fn key(app: &mut App, k: KeyEvent, tx: &mpsc::UnboundedSender<Msg>) -> bool {
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    if ctrl && k.code == KeyCode::Char('c') {
        return true;
    }

    // An overlay takes every key until it closes.
    if let Some(overlay) = app.overlay.take() {
        match overlay {
            Overlay::Help => {}
            Overlay::Spaces(list, mut sel) => match k.code {
                KeyCode::Up | KeyCode::Char('k') => app.overlay = Some(Overlay::Spaces(list, sel.saturating_sub(1))),
                KeyCode::Down | KeyCode::Char('j') => {
                    sel = (sel + 1).min(list.len().saturating_sub(1));
                    app.overlay = Some(Overlay::Spaces(list, sel));
                }
                KeyCode::Enter => {
                    if let Err(e) = app.open(list[sel].clone()) {
                        app.toast(e.to_string(), true);
                    }
                }
                KeyCode::Esc => {}
                _ => app.overlay = Some(Overlay::Spaces(list, sel)),
            },
            Overlay::Prompt(ask, mut text) => match k.code {
                KeyCode::Esc => {}
                KeyCode::Enter if !text.trim().is_empty() => {
                    let op = match ask {
                        Ask::NewTask { agent } => Op::TaskCreate { agent, title: text },
                        Ask::SendBack { id } => Op::TaskReview { id, approve: false, note: text },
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
        return false;
    }

    let alt = k.modifiers.contains(KeyModifiers::ALT);
    let chat_typing = app.page == 0;
    match k.code {
        KeyCode::Tab => app.page = (app.page + 1) % PAGES.len(),
        KeyCode::BackTab => app.page = (app.page + PAGES.len() - 1) % PAGES.len(),
        KeyCode::Char(c @ '1'..='6') if alt || !chat_typing => app.page = c as usize - '1' as usize,
        KeyCode::Char('p') if ctrl => match ipc::ns_list(Core(&app.state)) {
            Ok(list) => {
                let ids: Vec<String> = list.into_iter().map(|n| n.id).collect();
                let sel = ids.iter().position(|n| *n == app.ns).unwrap_or(0);
                app.overlay = Some(Overlay::Spaces(ids, sel));
            }
            Err(e) => app.toast(e.to_string(), true),
        },
        KeyCode::Char(c @ ('y' | 'n')) if ctrl => {
            if let Some(a) = app.approvals.first() {
                let id = s(a, "id").to_string();
                decide(app, id, c == 'y', false);
            }
        }
        KeyCode::Char('?') if !chat_typing || app.chat.input.is_empty() => app.overlay = Some(Overlay::Help),
        KeyCode::Char('q') if !chat_typing => return true,
        _ if chat_typing => chat_key(app, k, tx),
        _ => {
            let (st, ns) = (app.state.clone(), app.ns.clone());
            let out = match app.page {
                1 => app.crew.key(&k, &st, &ns),
                2 => {
                    let worker = app.crew.agents.iter().find(|a| !a.master).map(|a| a.id.clone()).or_else(|| {
                        ipc::agent_list(Core(&st), ns.clone()).ok().and_then(|l| l.into_iter().find(|a| !a.master).map(|a| a.id))
                    });
                    app.board.key(&k, worker)
                }
                3 => app.inbox.key(&k, &app.approvals, &st, &ns),
                4 => app.boxes.key(&k),
                _ => Out::None,
            };
            match out {
                Out::None => {}
                Out::Op(op) => spawn_op(app, op, tx),
                Out::Ask(ask) => app.overlay = Some(Overlay::Prompt(ask, String::new())),
                Out::Decide { id, approve, remember } => decide(app, id, approve, remember),
                Out::Toast(t) => app.toast(t, false),
            }
        }
    }
    false
}

fn chat_key(app: &mut App, k: KeyEvent, tx: &mpsc::UnboundedSender<Msg>) {
    let c = &mut app.chat;
    match k.code {
        KeyCode::Esc => c.input.clear(),
        KeyCode::PageUp => c.back = c.back.saturating_add(10),
        KeyCode::PageDown => c.back = c.back.saturating_sub(10),
        KeyCode::Backspace => {
            c.input.pop();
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
        KeyCode::Char(ch) if !k.modifiers.contains(KeyModifiers::CONTROL) => c.input.push(ch),
        _ => {}
    }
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
        chat::message(&mut out, "kalypso", ACCENT, "# Plan\n- one\n```\nlet x = 1;\n```\ndone");
        let text: Vec<String> = out.iter().map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect()).collect();
        assert_eq!(text, [" kalypso", " ▎ Plan", " ▎ • one", " ▎   let x = 1;", " ▎ done", ""]);
    }

    #[test]
    fn money_and_tokens_read_well() {
        assert_eq!((money(0), money(4_000), money(1_234_567)), ("$0.00".into(), "<$0.01".into(), "$1.23".into()));
        assert_eq!((tokens(950), tokens(12_300), tokens(4_500_000)), ("950".into(), "12.3k".into(), "4.5M".into()));
        assert_eq!(short("abcdef\nnext", 4), "abc…");
    }
}
