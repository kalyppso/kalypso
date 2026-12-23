//! kalypso-tui: KALYPSO in a terminal. It runs the core itself, like kalypso-server, so it
//! works on a machine with no desktop (over SSH, say). Chat with kalypso and answer approvals.
//!
//! Settings, from the environment:
//! - `KALYPSO_DATA_DIR`: the store, vault key and logs (default `~/.local/share/kalypso-tui`).
//!   Not the desktop app's folder while the app runs: both would use one database.
//! - `KALYPSO_NS`: the namespace (default the first one)
//! - `ANTHROPIC_API_KEY`: connects Anthropic if it isn't yet
//!
//! Keys: Enter sends, Ctrl-Y approves and Ctrl-N denies the oldest waiting call,
//! PageUp/PageDown scroll, Esc or Ctrl-C quits.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use kalypso_lib::ipc::{self, Core};
use kalypso_lib::{events, server};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph, Wrap};
use serde_json::Value;
use tokio::sync::mpsc;

enum Msg {
    Key(event::KeyEvent),
    Redraw,
    /// A core event, `{ event, payload }`.
    Core(Value),
    /// The master agent's id, once it exists.
    Master(String),
    Note(String),
}

#[derive(Default)]
struct App {
    ns: String,
    master: Option<String>,
    /// (kind, text): stored transcript events, as the desktop chat gets them.
    lines: Vec<(String, String)>,
    /// The reply being written, and the stored event it follows.
    partial: String,
    after: i64,
    /// Calls waiting for the user, oldest first: `ApprovalRequest`s as JSON.
    approvals: Vec<Value>,
    status: String,
    input: String,
    /// Lines scrolled up from the bottom.
    back: u16,
}

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}

impl App {
    fn apply(&mut self, frame: &Value) {
        let p = &frame["payload"];
        let mine = |p: &Value| s(p, "ns") == self.ns && self.master.as_deref() == Some(s(p, "agent_id"));
        match s(frame, "event") {
            events::AGENT_UPDATE if mine(p) => {
                if let Some(st) = p["status"].as_str() {
                    self.status = match p["reason"].as_str().filter(|r| !r.is_empty()) {
                        Some(r) => format!("{st}: {r}"),
                        None => st.to_string(),
                    };
                }
                if p["event"].is_object() {
                    let e = &p["event"];
                    if matches!(s(e, "kind"), "text" | "result" | "error") {
                        self.partial.clear();
                    }
                    self.after = e["id"].as_i64().unwrap_or(self.after);
                    self.lines.push((s(e, "kind").into(), s(e, "text").into()));
                }
            }
            events::AGENT_DELTA if mine(p) => {
                let after = p["after"].as_i64().unwrap_or(0);
                if after != self.after {
                    return; // A piece of text already stored, arriving late.
                }
                self.partial.push_str(s(p, "text"));
            }
            events::POLICY_APPROVAL if s(p, "ns") == self.ns => self.approvals.push(p.clone()),
            events::POLICY_SETTLED => self.approvals.retain(|a| a["id"] != *p),
            _ => {}
        }
    }

    fn transcript(&self) -> Vec<Line<'_>> {
        let mut out = Vec::new();
        if self.lines.is_empty() && self.partial.is_empty() {
            let dim = Style::new().fg(Color::DarkGray);
            out.push(Line::from("Ask kalypso to do something: it plans, starts agents and reports back.").style(dim));
            out.push(Line::from("Enter sends. Ctrl-Y / Ctrl-N answer approvals. Esc quits.").style(dim));
        }
        for (kind, text) in &self.lines {
            let (who, style) = match kind.as_str() {
                "input" => ("you", Style::new().bold()),
                "text" | "result" => ("kalypso", Style::new().fg(Color::Magenta).bold()),
                "error" => ("error", Style::new().fg(Color::Red).bold()),
                _ => {
                    // Tool calls and the like: one dim line.
                    let first = text.lines().next().unwrap_or("");
                    out.push(Line::from(format!("  · {kind}: {first}")).style(Style::new().fg(Color::DarkGray)));
                    continue;
                }
            };
            out.push(Line::from(Span::styled(who, style)));
            out.extend(text.lines().map(|l| Line::from(l.to_string())));
            out.push(Line::default());
        }
        if !self.partial.is_empty() {
            out.push(Line::from(Span::styled("kalypso", Style::new().fg(Color::Magenta).bold())));
            out.extend(self.partial.lines().map(|l| Line::from(l.to_string())));
        }
        out
    }

    fn draw(&self, f: &mut ratatui::Frame) {
        let shown = self.approvals.len().min(3) as u16;
        let [asks, chat, status, input] = Layout::vertical([
            Constraint::Length(if shown == 0 { 0 } else { shown * 2 + 2 }),
            Constraint::Min(3),
            Constraint::Length(1),
            Constraint::Length(3),
        ])
        .areas(f.area());

        if shown > 0 {
            let mut lines = Vec::new();
            for a in self.approvals.iter().take(3) {
                lines.push(Line::from(vec![Span::from(s(a, "source")).bold(), Span::from(format!("  {}", s(a, "action")))]));
                lines.push(Line::from(format!("  {}: {}", s(a, "policy"), s(a, "reason"))).style(Style::new().fg(Color::DarkGray)));
            }
            let title = format!(" Waiting for you ({}): Ctrl-Y approve, Ctrl-N deny ", self.approvals.len());
            f.render_widget(
                Paragraph::new(lines).block(Block::bordered().title(title).border_style(Style::new().fg(Color::Magenta))),
                asks,
            );
        }

        let text = Paragraph::new(self.transcript()).wrap(Wrap { trim: false });
        let total = text.line_count(chat.width) as u16;
        let bottom = total.saturating_sub(chat.height);
        f.render_widget(text.scroll((bottom.saturating_sub(self.back), 0)), chat);

        let status_line = format!(" {} · {}", self.ns, if self.status.is_empty() { "kalypso not started" } else { &self.status });
        f.render_widget(Paragraph::new(status_line).style(Style::new().add_modifier(Modifier::DIM)), status);
        f.render_widget(Paragraph::new(self.input.as_str()).block(Block::bordered().title(" Message kalypso ")), input);
        f.set_cursor_position((input.x + 1 + self.input.chars().count() as u16, input.y + 1));
    }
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

    let mut app = App { ns: ns.clone(), ..Default::default() };
    if let Some(m) = kalypso_lib::agent::master::get(&state.db, &ns)? {
        app.status = m.status.clone();
        if let Some(run) = ipc::agent_runs(Core(&state), ns.clone(), m.id.clone(), Some(1))?.into_iter().next() {
            for e in ipc::agent_events(Core(&state), ns.clone(), run.id, None)? {
                app.after = e.id;
                app.lines.push((e.kind, e.text));
            }
        }
        app.master = Some(m.id);
    }
    app.approvals = ipc::policy_pending(Core(&state), ns.clone())?.into_iter().map(serde_json::to_value).collect::<Result<_, _>>()?;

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

    let mut term = ratatui::init();
    let result = run(&mut term, &mut app, &state, &tx, &mut rx).await;
    ratatui::restore();
    result
}

