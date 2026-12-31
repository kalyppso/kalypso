//! The pages besides chat: Crew, Board, Inbox, Sandboxes and Spend. Each loads what it shows
//! from the core, draws it, and turns keys into an [`Out`] for the main loop to carry out.

use kalypso_lib::agent::AgentRecord;
use kalypso_lib::inbox::Notification;
use kalypso_lib::ipc::{self, AppState, Core};
use kalypso_lib::policy::{NewPolicy, Policy, Spec};
use kalypso_lib::questions::{Answer, Asked, Choice, Question};
use kalypso_lib::sandbox::SandboxRecord;
use kalypso_lib::task::Task;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Style, Stylize};
use ratatui::symbols;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Bar, BarChart, BarGroup, Cell, LineGauge, Paragraph, Row, Table, Wrap};
use serde_json::Value;

use crate::chat::s;
use crate::theme::*;

type Res<T> = kalypso_lib::error::Result<T>;

/// What a key asks the main loop to do.
pub enum Out {
    None,
    /// Work that waits on the core; the result comes back as a toast.
    Op(Op),
    /// Ask the user for a line of text first.
    Ask(Ask),
    Decide {
        id: String,
        approve: bool,
        remember: bool,
    },
    Toast(String),
    /// List a provider's models.
    Models(String),
    /// Pick a model for this agent (its id).
    AgentModel(String),
    /// Talk to this agent directly in Chat.
    ChatWith(String),
    /// Open a shell in this sandbox, starting it first when `start`.
    SandboxShell {
        id: String,
        start: bool,
    },
    /// Fork this agent: pick the message its conversation ends with, then a cap.
    Fork(String),
    /// Show a fork's and its parent's conversations since the fork.
    Compare(String),
    /// Pick a playbook to run for this request (a Board task).
    RunFor(String),
    /// Open the new-policy form.
    NewPolicy,
}

pub enum Op {
    Agent {
        id: String,
        action: &'static str,
    },
    Sandbox {
        id: String,
        start: bool,
    },
    TaskCreate {
        agent: String,
        title: String,
        verify: Option<String>,
    },
    TaskReview {
        id: String,
        approve: bool,
        note: String,
    },
    PlaybookStart {
        source: String,
        name: String,
        request: String,
    },
    PlaybookStop {
        id: String,
    },
    PlaybookSkip {
        id: String,
    },
    /// Fork `agent` at a user message (its seq; all of it when None), with a monthly cap in micro-dollars.
    Fork {
        agent: String,
        at: Option<i64>,
        budget: Option<i64>,
    },
    /// A fork takes its parent's place.
    Promote {
        id: String,
    },
    ProviderKey {
        id: String,
        key: String,
    },
    ProviderRemove {
        id: String,
    },
    /// Set an agent's model; kalypso's when `agent` is None.
    UseModel {
        agent: Option<String>,
        model: String,
    },
    SecretSet {
        key: String,
        value: String,
    },
    SecretDelete {
        id: String,
        key: String,
    },
    ServerCheck {
        id: String,
    },
    ServerTrust {
        id: String,
    },
    ServerDelete {
        id: String,
        name: String,
    },
    PolicyCreate(NewPolicy),
    PolicyDelete {
        id: String,
        name: String,
    },
    /// Add the hosts in ~/.ssh/config that name a key file.
    ServerImport,
    /// Add hosts found in a file, each with its key file or else `key` (a path in ~/.ssh).
    ServerAdd {
        hosts: Vec<kalypso_lib::servers::Found>,
        key: Option<String>,
    },
    SkillInstall {
        source: String,
        sha: String,
        paths: Vec<String>,
    },
    /// (id, commit) of each skill to update.
    SkillUpdate {
        list: Vec<(String, String)>,
    },
    SandboxRebuild {
        id: String,
    },
    SandboxNetwork {
        id: String,
        network: String,
    },
    SandboxProfile {
        id: String,
        profile: kalypso_lib::sandbox::Profile,
    },
}

pub enum Ask {
    NewTask {
        agent: String,
    },
    /// The new task's check: a command KALYPSO runs when the agent says it's done (optional).
    TaskCheck {
        agent: String,
        title: String,
    },
    SendBack {
        id: String,
    },
    RunPlaybook {
        source: String,
        name: String,
    },
    ProviderKey {
        id: String,
        name: String,
    },
    Budget,
    /// A file of servers to import: an Ansible inventory, a CSV or an ssh config.
    ImportFile,
    /// A key file for the picked hosts that name none.
    ImportKey {
        hosts: Vec<kalypso_lib::servers::Found>,
    },
    /// Where skills come from: a folder, a git URL or owner/repo; then a branch, tag or commit.
    SkillSource,
    SkillRef {
        source: String,
    },
    /// The task harness's model turns per attempt; 0 for each agent's own limit.
    Turns,
    /// A fork's own monthly cap in dollars (optional).
    ForkCap {
        agent: String,
        at: Option<i64>,
    },
    /// A secret's name, then its value.
    SecretName,
    SecretValue {
        name: String,
    },
}

fn up_down(k: &KeyEvent, sel: &mut usize, len: usize) -> bool {
    match k.code {
        KeyCode::Up | KeyCode::Char('k') => *sel = sel.saturating_sub(1),
        KeyCode::Down | KeyCode::Char('j') => *sel = (*sel + 1).min(len.saturating_sub(1)),
        KeyCode::Home | KeyCode::Char('g') => *sel = 0,
        KeyCode::End | KeyCode::Char('G') => *sel = len.saturating_sub(1),
        _ => return false,
    }
    true
}

fn empty(f: &mut ratatui::Frame, area: Rect, title: &str, what: &str) {
    let lines = vec![Line::from(Span::from(title.to_string()).bold()), Line::from(dim(what.to_string()))];
    f.render_widget(Paragraph::new(lines).centered(), centered(area, 70, 2));
}

// ---------- Crew ----------

#[derive(Default)]
pub struct Crew {
    pub agents: Vec<AgentRecord>,
    sel: usize,
    recent: Vec<(String, String)>,
    recent_for: String,
    /// The fork `P` was pressed on once; a second `P` promotes it.
    armed: Option<String>,
}

impl Crew {
    pub fn click(&mut self, row: usize, st: &AppState, ns: &str) {
        if row < self.agents.len() {
            self.sel = row;
            let _ = self.load_recent(st, ns);
        }
    }

    pub fn load(&mut self, st: &AppState, ns: &str) -> Res<()> {
        self.agents = ipc::agent_list(Core(st), ns.into())?;
        self.agents.sort_by_key(|a| !a.master);
        self.sel = self.sel.min(self.agents.len().saturating_sub(1));
        self.recent_for.clear();
        self.load_recent(st, ns)
    }

    /// The selected agent's latest run, last lines first.
    fn load_recent(&mut self, st: &AppState, ns: &str) -> Res<()> {
        let Some(a) = self.agents.get(self.sel) else { return Ok(()) };
        if self.recent_for == a.id {
            return Ok(());
        }
        self.recent_for = a.id.clone();
        self.recent.clear();
        if let Some(run) = ipc::agent_runs(Core(st), ns.into(), a.id.clone(), Some(1))?.into_iter().next() {
            let events = ipc::agent_events(Core(st), ns.into(), run.id, None)?;
            self.recent = events.into_iter().rev().take(40).map(|e| (e.kind, e.text)).collect();
        }
        Ok(())
    }

    pub fn selected(&self) -> Option<&AgentRecord> {
        self.agents.get(self.sel)
    }

    pub fn key(&mut self, k: &KeyEvent, st: &AppState, ns: &str) -> Out {
        if up_down(k, &mut self.sel, self.agents.len()) {
            self.armed = None;
            let _ = self.load_recent(st, ns);
            return Out::None;
        }
        let Some(a) = self.agents.get(self.sel) else { return Out::None };
        if k.code == KeyCode::Char('P') {
            if a.forked_from.is_none() {
                return Out::Toast(format!("{} isn't a fork; P promotes a fork over its parent", a.name));
            }
            let id = a.id.clone();
            if self.armed.as_deref() == Some(id.as_str()) {
                self.armed = None;
                return Out::Op(Op::Promote { id });
            }
            let name = a.name.clone();
            self.armed = Some(id);
            return Out::Toast(format!("P again: {name} takes its parent's place; the parent is stopped and kept as -archived"));
        }
        let live = matches!(a.status.as_str(), "running" | "starting" | "restarting");
        let action = match k.code {
            KeyCode::Char('s') if live => "stop",
            KeyCode::Char('s') => "start",
            KeyCode::Char('p') if a.status == "paused" => "resume",
            KeyCode::Char('p') if live => "pause",
            KeyCode::Char('t') if !a.master => return Out::Ask(Ask::NewTask { agent: a.id.clone() }),
            KeyCode::Char('m') => return Out::AgentModel(a.id.clone()),
            KeyCode::Char('f') if !a.master => return Out::Fork(a.id.clone()),
            KeyCode::Char('v') if a.forked_from.is_some() => return Out::Compare(a.id.clone()),
            KeyCode::Enter | KeyCode::Char('c') if !a.master => return Out::ChatWith(a.id.clone()),
            KeyCode::Char('r') => "restart",
            _ => return Out::None,
        };
        Out::Op(Op::Agent { id: a.id.clone(), action })
    }

