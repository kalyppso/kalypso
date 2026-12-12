//! Pushes changes from the core to the UI as Tauri events, so views update
//! without polling. Event names are part of the IPC contract.

use std::time::Duration;

use futures_util::StreamExt;
use tauri::{AppHandle, Emitter, Manager};

use crate::ipc::AppState;
use crate::sandbox::SandboxStatusEvent;

pub const SANDBOX_STATUS: &str = "sandbox://status";
pub const USAGE: &str = "usage://event";
pub const BUDGET_ALERT: &str = "budget://alert";
pub const POLICY_APPROVAL: &str = "policy://approval";
pub const POLICY_LOG: &str = "policy://log";
/// An approval stopped waiting (answered anywhere, or timed out); the payload is its id.
pub const POLICY_SETTLED: &str = "policy://settled";
pub const AGENT_UPDATE: &str = "agent://update";
/// Part of a reply still being written (`AgentDelta`); never stored.
pub const AGENT_DELTA: &str = "agent://delta";
/// A namespace's Board changed (src/task.rs); the payload is the namespace.
pub const TASK_CHANGED: &str = "task://changed";

/// The container engine connected, went away or is being started; the payload is its kind,
/// "none" or "starting".
pub const ENGINE: &str = "core://engine";

/// Follow the container engine for the life of the app. Every few seconds: while one is
/// connected, check it still answers; while none is, look for one. When one connects, prepare
/// every namespace's network and watch its events. Either way, the sandboxes' stored status is
/// corrected (#197) and the UI told.
pub fn spawn_engine_watcher(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut was: Option<bool> = None;
        let mut events: Option<tauri::async_runtime::JoinHandle<()>> = None;
        // Once per launch, so a machine you stop while KALYPSO is open stays stopped.
        let mut may_start_podman = true;
        loop {
            let state = app.state::<AppState>();
            let rt = &state.rt;
            let up = if rt.available() { !rt.disconnect_dead().await } else { rt.reconnect().await || rt.available() };
            if was != Some(up) {
                if let Some(e) = events.take() {
                    e.abort();
                }
                if up {
                    tracing::info!(runtime = %rt.kind(), "container engine connected");
                    for n in crate::ns::list(&state.db).unwrap_or_default() {
                        if let Err(e) = rt.ensure_network(&n.id).await {
                            tracing::warn!(ns = %n.id, error = %e, "could not prepare namespace network");
                        }
                    }
                    events = Some(spawn_sandbox_watcher(app.clone()));
                } else {
                    tracing::warn!("no container engine answers");
                }
                match crate::sandbox::reconcile(&state.db, rt).await {
                    Ok(changed) => changed.iter().for_each(|ev| emit_status(&app, ev)),
                    Err(e) => tracing::warn!(error = %e, "could not update sandbox statuses"),
                }
                // Sandboxes that kept running may hold secrets changed or revoked meanwhile.
                if up && was == Some(false) {
                    for n in crate::ns::list(&state.db).unwrap_or_default() {
                        crate::sandbox::redeliver_running(&state.db, &state.vault, rt, &n.id).await;
                    }
                }
                // At startup the UI reads the engine from `core_info`.
                if was.is_some() {
                    let _ = app.emit(ENGINE, rt.state());
                }
                was = Some(up);
            }
            if !up && may_start_podman {
                may_start_podman = false;
                if wants(&app, "startPodman") && crate::sandbox::oci::podman_machine_stopped().await {
                    tracing::info!("starting the Podman machine");
                    rt.set_starting(true);
                    let _ = app.emit(ENGINE, rt.state());
                    let started = crate::sandbox::oci::start_podman_machine().await;
                    rt.set_starting(false);
                    match started {
                        Ok(()) => continue, // connect now
                        Err(e) => {
                            tracing::warn!(error = %e, "could not start the Podman machine");
                            let _ = app.emit(ENGINE, rt.state());
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });
}

/// Follow the engine's event stream, reconnecting with backoff if it ends.
fn spawn_sandbox_watcher(app: AppHandle) -> tauri::async_runtime::JoinHandle<()> {
    tauri::async_runtime::spawn(async move {
        let mut backoff = Duration::from_secs(1);
        loop {
            let stream = match app.state::<AppState>().rt.watch() {
                Ok(s) => s,
                Err(_) => return, // No runtime: nothing to watch.
            };
            tracing::info!("watching sandbox events");
            let mut stream = Box::pin(stream);
            while let Some(ev) = stream.next().await {
                backoff = Duration::from_secs(1);
                forward(&app, ev);
            }
            tracing::warn!(retry_in = ?backoff, "sandbox event stream ended");
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(Duration::from_secs(30));
        }
    })
}

fn emit_status(app: &AppHandle, ev: &SandboxStatusEvent) {
    if let Err(e) = app.emit(SANDBOX_STATUS, ev) {
        tracing::warn!(error = %e, "could not emit sandbox status");
    }
}

fn forward(app: &AppHandle, ev: SandboxStatusEvent) {
    match crate::sandbox::apply_event(&app.state::<AppState>().db, &ev) {
        Ok(true) => emit_status(app, &ev),
        Ok(false) => {} // Already known, or a sandbox this database no longer has.
        Err(e) => tracing::warn!(error = %e, "could not record sandbox status"),
    }
}

/// Tell the UI about every metered model request, so spend updates live.
pub fn spawn_usage_events(app: AppHandle, mut rx: tokio::sync::broadcast::Receiver<crate::gateway::UsageEvent>) {
    tauri::async_runtime::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(ev) => {
                    let _ = app.emit(USAGE, &ev);
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => return,
            }
        }
    });
}