async fn run(
    term: &mut ratatui::DefaultTerminal,
    app: &mut App,
    state: &Arc<kalypso_lib::ipc::AppState>,
    tx: &mpsc::UnboundedSender<Msg>,
    rx: &mut mpsc::UnboundedReceiver<Msg>,
) -> Result<(), Box<dyn std::error::Error>> {
    loop {
        term.draw(|f| app.draw(f))?;
        let Some(msg) = rx.recv().await else { return Ok(()) };
        match msg {
            Msg::Redraw => {}
            Msg::Core(v) => app.apply(&v),
            Msg::Master(id) => app.master = Some(id),
            Msg::Note(n) => app.status = n,
            Msg::Key(k) => {
                let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
                match k.code {
                    KeyCode::Esc => return Ok(()),
                    KeyCode::Char('c') if ctrl => return Ok(()),
                    KeyCode::Char(c @ ('y' | 'n')) if ctrl => {
                        if let Some(a) = app.approvals.first() {
                            let id = s(a, "id").to_string();
                            if let Err(e) = ipc::policy_decide(Core(state), app.ns.clone(), id, c == 'y', None) {
                                app.status = e.to_string();
                            }
                        }
                    }
                    KeyCode::PageUp => app.back = app.back.saturating_add(10),
                    KeyCode::PageDown => app.back = app.back.saturating_sub(10),
                    KeyCode::Backspace => {
                        app.input.pop();
                    }
                    KeyCode::Enter if !app.input.trim().is_empty() => {
                        let text = std::mem::take(&mut app.input);
                        app.back = 0;
                        app.status = "Thinking".into();
                        let (state, ns, tx) = (state.clone(), app.ns.clone(), tx.clone());
                        tokio::spawn(async move {
                            if let Err(e) = send(&state, &ns, text, &tx).await {
                                let _ = tx.send(Msg::Note(e.to_string()));
                            }
                        });
                    }
                    KeyCode::Char(c) if !ctrl => app.input.push(c),
                    _ => {}
                }
            }
        }
    }
}

/// As the desktop chat sends: make kalypso if needed, start it if it's stopped, then send.
async fn send(
    state: &kalypso_lib::ipc::AppState,
    ns: &str,
    text: String,
    tx: &mpsc::UnboundedSender<Msg>,
) -> kalypso_lib::error::Result<()> {
    let m = ipc::master_ensure(Core(state), ns.into(), None).await?;
    let _ = tx.send(Msg::Master(m.id.clone()));
    if m.status == "paused" {
        let _ = tx.send(Msg::Note(format!("kalypso is paused ({}). Resume it in the app.", m.status_reason)));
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
    fn follows_the_reply_and_the_approvals() {
        let mut app = App { ns: "work".into(), master: Some("m1".into()), after: 4, ..Default::default() };
        let delta = |after: i64, text: &str| json!({ "event": events::AGENT_DELTA, "payload": { "ns": "work", "agent_id": "m1", "after": after, "text": text } });
        app.apply(&delta(4, "Hel"));
        app.apply(&delta(4, "lo"));
        app.apply(&delta(3, "stale"));
        assert_eq!(app.partial, "Hello");
        // Another agent's reply isn't kalypso's.
        app.apply(&json!({ "event": events::AGENT_DELTA, "payload": { "ns": "work", "agent_id": "a2", "after": 4, "text": "x" } }));
        assert_eq!(app.partial, "Hello");

        let stored = json!({ "event": events::AGENT_UPDATE, "payload": { "ns": "work", "agent_id": "m1", "status": null, "reason": null,
            "event": { "id": 5, "run_id": "r", "ts": "", "kind": "text", "text": "Hello" } } });
        app.apply(&stored);
        assert_eq!((app.partial.as_str(), app.after, app.lines.len()), ("", 5, 1));

        app.apply(&json!({ "event": events::POLICY_APPROVAL, "payload": { "id": "q1", "ns": "work", "action": "rm -rf build" } }));
        app.apply(&json!({ "event": events::POLICY_APPROVAL, "payload": { "id": "q2", "ns": "personal" } }));
        assert_eq!(app.approvals.len(), 1);
        app.apply(&json!({ "event": events::POLICY_SETTLED, "payload": "q1" }));
        assert!(app.approvals.is_empty());
    }
}
