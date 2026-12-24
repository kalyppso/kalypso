//! Proofs from agents, with the `kx-proof` command (see `crate::proofs`).
//!
//! - `POST /_kalypso/proofs` `{title, command}`: KALYPSO runs the command in the caller's
//!   sandbox itself and keeps the exit code and output as proof (`run`).
//! - `POST /_kalypso/proofs` `{title, note?, link?}`: what the agent says, kept as a `note`.
//!
//! A command is checked by the namespace's policies as a shell command first, as if the agent
//! ran it, and its output is kept and returned with secret values hidden.

#![allow(clippy::result_large_err)]

use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;

use super::{resolve, token, Gateway};
use crate::policy::ToolCall;
use crate::proofs::NewProof;
use crate::task::CheckRun;

const MAX_COMMAND: usize = 4096;
const MAX_NOTE: usize = 4000;
/// As long as a task's check may take.
const TIMEOUT: Duration = Duration::from_secs(600);

#[derive(Deserialize)]
struct Give {
    title: String,
    #[serde(default)]
    command: String,
    #[serde(default)]
    note: String,
    #[serde(default)]
    link: String,
}

fn refuse(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(serde_json::json!({ "error": msg.into() }))).into_response()
}

pub async fn give(State(gw): State<Arc<Gateway>>, headers: HeaderMap, body: Bytes) -> Response {
    let Some(tok) = token(&headers) else { return refuse(StatusCode::UNAUTHORIZED, "missing KALYPSO gateway key") };
    let (key_id, ns, source) = match resolve(&gw.db, tok) {
        Ok(Some(k)) => k,
        Ok(None) => return refuse(StatusCode::UNAUTHORIZED, "unknown or revoked KALYPSO gateway key"),
        Err(e) => return refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    // The agent whose sandbox this key belongs to.
    let agent = match super::secrets::sandbox_of(&gw.db, &key_id) {
        Ok(Some(sb)) => crate::agent::in_sandbox(&gw.db, &sb).ok().and_then(|a| a.into_iter().find(|a| a.ns == ns)),
        _ => None,
    };
    let Some(agent) = agent else { return refuse(StatusCode::FORBIDDEN, "only agents in sandboxes can give proof") };
    let Ok(req) = serde_json::from_slice::<Give>(&body) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            "expected {\"title\": \"what it shows\", \"command\": \"shell line\"} or {\"title\", \"note\", \"link\"}",
        );
    };
    let task = crate::proofs::current_task(&gw.db, &ns, &agent.id).unwrap_or_default();
    // A proof marks a milestone: a task's result. Outside a task there's nothing to prove.
    if task.is_empty() {
        return refuse(
            StatusCode::BAD_REQUEST,
            "proofs are for milestones: the result that shows a task is done, and you have no task now. Say what you did in your reply instead",
        );
    }
    let command = req.command.trim();
    if command.is_empty() {
        if req.note.len() > MAX_NOTE {
            return refuse(StatusCode::BAD_REQUEST, format!("a note is at most {MAX_NOTE} characters"));
        }
        let p = NewProof {
            ns: &ns,
            agent_id: &agent.id,
            task_id: &task,
            kind: "note",
            title: &req.title,
            command: "",
            exit_code: None,
            output: &req.note,
            link: &req.link,
        };
        return match crate::proofs::add(&gw.db, p) {
            Ok(id) => {
                shown(&gw, &ns);
                Json(serde_json::json!({ "id": id })).into_response()
            }
            Err(e) => refuse(StatusCode::BAD_REQUEST, e.to_string()),
        };
    }
    if let Err(e) = crate::proofs::check(&req.title, &req.link) {
        return refuse(StatusCode::BAD_REQUEST, e.to_string());
    }
    if command.len() > MAX_COMMAND {
        return refuse(StatusCode::BAD_REQUEST, format!("the command must be at most {MAX_COMMAND} characters"));
    }
    let call = ToolCall { kind: "bash".into(), command: Some(command.into()), tool: Some("kx-proof".into()), ..Default::default() };
    if let Err(d) = super::decide(&gw, &key_id, &ns, &source, &call, None).await {
        return refuse(StatusCode::FORBIDDEN, d.reason.unwrap_or_else(|| "blocked by policy".into()));
    }
    let Some(rt) = gw.runtime() else { return refuse(StatusCode::SERVICE_UNAVAILABLE, "no container engine is connected") };
    let (exit, output) = match crate::task::run_in_agent(&gw.db, &rt, &ns, &agent.id, command, TIMEOUT).await {
        CheckRun::Exited(code, out) => (Some(code), out),
        CheckRun::TimedOut => (None, format!("timed out after {} minutes", TIMEOUT.as_secs() / 60)),
        CheckRun::Broken(e) => return refuse(StatusCode::BAD_GATEWAY, e),
    };
    // Fail closed: without the values to hide, nothing is kept or returned.
    let Ok(secrets) = gw.vault.values_for_scan(&gw.db, &ns) else {
        return refuse(StatusCode::INTERNAL_SERVER_ERROR, "couldn't check the output for secrets");
    };
    let output = crate::policy::hide_secrets(&output, &secrets);
    let p = NewProof {
        ns: &ns,
        agent_id: &agent.id,
        task_id: &task,
        kind: "run",
        title: &req.title,
        command,
        exit_code: exit,
        output: &output,
        link: &req.link,
    };
    match crate::proofs::add(&gw.db, p) {
        Ok(id) => {
            shown(&gw, &ns);
            Json(serde_json::json!({ "id": id, "exit": exit, "output": output })).into_response()
        }
        Err(e) => refuse(StatusCode::BAD_REQUEST, e.to_string()),
    }
}

/// Tell whoever shows the board (the Proofs page listens to it) that something new is there.
fn shown(gw: &super::Gateway, ns: &str) {
    if let Some(b) = gw.board.get() {
        b.changed(ns);
    }
}