    pub fn draw(&self, f: &mut ratatui::Frame, area: Rect) {
        if self.agents.is_empty() {
            return empty(f, area, "No agents yet", "Ask kalypso in Chat to set some up, or add them in the desktop app.");
        }
        let [list, detail] = Layout::horizontal([Constraint::Length(42), Constraint::Min(30)]).spacing(1).areas(area);
        let rows = self.agents.iter().enumerate().map(|(i, a)| {
            let picked = i == self.sel;
            let name = if a.master { format!("{} ★", a.name) } else { a.name.clone() };
            let mut line = vec![Span::styled(if picked { "▌ " } else { "  " }, Style::new().fg(th().accent))];
            line.push(if picked { Span::from(name).bold() } else { Span::from(name) });
            Row::new(vec![Cell::from(Line::from(line)), Cell::from(Line::from(status(&a.status)))])
        });
        let table =
            Table::new(rows, [Constraint::Min(18), Constraint::Length(14)]).block(panel(&format!("Crew · {}", self.agents.len()), true));
        f.render_widget(table, list);

        let Some(a) = self.selected() else { return };
        let field = |k: &str, v: String| Line::from(vec![dim(format!("{k:<10}")), Span::from(v)]);
        let mut lines = vec![Line::from(vec![accent(a.name.clone()), dim(format!("  {}", a.role))]), Line::from(status(&a.status))];
        if !a.status_reason.is_empty() {
            lines.push(Line::from(dim(short(&a.status_reason, 120))));
        }
        lines.push(Line::default());
        lines.push(field("model", if a.model.is_empty() { a.runtime.clone() } else { a.model.clone() }));
        lines
            .push(field("effort", if a.effort_now.is_empty() { a.effort.clone() } else { format!("{} ({} now)", a.effort, a.effort_now) }));
        if let Some(repo) = &a.repo {
            lines.push(field("repo", format!("{repo}{}", a.branch.as_deref().map(|b| format!(" @ {b}")).unwrap_or_default())));
        }
        lines.push(field("restart", a.restart.clone()));
        if let Some(from) = &a.forked_from {
            lines.push(field("fork of", from.clone()));
        }
        lines.push(Line::default());
        lines.push(Line::from(Span::from("Latest run").bold()));
        if self.recent.is_empty() {
            lines.push(Line::from(dim("Nothing yet.")));
        }
        for (kind, text) in self.recent.iter().take(30) {
            let color = match kind.as_str() {
                "error" => th().red,
                "text" | "result" => ratatui::style::Color::White,
                _ => th().dim,
            };
            lines.push(Line::from(vec![dim(format!("{kind:<8} ")), Span::styled(short(text, 160), Style::new().fg(color))]));
        }
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }).block(panel("", false)), detail);
    }
}

// ---------- Board ----------

const COLUMNS: [&str; 5] = ["queued", "running", "review", "done", "failed"];

#[derive(Default)]
pub struct Board {
    tasks: Vec<Task>,
    names: std::collections::HashMap<String, String>,
    col: usize,
    row: usize,
}

impl Board {
    /// A click `x` of `width` across: that column.
    pub fn click(&mut self, x: u16, width: u16) {
        self.col = (x as usize * COLUMNS.len() / width.max(1) as usize).min(COLUMNS.len() - 1);
        self.row = 0;
    }

    pub fn load(&mut self, st: &AppState, ns: &str) -> Res<()> {
        self.tasks = ipc::task_list(Core(st), ns.into())?;
        self.names = ipc::agent_list(Core(st), ns.into())?.into_iter().map(|a| (a.id, a.name)).collect();
        Ok(())
    }

    fn column(&self, c: usize) -> Vec<&Task> {
        self.tasks.iter().filter(|t| t.status == COLUMNS[c]).collect()
    }

    fn selected(&self) -> Option<&Task> {
        self.column(self.col).get(self.row).copied()
    }

    pub fn key(&mut self, k: &KeyEvent, first_worker: Option<String>) -> Out {
        match k.code {
            KeyCode::Left | KeyCode::Char('h') => self.col = self.col.saturating_sub(1),
            KeyCode::Right | KeyCode::Char('l') => self.col = (self.col + 1).min(COLUMNS.len() - 1),
            KeyCode::Char('n') => {
                return match first_worker {
                    Some(agent) => Out::Ask(Ask::NewTask { agent }),
                    None => Out::Toast("Add an agent first: tasks go to a crew member.".into()),
                }
            }
            KeyCode::Char('y' | 'a') => {
                if let Some(t) = self.selected().filter(|t| t.status == "review") {
                    return Out::Op(Op::TaskReview { id: t.id.clone(), approve: true, note: String::new() });
                }
            }
            KeyCode::Char('x' | 'r') => {
                if let Some(t) = self.selected().filter(|t| t.status == "review") {
                    return Out::Ask(Ask::SendBack { id: t.id.clone() });
                }
            }
            KeyCode::Char('p') => {
                if let Some(t) = self.selected() {
                    let request = if t.description.is_empty() { t.title.clone() } else { format!("{}: {}", t.title, t.description) };
                    return Out::RunFor(request);
                }
            }
            _ => {
                let len = self.column(self.col).len();
                up_down(k, &mut self.row, len);
                return Out::None;
            }
        }
        self.row = self.row.min(self.column(self.col).len().saturating_sub(1));
        Out::None
    }

    pub fn draw(&self, f: &mut ratatui::Frame, area: Rect) {
        if self.tasks.is_empty() {
            return empty(f, area, "The Board is empty", "Press n to add a task, or ask kalypso to plan one in Chat.");
        }
        let [cols, detail] = Layout::vertical([Constraint::Min(6), Constraint::Length(8)]).areas(area);
        let areas = Layout::horizontal([Constraint::Fill(1); 5]).spacing(1).split(cols);
        for (c, name) in COLUMNS.iter().enumerate() {
            let tasks = self.column(c);
            let mut lines = Vec::new();
            for (r, t) in tasks.iter().enumerate() {
                let picked = c == self.col && r == self.row;
                let w = areas[c].width.saturating_sub(6) as usize;
                let bar = Span::styled(if picked { "▌ " } else { "  " }, Style::new().fg(th().accent));
                // Titles get two lines; the second is cut.
                let style = if picked { Style::new().bold() } else { Style::new() };
                let (first, rest) = split_at_word(&t.title, w);
                lines.push(Line::from(vec![bar.clone(), Span::styled(first, style)]));
                if !rest.is_empty() {
                    lines.push(Line::from(vec![bar.clone(), Span::styled(short(&rest, w), style)]));
                }
                let who = self.names.get(&t.agent_id).cloned().unwrap_or_default();
                let cost = if t.cost_usd > 0.0 { format!(" · ${:.2}", t.cost_usd) } else { String::new() };
                lines.push(Line::from(vec![Span::from("  "), dim(short(&format!("{who}{cost}"), w))]));
                lines.push(Line::default());
            }
            if tasks.is_empty() {
                lines.push(Line::from(Span::styled("  —", Style::new().fg(th().faint))));
            }
            let title = format!("{name} {}", tasks.len());
            f.render_widget(Paragraph::new(lines).block(panel(&title, c == self.col)), areas[c]);
        }

        let mut lines = Vec::new();
        match self.selected() {
            Some(t) => {
                let mut head = vec![Span::from(t.title.clone()).bold(), Span::from("  ")];
                head.extend(status(&t.status));
                lines.push(Line::from(head));
                for (label, text) in
                    [("note", &t.status_note), ("review", &t.review_note), ("asked", &t.description), ("result", &t.result)]
                {
                    if !text.is_empty() {
                        lines.push(Line::from(vec![dim(format!("{label:<8}")), Span::from(short(text, 300))]));
                    }
                }
            }
            None => lines.push(Line::from(dim("No task here."))),
        }
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }).block(panel("Task", false)), detail);
    }

    pub fn hints(&self) -> Vec<(&'static str, &'static str)> {
        let mut k = vec![("←→↑↓", "move"), ("n", "new task")];
        if self.selected().is_some_and(|t| t.status == "review") {
            k.extend([("y", "approve"), ("x", "send back")]);
        }
        if self.selected().is_some() {
            k.push(("p", "run a playbook on it"));
        }
        k
    }
}

/// The words of `s` that fit in `w` characters, and the rest.
fn split_at_word(s: &str, w: usize) -> (String, String) {
    if s.chars().count() <= w {
        return (s.to_string(), String::new());
    }
    let cut: String = s.chars().take(w).collect();
    match cut.rfind(' ') {
        Some(i) if i > 0 => (s[..i].to_string(), s[i + 1..].to_string()),
        _ => (cut.clone(), s[cut.len()..].to_string()),
    }
}

// ---------- Playbooks (workflows) ----------

#[derive(Default)]
pub struct Playbooks {
    books: Vec<kalypso_lib::playbook::PlaybookInfo>,
    runs: Vec<kalypso_lib::playbook::PlaybookRun>,
    sel: usize,
    /// The run `s` was pressed on once; a second `s` skips its phase.
    armed: Option<String>,
}

impl Playbooks {
    pub fn click(&mut self, row: usize) {
        if row < self.books.len() {
            self.sel = row;
        }
    }

    pub fn load(&mut self, st: &AppState, ns: &str) -> Res<()> {
        self.books = ipc::playbook_list(Core(st), ns.into())?;
        self.runs = ipc::playbook_runs(Core(st), ns.into())?;
        Ok(())
    }

    pub fn names(&self) -> Vec<String> {
        self.books.iter().map(|b| b.name.clone()).collect()
    }

    /// The playbook called `name`, as (source, name).
    pub fn find(&self, name: &str) -> Option<(String, String)> {
        self.books.iter().find(|b| b.name == name).map(|b| (b.source.clone(), b.name.clone()))
    }

    pub fn key(&mut self, k: &KeyEvent, st: &AppState, ns: &str) -> Out {
        if up_down(k, &mut self.sel, self.books.len()) {
            self.armed = None;
            return Out::None;
        }
        let Some(b) = self.books.get(self.sel) else { return Out::None };
        if k.code == KeyCode::Char('s') {
            let Some(r) = self.runs.iter().find(|r| r.name == b.name && matches!(r.status.as_str(), "running" | "waiting")) else {
                return Out::Toast("No run of it is going.".into());
            };
            if self.armed.as_deref() == Some(r.id.as_str()) {
                self.armed = None;
                return Out::Op(Op::PlaybookSkip { id: r.id.clone() });
            }
            let phase = r.phase.clone();
            self.armed = Some(r.id.clone());
            return Out::Toast(format!("s again to skip {phase}: its open tasks are cancelled"));
        }
        match k.code {
            KeyCode::Enter | KeyCode::Char('r') if !b.error.is_empty() => {
                Out::Toast(format!("{} can't run: {}", b.name, short(&b.error, 80)))
            }
            KeyCode::Enter | KeyCode::Char('r') if !b.approved => Out::Toast("Read it, then press y to approve this version first.".into()),
            KeyCode::Enter | KeyCode::Char('r') => Out::Ask(Ask::RunPlaybook { source: b.source.clone(), name: b.name.clone() }),
            KeyCode::Char('y' | 'A') => match ipc::playbook_approve(Core(st), ns.into(), b.source.clone(), b.content.clone()) {
                Ok(p) => {
                    let name = p.name.clone();
                    self.books[self.sel] = p;
                    Out::Toast(format!("{name}: approved"))
                }
                Err(e) => Out::Toast(e.to_string()),
            },
            KeyCode::Char('x') => match self.runs.iter().find(|r| r.name == b.name && r.status == "running") {
                Some(r) => Out::Op(Op::PlaybookStop { id: r.id.clone() }),
                None => Out::Toast("No run of it is going.".into()),
            },
            _ => Out::None,
        }
    }