/// Budget alerts become desktop notifications, and an event so open views refresh.
pub fn spawn_budget_alerts(app: AppHandle, mut rx: tokio::sync::broadcast::Receiver<crate::gateway::BudgetAlert>) {
    use tauri_plugin_notification::NotificationExt;
    tauri::async_runtime::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(alert) => {
                    tracing::info!(ns = %alert.ns, message = %alert.message, "budget alert");
                    if wants(&app, "notifyBudget") {
                        if let Err(e) =
                            app.notification().builder().title(format!("KALYPSO budget, {}", alert.ns)).body(&alert.message).show()
                        {
                            tracing::warn!(error = %e, "could not show a desktop notification");
                        }
                    }
                    let _ = app.emit(BUDGET_ALERT, &alert);
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => return,
            }
        }
    });
}

/// A call waiting for approval becomes a desktop notification and an in-app prompt;
/// every logged decision tells open views to refresh.
pub fn spawn_policy_events(
    app: AppHandle,
    mut approvals: tokio::sync::broadcast::Receiver<crate::policy::ApprovalRequest>,
    mut log: tokio::sync::broadcast::Receiver<String>,
) {
    use tauri_plugin_notification::NotificationExt;
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            match approvals.recv().await {
                Ok(req) => {
                    let body = format!("{} wants to run {}. Open KALYPSO to approve or deny.", req.source, req.action);
                    if wants(&handle, "notifyApprovals") {
                        if let Err(e) = handle.notification().builder().title(format!("Approval needed: {}", req.policy)).body(body).show()
                        {
                            tracing::warn!(error = %e, "could not show a desktop notification");
                        }
                    }
                    let _ = handle.emit(POLICY_APPROVAL, &req);
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => return,
            }
        }
    });
    tauri::async_runtime::spawn(async move {
        loop {
            match log.recv().await {
                Ok(ns) => {
                    let _ = app.emit(POLICY_LOG, &ns);
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => return,
            }
        }
    });
}

/// A desktop-notification switch from the user's preferences (Settings → Preferences). On unless turned off.
pub(crate) fn wants(app: &AppHandle, key: &str) -> bool {
    let prefs = app.state::<AppState>().db.setting("preferences").ok().flatten();
    prefs.as_ref().and_then(|p| p.get(key)).and_then(|v| v.as_bool()).unwrap_or(true)
}

/// Agent status changes and transcript lines go to the UI; budget blocks from the
/// gateway pause the agents in the blocked sandbox.
pub fn spawn_agent_events(
    app: AppHandle,
    agents: std::sync::Arc<crate::agent::supervisor::Supervisor>,
    mut blocks: tokio::sync::broadcast::Receiver<crate::gateway::BudgetBlocked>,
) {
    let mut updates = agents.subscribe();
    let mut deltas = agents.subscribe_deltas();
    let live = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            match deltas.recv().await {
                Ok(d) => {
                    let _ = live.emit(AGENT_DELTA, &d);
                }
                // A missed piece only shows late: the full text replaces it when it's stored.
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => return,
            }
        }
    });
    tauri::async_runtime::spawn(async move {
        loop {
            match updates.recv().await {
                Ok(u) => {
                    let _ = app.emit(AGENT_UPDATE, &u);
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => return,
            }
        }
    });
    tauri::async_runtime::spawn(async move {
        loop {
            match blocks.recv().await {
                Ok(b) => agents.on_budget_block(&b.ns, &b.key_id, &b.reason, b.namespace).await,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => return,
            }
        }
    });
}

