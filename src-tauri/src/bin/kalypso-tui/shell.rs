//! The terminal box: shell commands (`!cmd`) and plugins run here, on this machine, with
//! their output in a small pane of the same window.

use std::process::Stdio;

use ratatui::layout::Rect;
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{mpsc, oneshot};

use crate::theme::*;
use crate::Msg;

/// Lines kept; older ones scroll away.
const KEEP: usize = 2000;

#[derive(Default)]
pub struct Shell {
    pub open: bool,
    lines: Vec<(String, bool)>,
    /// What runs now, and how to stop it.
    running: Option<(String, oneshot::Sender<()>)>,
    pub back: u16,
    /// What's typed at the box's prompt (ctrl-t), earlier lines, and where Up is in them.
    pub input: String,
    history: Vec<String>,
    hist: usize,
    /// Where commands run: `cd` in the box changes it.
    cwd: Option<std::path::PathBuf>,
    /// Set while the box runs in an agent's sandbox (ctrl-o) instead of on this machine.
    pub inside: Option<Inside>,
}

/// An agent's sandbox the box runs in: the commands that run a script there, without and with a
/// terminal (`SCRIPT` stands for it), and the folder the box is in.
pub struct Inside {
    pub name: String,
    pub run: Vec<String>,
    pub tty: Vec<String>,
    pub cwd: String,
}

/// Where the script goes in [`Inside`]'s commands.
pub const SCRIPT: &str = "\u{0}script";

impl Inside {
    fn command(&self, template: &[String], line: &str) -> Vec<String> {
        let script = format!("cd '{}' && {line}", self.cwd.replace('\'', "'\\''"));
        template.iter().map(|a| if a == SCRIPT { script.clone() } else { a.clone() }).collect()
    }
}

impl Shell {
    pub fn busy(&self) -> bool {
        self.running.is_some()
    }

    /// Run what's typed at the prompt; `cd` is handled here, since each line is its own shell.
    pub fn submit(&mut self, tx: &mpsc::UnboundedSender<Msg>) {
        let line = std::mem::take(&mut self.input);
        let line = line.trim();
        if line.is_empty() {
            return;
        }
        self.history.push(line.to_string());
        self.hist = self.history.len();
        if let Some(inside) = &mut self.inside {
            if line == "cd" || line.starts_with("cd ") {
                // Followed by the folder's name only: the next command says if it isn't there.
                let to = line[2..].trim();
                let next = std::path::Path::new(&inside.cwd).join(if to.is_empty() || to == "~" { "/work" } else { to });
                let mut parts: Vec<String> = Vec::new();
                for c in next.components() {
                    match c {
                        std::path::Component::ParentDir => {
                            parts.pop();
                        }
                        std::path::Component::Normal(p) => parts.push(p.to_string_lossy().into()),
                        _ => {}
                    }
                }
                inside.cwd = format!("/{}", parts.join("/"));
                return self.push(format!("$ {line}"), false);
            }
            if line == "clear" {
                return self.clear();
            }
            if interactive(line) {
                let _ = tx.send(Msg::RunShell(inside.command(&inside.tty, line)));
                return self.push(format!("$ {line}"), false);
            }
            let argv = inside.command(&inside.run, line);
            let mut cmd = tokio::process::Command::new(&argv[0]);
            cmd.args(&argv[1..]);
            return self.run(line.to_string(), cmd, tx);
        }
        if line == "cd" || line.starts_with("cd ") {
            let to = line[2..].trim();
            let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
            let base = self.cwd.clone().unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
            let to = if to.is_empty() || to == "~" { home.into() } else { base.join(to.replacen('~', &home, 1)) };
            match to.canonicalize() {
                Ok(dir) if dir.is_dir() => {
                    self.push(format!("$ {line}"), false);
                    self.cwd = Some(dir);
                }
                _ => self.push(format!("cd: no such directory: {}", to.display()), true),
            }
            return;
        }
        if line == "clear" {
            return self.clear();
        }
        if interactive(line) {
            // It wants a whole terminal: hand it this one until it ends.
            self.push(format!("$ {line}"), false);
            let dir = self.cwd.clone().unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
            let shell = std::env::var("SHELL").unwrap_or_else(|_| "sh".into());
            let script = format!("cd '{}' && {line}", dir.display().to_string().replace('\'', "'\\''"));
            let _ = tx.send(Msg::RunShell(vec![shell, "-c".into(), script]));
            return;
        }
        self.sh(line, tx);
    }

