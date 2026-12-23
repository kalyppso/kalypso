//! Sandboxes on inventory servers (#72): the server's own Docker or Podman, driven over a
//! linked SSH session (`ssh::connect_linked`), with the same hardening as local sandboxes.
//!
//! - **Engine:** its Unix socket on the server is tunnelled to a local socket in a private
//!   folder, and the usual [`OciProvider`] talks to it as to a local engine.
//! - **Model gateway:** the server listens on `~/.kalypso/gw/gateway.sock` and sends its
//!   connections back over the session to the local gateway. Sandboxes get that folder mounted
//!   where local ones get theirs, so model keys stay here and calls are metered and budgeted.
//! - **Namespaces:** a server belongs to one namespace, and its engine serves only that one.

use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;

use super::oci::{OciProvider, Remote};
use super::Runtime;
use crate::error::{KalypsoError, Result};
use crate::servers::{self, Server};
use crate::store::Db;
use crate::vault::Vault;

/// The engine sockets the login user may use, in order: rootless Podman, Docker, root Podman.
const FIND_ENGINE: &str = r#"for s in "${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/podman/podman.sock" /var/run/docker.sock /run/podman/podman.sock; do if [ -S "$s" ] && [ -w "$s" ]; then echo "$s"; exit 0; fi; done; exit 1"#;

/// The folder for the gateway socket, emptied of one left by an earlier session.
const GATEWAY_DIR: &str =
    r#"d="$HOME/.kalypso/gw" && mkdir -p "$d" && chmod 755 "$HOME/.kalypso" "$d" && rm -f "$d/gateway.sock" && echo "$d""#;

/// What sandboxes on `srv` are stored with (`sandboxes.runtime`).
pub fn kind_of(srv: &Server) -> String {
    format!("{}{}", servers::SERVER_KIND, srv.id)
}

/// Single-quote `s` for the server's shell.
fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Connect to `srv`'s container engine and add it to `rt`. False when there is nothing to do:
/// it's connected already, or the server is down or has no engine.
pub async fn attach(db: &Db, vault: &Vault, rt: &Runtime, srv: &Server) -> Result<bool> {
    let kind = kind_of(srv);
    if rt.has_remote(&kind) || srv.status != "up" || srv.engines.is_empty() {
        return Ok(false);
    }
    let session = Arc::new(crate::ssh::connect_linked(db, vault, srv).await?);
    let (code, out) = session.run(FIND_ENGINE).await?;
    if code != 0 {
        return Err(KalypsoError::Runtime(format!(
            "{} has no Docker or Podman socket {} can use. Add {} to the docker group, or run `systemctl --user enable --now podman.socket` as {}",
            srv.name, srv.user, srv.user, srv.user
        )));
    }
    let engine_sock = out.trim().to_string();
    let (code, out) = session.run(GATEWAY_DIR).await?;
    if code != 0 {
        return Err(KalypsoError::Runtime(format!("couldn't prepare the gateway folder on {}: {}", srv.name, out.trim())));
    }
    let gw_dir = out.trim().to_string();
    let gw_sock = format!("{gw_dir}/gateway.sock");
    session.forward_gateway(&gw_sock).await.map_err(|e| {
        KalypsoError::Runtime(format!(
            "{e}. In {}'s sshd_config, AllowTcpForwarding and AllowStreamLocalForwarding must not be \"no\" (Alpine sets the first to no)",
            srv.name
        ))
    })?;
    // sshd makes it 0600; agents run as other users in their sandboxes. Their key is the check.
    session.run(&format!("chmod 666 {}", quote(&gw_sock))).await?;
    let docker = engine_client(&session, engine_sock.clone(), &srv.id)?;
    docker.ping().await.map_err(|e| KalypsoError::Runtime(format!("{}'s container engine didn't answer: {e}", srv.name)))?;
    let engine = if engine_sock.contains("podman") { "podman" } else { "docker" };
    let remote = Remote { kind, label: srv.name.clone(), ns: srv.ns.clone(), gw_dir, session };
    rt.add_remote(Arc::new(OciProvider::on_server(docker, engine, remote)));
    tracing::info!(ns = %srv.ns, server = %srv.name, engine, "server's container engine connected");
    Ok(true)
}

