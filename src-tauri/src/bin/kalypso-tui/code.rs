//! Code in chat: fenced blocks with line numbers and a little syntax colour, and diffs with
//! green and red bands, numbered as in the file (from the `@@` hunk headers).

use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};

use crate::theme::*;

const KEYWORDS: &[&str] = &[
    "fn",
    "let",
    "mut",
    "pub",
    "use",
    "mod",
    "match",
    "if",
    "else",
    "for",
    "while",
    "loop",
    "in",
    "return",
    "struct",
    "enum",
    "impl",
    "trait",
    "const",
    "static",
    "async",
    "await",
    "move",
    "ref",
    "where",
    "type",
    "as",
    "break",
    "continue",
    "def",
    "class",
    "import",
    "from",
    "function",
    "var",
    "export",
    "interface",
    "package",
    "func",
    "go",
    "defer",
    "select",
    "range",
    "lambda",
    "with",
    "try",
    "catch",
    "except",
    "finally",
    "raise",
    "throw",
    "new",
    "yield",
    "elif",
    "not",
    "and",
    "or",
    "is",
    "self",
    "Self",
    "this",
    "super",
    "true",
    "false",
    "True",
    "False",
    "None",
    "nil",
    "null",
    "undefined",
    "void",
    "int",
    "bool",
    "string",
    "echo",
    "then",
    "fi",
    "do",
    "done",
    "case",
    "esac",
];

/// One code block being drawn.
pub struct Block {
    diff: bool,
    /// Line numbers: in a diff, the old and new files' (from the hunk headers).
    old: usize,
    new: usize,
}

impl Block {
    pub fn start(fence: &str) -> Self {
        let lang = fence.trim_start().trim_start_matches('`').trim().to_lowercase();
        Block { diff: matches!(lang.as_str(), "diff" | "patch"), old: 1, new: 1 }
    }

    pub fn line(&mut self, l: &str) -> Line<'static> {
        let t = th();
        let gutter = |n: Option<usize>, mark: &str, color: Color| {
            vec![
                Span::styled(n.map(|n| format!("{n:>4} ")).unwrap_or_else(|| "     ".into()), Style::new().fg(t.faint)),
                Span::styled(format!("{mark} "), Style::new().fg(color)),
            ]
        };
        if !self.diff {
            let mut spans = gutter(Some(self.new), " ", t.faint);
            self.new += 1;
            spans.extend(highlight(l));
            return Line::from(spans);
        }
        if let Some(h) = l.strip_prefix("@@") {
            // @@ -12,5 +12,7 @@ context
            let mut nums =
                h.split_whitespace().take(2).map(|p| p.get(1..).unwrap_or("").split(',').next().and_then(|n| n.parse().ok()).unwrap_or(1));
            (self.old, self.new) = (nums.next().unwrap_or(1), nums.next().unwrap_or(1));
            return Line::from(Span::styled(format!("     {l}"), Style::new().fg(t.accent2).italic()));
        }
        if l.starts_with("+++") || l.starts_with("---") || l.starts_with("diff ") || l.starts_with("index ") {
            return Line::from(Span::styled(format!("     {l}"), Style::new().fg(t.dim).bold()));
        }
        let (mark, rest) = l.split_at(l.chars().next().map(char::len_utf8).unwrap_or(0));
        match mark {
            "+" => {
                let mut s = gutter(Some(self.new), "+", t.green);
                self.new += 1;
                s.extend(highlight(rest));
                Line::from(s).style(Style::new().bg(mix(t.green, Color::Black, 0.82)))
            }
            "-" => {
                let mut s = gutter(Some(self.old), "-", t.red);
                self.old += 1;
                s.extend(highlight(rest));
                Line::from(s).style(Style::new().bg(mix(t.red, Color::Black, 0.8)))
            }
            _ => {
                let mut s = gutter(Some(self.new), " ", t.faint);
                (self.old, self.new) = (self.old + 1, self.new + 1);
                s.extend(highlight(rest));
                Line::from(s)
            }
        }
    }
}

/// Colour one line: keywords, strings, numbers, comments and Types.
pub fn highlight(l: &str) -> Vec<Span<'static>> {
    let t = th();
    let mut out = Vec::new();
    let chars: Vec<char> = l.chars().collect();
    let mut i = 0;
    let text = |a: usize, b: usize| chars[a..b].iter().collect::<String>();
    while i < chars.len() {
        let c = chars[i];
        let rest = text(i, chars.len());
        if rest.starts_with("//") || (c == '#' && (i == 0 || chars[i - 1] == ' ')) || rest.starts_with("-- ") {
            out.push(Span::styled(rest, Style::new().fg(t.dim).italic()));
            break;
        }
        let start = i;
        if c == '"' || c == '\'' || c == '`' {
            i += 1;
            while i < chars.len() && chars[i] != c {
                i += if chars[i] == '\\' { 2 } else { 1 };
            }
            i = (i + 1).min(chars.len());
            out.push(Span::styled(text(start, i), Style::new().fg(t.green)));
        } else if c.is_ascii_digit() {
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '.' || chars[i] == '_') {
                i += 1;
            }
            out.push(Span::styled(text(start, i), Style::new().fg(t.yellow)));
        } else if c.is_alphabetic() || c == '_' {
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let w = text(start, i);
            let style = if KEYWORDS.contains(&w.as_str()) {
                Style::new().fg(t.accent2)
            } else if w.chars().next().is_some_and(char::is_uppercase) {
                Style::new().fg(t.accent)
            } else if chars.get(i) == Some(&'(') || chars.get(i) == Some(&'!') {
                Style::new().fg(Color::Rgb(125, 211, 252))
            } else {
                Style::new().fg(Color::Rgb(226, 226, 232))
            };
            out.push(Span::styled(w, style));
        } else {
            while i < chars.len()
                && !chars[i].is_alphanumeric()
                && !matches!(chars[i], '"' | '\'' | '`' | '_' | '#')
                && !text(i, chars.len()).starts_with("//")
            {
                i += 1;
            }
            i = i.max(start + 1);
            out.push(Span::styled(text(start, i), Style::new().fg(Color::Rgb(160, 160, 172))));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(l: &Line) -> String {
        l.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn numbers_diff_lines_from_the_hunk() {
        let mut b = Block::start("```diff");
        b.line("@@ -44,3 +44,4 @@ fn x");
        assert_eq!(plain(&b.line(" let t = th();")), "  44   let t = th();");
        assert_eq!(plain(&b.line("-let a = 1;")), "  45 - let a = 1;");
        assert_eq!(plain(&b.line("+let a = 2;")), "  45 + let a = 2;");
        assert_eq!(plain(&b.line(" done")), "  46   done");
        let words: Vec<String> = highlight("let s = \"a b\"; // note").iter().map(|s| s.content.to_string()).collect();
        assert_eq!(words, ["let", " ", "s", " = ", "\"a b\"", "; ", "// note"]);
    }
}