    pub fn draw(&self, f: &mut ratatui::Frame, area: Rect) {
        if self.books.is_empty() {
            return empty(f, area, "No playbooks", "Add one in the desktop app, or in a repository's .kalypso/playbooks/.");
        }
        let [list, detail] = Layout::horizontal([Constraint::Length(40), Constraint::Min(30)]).spacing(1).areas(area);
        let lines: Vec<Line> = self
            .books
            .iter()
            .enumerate()
            .map(|(i, b)| {
                let picked = i == self.sel;
                let mark = if !b.error.is_empty() {
                    Span::styled("  ✗", Style::new().fg(th().red))
                } else if !b.approved {
                    Span::styled("  needs approval", Style::new().fg(th().yellow))
                } else {
                    Span::from("")
                };
                Line::from(vec![
                    Span::styled(if picked { "▌ " } else { "  " }, Style::new().fg(th().accent)),
                    if picked { Span::from(b.name.clone()).bold() } else { Span::from(b.name.clone()) },
                    mark,
                ])
            })
            .collect();
        f.render_widget(Paragraph::new(lines).block(panel(&format!("Playbooks · {}", self.books.len()), true)), list);

        let Some(b) = self.books.get(self.sel) else { return };
        let mut lines =
            vec![Line::from(vec![accent(b.name.clone()), dim(format!("  {} · {}", b.source, b.version.get(..8).unwrap_or(&b.version)))])];
        if !b.description.is_empty() {
            lines.push(Line::from(b.description.clone()));
        }
        if !b.error.is_empty() {
            lines.push(Line::from(Span::styled(b.error.clone(), Style::new().fg(th().red))));
        }
        lines.push(Line::default());
        lines.push(Line::from(Span::from("Phases").bold()));
        let n = b.phases.len().max(1);
        for (i, ph) in b.phases.iter().enumerate() {
            let gate = if ph.gate.is_empty() { String::new() } else { format!("  ⟶ {}", ph.gate) };
            lines.push(Line::from(vec![
                Span::styled(
                    format!(" {:>2} ", i + 1),
                    Style::new().fg(ratatui::style::Color::Black).bg(along(i as f64 / n as f64)).bold(),
                ),
                Span::from(format!("  {} ", ph.id)).bold(),
                dim(format!("by {}{gate}", ph.role)),
            ]));
        }
        let runs: Vec<_> = self.runs.iter().filter(|r| r.name == b.name).take(8).collect();
        lines.push(Line::default());
        lines.push(Line::from(Span::from("Runs").bold()));
        if runs.is_empty() {
            lines.push(Line::from(dim("Not run yet. Press r to start one.")));
        }
        for r in runs {
            let mut l = status(&r.status);
            l.push(dim(format!("  {}  ", r.phase)));
            l.push(Span::from(short(&r.request, 60)));
            if !r.note.is_empty() {
                l.push(dim(format!("  · {}", short(&r.note, 50))));
            }
            lines.push(Line::from(l));
        }
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }).block(panel("", false)), detail);
    }
}

// ---------- Inbox ----------

#[derive(Default)]
pub struct Inbox {
    notes: Vec<Notification>,
    sel: usize,
}

impl Inbox {
    pub fn click(&mut self, row: usize, len: usize) {
        if row < len {
            self.sel = row;
        }
    }

    pub fn load(&mut self, st: &AppState, ns: &str) -> Res<()> {
        self.notes = ipc::inbox_list(Core(st), ns.into())?.into_iter().filter(|n| n.kind != "approval").collect();
        Ok(())
    }

    pub fn key(&mut self, k: &KeyEvent, approvals: &[Value], st: &AppState, ns: &str) -> Out {
        let len = approvals.len() + self.notes.len();
        if up_down(k, &mut self.sel, len) {
            return Out::None;
        }
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);
        match (k.code, approvals.get(self.sel)) {
            (KeyCode::Char('y'), Some(a)) => Out::Decide { id: s(a, "id").into(), approve: true, remember: false },
            (KeyCode::Char('Y'), Some(a)) => Out::Decide { id: s(a, "id").into(), approve: true, remember: true },
            (KeyCode::Char('n'), Some(a)) if !shift => Out::Decide { id: s(a, "id").into(), approve: false, remember: false },
            (KeyCode::Char('m'), _) => match ipc::inbox_mark(Core(st), ns.into(), None, true) {
                Ok(()) => {
                    self.notes.iter_mut().for_each(|n| n.read = true);
                    Out::Toast("All read".into())
                }
                Err(e) => Out::Toast(e.to_string()),
            },
            _ => Out::None,
        }
    }

    pub fn draw(&self, f: &mut ratatui::Frame, area: Rect, approvals: &[Value]) {
        if approvals.is_empty() && self.notes.is_empty() {
            return empty(f, area, "All clear", "Approvals and news from the crew show up here.");
        }
        let [list, detail] = Layout::horizontal([Constraint::Percentage(45), Constraint::Percentage(55)]).spacing(1).areas(area);
        let sel = self.sel.min((approvals.len() + self.notes.len()).saturating_sub(1));
        let mut lines = Vec::new();
        let w = list.width.saturating_sub(8) as usize;
        for (i, a) in approvals.iter().enumerate() {
            let picked = i == sel;
            lines.push(Line::from(vec![
                Span::styled(if picked { "▌ " } else { "  " }, Style::new().fg(th().accent)),
                Span::styled("● ", Style::new().fg(th().yellow)),
                Span::styled(
                    short(&format!("{}  {}", s(a, "source"), s(a, "action")), w),
                    if picked { Style::new().bold() } else { Style::new() },
                ),
            ]));
        }
        for (j, n) in self.notes.iter().enumerate() {
            let picked = approvals.len() + j == sel;
            let dot = if n.read { Span::styled("  ", Style::new()) } else { Span::styled("● ", Style::new().fg(th().accent)) };
            let style = if picked {
                Style::new().bold()
            } else if n.read {
                Style::new().fg(th().dim)
            } else {
                Style::new()
            };
            lines.push(Line::from(vec![
                Span::styled(if picked { "▌ " } else { "  " }, Style::new().fg(th().accent)),
                dot,
                Span::styled(short(&n.title, w), style),
            ]));
        }
        f.render_widget(Paragraph::new(lines).block(panel(&format!("Inbox · {} waiting", approvals.len()), true)), list);

        let lines: Vec<Line> = if let Some(a) = approvals.get(sel) {
            let mut l = vec![
                Line::from(vec![Span::styled("Needs your approval", Style::new().fg(th().yellow).bold())]),
                Line::default(),
                Line::from(vec![dim("from      "), Span::from(s(a, "source").to_string()).bold()]),
                Line::from(vec![dim("policy    "), Span::from(s(a, "policy").to_string())]),
                Line::from(vec![dim("why       "), Span::from(s(a, "reason").to_string())]),
                Line::default(),
            ];
            l.extend(s(a, "detail").lines().map(|x| Line::from(Span::styled(x.to_string(), Style::new().fg(ratatui::style::Color::Gray)))));
            l.push(Line::default());
            l.push(keys(&[("y", "approve"), ("Y", "approve for this run"), ("n", "deny")]));
            l
        } else if let Some(n) = self.notes.get(sel - approvals.len()) {
            let mut l =
                vec![Line::from(Span::from(n.title.clone()).bold()), Line::from(dim(format!("{} · {}", n.kind, n.ts))), Line::default()];
            l.extend(n.body.lines().map(|x| Line::from(x.to_string())));
            l
        } else {
            vec![]
        };
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).block(panel("", false)), detail);
    }
}

// ---------- Sandboxes ----------

#[derive(Default)]
pub struct Sandboxes {
    list: Vec<SandboxRecord>,
    sel: usize,
    /// The sandbox `R` was pressed on once; a second `R` makes it again.
    armed: Option<String>,
}

impl Sandboxes {
    pub fn click(&mut self, row: usize) {
        if row < self.list.len() {
            self.sel = row;
        }
    }

    pub fn load(&mut self, st: &AppState, ns: &str) -> Res<()> {
        self.list = ipc::sandbox_list(Core(st), ns.into())?;
        Ok(())
    }

    /// The keys, the one waiting for its second press shown picked.
    pub fn hints(&self) -> Vec<(&'static str, &'static str)> {
        let armed = self.armed.as_deref().and_then(|a| a.split(':').next()).unwrap_or("");
        let pick = |k: &'static str, what: &'static str, again: &'static str| (k, if k == armed { again } else { what });
        vec![
            ("j/k", "pick"),
            ("enter", "shell"),
            ("s", "start/stop"),
            pick("R", "make again", "›again to make it again"),
            pick("i", "internet", "›again to change internet"),
            pick("t", "tools", "›again to change tools"),
        ]
    }

    pub fn key(&mut self, k: &KeyEvent) -> Out {
        if up_down(k, &mut self.sel, self.list.len()) {
            self.armed = None;
            return Out::None;
        }
        match (k.code, self.list.get(self.sel)) {
            (KeyCode::Char('s'), Some(b)) => Out::Op(Op::Sandbox { id: b.id.clone(), start: b.status != "running" }),
            (KeyCode::Char('o') | KeyCode::Enter, Some(b)) => Out::SandboxShell { id: b.id.clone(), start: b.status != "running" },
            // Both make the sandbox again, so each asks for a second press; armed is "key:id".
            (KeyCode::Char(c @ ('R' | 'i' | 't')), Some(b)) if self.armed.as_deref() == Some(format!("{c}:{}", b.id).as_str()) => {
                self.armed = None;
                match c {
                    'R' => Out::Op(Op::SandboxRebuild { id: b.id.clone() }),
                    'i' => Out::Op(Op::SandboxNetwork { id: b.id.clone(), network: flip(&b.network).into() }),
                    _ => Out::Op(Op::SandboxProfile { id: b.id.clone(), profile: next_tools(b.profile) }),
                }
            }
            (KeyCode::Char('R'), Some(b)) => {
                self.armed = Some(format!("R:{}", b.id));
                Out::Toast(format!("R again to make {} again: its files, /work included, are lost", b.name))
            }
            (KeyCode::Char('i'), Some(b)) => {
                self.armed = Some(format!("i:{}", b.id));
                Out::Toast(format!("i again to make {} again with internet {}: /work is lost", b.name, net_label(flip(&b.network))))
            }
            (KeyCode::Char('t'), Some(b)) => {
                self.armed = Some(format!("t:{}", b.id));
                Out::Toast(format!("t again to make {} again with the {} tools: /work is lost", b.name, next_tools(b.profile).as_str()))
            }
            _ => Out::None,
        }
    }

