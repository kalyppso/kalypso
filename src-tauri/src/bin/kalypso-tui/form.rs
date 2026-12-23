//! An agent's questions as a form: a tab per question, its options (or your own words), then
//! a Submit tab with every answer, as Claude Code asks them.

use kalypso_lib::questions::{Answer, Asked};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph, Wrap};

use crate::theme::*;

pub struct Form {
    pub asked: Asked,
    tab: usize,
    cursor: usize,
    picked: Vec<Vec<bool>>,
    other: Vec<String>,
    /// Writing your own answer for the current question.
    typing: bool,
    /// Put away with esc; `:answer` brings it back.
    pub hidden: bool,
}

/// What the form wants done.
pub enum Done {
    Nothing,
    Submit(Vec<Answer>),
    Cancel,
}

impl Form {
    pub fn new(asked: Asked) -> Self {
        let n = asked.questions.len();
        let picked = asked.questions.iter().map(|q| vec![false; q.options.len()]).collect();
        Form { asked, tab: 0, cursor: 0, picked, other: vec![String::new(); n], typing: false, hidden: false }
    }

    fn submit_tab(&self) -> bool {
        self.tab == self.asked.questions.len()
    }

    fn answered(&self, i: usize) -> bool {
        self.picked[i].iter().any(|p| *p) || !self.other[i].trim().is_empty()
    }

    fn rows(&self) -> usize {
        if self.submit_tab() {
            2
        } else {
            self.asked.questions[self.tab].options.len() + 1
        }
    }

    fn go(&mut self, tab: usize) {
        self.tab = tab.min(self.asked.questions.len());
        self.cursor = 0;
        self.typing = false;
    }

    fn answers(&self) -> Vec<Answer> {
        self.asked
            .questions
            .iter()
            .enumerate()
            .map(|(i, q)| Answer {
                picked: q.options.iter().zip(&self.picked[i]).filter(|(_, p)| **p).map(|(o, _)| o.label.clone()).collect(),
                other: self.other[i].trim().to_string(),
            })
            .collect()
    }

    pub fn key(&mut self, k: &KeyEvent) -> Done {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if self.typing {
            let other = &mut self.other[self.tab];
            match k.code {
                KeyCode::Esc => self.typing = false,
                KeyCode::Enter => {
                    if !other.trim().is_empty() && !self.asked.questions[self.tab].multi {
                        self.picked[self.tab].iter_mut().for_each(|p| *p = false);
                    }
                    let next = self.tab + 1;
                    self.go(next);
                }
                KeyCode::Backspace => {
                    other.pop();
                }
                KeyCode::Char(c) if !ctrl => other.push(c),
                _ => {}
            }
            return Done::Nothing;
        }
        let rows = self.rows();
        match k.code {
            KeyCode::Esc => self.hidden = true,
            KeyCode::Up | KeyCode::Char('k') => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => self.cursor = (self.cursor + 1).min(rows - 1),
            KeyCode::Left | KeyCode::Char('h') | KeyCode::BackTab => {
                let back = self.tab.saturating_sub(1);
                self.go(back);
            }
            KeyCode::Right | KeyCode::Char('l') | KeyCode::Tab => {
                let next = self.tab + 1;
                self.go(next);
            }
            KeyCode::Char(c @ '1'..='9') if (c as usize - '1' as usize) < rows => {
                self.cursor = c as usize - '1' as usize;
                return self.choose();
            }
            KeyCode::Enter | KeyCode::Char(' ') => return self.choose(),
            _ => {}
        }
        Done::Nothing
    }

    fn choose(&mut self) -> Done {
        if self.submit_tab() {
            return if self.cursor == 0 { Done::Submit(self.answers()) } else { Done::Cancel };
        }
        let q = &self.asked.questions[self.tab];
        if self.cursor == q.options.len() {
            self.typing = true;
            return Done::Nothing;
        }
        if q.multi {
            self.picked[self.tab][self.cursor] ^= true;
        } else {
            self.picked[self.tab] = (0..q.options.len()).map(|i| i == self.cursor).collect();
            self.other[self.tab].clear();
            let next = self.tab + 1;
            self.go(next);
        }
        Done::Nothing
    }

    pub fn height(&self, width: u16) -> u16 {
        let body = if self.submit_tab() {
            self.asked.questions.len() + 3
        } else {
            let q = &self.asked.questions[self.tab];
            let wrap = (q.question.chars().count() / width.saturating_sub(6).max(10) as usize) + 1;
            wrap + 1 + q.options.iter().map(|o| if o.description.is_empty() { 1 } else { 2 }).sum::<usize>() + 1
        };
        (body + 6) as u16
    }