    /// Up and Down at the prompt walk through earlier lines.
    pub fn recall(&mut self, up: bool) {
        self.hist = if up { self.hist.saturating_sub(1) } else { (self.hist + 1).min(self.history.len()) };
        self.input = self.history.get(self.hist).cloned().unwrap_or_default();
    }

    /// Run `line` with the user's shell.
    pub fn sh(&mut self, line: &str, tx: &mpsc::UnboundedSender<Msg>) {
        #[cfg(windows)]
        let cmd = {
            let mut c = tokio::process::Command::new("cmd");
            c.arg("/C").arg(line);
            c
        };
        #[cfg(not(windows))]
        let cmd = {
            let mut c = tokio::process::Command::new(std::env::var("SHELL").unwrap_or_else(|_| "sh".into()));
            c.arg("-c").arg(line);
            c
        };
        self.run(line.to_string(), cmd, tx);
    }

    pub fn run(&mut self, title: String, mut cmd: tokio::process::Command, tx: &mpsc::UnboundedSender<Msg>) {
        if let Some((what, _)) = &self.running {
            self.push(format!("still running: {what} (:kill stops it)"), true);
            return;
        }
        self.open = true;
        self.back = 0;
        self.push(format!("$ {title}"), false);
        if let Some(dir) = &self.cwd {
            cmd.current_dir(dir);
        }
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => return self.push(format!("could not start: {e}"), true),
        };
        let (kill, killed) = oneshot::channel();
        self.running = Some((title, kill));
        let out = child.stdout.take().map(|o| forward(BufReader::new(o), tx.clone(), false));
        let err = child.stderr.take().map(|e| forward(BufReader::new(e), tx.clone(), true));
        let tx = tx.clone();
        tokio::spawn(async move {
            let code = tokio::select! {
                status = child.wait() => status.ok().and_then(|s| s.code()),
                _ = killed => {
                    let _ = child.kill().await;
                    None
                }
            };
            for t in [out, err].into_iter().flatten() {
                let _ = t.await;
            }
            let _ = tx.send(Msg::ShellDone(code));
        });
    }

    pub fn kill(&mut self) -> bool {
        match self.running.take() {
            Some((_, kill)) => {
                let _ = kill.send(());
                true
            }
            None => false,
        }
    }

    pub fn push(&mut self, line: String, error: bool) {
        self.lines.push((line, error));
        if self.lines.len() > KEEP {
            self.lines.drain(..self.lines.len() - KEEP);
        }
    }

    pub fn done(&mut self, code: Option<i32>) {
        self.running = None;
        match code {
            Some(0) => self.push("✓ done".into(), false),
            Some(c) => self.push(format!("✗ exit {c}"), true),
            None => self.push("✗ stopped".into(), true),
        }
    }

    pub fn clear(&mut self) {
        self.lines.clear();
    }

    pub fn draw(&self, f: &mut ratatui::Frame, area: Rect, frame: usize, focused: bool) {
        f.render_widget(Clear, area);
        let height = area.height.saturating_sub(3) as usize;
        let end = self.lines.len().saturating_sub(self.back as usize);
        let lines: Vec<Line> = self.lines[end.saturating_sub(height)..end]
            .iter()
            .map(|(l, err)| {
                if let Some(cmd) = l.strip_prefix("$ ") {
                    Line::from(vec![Span::styled("$ ", Style::new().fg(th().accent).bold()), Span::from(cmd.to_string()).bold()])
                } else if *err {
                    Line::from(Span::styled(l.clone(), Style::new().fg(th().red)))
                } else {
                    Line::from(l.clone())
                }
            })
            .collect();
        let title = match &self.running {
            Some((what, _)) => format!("{} {}", crate::SPIN[frame % crate::SPIN.len()], short(what, 50)),
            None => match &self.inside {
                Some(i) => format!("in {}'s sandbox", i.name),
                None => "terminal".into(),
            },
        };
        let mut lines = lines;
        // The prompt sits on the last row, as in a terminal.
        while lines.len() < height {
            lines.insert(0, Line::default());
        }
        let here = match &self.inside {
            Some(i) => i.cwd.clone(),
            None => self.cwd.as_ref().and_then(|d| d.file_name()).map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
        };
        lines.push(Line::from(vec![
            dim(here.clone()),
            Span::styled(" ❯ ", Style::new().fg(if focused { th().accent } else { th().faint }).bold()),
            if self.input.is_empty() && !focused { dim("ctrl-t to type here") } else { Span::from(self.input.clone()) },
        ]));
        let keys = if focused {
            " esc leave · ctrl-t hide · ctrl-o this machine/sandbox · ctrl-c stop "
        } else {
            " ctrl-t type · ctrl-o sandbox · :kill · :clear "
        };
        let block = panel(&title, focused || self.running.is_some()).title_bottom(Line::from(dim(keys)).right_aligned());
        let inner = block.inner(area);
        f.render_widget(Paragraph::new(lines).block(block), area);
        if focused {
            let x = inner.x + here.chars().count() as u16 + 3 + self.input.chars().count() as u16;
            f.set_cursor_position((x.min(inner.right().saturating_sub(1)), inner.bottom().saturating_sub(1)));
        }
    }
}