    pub fn draw(&self, f: &mut ratatui::Frame, area: Rect) {
        if self.list.is_empty() {
            return empty(f, area, "No sandboxes", "Agents get one when they start.");
        }
        let head = Row::new(["", "name", "status", "provider", "internet", "tools", "cpu · memory", "image"].map(|h| Cell::from(dim(h))))
            .bottom_margin(1);
        let rows = self.list.iter().enumerate().map(|(i, b)| {
            let picked = i == self.sel;
            let name = if picked { Span::from(b.name.clone()).bold() } else { Span::from(b.name.clone()) };
            Row::new(vec![
                Cell::from(Span::styled(if picked { "▌" } else { " " }, Style::new().fg(th().accent))),
                Cell::from(name),
                Cell::from(Line::from(status(&b.status))),
                Cell::from(b.runtime.clone()),
                Cell::from(match b.network.as_str() {
                    "isolated" | "namespace" => Span::styled("○ off", Style::new().fg(th().dim)),
                    n => Span::styled(format!("● {}", net_label(n)), Style::new().fg(th().green).bold()),
                }),
                Cell::from(Span::styled(b.profile.as_str(), Style::new().fg(if b.profile.is_standard() { th().dim } else { th().accent }))),
                Cell::from(format!("{} · {} MB", b.cpu, b.mem_mb)),
                Cell::from(dim(b.image.clone())),
            ])
        });
        let widths = [
            Constraint::Length(1),
            Constraint::Min(16),
            Constraint::Length(13),
            Constraint::Length(14),
            Constraint::Length(13),
            Constraint::Length(9),
            Constraint::Length(14),
            Constraint::Min(20),
        ];
        f.render_widget(
            Table::new(rows, widths).header(head).column_spacing(2).block(panel(&format!("Sandboxes · {}", self.list.len()), true)),
            area,
        );
    }
}

// ---------- Spend ----------

#[derive(Default)]
pub struct Spend {
    overview: Option<kalypso_lib::budget::BudgetOverview>,
    summary: Option<kalypso_lib::gateway::UsageSummary>,
    /// The five most expensive runs of the last 30 days.
    costly: Vec<kalypso_lib::gateway::UsageRun>,
    /// Over the last 30 days: (done, failed, what they cost in dollars).
    ended: (usize, usize, f64),
}

impl Spend {
    pub fn load(&mut self, st: &AppState, ns: &str) -> Res<()> {
        self.overview = Some(ipc::budget_overview(Core(st), ns.into())?);
        self.summary = Some(ipc::usage_summary(Core(st), Some(ns.into()), Some(14))?);
        self.costly = ipc::usage_runs(Core(st), ns.into(), Some(30), Some(true))?;
        // Failed tasks count in: that money was spent getting work done. Times are UTC text.
        let since = (chrono::Utc::now() - chrono::Duration::days(30)).format("%Y-%m-%d %H:%M:%S").to_string();
        self.ended = (0, 0, 0.0);
        for t in ipc::task_list(Core(st), ns.into())? {
            if matches!(t.status.as_str(), "done" | "failed") && t.finished_at.as_deref().is_some_and(|f| f >= since.as_str()) {
                if t.status == "done" {
                    self.ended.0 += 1
                } else {
                    self.ended.1 += 1
                }
                self.ended.2 += t.cost_usd;
            }
        }
        Ok(())
    }

    pub fn draw(&self, f: &mut ratatui::Frame, area: Rect) {
        let (Some(o), Some(u)) = (&self.overview, &self.summary) else { return };
        let quiet = u.totals.requests == 0;
        let [top, chart, models] =
            Layout::vertical([Constraint::Length(6), Constraint::Min(8), Constraint::Length(if quiet { 0 } else { 9 })]).areas(area);

        let [month, totals] = Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)]).spacing(1).areas(top);
        let limit = o.budget.monthly_limit;
        let ratio = if limit > 0 { (o.month_spent as f64 / limit as f64).clamp(0.0, 1.0) } else { 0.0 };
        let over = limit > 0 && ratio >= o.budget.alert_at;
        let label = if limit > 0 {
            format!("{} of {}  ·  {:.0}%", money(o.month_spent), money(limit), ratio * 100.0)
        } else {
            format!("{} · no monthly limit", money(o.month_spent))
        };
        let gauge = LineGauge::default()
            .ratio(ratio)
            .label(Span::from(label).bold())
            .filled_style(Style::new().fg(if over { th().yellow } else { th().accent }))
            .unfilled_style(Style::new().fg(th().faint))
            .line_set(symbols::line::THICK);
        let inner = panel("This month", true);
        let at = inner.inner(month);
        f.render_widget(inner, month);
        f.render_widget(gauge, Rect { y: at.y + 1, height: 1, ..at });

        let t = &u.totals;
        let stat = |v: String, what: &str| Line::from(vec![Span::from(format!("{v:>9}")).bold(), dim(format!("  {what}"))]);
        let lines = vec![
            stat(money(t.cost_micros), "spent in 14 days"),
            stat(t.requests.to_string(), "model calls"),
            stat(tokens(t.input_tokens + t.output_tokens), "tokens"),
            stat(tokens(t.cache_read), "read from cache"),
        ];
        f.render_widget(Paragraph::new(lines).block(panel("14 days", false)), totals);

        if quiet {
            return empty(f, chart, "No model calls in the last 14 days", "Spend per day and per model show up here once the crew works.");
        }
        let bars: Vec<Bar> = u
            .by_day
            .iter()
            .map(|d| {
                let day = d.name.get(8..10).unwrap_or(&d.name).to_string();
                Bar::default().value(d.totals.cost_micros.max(0) as u64).label(Line::from(day)).text_value(money(d.totals.cost_micros))
            })
            .collect();
        let width = if bars.is_empty() { 1 } else { ((chart.width.saturating_sub(4)) / bars.len() as u16).saturating_sub(1).clamp(3, 9) };
        let block = panel("Spend per day", false);
        if bars.is_empty() {
            f.render_widget(Paragraph::new(dim("No model calls in the last 14 days.")).block(block), chart);
        } else {
            let chart_w = BarChart::default()
                .data(BarGroup::default().bars(&bars))
                .bar_width(width)
                .bar_gap(1)
                .bar_style(Style::new().fg(th().accent))
                .value_style(Style::new().fg(ratatui::style::Color::Black).bg(th().accent))
                .label_style(Style::new().fg(th().dim))
                .block(block);
            f.render_widget(chart_w, chart);
        }

        let mut by_model: Vec<_> = u.by_model.iter().collect();
        by_model.sort_by_key(|g| -g.totals.cost_micros);
        let top_cost = by_model.first().map(|g| g.totals.cost_micros).unwrap_or(0).max(1);
        let rows = by_model.iter().take(6).map(|g| {
            let n = ((g.totals.cost_micros as f64 / top_cost as f64) * 20.0).round() as usize;
            Row::new(vec![
                Cell::from(g.name.clone()),
                Cell::from(Span::styled("━".repeat(n.max(1)), Style::new().fg(th().accent))),
                Cell::from(Line::from(money(g.totals.cost_micros)).right_aligned()),
                Cell::from(Line::from(dim(format!("{} calls", g.totals.requests))).right_aligned()),
            ])
        });
        let [models, costly] = Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)]).spacing(1).areas(models);
        let widths = [Constraint::Min(16), Constraint::Length(22), Constraint::Length(10), Constraint::Length(12)];
        f.render_widget(Table::new(rows, widths).column_spacing(2).block(panel("By model", false)), models);

        let (done, failed, spent) = self.ended;
        let per_task = if done > 0 {
            format!("${:.2} per done task, 30 days ({done} done, {failed} failed)", spent / done as f64)
        } else {
            "no task done in 30 days".into()
        };
        let rows = self.costly.iter().map(|r| {
            let t = &r.totals;
            let mut why = vec![format!("{} calls", t.requests), format!("context {}", tokens(r.context_max))];
            if t.errors > 0 {
                why.push(format!("{} retried", t.errors));
            }
            if r.loop_stops > 0 {
                why.push(format!("{} loop stops", r.loop_stops));
            }
            Row::new(vec![
                Cell::from(r.source.clone()),
                Cell::from(Line::from(money(t.cost_micros)).right_aligned()),
                Cell::from(dim(why.join(" · "))),
            ])
        });
        let widths = [Constraint::Length(18), Constraint::Length(9), Constraint::Min(20)];
        let title = format!("Most expensive · {per_task}");
        f.render_widget(Table::new(rows, widths).column_spacing(2).block(panel(&title, false)), costly);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_chat_models_are_offered_to_agents() {
        for m in ["gemini-3.5-flash-lite", "gemini-4-neon", "gpt-5", "openai/gpt-oss-120b"] {
            assert!(super::can_chat(m), "{m}");
        }
        for m in [
            "antigravity-preview-latest",
            "veo-3.0-generate",
            "gemini-embedding-001",
            "imagen-4.0",
            "aqa",
            "lyria-2",
            "gemini-2.5-flash-preview-tts",
        ] {
            assert!(!super::can_chat(m), "{m}");
        }
    }

    #[test]
    fn titles_split_between_words() {
        assert_eq!(super::split_at_word("Fix the flaky test", 9), ("Fix the".into(), "flaky test".into()));
        assert_eq!(super::split_at_word("short", 9), ("short".into(), String::new()));
        assert_eq!(super::split_at_word("abcdefghijkl", 5), ("abcde".into(), "fghijkl".into()));
    }
}

// ---------- Proofs ----------

/// The vault: secret names and where they may be used. Values never show here.
#[derive(Default)]
pub struct Vault {
    list: Vec<kalypso_lib::vault::SecretMeta>,
    sel: usize,
    /// The secret `X` was pressed on once; a second `X` deletes it.
    armed: Option<String>,
}

