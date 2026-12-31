//! The `:` commands, their completion, and plugins.
//!
//! A plugin is any executable file in `<data>/plugins/`: `:name args` runs it in the terminal
//! box with `KALYPSO_NS`, `KALYPSO_DATA_DIR` and `KALYPSO_PAGE` set. To add a built-in command,
//! add a row to [`COMMANDS`] and a match arm in `main.rs`'s `command`.

use std::path::Path;

pub struct Cmd {
    pub name: &'static str,
    pub args: &'static str,
    pub help: &'static str,
}

const fn c(name: &'static str, args: &'static str, help: &'static str) -> Cmd {
    Cmd { name, args, help }
}

pub const COMMANDS: &[Cmd] = &[
    c("chat", "", "go to Chat"),
    c("crew", "", "go to Crew"),
    c("board", "", "go to the Board"),
    c("playbooks", "", "go to Playbooks (workflows)"),
    c("inbox", "", "go to the Inbox"),
    c("sandboxes", "", "go to Sandboxes"),
    c("spend", "", "go to Spend"),
    c("proofs", "", "go to Proofs: what the agents showed works"),
    c("models", "", "go to Models: providers, keys and models"),
    c("policies", "", "go to Policies: rules and calls waiting for approval"),
    c("model", "<provider/model>", "change the model of whoever chat talks to"),
    c("export", "", "save this conversation as Markdown"),
    c("new", "", "start a new conversation with kalypso"),
    c("talk", "[agent]", "talk to an agent directly (a picker without a name)"),
    c("kalypso", "", "talk to kalypso again"),
    c("task", "<title>", "add a task for the selected or first crew member"),
    c("run", "<playbook> [request]", "start a playbook"),
    c("fork", "", "fork the agent chat talks to, from one of your messages"),
    c("skill-add", "", "install skills from a folder, a git URL or owner/repo"),
    c("skill-updates", "", "check every installed skill for a newer version"),
    c("skill-update", "[name|all]", "update skills :skill-updates found"),
    c("decisions", "", "the quick decisions the cheap model made, in the terminal box"),
    c("answer", "", "show the question waiting for you"),
    c("approve", "[all]", "approve the oldest waiting call, or all of them"),
    c("deny", "[all]", "deny the oldest waiting call, or all of them"),
    c("ns", "<namespace>", "switch namespace"),
    c("theme", "<name>", "change the colours"),
    c("sh", "<command>", "run a shell command in the terminal box (or :!command)"),
    c("term", "", "show or hide the terminal box"),
    c("kill", "", "stop the command in the terminal box"),
    c("clear", "", "a fresh conversation (the terminal box, when it is open)"),
    c("plugins", "", "list plugins and where to add them"),
    c("settings", "", "kalypso's and this app's settings (or , in normal mode)"),
    c("help", "", "every key and command"),
    c("quit", "", "leave, after you confirm (or ctrl-c, ctrl-d)"),
];

/// The plugins in `dir`: executable files, by name.
pub fn plugins(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|e| e.path().is_file() && executable(&e.path()))
        .filter_map(|e| e.file_name().to_str().map(str::to_string))
        .filter(|n| !n.starts_with('.') && !COMMANDS.iter().any(|c| c.name == n))
        .collect();
    names.sort();
    names
}

#[cfg(unix)]
fn executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    p.metadata().map(|m| m.permissions().mode() & 0o111 != 0).unwrap_or(false)
}

#[cfg(not(unix))]
fn executable(p: &Path) -> bool {
    matches!(p.extension().and_then(|e| e.to_str()), Some("exe" | "bat" | "cmd" | "ps1"))
}

/// What could complete `input`: (the whole line it completes to, a note).
pub fn suggest(input: &str, plugins: &[String], playbooks: &[String], namespaces: &[String], models: &[String]) -> Vec<(String, String)> {
    let (head, rest) = input.split_once(' ').unwrap_or((input, ""));
    let values = |list: Vec<String>| -> Vec<(String, String)> {
        list.into_iter().filter(|v| v.starts_with(rest)).map(|v| (format!("{head} {v}"), String::new())).collect()
    };
    if input.contains(' ') {
        return match head {
            "theme" => values(crate::theme::THEMES.iter().map(|t| t.name.to_string()).collect()),
            "ns" => values(namespaces.to_vec()),
            "run" if !rest.contains(' ') => values(playbooks.to_vec()),
            "approve" | "deny" => values(vec!["all".into()]),
            "model" => values(models.to_vec()),
            _ => vec![],
        };
    }
    let mut out: Vec<(String, String)> = COMMANDS
        .iter()
        .filter(|c| c.name.starts_with(head))
        .map(|c| (c.name.to_string(), format!("{}  {}", c.args, c.help).trim().to_string()))
        .collect();
    out.extend(plugins.iter().filter(|p| p.starts_with(head)).map(|p| (p.clone(), "plugin".to_string())));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completes_commands_and_their_values() {
        let names = |v: Vec<(String, String)>| v.into_iter().map(|(n, _)| n).collect::<Vec<_>>();
        assert_eq!(names(suggest("th", &[], &[], &[], &[])), ["theme"]);
        assert_eq!(names(suggest("theme oc", &[], &[], &[], &[])), ["theme ocean"]);
        assert_eq!(names(suggest("run re", &[], &["release".into(), "review".into()], &[], &[])), ["run release", "run review"]);
        assert_eq!(names(suggest("gi", &["gitlog".into()], &[], &[], &[])), ["gitlog"]);
    }
}