    pub fn draw(&self, f: &mut ratatui::Frame, area: Rect) {
        let t = th();
        f.render_widget(Clear, area);
        // The tabs: each question's header, ticked once answered, then Submit.
        let mut tabs = vec![Span::styled("Ask  ", Style::new().fg(t.accent).bold())];
        for (i, q) in self.asked.questions.iter().enumerate() {
            let style = if i == self.tab { Style::new().fg(Color::Black).bg(t.accent).bold() } else { Style::new().fg(t.dim) };
            tabs.push(Span::styled(format!(" {} ", q.header), style));
            tabs.push(if self.answered(i) { Span::styled("✔ ", Style::new().fg(t.green)) } else { Span::from("  ") });
        }
        let style = if self.submit_tab() { Style::new().fg(Color::Black).bg(t.accent).bold() } else { Style::new().fg(t.dim) };
        tabs.push(Span::styled(" Submit ", style));
        let mut lines = vec![Line::from(tabs), Line::default()];

        let row = |i: usize, label: String, chosen: bool| {
            let here = i == self.cursor;
            let mut l = vec![Span::styled(if here { "❯ " } else { "  " }, Style::new().fg(t.accent).bold())];
            l.push(Span::styled(format!("{}. ", i + 1), Style::new().fg(t.faint)));
            l.push(Span::styled(label, if here { Style::new().fg(t.accent).bold() } else { Style::new() }));
            if chosen {
                l.push(Span::styled("  ✔", Style::new().fg(t.green)));
            }
            Line::from(l)
        };
        if self.submit_tab() {
            let w = self.asked.questions.iter().map(|q| q.header.chars().count()).max().unwrap_or(0) + 2;
            for (q, a) in self.asked.questions.iter().zip(self.answers()) {
                let said = [a.picked, if a.other.is_empty() { vec![] } else { vec![a.other] }].concat().join(", ");
                lines.push(Line::from(vec![
                    Span::from(format!("{:<w$}", format!("{}:", q.header))).bold(),
                    if said.is_empty() { Span::styled("(no answer)", Style::new().fg(t.yellow)) } else { Span::from(said) },
                ]));
            }
            lines.push(Line::default());
            lines.push(row(0, "Submit answers".into(), false));
            lines.push(row(1, "Cancel".into(), false));
        } else {
            let q = &self.asked.questions[self.tab];
            lines.push(Line::from(Span::from(q.question.clone()).bold()));
            if q.multi {
                lines.push(Line::from(dim("Pick any that apply.")));
            } else {
                lines.push(Line::default());
            }
            for (i, o) in q.options.iter().enumerate() {
                let label =
                    if q.multi { format!("[{}] {}", if self.picked[self.tab][i] { "x" } else { " " }, o.label) } else { o.label.clone() };
                lines.push(row(i, label, !q.multi && self.picked[self.tab][i]));
                if !o.description.is_empty() {
                    lines.push(Line::from(dim(format!("     {}", o.description))));
                }
            }
            let n = q.options.len();
            let other = &self.other[self.tab];
            let label = if self.typing || !other.is_empty() { format!("Something else: {other}") } else { "Something else…".into() };
            lines.push(row(n, label, false));
            if self.typing {
                let x = area.x + 2 + 7 + "Something else: ".chars().count() as u16 + other.chars().count() as u16;
                f.set_cursor_position((x.min(area.right() - 2), area.y + lines.len() as u16));
            }
        }
        lines.push(Line::default());
        let keys = if self.typing {
            "type your answer · enter to confirm · esc to stop"
        } else {
            "↑/↓ navigate · ←/→ switch · enter to select · esc to put away"
        };
        lines.push(Line::from(dim(keys)));
        let title = format!("{} asks", if self.asked.from.is_empty() { "kalypso" } else { &self.asked.from });
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).block(panel(&title, true)), area);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kalypso_lib::questions::{Choice, Question};
    use ratatui::crossterm::event::KeyEvent;

    fn key(c: KeyCode) -> KeyEvent {
        KeyEvent::new(c, KeyModifiers::NONE)
    }

    #[test]
    fn picks_then_submits() {
        let q = |h: &str, multi| Question {
            header: h.into(),
            question: "?".into(),
            options: vec![
                Choice { label: "A".into(), description: String::new() },
                Choice { label: "B".into(), description: String::new() },
            ],
            multi,
        };
        let asked = Asked {
            id: "q".into(),
            ns: "w".into(),
            from: "kalypso".into(),
            questions: vec![q("One", false), q("Two", true)],
            asked_at: String::new(),
        };
        let mut f = Form::new(asked);
        f.key(&key(KeyCode::Char('2'))); // B, then on to Two
        f.key(&key(KeyCode::Enter)); // toggle A
        f.key(&key(KeyCode::Char('3'))); // something else
        for c in "C".chars() {
            f.key(&key(KeyCode::Char(c)));
        }
        f.key(&key(KeyCode::Enter)); // on to Submit
        match f.key(&key(KeyCode::Enter)) {
            Done::Submit(a) => {
                assert_eq!(a[0].picked, ["B"]);
                assert_eq!((a[1].picked.clone(), a[1].other.clone()), (vec!["A".to_string()], "C".to_string()));
            }
            _ => panic!("expected the answers"),
        }
    }
}
