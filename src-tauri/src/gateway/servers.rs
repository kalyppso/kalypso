//! Commands on the namespace's servers (#72), for agents, with the `kx-server` command.
//!
//! - `GET  /_kalypso/servers`        the namespace's servers: name, tags, status, system
//! - `POST /_kalypso/servers/exec`   `{server, command}`: run one shell line there
//!
//! Each command is checked by the namespace's policies as a shell command first, so the rules
//! agents follow in their sandbox hold on servers too. A server tagged `prod` always asks the
//! user, unless they said yes to it for the rest of the run. The command runs over SSH with the
//! server's login from the vault, which agents never see; its output comes back with secret
//! values hidden, and every run is in the audit log.

// Handlers answer with an HTTP response as their error, as in the other gateway routes.
#![allow(clippy::result_large_err)]

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;

use super::{resolve, token, Gateway};
use crate::policy::ToolCall;
use crate::servers::{self, Server};

/// The tag that makes every command on a server wait for the user.
pub const PROD_TAG: &str = "prod";
/// The longest command line accepted: anything longer isn't something to approve by reading.
const MAX_COMMAND: usize = 4096;

fn refuse(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(serde_json::json!({ "error": msg.into() }))).into_response()
}

/// The caller's (key id, namespace, name), from a sandbox's gateway key.
fn caller(gw: &Gateway, headers: &HeaderMap) -> Result<(String, String, String), Response> {
    let Some(tok) = token(headers) else { return Err(refuse(StatusCode::UNAUTHORIZED, "missing KALYPSO gateway key")) };
    let (key_id, ns, source) = match resolve(&gw.db, tok) {
        Ok(Some(k)) => k,
        Ok(None) => return Err(refuse(StatusCode::UNAUTHORIZED, "unknown or revoked KALYPSO gateway key")),
        Err(e) => return Err(refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())),
    };
    match super::secrets::sandbox_of(&gw.db, &key_id) {
        Ok(Some(_)) => Ok((key_id, ns, source)),
        _ => Err(refuse(StatusCode::FORBIDDEN, "only agents in sandboxes can use servers")),
    }
}

pub async fn list(State(gw): State<Arc<Gateway>>, headers: HeaderMap) -> Response {
    let (_, ns, _) = match caller(&gw, &headers) {
        Ok(c) => c,
        Err(r) => return r,
    };
    match servers::list(&gw.db, &ns) {
        Ok(list) => Json(
            list.iter()
                .map(|s| serde_json::json!({ "name": s.name, "tags": s.tags, "status": s.status, "os": s.os, "arch": s.arch }))
                .collect::<Vec<_>>(),
        )
        .into_response(),
        Err(e) => refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Deserialize)]
struct Exec {
    server: String,
    command: String,
}

/// The namespace's server called `name` (or with that id).
fn find(gw: &Gateway, ns: &str, name: &str) -> Option<Server> {
    servers::list(&gw.db, ns).ok()?.into_iter().find(|s| s.name.eq_ignore_ascii_case(name) || s.id == name)
}

pub async fn exec(State(gw): State<Arc<Gateway>>, headers: HeaderMap, body: Bytes) -> Response {
    let (key_id, ns, source) = match caller(&gw, &headers) {
        Ok(c) => c,
        Err(r) => return r,
    };
    let Ok(req) = serde_json::from_slice::<Exec>(&body) else {
        return refuse(StatusCode::BAD_REQUEST, "expected {\"server\": \"name\", \"command\": \"shell line\"}");
    };
    if req.command.trim().is_empty() || req.command.len() > MAX_COMMAND {
        return refuse(StatusCode::BAD_REQUEST, format!("the command must be 1 to {MAX_COMMAND} characters"));
    }
    let Some(srv) = find(&gw, &ns, &req.server) else {
        return refuse(StatusCode::NOT_FOUND, format!("this namespace has no server called {}", req.server));
    };
    let call = ToolCall {
        kind: "bash".into(),
        command: Some(req.command.clone()),
        tool: Some(format!("server:{}", srv.name)),
        ..Default::default()
    };
    let prod = srv.tags.iter().any(|t| t.eq_ignore_ascii_case(PROD_TAG)).then(|| super::DefaultAsk {
        policy_id: format!("server:{}", srv.id),
        name: format!("Commands on {}", srv.name),
        rule: format!("Servers tagged {PROD_TAG} run an agent's commands only after you approve them."),
        reason: format!("{source} wants to run a command on {}", srv.name),
        category: "deploy",
    });
    let target = format!("{}: {}", srv.name, crate::policy::describe(&call, &[]));
    if let Err(d) = super::decide(&gw, &key_id, &ns, &source, &call, prod).await {
        let _ = gw.db.audit(Some(&ns), &source, "server.exec_denied", &target);
        return refuse(StatusCode::FORBIDDEN, d.reason.unwrap_or_else(|| "blocked by policy".into()));
    }
    let _ = gw.db.audit(Some(&ns), &source, "server.exec", &target);
    let session = match crate::ssh::connect(&gw.db, &gw.vault, &srv).await {
        Ok(s) => s,
        Err(e) => return refuse(StatusCode::BAD_GATEWAY, e.to_string()),
    };
    let ran = session.run(&req.command).await;
    session.close().await;
    match ran {
        Ok((exit, output)) => {
            // Fail closed: without the values to hide, the output isn't returned.
            let Ok(secrets) = gw.vault.values_for_scan(&gw.db, &ns) else {
                return refuse(StatusCode::INTERNAL_SERVER_ERROR, "couldn't check the output for secrets");
            };
            Json(serde_json::json!({ "exit": exit, "output": crate::policy::hide_secrets(&output, &secrets) })).into_response()
        }
        Err(e) => refuse(StatusCode::BAD_GATEWAY, e.to_string()),
    }
}