impl Vault {
    pub fn load(&mut self, st: &AppState, ns: &str) -> Res<()> {
        self.list = ipc::secret_list(Core(st), ns.into())?;
        self.sel = self.sel.min(self.list.len().saturating_sub(1));
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn click(&mut self, row: usize) {
        // Under the panel's edge, the header and its gap.
        if row >= 3 && row - 3 < self.list.len() {
            self.sel = row - 3;
        }
    }

    pub fn key(&mut self, k: &KeyEvent) -> Out {
        if up_down(k, &mut self.sel, self.list.len()) {
            self.armed = None;
            return Out::None;
        }
        match k.code {
            KeyCode::Char('n') => Out::Ask(Ask::SecretName),
            KeyCode::Char('d' | 'X') => match self.list.get(self.sel) {
                Some(s) if self.armed.as_deref() == Some(s.id.as_str()) => {
                    self.armed = None;
                    Out::Op(Op::SecretDelete { id: s.id.clone(), key: s.key.clone() })
                }
                Some(s) => {
                    self.armed = Some(s.id.clone());
                    Out::Toast(format!("d again to delete {}", s.key))
                }
                None => Out::None,
            },
            _ => Out::None,
        }
    }

    pub fn draw(&self, f: &mut ratatui::Frame, area: Rect) {
        if self.list.is_empty() {
            return empty(
                f,
                area,
                "The vault is empty",
                "Press n to add a secret. Agents get it as a file, never its value in their prompt.",
            );
        }
        let t = th();
        let rows = self.list.iter().enumerate().map(|(i, s)| {
            let style = if i == self.sel { Style::new().fg(t.accent).bold() } else { Style::new() };
            Row::new(vec![
                Cell::from(if i == self.sel { "▌" } else { " " }).style(Style::new().fg(t.accent)),
                Cell::from(s.key.clone()).style(style),
                Cell::from(s.scope.clone()).style(Style::new().fg(t.dim)),
                Cell::from("••••••••").style(Style::new().fg(t.faint)),
                Cell::from(s.updated_at.get(..16).unwrap_or(&s.updated_at).to_string()).style(Style::new().fg(t.dim)),
            ])
        });
        let table = Table::new(
            rows,
            [Constraint::Length(1), Constraint::Min(20), Constraint::Length(12), Constraint::Length(10), Constraint::Length(17)],
        )
        .header(Row::new(vec!["", "name", "scope", "value", "changed"]).style(Style::new().fg(t.dim)).bottom_margin(1))
        .block(panel(&format!("Vault · {}", self.list.len()), true));
        f.render_widget(table, area);
    }
}

/// Servers: the machines agents may reach over SSH, checked by KALYPSO.
#[derive(Default)]
pub struct Servers {
    list: Vec<kalypso_lib::servers::Server>,
    sel: usize,
    /// The server `X` was pressed on once; a second `X` deletes it.
    armed: Option<String>,
}

impl Servers {
    pub fn load(&mut self, st: &AppState, ns: &str) -> Res<()> {
        self.list = ipc::server_list(Core(st), ns.into())?;
        self.sel = self.sel.min(self.list.len().saturating_sub(1));
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn click(&mut self, row: usize) {
        if row >= 3 && row - 3 < self.list.len() {
            self.sel = row - 3;
        }
    }

    pub fn key(&mut self, k: &KeyEvent) -> Out {
        if up_down(k, &mut self.sel, self.list.len()) {
            self.armed = None;
            return Out::None;
        }
        let s = self.list.get(self.sel);
        match (k.code, s) {
            (KeyCode::Char('n'), _) => Out::Op(Op::ServerImport),
            (KeyCode::Char('i'), _) => Out::Ask(Ask::ImportFile),
            (KeyCode::Char('r' | 'c') | KeyCode::Enter, Some(s)) => Out::Op(Op::ServerCheck { id: s.id.clone() }),
            (KeyCode::Char('T'), Some(s)) if s.status == "host_key_changed" => Out::Op(Op::ServerTrust { id: s.id.clone() }),
            (KeyCode::Char('d' | 'X'), Some(s)) if self.armed.as_deref() == Some(s.id.as_str()) => {
                self.armed = None;
                Out::Op(Op::ServerDelete { id: s.id.clone(), name: s.name.clone() })
            }
            (KeyCode::Char('d' | 'X'), Some(s)) => {
                self.armed = Some(s.id.clone());
                Out::Toast(format!("d again to remove {}", s.name))
            }
            _ => Out::None,
        }
    }

    pub fn draw(&self, f: &mut ratatui::Frame, area: Rect) {
        if self.list.is_empty() {
            return empty(
                f,
                area,
                "No servers yet",
                "Press n to add the hosts in your ~/.ssh/config, or i to import an Ansible inventory or CSV. Agents reach them through KALYPSO, never with the key.",
            );
        }
        let t = th();
        let rows = self.list.iter().enumerate().map(|(i, s)| {
            let picked = i == self.sel;
            let (mark, color, what) = match s.status.as_str() {
                "up" => ("●", t.green, "up".to_string()),
                "down" => ("●", t.red, "down".to_string()),
                "host_key_changed" => ("!", t.yellow, "key changed (T)".to_string()),
                _ => ("○", t.faint, "not checked".to_string()),
            };
            let port = if s.port == 22 { String::new() } else { format!(":{}", s.port) };
            let system = [s.os.as_str(), s.arch.as_str()].iter().filter(|x| !x.is_empty()).copied().collect::<Vec<_>>().join(" · ");
            Row::new(vec![
                Cell::from(if picked { "▌" } else { " " }).style(Style::new().fg(t.accent)),
                Cell::from(s.name.clone()).style(if picked { Style::new().fg(t.accent).bold() } else { Style::new() }),
                Cell::from(Line::from(vec![
                    Span::styled(format!("{mark} "), Style::new().fg(color)),
                    Span::styled(what, Style::new().fg(color)),
                ])),
                Cell::from(dim(format!("{}@{}{port}", s.user, s.host))),
                Cell::from(dim(system)),
                Cell::from(dim(s.engines.join(" "))),
                Cell::from(dim(s.latency_ms.map(|m| format!("{m} ms")).unwrap_or_default())),
                Cell::from(Span::styled(s.tags.join(" "), Style::new().fg(t.accent))),
            ])
        });
        let table = Table::new(
            rows,
            [
                Constraint::Length(1),
                Constraint::Min(14),
                Constraint::Length(17),
                Constraint::Min(24),
                Constraint::Length(22),
                Constraint::Length(14),
                Constraint::Length(7),
                Constraint::Min(10),
            ],
        )
        .header(
            Row::new(vec!["", "name", "status", "address", "system", "engines", "ping", "tags"])
                .style(Style::new().fg(t.dim))
                .bottom_margin(1),
        )
        .column_spacing(2)
        .block(panel(&format!("Servers · {}", self.list.len()), true));
        f.render_widget(table, area);
        // Why a server is down, under the table.
        if let Some(s) = self.list.get(self.sel).filter(|s| !s.reason.is_empty()) {
            let y = area.y + 4 + self.list.len() as u16 + 1;
            if y + 1 < area.bottom() {
                let line = Rect { x: area.x + 3, y, width: area.width.saturating_sub(6), height: 1 };
                f.render_widget(Paragraph::new(dim(format!("{}: {}", s.name, s.reason))), line);
            }
        }
    }
}

/// Policies: calls waiting for approval on top, then every policy that applies here.
#[derive(Default)]
pub struct Policies {
    list: Vec<Policy>,
    sel: usize,
    /// Showing the picked policy's rule and spec.
    open: bool,
    /// The policy `d` was pressed on once; a second `d` deletes it.
    armed: Option<String>,
}

/// A spec's kind and what it checks, in words, as the desktop app says it.
fn spec_line(s: &Spec) -> (&'static str, String) {
    let list = |v: &[String]| v.join(", ");
    match s {
        Spec::Command { patterns } => ("command", format!("Commands matching {} pattern(s)", patterns.len())),
        Spec::Path { allow, deny } => ("path", format!("allow {} · deny {}", list(allow), list(deny))),
        Spec::Host { allow, deny } => ("host", format!("allow {} host(s) · deny {}", allow.len(), list(deny))),
        Spec::Secrets => ("secrets", "Any secret value of this namespace".into()),
        Spec::Cost { max } => ("cost", format!("Calls over ${:.2}", *max as f64 / 1e6)),
        Spec::Text => ("text", "Plain language: checked by the judge".into()),
        Spec::SecretRequest { names } if names.is_empty() => ("secret_request", "Any on-request secret".into()),
        Spec::SecretRequest { names } => ("secret_request", format!("Requests for {}", list(names))),
        Spec::Server { names, tags } => {
            let on: Vec<String> = names.iter().cloned().chain(tags.iter().map(|t| format!("servers tagged {t}"))).collect();
            ("server", if on.is_empty() { "Commands on any server".into() } else { format!("Commands on {}", on.join(" or ")) })
        }
    }
}

impl Policies {
    pub fn load(&mut self, st: &AppState, ns: &str) -> Res<()> {
        self.list = ipc::policy_list(Core(st), ns.into())?;
        Ok(())
    }

    pub fn click(&mut self, row: usize) {
        self.sel = row.saturating_sub(3);
    }

    pub fn key(&mut self, k: &KeyEvent, approvals: &[Value]) -> Out {
        let len = approvals.len() + self.list.len();
        if up_down(k, &mut self.sel, len) {
            self.armed = None;
            return Out::None;
        }
        let a = approvals.get(self.sel);
        let p = self.sel.checked_sub(approvals.len()).and_then(|i| self.list.get(i));
        match (k.code, a, p) {
            (KeyCode::Char('y'), Some(a), _) => Out::Decide { id: s(a, "id").into(), approve: true, remember: false },
            (KeyCode::Char('x'), Some(a), _) => Out::Decide { id: s(a, "id").into(), approve: false, remember: false },
            (KeyCode::Char('n'), ..) => Out::NewPolicy,
            (KeyCode::Enter, _, Some(_)) => {
                self.open = !self.open;
                Out::None
            }
            (KeyCode::Esc | KeyCode::Char('h'), ..) => {
                self.open = false;
                Out::None
            }
            (KeyCode::Char('d'), _, Some(p)) if self.armed.as_deref() == Some(p.id.as_str()) => {
                self.armed = None;
                Out::Op(Op::PolicyDelete { id: p.id.clone(), name: p.name.clone() })
            }
            (KeyCode::Char('d'), _, Some(p)) => {
                self.armed = Some(p.id.clone());
                Out::Toast(format!("d again to delete {}", p.name))
            }
            _ => Out::None,
        }
    }