#[cfg(unix)]
fn engine_client(session: &Arc<crate::ssh::Session>, remote: String, id: &str) -> Result<bollard::Docker> {
    // A random folder only this user can open: whoever opens the socket drives the server's engine.
    static DIR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    let dir = match DIR.get() {
        Some(d) => d,
        None => {
            use std::os::unix::fs::DirBuilderExt;
            // Not recursive: a folder someone made first under this random name fails instead of being used.
            let d = std::env::temp_dir().join(crate::vault::new_id("kalypso-servers"));
            std::fs::DirBuilder::new().mode(0o700).create(&d)?;
            DIR.get_or_init(|| d)
        }
    };
    let local = dir.join(format!("{id}.sock"));
    session.serve_socket(remote, &local)?;
    bollard::Docker::connect_with_unix(&local.display().to_string(), 120, bollard::API_DEFAULT_VERSION)
        .map_err(|e| KalypsoError::Runtime(e.to_string()))
}

// shortcut: no tunnelled engine on Windows yet (a named pipe instead of a Unix socket); add when #196 lands.
#[cfg(not(unix))]
fn engine_client(_: &Arc<crate::ssh::Session>, _: String, _: &str) -> Result<bollard::Docker> {
    Err(KalypsoError::Runtime("running sandboxes on servers needs KALYPSO on macOS or Linux for now".into()))
}