/// Tell the UI which namespace's Board changed.
pub fn spawn_task_events(app: AppHandle, mut changes: tokio::sync::broadcast::Receiver<String>) {
    tauri::async_runtime::spawn(async move {
        loop {
            match changes.recv().await {
                Ok(ns) => {
                    let _ = app.emit(TASK_CHANGED, &ns);
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => return,
            }
        }
    });
}

/// Tell every window when an approval stops waiting, so the chat and the app-wide prompt agree.
pub fn spawn_approval_settled(app: AppHandle, mut settled: tokio::sync::broadcast::Receiver<String>) {
    tauri::async_runtime::spawn(async move {
        loop {
            match settled.recv().await {
                Ok(id) => {
                    let _ = app.emit(POLICY_SETTLED, &id);
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => return,
            }
        }
    });
}

/// The current minute's numbers per namespace (`MetricsTick`), every 2 s (#21).
pub const METRICS_TICK: &str = "metrics://tick";

/// Monitoring (#21): catch up on gateway usage since the last run, then keep the store current.
/// Gauges (agents, sandboxes, CPU, memory) are sampled every 15 s; the current minute is rolled
/// up and sent to the UI every 2 s. Sampling waits on the engine (about a second per sandbox),
/// so it runs on its own and never holds up the ticks.
pub fn spawn_metrics(app: AppHandle) {
    let db = app.state::<AppState>().db.clone();
    if let Err(e) = crate::metrics::backfill(&db) {
        tracing::warn!(error = %e, "could not catch up on monitoring");
    }
    let sampler = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            let state = sampler.state::<AppState>();
            let minute = crate::metrics::now_minute();
            for (ns, values) in crate::metrics::states(&state.db).unwrap_or_default() {
                let _ = crate::metrics::record(&state.db, &ns, minute, &values);
                if state.rt.available() {
                    if let Some(load) = crate::metrics::sandbox_load(&state.db, &state.rt, &ns).await {
                        let _ = crate::metrics::record(&state.db, &ns, minute, &load);
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(15)).await;
        }
    });
    tauri::async_runtime::spawn(async move {
        loop {
            match crate::metrics::ticks(&db) {
                Ok(ticks) => {
                    for t in ticks {
                        let _ = app.emit(METRICS_TICK, &t);
                    }
                }
                Err(e) => tracing::warn!(error = %e, "could not read this minute's numbers"),
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    });
}

/// A namespace's links changed state (#23); the payload is the namespace.
pub const LINKS_CHANGED: &str = "links://changed";

/// Check every link every 10 s and tell the UI when one goes up or down (#23).
pub fn spawn_links(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        loop {
            let db = app.state::<AppState>().db.clone();
            let mut changed = std::collections::BTreeSet::new();
            for link in crate::links::all(&db).unwrap_or_default() {
                let c = crate::links::check(&db, &link).await;
                if crate::links::record(&db, &link, &c).unwrap_or(false) {
                    changed.insert(link.ns.clone());
                }
            }
            for ns in changed {
                let _ = app.emit(LINKS_CHANGED, &ns);
            }
            tokio::time::sleep(crate::links::HEARTBEAT).await;
        }
    });
}

/// A namespace's Changes were synced (#29); the payload is the namespace.
pub const CHANGES_SYNCED: &str = "changes://synced";

/// Sync every namespace's followed repositories from GitHub every 60 s (#29).
pub fn spawn_changes(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        loop {
            let state = app.state::<AppState>();
            for n in crate::ns::list(&state.db).unwrap_or_default() {
                if crate::changes::followed(&state.db, &n.id).map(|f| f.is_empty()).unwrap_or(true) {
                    continue;
                }
                crate::changes::sync_ns(&state.db, &state.vault, &state.github, &state.gitlab, &n.id).await;
                let _ = app.emit(CHANGES_SYNCED, &n.id);
            }
            tokio::time::sleep(crate::changes::POLL).await;
        }
    });
}