    /// The `n` form: a server policy, by names and tags.
    pub fn form(ns: &str) -> crate::form::Form {
        let q = |header: &str, question: &str, options: &[(&str, &str)]| Question {
            header: header.into(),
            question: question.into(),
            options: options.iter().map(|(l, d)| Choice { label: l.to_string(), description: d.to_string() }).collect(),
            multi: false,
        };
        crate::form::Form::new(Asked {
            id: "policy-new".into(),
            ns: ns.into(),
            from: "New server policy".into(),
            questions: vec![
                q("Name", "What is the policy called?", &[]),
                q("Servers", "Server names, comma separated (globs like db-*). Empty with no tags: every server.", &[]),
                q("Tags", "Server tags, comma separated (prod, staging).", &[]),
                q(
                    "Action",
                    "What happens when an agent runs a command there?",
                    &[("approve", "ask you first"), ("block", "never run it"), ("warn", "run it and log a warning")],
                ),
            ],
            asked_at: String::new(),
        })
    }

    /// The form's answers as a new policy.
    pub fn submitted(answers: &[Answer]) -> Out {
        let text = |i: usize| answers.get(i).map(|a| a.other.trim().to_string()).unwrap_or_default();
        let split = |i: usize| text(i).split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect::<Vec<_>>();
        let enforcement = answers.get(3).and_then(|a| a.picked.first().cloned()).unwrap_or_else(|| text(3));
        let spec = Spec::Server { names: split(1), tags: split(2) };
        let rule = spec_line(&spec).1;
        Out::Op(Op::PolicyCreate(NewPolicy {
            name: text(0),
            rule,
            category: "deploy".into(),
            enforcement,
            applies_to: None,
            spec,
            everywhere: None,
        }))
    }

    pub fn draw(&self, f: &mut ratatui::Frame, area: Rect, approvals: &[Value]) {
        if approvals.is_empty() && self.list.is_empty() {
            return empty(f, area, "No policies", "Press n to add a server policy.");
        }
        let t = th();
        let sel = self.sel.min((approvals.len() + self.list.len()).saturating_sub(1));
        let p = sel.checked_sub(approvals.len()).and_then(|i| self.list.get(i));
        let [table_area, detail] =
            Layout::vertical([Constraint::Min(5), Constraint::Length(if self.open && p.is_some() { 10 } else { 0 })])
                .spacing(1)
                .areas(area);
        let bar = |picked: bool| Cell::from(if picked { "▌" } else { " " }).style(Style::new().fg(t.accent));
        let name = |n: String, picked: bool| Cell::from(n).style(if picked { Style::new().fg(t.accent).bold() } else { Style::new() });
        let waiting = approvals.iter().enumerate().map(|(i, a)| {
            Row::new(vec![
                bar(i == sel),
                name(s(a, "policy").to_string(), i == sel),
                Cell::from(Span::styled("● waiting", Style::new().fg(t.yellow))),
                Cell::from(Span::styled("y / x", Style::new().fg(t.yellow))),
                Cell::from(format!("{}: {}", s(a, "source"), s(a, "action"))),
            ])
        });
        let policies = self.list.iter().enumerate().map(|(j, p)| {
            let picked = approvals.len() + j == sel;
            let (kind, what) = spec_line(&p.spec);
            let row = Row::new(vec![
                bar(picked),
                name(p.name.clone(), picked),
                Cell::from(dim(kind)),
                Cell::from(p.enforcement.clone()),
                Cell::from(dim(what)),
            ]);
            if p.enabled {
                row
            } else {
                row.style(Style::new().fg(t.faint))
            }
        });
        let table = Table::new(
            waiting.chain(policies),
            [Constraint::Length(1), Constraint::Min(20), Constraint::Length(14), Constraint::Length(8), Constraint::Min(20)],
        )
        .header(Row::new(vec!["", "name", "kind", "action", "check"]).style(Style::new().fg(t.dim)).bottom_margin(1))
        .column_spacing(2)
        .block(panel(&format!("Policies · {} · {} waiting", self.list.len(), approvals.len()), true));
        f.render_widget(table, table_area);
        if let Some(p) = p.filter(|_| self.open) {
            let mut lines = vec![Line::from(Span::from(p.rule.clone())), Line::default()];
            let spec = serde_json::to_string_pretty(&p.spec).unwrap_or_default();
            lines.extend(spec.lines().map(|l| Line::from(dim(l.to_string()))));
            f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).block(panel(&p.name, false)), detail);
        }
    }
}

/// Proofs as a tree: one root per task (its check is the verdict), and under it the steps the
/// agent showed on the way. Proofs from no task group under their agent.
#[derive(Default)]
pub struct Proofs {
    list: Vec<kalypso_lib::proofs::Proof>,
    groups: Vec<Group>,
    /// The roots shown open, by key.
    open: std::collections::HashSet<String>,
    /// Show proofs from no task too (from before proofs needed one): hidden, they aren't milestones.
    loose: bool,
    sel: usize,
    /// How far the detail is scrolled, and whether it fills the page.
    scroll: u16,
    wide: bool,
}

struct Group {
    key: String,
    title: String,
    agent: String,
    /// The task's check, if one ran: the root's verdict (the newest).
    check: Option<usize>,
    /// The agent's own proofs, oldest first.
    steps: Vec<usize>,
}

/// One row of the tree: a root, or a step under it.
#[derive(Clone, Copy)]
enum Node {
    Root(usize),
    Step(usize, usize),
}

impl Proofs {
    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    pub fn len(&self) -> usize {
        self.groups.len()
    }

    pub fn load(&mut self, st: &AppState, ns: &str) -> Res<()> {
        self.list = kalypso_lib::proofs::list(&st.db, ns, 500)?;
        self.groups = group(&self.list);
        self.sel = self.sel.min(self.rows().len().saturating_sub(1));
        Ok(())
    }

    fn rows(&self) -> Vec<Node> {
        let mut rows = Vec::new();
        for (g, gr) in self.groups.iter().enumerate() {
            if gr.key.starts_with("agent:") && !self.loose {
                continue;
            }
            rows.push(Node::Root(g));
            if self.open.contains(&gr.key) {
                rows.extend(gr.steps.iter().map(|&p| Node::Step(g, p)));
            }
        }
        rows
    }

    fn toggle(&mut self, g: usize, open: Option<bool>) {
        let key = self.groups[g].key.clone();
        let now = open.unwrap_or(!self.open.contains(&key));
        if now {
            self.open.insert(key)
        } else {
            self.open.remove(&key)
        };
    }

    pub fn key(&mut self, k: &KeyEvent) -> Out {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let rows = self.rows();
        let at = rows.get(self.sel).copied();
        match (k.code, at) {
            (KeyCode::Char('d'), _) if ctrl => self.scroll = self.scroll.saturating_add(15),
            (KeyCode::Char('u'), _) if ctrl => self.scroll = self.scroll.saturating_sub(15),
            (KeyCode::Char('J') | KeyCode::PageDown, _) => self.scroll = self.scroll.saturating_add(3),
            (KeyCode::Char('K') | KeyCode::PageUp, _) => self.scroll = self.scroll.saturating_sub(3),
            (KeyCode::Char('f'), _) => self.wide = !self.wide,
            (KeyCode::Char('a'), _) => (self.loose, self.sel, self.scroll) = (!self.loose, 0, 0),
            (KeyCode::Esc, _) if self.wide => self.wide = false,
            // Open or close a root; on a step, enter shows it full width and h goes back up.
            (KeyCode::Enter | KeyCode::Char(' '), Some(Node::Root(g))) => self.toggle(g, None),
            (KeyCode::Char('l') | KeyCode::Right, Some(Node::Root(g))) => self.toggle(g, Some(true)),
            (KeyCode::Char('h') | KeyCode::Left, Some(Node::Root(g))) => self.toggle(g, Some(false)),
            (KeyCode::Char('h') | KeyCode::Left, Some(Node::Step(g, _))) => {
                self.sel = rows.iter().position(|n| matches!(n, Node::Root(r) if *r == g)).unwrap_or(0);
                self.toggle(g, Some(false));
                self.scroll = 0;
            }
            (KeyCode::Enter, Some(Node::Step(..))) => self.wide = !self.wide,
            _ => {
                if up_down(k, &mut self.sel, rows.len()) {
                    self.scroll = 0;
                }
            }
        }
        Out::None
    }

    pub fn click(&mut self, row: usize) {
        if self.wide {
            return;
        }
        match self.rows().get(row).copied() {
            // A click on the picked root opens or closes it.
            Some(Node::Root(g)) if row == self.sel => self.toggle(g, None),
            Some(_) => (self.sel, self.scroll) = (row, 0),
            None => {}
        }
    }