fn forward<R: tokio::io::AsyncRead + Unpin + Send + 'static>(
    r: BufReader<R>,
    tx: mpsc::UnboundedSender<Msg>,
    err: bool,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut lines = r.lines();
        while let Ok(Some(l)) = lines.next_line().await {
            if tx.send(Msg::ShellLine(strip_ansi(&l), err)).is_err() {
                return;
            }
        }
    })
}

/// Text without terminal colour and cursor codes, which would draw over the screen.
pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => {
                if chars.peek() == Some(&'[') {
                    chars.next();
                    // Up to the final byte of the sequence.
                    for n in chars.by_ref() {
                        if ('@'..='~').contains(&n) {
                            break;
                        }
                    }
                } else {
                    chars.next();
                }
            }
            '\t' => out.push_str("    "),
            '\r' => {}
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn colour_codes_are_taken_out() {
        assert_eq!(super::strip_ansi("\x1b[1;32mok\x1b[0m\tdone\r"), "ok    done");
    }
}

/// A command that needs a real terminal: an editor, a pager, ssh, a bare shell or REPL, or
/// `… exec -it` / `msb exec -t`. The box can't host those; they get the whole screen.
pub fn interactive(line: &str) -> bool {
    let words: Vec<&str> = line.split_whitespace().collect();
    let Some(first) = words.first().map(|w| w.rsplit('/').next().unwrap_or(w)) else { return false };
    let always = ["ssh", "vim", "vi", "nvim", "nano", "emacs", "less", "more", "man", "top", "htop", "btop", "tmux", "watch"];
    let bare = ["bash", "zsh", "fish", "sh", "python", "python3", "node", "irb", "psql", "mysql", "sqlite3"];
    always.contains(&first)
        || (words.len() == 1 && bare.contains(&first))
        || (words.iter().any(|w| matches!(*w, "exec" | "run" | "attach"))
            && words.iter().any(|w| matches!(*w, "-it" | "-ti" | "-t" | "--tty")))
}

#[cfg(test)]
mod interactive_tests {
    #[test]
    fn knows_what_needs_a_terminal() {
        for l in ["msb exec -t -u 1 -w /work box -- bash", "docker exec -it c sh", "ssh host", "vim a.rs", "python3", "/bin/bash"] {
            assert!(super::interactive(l), "{l}");
        }
        for l in ["ls -la", "python3 x.py", "docker ps", "cargo test -t", "git log"] {
            assert!(!super::interactive(l), "{l}");
        }
    }
}