/// Connect `srv`'s engine if it isn't, then follow its sandbox events until the session ends,
/// reconnecting every 30 s while the server is in the inventory. Errors are kept on the server's
/// record by the next check; here they are only logged.
pub fn follow(db: Arc<Db>, vault: Arc<Vault>, rt: Runtime, events: crate::events::Sink, srv: Server) {
    static FOLLOWED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    let kind = kind_of(&srv);
    {
        let mut followed = FOLLOWED.lock().unwrap();
        if followed.contains(&kind) {
            return;
        }
        followed.push(kind.clone());
    }
    tokio::spawn(async move {
        loop {
            let Ok(current) = servers::get(&db, &srv.ns, &srv.id) else {
                rt.remove_remote(&kind); // removed from the inventory
                FOLLOWED.lock().unwrap().retain(|k| *k != kind);
                return;
            };
            match attach(&db, &vault, &rt, &current).await {
                Ok(true) => {
                    if let Ok(changed) = super::reconcile(&db, &rt).await {
                        changed.iter().for_each(|ev| events.emit(crate::events::SANDBOX_STATUS, ev));
                    }
                    if let Ok(mut stream) = rt.provider(&kind).and_then(|p| p.watch()) {
                        while let Some(ev) = stream.next().await {
                            if super::apply_event(&db, &ev).unwrap_or(false) {
                                events.emit(crate::events::SANDBOX_STATUS, &ev);
                            }
                        }
                    }
                    tracing::warn!(server = %current.name, "lost the server's container engine; reconnecting");
                    rt.remove_remote(&kind);
                }
                Ok(false) => {}
                Err(e) => tracing::warn!(server = %current.name, error = %e, "could not connect to the server's container engine"),
            }
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gateway::{pricing::Pricing, summary, Gateway};
    use crate::sandbox::{self, NewSandbox, SECRETS_DIR};
    use crate::vault::new_id;

    #[test]
    fn quotes_for_the_shell() {
        assert_eq!(quote("/home/o'neil/gw"), r"'/home/o'\''neil/gw'");
    }

    /// `KALYPSO_TEST_SSH=host:port:user:keyfile`: a server whose user can use a container engine,
    /// and whose home folder is at the same path for that engine (a real server, or a test one).
    #[tokio::test]
    async fn a_sandbox_on_a_server_is_hardened_and_reaches_the_local_gateway() {
        let Ok(target) = std::env::var("KALYPSO_TEST_SSH") else { return };
        let [host, port, user, key] = target.splitn(4, ':').collect::<Vec<_>>()[..] else { panic!("host:port:user:keyfile") };
        let db = Arc::new(Db::open_in_memory().unwrap());
        let vault = Arc::new(Vault::ephemeral());
        let rt = Runtime::none();
        let ns = format!("rm{}", &new_id("x")[2..8]);
        db.with(|c| Ok(c.execute("INSERT INTO namespaces (id, name) VALUES (?1, ?1)", [&ns])?)).unwrap();
        vault.create_ns_key(&db, &ns).unwrap();

        // A stand-in model provider that shows the key it got.
        let up = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up_url = format!("http://{}", up.local_addr().unwrap());
        let app = axum::Router::new().fallback(|h: axum::http::HeaderMap| async move {
            let key = h.get("x-api-key").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
            axum::Json(serde_json::json!({"model": "claude-opus-5-5", "saw_key": key, "usage": {"input_tokens": 10, "output_tokens": 5}}))
        });
        tokio::spawn(async move { axum::serve(up, app).await.unwrap() });
        vault.set(&db, &ns, "ANTHROPIC_API_KEY", "sk-ant-model-key", "gateway").unwrap();
        vault.set(&db, &ns, "ANTHROPIC_BASE_URL", &up_url, "gateway").unwrap();
        Gateway::new(db.clone(), vault.clone(), Pricing::builtin()).listen_sandbox_tcp().await.unwrap();

        let input = servers::ServerInput {
            name: "box".into(),
            host: host.into(),
            port: Some(port.parse().unwrap()),
            user: user.into(),
            auth: "key".into(),
            secret: Some(std::fs::read_to_string(key).unwrap()),
            ..Default::default()
        };
        let srv = servers::save(&db, &vault, &ns, input).unwrap();
        let c = crate::ssh::check(&db, &vault, &srv).await;
        servers::record(&db, &srv, &c).unwrap();
        let srv = servers::get(&db, &ns, &srv.id).unwrap();
        assert!(attach(&db, &vault, &rt, &srv).await.unwrap(), "{}", srv.reason);
        assert!(!rt.available(), "a server's engine isn't this machine's");
        assert_eq!(rt.infos(&ns).len(), 1);
        assert!(rt.infos("other").is_empty(), "another namespace sees the server");

        let spec = NewSandbox {
            name: "remote".into(),
            image: "docker.io/curlimages/curl:8.10.1".into(),
            cpu: 1.0,
            mem_mb: 256,
            network: "isolated".into(),
            provider: Some(kind_of(&srv)),
            profile: Default::default(),
        };
        let sb = sandbox::create(&db, &rt, &ns, spec).await.unwrap();
        sandbox::start(&db, &rt, &ns, &sb.id).await.unwrap();
        sandbox::deliver_secrets(&db, &vault, &rt, &ns, &sb.id).await.unwrap();

        // Hardened as locally: not root, read-only root, no capabilities.
        let (_, who) =
            sandbox::exec(&rt, &ns, &sb.id, &["sh", "-c", "id -u; touch /x 2>&1 || echo ro; grep CapEff /proc/self/status"], false)
                .await
                .unwrap();
        assert!(!who.starts_with("0\n"), "{who}");
        assert!(who.contains("ro"), "{who}");
        assert!(who.contains("0000000000000000"), "{who}");

        let script = format!(
            "curl -sS --unix-socket {}/gateway.sock -H \"x-api-key: $(cat {SECRETS_DIR}/KALYPSO_GATEWAY_KEY)\" \
             -H 'content-type: application/json' -d '{{\"model\":\"claude-opus-5-5\"}}' {}/anthropic/v1/messages",
            crate::gateway::SANDBOX_SOCKET_DIR,
            crate::gateway::SANDBOX_URL,
        );
        let (code, body) = sandbox::exec(&rt, &ns, &sb.id, &["sh", "-c", &script], false).await.unwrap();
        assert_eq!(code, 0, "{body}");
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["saw_key"], "sk-ant-model-key");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(summary(&db, Some(&ns), 1).unwrap().totals.requests, 1, "metered by the local gateway");

        sandbox::remove(&db, &rt, &ns, &sb.id).await.unwrap();
        assert!(sandbox::list(&db, &ns).unwrap().is_empty());
        rt.remove_remote(&kind_of(&srv));
    }
}
