//! `POST /_kalypso/questions` `{questions: [...]}`: an agent asks the user and waits for the
//! answers (see `crate::questions`), for the `kx-ask` command.

#![allow(clippy::result_large_err)]

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;

use super::{resolve, token, Gateway};
use crate::questions::Question;

#[derive(Deserialize)]
struct Ask {
    /// New questions, or the id of ones asked before to keep waiting on.
    #[serde(default)]
    questions: Vec<Question>,
    #[serde(default)]
    id: String,
    /// Seconds to wait before answering "still waiting" (the agent's shell gives up at 10 min).
    #[serde(default)]
    wait: Option<u64>,
}

fn refuse(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(serde_json::json!({ "error": msg.into() }))).into_response()
}

pub async fn ask(State(gw): State<Arc<Gateway>>, headers: HeaderMap, body: Bytes) -> Response {
    let Some(tok) = token(&headers) else { return refuse(StatusCode::UNAUTHORIZED, "missing KALYPSO gateway key") };
    let (_, ns, source) = match resolve(&gw.db, tok) {
        Ok(Some(k)) => k,
        Ok(None) => return refuse(StatusCode::UNAUTHORIZED, "unknown or revoked KALYPSO gateway key"),
        Err(e) => return refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let Ok(req) = serde_json::from_slice::<Ask>(&body) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            "expected {\"questions\": [{\"header\", \"question\", \"options\": [{\"label\", \"description\"}], \"multi\"}]}",
        );
    };
    let id = if req.id.is_empty() {
        match crate::questions::open(&ns, &source, req.questions) {
            Ok(id) => id,
            Err(e) => return refuse(StatusCode::BAD_REQUEST, e.to_string()),
        }
    } else {
        req.id
    };
    let wait = std::time::Duration::from_secs(req.wait.unwrap_or(540).min(570));
    match crate::questions::wait(&ns, &id, wait).await {
        Ok(Some(Some(answers))) => Json(serde_json::json!({ "answers": answers })).into_response(),
        Ok(Some(None)) => Json(serde_json::json!({ "cancelled": true })).into_response(),
        Ok(None) => Json(serde_json::json!({ "waiting": id })).into_response(),
        Err(crate::error::KalypsoError::NotFound(m)) => refuse(StatusCode::NOT_FOUND, m),
        Err(e) => refuse(StatusCode::GONE, e.to_string()),
    }
}