    pub fn draw(&self, f: &mut ratatui::Frame, area: Rect) {
        if self.list.is_empty() {
            return empty(
                f,
                area,
                "No proofs yet",
                "Task checks land here, and anything an agent shows with `kx-proof run \"what\" -- command`.",
            );
        }
        let rows = self.rows();
        let loose = self.groups.iter().filter(|g| g.key.starts_with("agent:")).map(|g| g.steps.len()).sum::<usize>();
        if rows.is_empty() {
            return empty(
                f,
                area,
                "No milestones proven yet",
                &format!("Proofs mark a task's milestones. a shows {loose} older ones from no task."),
            );
        }
        let t = th();
        let split =
            if self.wide { [Constraint::Length(0), Constraint::Min(30)] } else { [Constraint::Percentage(42), Constraint::Min(30)] };
        let [list, detail] = Layout::horizontal(split).spacing(1).areas(area);
        let when = |p: &kalypso_lib::proofs::Proof| dim(p.created_at.get(5..16).unwrap_or_default().replace('T', " "));
        let table = rows.iter().enumerate().map(|(i, n)| {
            let picked = i == self.sel;
            let bar = Span::styled(if picked { "▌" } else { " " }, Style::new().fg(t.accent));
            let bold = |s: String| if picked { Span::from(s).bold() } else { Span::from(s) };
            match *n {
                Node::Root(g) => {
                    let gr = &self.groups[g];
                    let (mark, color) = root_mark(gr, &self.list);
                    let arrow = if gr.steps.is_empty() {
                        "  "
                    } else if self.open.contains(&gr.key) {
                        "▾ "
                    } else {
                        "▸ "
                    };
                    let newest = gr.check.into_iter().chain(gr.steps.iter().copied()).min().map(|p| &self.list[p]);
                    Row::new(vec![
                        Cell::from(Line::from(vec![
                            bar,
                            dim(arrow),
                            Span::styled(format!("{mark} "), Style::new().fg(color)),
                            bold(gr.title.clone()),
                        ])),
                        Cell::from(dim(match gr.steps.len() {
                            0 => String::new(),
                            1 => "1 step".into(),
                            n => format!("{n} steps"),
                        })),
                        Cell::from(newest.map(when).unwrap_or_default()),
                    ])
                }
                Node::Step(g, p) => {
                    let pr = &self.list[p];
                    let last = self.groups[g].steps.last() == Some(&p);
                    let (mark, color) = mark(pr);
                    Row::new(vec![
                        Cell::from(Line::from(vec![
                            bar,
                            Span::styled(if last { "  └ " } else { "  ├ " }, Style::new().fg(t.faint)),
                            Span::styled(format!("{mark} "), Style::new().fg(color)),
                            if picked { Span::from(pr.title.clone()).bold() } else { dim(pr.title.clone()) },
                        ])),
                        Cell::from(dim(pr.exit_code.map(|n| format!("exit {n}")).unwrap_or_default())),
                        Cell::from(when(pr)),
                    ])
                }
            }
        });
        let verified = self.list.iter().filter(|p| p.verified()).count();
        let title = format!("Proofs · {} tasks · {verified} verified", self.groups.iter().filter(|g| !g.key.starts_with("agent:")).count());
        f.render_widget(
            Table::new(table, [Constraint::Min(16), Constraint::Length(9), Constraint::Length(11)]).block(panel(&title, true)),
            list,
        );

        let Some(&node) = rows.get(self.sel) else { return };
        let (lines, output);
        match node {
            Node::Step(_, p) => {
                output = clean(&self.list[p].output);
                lines = proof_detail(&self.list[p], &output);
            }
            Node::Root(g) => {
                let gr = &self.groups[g];
                output = gr.check.map(|c| clean(&self.list[c].output)).unwrap_or_default();
                lines = root_detail(gr, &self.list, &output);
            }
        }
        let hint = match (node, self.wide) {
            (_, true) => " J/K scroll · f back ",
            (Node::Root(_), _) => " enter open · J/K scroll · f full width ",
            _ => " h back up · J/K scroll · enter full width ",
        };
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).scroll((self.scroll, 0)).block(panel(hint, false)), detail);
    }
}

/// Proofs into roots: by task, else by agent; newest root first, steps oldest first.
fn group(list: &[kalypso_lib::proofs::Proof]) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    for (i, p) in list.iter().enumerate() {
        let key = if p.task_id.is_empty() { format!("agent:{}", p.agent_id) } else { p.task_id.clone() };
        let g = match groups.iter().position(|g| g.key == key) {
            Some(g) => g,
            None => {
                let agent = if p.agent.is_empty() { p.agent_id.clone() } else { p.agent.clone() };
                let title = match p.task.as_str() {
                    "" if p.task_id.is_empty() => format!("{agent}: not part of a task"),
                    "" => "a task that's gone".into(),
                    t => t.to_string(),
                };
                groups.push(Group { key, title, agent, check: None, steps: Vec::new() });
                groups.len() - 1
            }
        };
        match p.kind.as_str() {
            "check" if groups[g].check.is_none() => groups[g].check = Some(i),
            "check" => {}
            _ => groups[g].steps.insert(0, i),
        }
    }
    groups
}

fn root_mark(g: &Group, list: &[kalypso_lib::proofs::Proof]) -> (&'static str, ratatui::style::Color) {
    match g.check.map(|c| &list[c]) {
        Some(c) => mark(c),
        None => ("○", th().faint),
    }
}

fn clean(output: &str) -> String {
    output.lines().map(crate::shell::strip_ansi).collect::<Vec<_>>().join("\n")
}

/// A root: its verdict, its check's command and output, and how the agent got there.
fn root_detail<'a>(g: &Group, list: &[kalypso_lib::proofs::Proof], output: &'a str) -> Vec<Line<'a>> {
    let t = th();
    let (root, color) = root_mark(g, list);
    let check = g.check.map(|c| &list[c]);
    let verdict = match check {
        Some(c) if c.passed() => "verified: the task's check passed (KALYPSO ran it)".to_string(),
        Some(c) => format!("the task's check failed: {}", c.exit_code.map_or("timed out".into(), |n| format!("exit {n}"))),
        None if g.key.starts_with("agent:") => "not part of a task, so nothing here is verified".to_string(),
        None => "no check has run for this task: nothing here is verified".to_string(),
    };
    let mut lines = vec![
        Line::from(vec![Span::styled(format!("{root} "), Style::new().fg(color).bold()), Span::from(g.title.clone()).bold()]),
        Line::from(Span::styled(verdict, Style::new().fg(color))),
        Line::default(),
        Line::from(vec![dim(format!("{:<9}", "agent")), Span::from(g.agent.clone())]),
    ];
    if let Some(c) = check {
        lines.push(Line::default());
        lines.push(Line::from(vec![Span::styled("$ ", Style::new().fg(t.accent)), Span::from(c.command.clone()).bold()]));
        lines.extend(rendered(output));
    }
    if !g.steps.is_empty() {
        lines.push(Line::default());
        lines.push(Line::from(Span::styled("How it got there", Style::new().fg(t.accent).bold())));
        for &p in &g.steps {
            let p = &list[p];
            let (m, c) = mark(p);
            lines.push(Line::from(vec![
                Span::styled(format!("  {m} "), Style::new().fg(c)),
                Span::from(p.title.clone()),
                dim(format!("  {}", p.exit_code.map(|n| format!("exit {n}")).unwrap_or_default())),
            ]));
        }
    }
    lines
}

/// One proof: what it is, who chose it, the command and its output.
fn proof_detail<'a>(p: &kalypso_lib::proofs::Proof, output: &'a str) -> Vec<Line<'a>> {
    let t = th();
    let (mark, color) = mark(p);
    let field = |k: &str, v: String| Line::from(vec![dim(format!("{k:<9}")), Span::from(v)]);
    let exit = match p.exit_code {
        Some(n) => format!("exit {n}"),
        None => "timed out".into(),
    };
    let verdict = match p.kind.as_str() {
        "note" => "the agent's word, not checked".to_string(),
        "check" if p.passed() => "verified: the task's check passed (KALYPSO ran it)".to_string(),
        "check" => format!("the task's check failed: {exit}"),
        _ if own_script(&p.command) => format!("not verified: the agent chose it and runs its own script; KALYPSO ran it, {exit}"),
        _ => format!("not verified: the agent chose the command; KALYPSO ran it, {exit}"),
    };
    let mut lines = vec![
        Line::from(vec![Span::styled(format!("{mark} "), Style::new().fg(color).bold()), Span::from(p.title.clone()).bold()]),
        Line::from(Span::styled(verdict, Style::new().fg(color))),
        Line::default(),
        field("agent", if p.agent.is_empty() { p.agent_id.clone() } else { p.agent.clone() }),
    ];
    if !p.task.is_empty() {
        lines.push(field("task", p.task.clone()));
    }
    lines.push(field("when", p.created_at.replace('T', " ")));
    if !p.link.is_empty() {
        lines.push(Line::from(vec![dim(format!("{:<9}", "link")), Span::styled(p.link.clone(), Style::new().fg(t.accent2).underlined())]));
    }
    if !p.command.is_empty() {
        lines.push(Line::default());
        lines.push(Line::from(vec![Span::styled("$ ", Style::new().fg(t.accent)), Span::from(p.command.clone()).bold()]));
    }
    lines.extend(rendered(output));
    lines
}

/// Output read like a chat message: Markdown rendered, code and diffs coloured, full brightness.
fn rendered(output: &str) -> Vec<Line<'_>> {
    if output.is_empty() {
        return Vec::new();
    }
    let mut body = Vec::new();
    crate::chat::message(&mut body, "kalypso", th().faint, output);
    let mut lines = vec![Line::default()];
    for mut l in body.into_iter().skip(1) {
        if l.spans.first().is_some_and(|s| s.content.contains('▎')) {
            l.spans.remove(0); // the chat's message bar
        }
        lines.push(l);
    }
    lines
}

/// ✓ and ✗ only for task checks; what the agent ran itself is "·", whatever its exit code.
fn mark(p: &kalypso_lib::proofs::Proof) -> (&'static str, ratatui::style::Color) {
    let t = th();
    match (p.kind.as_str(), p.exit_code) {
        ("note", _) => ("✎", t.accent2),
        ("check", Some(0)) => ("✓", t.green),
        ("check", _) => ("✗", t.red),
        _ => ("·", t.dim),
    }
}

/// The command runs a file in /work, where the agent writes: a test it wrote itself.
/// shortcut: spots `python3 x.py`, `bash ./x.sh`, `/work/x` and the like, not every way to run a file.
fn own_script(cmd: &str) -> bool {
    let words: Vec<&str> = cmd.split_whitespace().collect();
    let runner = |w: &str| matches!(w, "python" | "python3" | "node" | "bash" | "sh" | "ruby" | "perl" | "deno" | "bun" | "php");
    let file = |w: &str| w.starts_with("/work/") || w.starts_with("./") || (!w.starts_with('-') && !w.contains('/') && w.contains('.'));
    match words.as_slice() {
        [w, ..] if w.starts_with("/work/") || w.starts_with("./") => true,
        [r, rest @ ..] if runner(r) => rest.iter().find(|w| !w.starts_with('-')).is_some_and(|w| file(w)),
        _ => false,
    }
}

#[cfg(test)]
mod proof_tests {
    fn proof(id: i64, task: &str, kind: &str) -> kalypso_lib::proofs::Proof {
        kalypso_lib::proofs::Proof {
            id,
            ns: "w".into(),
            agent_id: "a1".into(),
            agent: "pentester".into(),
            task_id: task.into(),
            task: if task.is_empty() { String::new() } else { format!("task {task}") },
            kind: kind.into(),
            title: format!("p{id}"),
            command: String::new(),
            exit_code: Some(0),
            output: String::new(),
            link: String::new(),
            created_at: String::new(),
        }
    }

