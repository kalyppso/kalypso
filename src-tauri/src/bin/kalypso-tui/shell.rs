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
}

impl Shell {
    pub fn busy(&self) -> bool {
        self.running.is_some()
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

    pub fn draw(&self, f: &mut ratatui::Frame, area: Rect, frame: usize) {
        f.render_widget(Clear, area);
        let height = area.height.saturating_sub(2) as usize;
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
            None => "terminal".into(),
        };
        let block = panel(&title, self.running.is_some()).title_bottom(Line::from(dim(" ctrl-t hide · :kill · :clear ")).right_aligned());
        f.render_widget(Paragraph::new(lines).block(block), area);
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