    #[test]
    fn proofs_group_under_their_task_with_the_check_on_top() {
        // Newest first, as the store lists them.
        let list = [proof(5, "t1", "check"), proof(4, "", "run"), proof(3, "t1", "run"), proof(2, "t1", "run")];
        let g = super::group(&list);
        assert_eq!(g.len(), 2);
        assert_eq!((g[0].title.as_str(), g[0].check, g[0].steps.clone()), ("task t1", Some(0), vec![3, 2]));
        assert_eq!((g[1].title.as_str(), g[1].check, g[1].steps.clone()), ("pentester: not part of a task", None, vec![1]));
    }

    #[test]
    fn spots_a_script_the_agent_wrote() {
        for own in ["python3 check_all.py", "bash ./run.sh", "/work/t.sh", "./t", "python3 -u /work/a.py"] {
            assert!(super::own_script(own), "{own}");
        }
        for not in ["npm test", "curl -sI https://x.kr", "pytest -q", "python3 -m pytest", "cargo test"] {
            assert!(!super::own_script(not), "{not}");
        }
    }
}

// ---------- Models ----------

#[derive(Default)]
pub struct Models {
    list: Vec<kalypso_lib::providers::ModelProvider>,
    sel: usize,
    /// Models each provider offers, once asked: provider id → names.
    pub models: std::collections::HashMap<String, Vec<String>>,
    /// In the model list (l) rather than the providers.
    inside: bool,
    msel: usize,
    /// kalypso's model now.
    pub current: String,
    /// The provider `d` was pressed on once; a second `d` removes its key.
    armed: Option<String>,
}

/// Models that can't run an agent (speech, images, embeddings, Google's single-turn previews).
/// The same list as NOT_AGENTS in src/components/Providers.tsx.
pub fn can_chat(model: &str) -> bool {
    static NOT: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)whisper|tts|transcri|speech|audio|guard|moderation|embed|rerank|dall-?e|image|allam|distil|-instruct-v0|davinci|babbage|antigravity|\bveo|lyria|\baqa").unwrap()
    });
    !NOT.is_match(model)
}

impl Models {
    /// The providers with a key, by id.
    pub fn connected(&self) -> Vec<String> {
        self.list.iter().filter(|p| p.connected).map(|p| p.id.clone()).collect()
    }

    pub fn load(&mut self, st: &AppState, ns: &str) -> Res<()> {
        let mut list = ipc::provider_list(Core(st), ns.into())?;
        list.sort_by_key(|p| (!p.connected, p.local, p.name.to_lowercase()));
        self.list = list;
        self.current = kalypso_lib::agent::master::get(&st.db, ns).ok().flatten().map(|m| m.model).unwrap_or_default();
        Ok(())
    }

    /// `provider/model` names of every chat model loaded so far, for `:model`.
    pub fn names(&self) -> Vec<String> {
        let mut v: Vec<String> =
            self.models.iter().flat_map(|(p, ms)| ms.iter().filter(|m| can_chat(m)).map(move |m| full_name(p, m))).collect();
        v.sort();
        v
    }

    pub fn click(&mut self, row: usize) {
        if row < self.list.len() {
            (self.sel, self.inside) = (row, false);
        }
    }

    pub fn key(&mut self, k: &KeyEvent) -> Out {
        let Some(p) = self.list.get(self.sel) else { return Out::None };
        let models = self.models.get(&p.id).cloned().unwrap_or_default();
        if self.inside {
            if up_down(k, &mut self.msel, models.len()) {
                return Out::None;
            }
            return match k.code {
                KeyCode::Char('h') | KeyCode::Left | KeyCode::Esc => {
                    self.inside = false;
                    Out::None
                }
                KeyCode::Char('u') | KeyCode::Enter => match models.get(self.msel) {
                    Some(m) => Out::Op(Op::UseModel { agent: None, model: full_name(&p.id, m) }),
                    None => Out::None,
                },
                _ => Out::None,
            };
        }
        if up_down(k, &mut self.sel, self.list.len()) {
            return Out::None;
        }
        match k.code {
            KeyCode::Char('n' | 'K' | 'c') => Out::Ask(Ask::ProviderKey { id: p.id.clone(), name: p.name.clone() }),
            KeyCode::Char('d' | 'X') if p.connected && self.armed.as_deref() == Some(p.id.as_str()) => {
                self.armed = None;
                Out::Op(Op::ProviderRemove { id: p.id.clone() })
            }
            KeyCode::Char('d' | 'X') if p.connected => {
                self.armed = Some(p.id.clone());
                Out::Toast(format!("d again to remove the {} key", p.name))
            }
            KeyCode::Char('l') | KeyCode::Right | KeyCode::Enter if p.connected || !p.needs_key => {
                if models.is_empty() {
                    return Out::Models(p.id.clone());
                }
                (self.inside, self.msel) = (true, 0);
                Out::None
            }
            KeyCode::Char('l') | KeyCode::Right | KeyCode::Enter => Out::Ask(Ask::ProviderKey { id: p.id.clone(), name: p.name.clone() }),
            _ => Out::None,
        }
    }

    pub fn hints(&self) -> Vec<(&'static str, &'static str)> {
        if self.inside {
            return vec![("j/k", "pick"), ("u", "use for kalypso"), ("h", "back")];
        }
        vec![("j/k", "pick"), ("enter", "models"), ("n", "add key"), ("d d", "remove key")]
    }

    pub fn draw(&self, f: &mut ratatui::Frame, area: Rect) {
        let t = th();
        let [list, detail] = Layout::horizontal([Constraint::Length(40), Constraint::Min(30)]).spacing(1).areas(area);
        let connected = self.list.iter().filter(|p| p.connected).count();
        let rows = self.list.iter().enumerate().map(|(i, p)| {
            let picked = i == self.sel;
            let (dot, color) = if p.connected { ("●", t.green) } else { ("○", t.faint) };
            let name = if picked { Span::from(p.name.clone()).bold() } else { Span::from(p.name.clone()) };
            let tag = if p.local {
                "local"
            } else if !p.free.is_empty() {
                "free tier"
            } else {
                ""
            };
            Row::new(vec![
                Cell::from(Line::from(vec![
                    Span::styled(if picked { "▌" } else { " " }, Style::new().fg(t.accent)),
                    Span::styled(format!("{dot} "), Style::new().fg(color)),
                    name,
                ])),
                Cell::from(dim(tag)),
            ])
        });
        let title = format!("Providers · {connected} connected");
        f.render_widget(Table::new(rows, [Constraint::Min(20), Constraint::Length(10)]).block(panel(&title, !self.inside)), list);

        let Some(p) = self.list.get(self.sel) else { return };
        let field = |k: &str, v: String| Line::from(vec![dim(format!("{k:<10}")), Span::from(v)]);
        let mut lines = vec![Line::from(gradient(&p.name, true))];
        lines.push(if p.connected {
            Line::from(Span::styled("● connected", Style::new().fg(t.green)))
        } else if p.needs_key {
            Line::from(vec![Span::styled("○ not connected", Style::new().fg(t.dim)), dim("  press n to paste a key")])
        } else {
            Line::from(Span::styled("○ needs no key: enter lists its models", Style::new().fg(t.dim)))
        });
        if !p.note.is_empty() {
            lines.push(Line::from(dim(p.note.clone())));
        }
        lines.push(Line::default());
        if !p.keys_url.is_empty() {
            lines.push(Line::from(vec![
                dim(format!("{:<10}", "keys at")),
                Span::styled(p.keys_url.clone(), Style::new().fg(t.accent2).underlined()),
            ]));
        }
        if !p.free.is_empty() {
            lines.push(field("free", p.free.clone()));
        }
        if !p.base_url.is_empty() {
            lines.push(field("address", p.base_url.clone()));
        }
        lines.push(field("runs on", p.runtime.clone()));
        if !self.current.is_empty() {
            lines.push(field("kalypso", self.current.clone()));
        }
        lines.push(Line::default());
        match self.models.get(&p.id) {
            None => lines.push(Line::from(dim("Models: press enter to list them."))),
            Some(ms) if ms.is_empty() => lines.push(Line::from(dim("It lists no models."))),
            Some(ms) => {
                lines.push(Line::from(Span::from(format!("Models · {}", ms.len())).bold()));
                let skip = self.msel.saturating_sub(detail.height.saturating_sub(lines.len() as u16 + 4) as usize);
                for (i, m) in ms.iter().enumerate().skip(skip) {
                    let picked = self.inside && i == self.msel;
                    let using = full_name(&p.id, m) == self.current || *m == self.current;
                    let mut l = vec![Span::styled(if picked { "▌ " } else { "  " }, Style::new().fg(t.accent))];
                    l.push(if picked { Span::styled(m.clone(), Style::new().fg(t.accent).bold()) } else { Span::from(m.clone()) });
                    if using {
                        l.push(Span::styled("  ✻ kalypso", Style::new().fg(t.accent2)));
                    }
                    lines.push(Line::from(l));
                }
            }
        }
        f.render_widget(Paragraph::new(lines).block(panel("", self.inside)), detail);
    }
}

/// How agents name a model: Anthropic's plainly, the rest as `provider/model`.
fn full_name(provider: &str, model: &str) -> String {
    if provider == "anthropic" || model.starts_with(&format!("{provider}/")) {
        model.to_string()
    } else {
        format!("{provider}/{model}")
    }
}

/// The next network: none, through the egress proxy (every host checked against your policies),
/// or open (straight out with DNS, for tools the proxy can't carry; your network stays blocked).
fn flip(network: &str) -> &'static str {
    match network {
        "internet" => "open",
        "open" => "isolated",
        _ => "internet",
    }
}

pub fn net_label(network: &str) -> &'static str {
    match network {
        "internet" => "via proxy",
        "open" => "open",
        _ => "off",
    }
}

/// The next toolset: standard, pentest (nmap and friends), debug.
fn next_tools(p: kalypso_lib::sandbox::Profile) -> kalypso_lib::sandbox::Profile {
    use kalypso_lib::sandbox::Profile::*;
    match p {
        Standard => Pentest,
        Pentest => Debug,
        Debug => Standard,
    }
}
