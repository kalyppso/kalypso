//! SSH to inventory servers (#71), in-process (russh): no `ssh` binary, and the login never
//! touches the disk. It comes from the vault for each connection and is dropped after it.
//!
//! - **Host keys** are pinned: the first key a server shows is recorded (`servers::record`),
//!   and a connection to a server showing another key is refused before logging in, so the
//!   login is never sent to a machine pretending to be it.
//! - **Jump hosts:** a server with `via` is reached by a `direct-tcpip` channel through its
//!   jump host, whose own key is checked the same way.
//! - Commands run with a time limit and their output is capped.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use russh::keys::{HashAlg, PrivateKeyWithHashAlg};
use russh::{client, ChannelMsg};

use crate::error::{KalypsoError, Result};
use crate::servers::{self, Check, Server};
use crate::store::Db;
use crate::vault::Vault;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_OUTPUT: usize = 64 * 1024;
const MAX_HOPS: usize = 4;

/// Checks the host key against the pinned one, and remembers the key it saw.
struct Pin {
    expected: Option<String>,
    seen: Arc<Mutex<Option<String>>>,
    /// Pass the server's gateway socket on to the local gateway (#72): set on linked sessions.
    gateway: bool,
}

impl client::Handler for Pin {
    type Error = russh::Error;

    async fn check_server_key(&mut self, key: &russh::keys::PublicKeyOrCertificate) -> std::result::Result<bool, Self::Error> {
        let data = match key {
            russh::keys::PublicKeyOrCertificate::PublicKey { key, .. } => key.key_data().clone(),
            russh::keys::PublicKeyOrCertificate::Certificate(c) => c.public_key().clone(),
        };
        let fp = data.fingerprint(HashAlg::Sha256).to_string();
        let ok = self.expected.as_ref().is_none_or(|e| *e == fp);
        *self.seen.lock().unwrap() = Some(fp);
        Ok(ok)
    }

    /// A sandbox on the server opened the gateway socket: pipe it to the local gateway's sandbox
    /// port, which checks the sandbox's key as it does for local relays. Dropping `reply` refuses.
    async fn server_channel_open_forwarded_streamlocal(
        &mut self,
        channel: russh::Channel<client::Msg>,
        _socket_path: &str,
        reply: client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> std::result::Result<(), Self::Error> {
        let Some(port) = crate::gateway::sandbox_port().filter(|_| self.gateway) else { return Ok(()) };
        reply.accept().await;
        tokio::spawn(async move {
            if let Ok(mut local) = tokio::net::TcpStream::connect(("127.0.0.1", port)).await {
                let _ = tokio::io::copy_bidirectional(&mut channel.into_stream(), &mut local).await;
            }
        });
        Ok(())
    }
}

/// Why a connection failed, in words for the Servers page.
#[derive(Debug)]
pub enum Failure {
    /// The server showed a different host key than the pinned one: (pinned, seen).
    HostKeyChanged {
        server: String,
        pinned: String,
        seen: String,
    },
    Other(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failure::HostKeyChanged { server, pinned, seen } => write!(
                f,
                "{server} showed a different host key ({seen}) than the one KALYPSO knows ({pinned}). If it was reinstalled, trust the new key; otherwise something may be pretending to be it"
            ),
            Failure::Other(why) => f.write_str(why),
        }
    }
}

impl From<Failure> for KalypsoError {
    fn from(f: Failure) -> Self {
        KalypsoError::Runtime(f.to_string())
    }
}

/// A logged-in connection, with the jump host connections it runs through.
pub struct Session {
    handle: client::Handle<Pin>,
    _hops: Vec<client::Handle<Pin>>,
    /// The host key it showed, `SHA256:…`.
    pub host_key: String,
}

/// A linked session stays open for as long as its sandboxes do, so it pings instead of timing out.
fn config(linked: bool) -> Arc<client::Config> {
    Arc::new(if linked {
        client::Config {
            inactivity_timeout: None,
            keepalive_interval: Some(Duration::from_secs(20)),
            keepalive_max: 3,
            ..Default::default()
        }
    } else {
        client::Config { inactivity_timeout: Some(Duration::from_secs(60)), ..Default::default() }
    })
}

/// Connect and log in to `s`, through its jump hosts.
pub async fn connect(db: &Db, vault: &Vault, s: &Server) -> std::result::Result<Session, Failure> {
    open(db, vault, s, false).await
}

/// [`connect`] for running sandboxes there (#72): kept alive, and carrying the gateway back.
pub async fn connect_linked(db: &Db, vault: &Vault, s: &Server) -> std::result::Result<Session, Failure> {
    open(db, vault, s, true).await
}

async fn open(db: &Db, vault: &Vault, s: &Server, linked: bool) -> std::result::Result<Session, Failure> {
    // The chain from the first hop to `s`.
    let mut chain = vec![s.clone()];
    while let Some(via) = chain.last().and_then(|c| c.via.clone()) {
        if chain.len() > MAX_HOPS {
            return Err(Failure::Other("too many jump hosts".into()));
        }
        let hop = servers::get(db, &s.ns, &via).map_err(|e| Failure::Other(format!("jump host: {e}")))?;
        chain.push(hop);
    }
    chain.reverse();
    let mut hops: Vec<client::Handle<Pin>> = Vec::new();
    for (i, srv) in chain.iter().enumerate() {
        let seen = Arc::new(Mutex::new(None));
        let last = i + 1 == chain.len();
        let pin = Pin { expected: srv.host_key.clone(), seen: seen.clone(), gateway: linked && last };
        let connected = tokio::time::timeout(CONNECT_TIMEOUT, async {
            match hops.last() {
                None => client::connect(config(linked), (srv.host.as_str(), srv.port), pin).await,
                Some(prev) => {
                    let ch = prev.channel_open_direct_tcpip(srv.host.clone(), srv.port as u32, "127.0.0.1", 0).await?;
                    client::connect_stream(config(linked), ch.into_stream(), pin).await
                }
            }
        })
        .await;
        let seen = seen.lock().unwrap().clone();
        let mut handle = match connected {
            Err(_) => return Err(Failure::Other(format!("{} didn't answer within {}s", srv.name, CONNECT_TIMEOUT.as_secs()))),
            Ok(Err(e)) => {
                if let (Some(pinned), Some(seen)) = (&srv.host_key, &seen) {
                    if pinned != seen {
                        return Err(Failure::HostKeyChanged { server: srv.name.clone(), pinned: pinned.clone(), seen: seen.clone() });
                    }
                }
                return Err(Failure::Other(format!("couldn't connect to {}: {}", srv.name, plain(&e))));
            }
            Ok(Ok(h)) => h,
        };
        login(db, vault, srv, &mut handle).await?;
        if i + 1 == chain.len() {
            let host_key = seen.unwrap_or_default();
            return Ok(Session { handle, _hops: hops, host_key });
        }
        hops.push(handle);
    }
    unreachable!("the chain ends with the server itself")
}

fn plain(e: &russh::Error) -> String {
    match e {
        russh::Error::IO(io) => io.to_string(),
        russh::Error::UnknownKey => "its host key isn't trusted".into(),
        e => e.to_string(),
    }
}

async fn login(db: &Db, vault: &Vault, s: &Server, h: &mut client::Handle<Pin>) -> std::result::Result<(), Failure> {
    let secret = servers::login(db, vault, s).map_err(|e| Failure::Other(e.to_string()))?;
    let refused = |e: russh::Error| Failure::Other(format!("logging in to {} failed: {}", s.name, plain(&e)));
    let res = if s.auth == "password" {
        h.authenticate_password(s.user.clone(), secret.as_str()).await.map_err(refused)?
    } else {
        let key = russh::keys::decode_secret_key(&secret, None).map_err(|e| {
            Failure::Other(if e.to_string().to_lowercase().contains("encrypted") || matches!(e, russh::keys::Error::KeyIsEncrypted) {
                format!("{}'s key has a passphrase. Use a key without one, made for KALYPSO", s.name)
            } else {
                format!("{}'s key can't be read: {e}", s.name)
            })
        })?;
        let hash = h.best_supported_rsa_hash().await.map_err(refused)?.flatten();
        h.authenticate_publickey(s.user.clone(), PrivateKeyWithHashAlg::new(Arc::new(key), hash)).await.map_err(refused)?
    };
    if res.success() {
        Ok(())
    } else {
        Err(Failure::Other(format!("{} refused the {} for {}", s.name, if s.auth == "password" { "password" } else { "key" }, s.user)))
    }
}

impl Session {
    /// Run `cmd` (a shell line on the server) and collect its exit code and output.
    pub async fn run(&self, cmd: &str) -> Result<(u32, String)> {
        let mut ch = self.handle.channel_open_session().await.map_err(|e| KalypsoError::Runtime(plain(&e)))?;
        ch.exec(true, cmd).await.map_err(|e| KalypsoError::Runtime(plain(&e)))?;
        let mut out = Vec::new();
        let mut code = None;
        let collect = async {
            while let Some(msg) = ch.wait().await {
                match msg {
                    ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. } => {
                        let room = MAX_OUTPUT.saturating_sub(out.len());
                        out.extend_from_slice(&data[..data.len().min(room)]);
                    }
                    ChannelMsg::ExitStatus { exit_status } => code = Some(exit_status),
                    _ => {}
                }
            }
        };
        if tokio::time::timeout(COMMAND_TIMEOUT, collect).await.is_err() {
            return Err(KalypsoError::Runtime(format!("the command didn't finish within {}s", COMMAND_TIMEOUT.as_secs())));
        }
        Ok((code.unwrap_or(255), String::from_utf8_lossy(&out).into_owned()))
    }

    /// Ask the server to listen on the Unix socket `path` and send its connections here,
    /// where they go to the gateway (see [`Pin`]).
    pub async fn forward_gateway(&self, path: &str) -> Result<()> {
        self.handle
            .streamlocal_forward(path)
            .await
            .map_err(|e| KalypsoError::Runtime(format!("the server refused to forward the gateway socket: {}", plain(&e))))
    }

    /// Serve the server's Unix socket `remote` (its container engine) at `local`, a socket in a
    /// folder only this user can open. Stops once the session is gone.
    #[cfg(unix)]
    pub fn serve_socket(self: &Arc<Self>, remote: String, local: &std::path::Path) -> Result<()> {
        let _ = std::fs::remove_file(local);
        let listener = tokio::net::UnixListener::bind(local)?;
        let me = Arc::downgrade(self);
        tokio::spawn(async move {
            while let Ok((mut conn, _)) = listener.accept().await {
                let Some(s) = me.upgrade() else { break };
                let remote = remote.clone();
                tokio::spawn(async move {
                    if let Ok(ch) = s.handle.channel_open_direct_streamlocal(remote).await {
                        let _ = tokio::io::copy_bidirectional(&mut conn, &mut ch.into_stream()).await;
                    }
                });
            }
        });
        Ok(())
    }

    pub async fn close(self) {
        let _ = self.handle.disconnect(russh::Disconnect::ByApplication, "", "en").await;
    }
}

/// What the health check runs: plain POSIX sh, one `key=value` per line.
const PROBE: &str = r#"printf 'os=%s\n' "$( (. /etc/os-release 2>/dev/null && echo "$PRETTY_NAME") || uname -sr)"; printf 'arch=%s\n' "$(uname -m)"; for e in docker podman; do command -v "$e" >/dev/null 2>&1 && echo "engine=$e"; done; true"#;

/// Read the probe's answer: (os, arch, engines).
fn parse_probe(out: &str) -> (String, String, Vec<String>) {
    let (mut os, mut arch, mut engines) = (String::new(), String::new(), Vec::new());
    for line in out.lines() {
        match line.split_once('=') {
            Some(("os", v)) => os = v.trim().to_string(),
            Some(("arch", v)) => arch = v.trim().to_string(),
            Some(("engine", v)) => engines.push(v.trim().to_string()),
            _ => {}
        }
    }
    (os, arch, engines)
}

/// Connect, log in and look around: reachability, latency, OS, architecture and engines.
pub async fn check(db: &Db, vault: &Vault, s: &Server) -> Check {
    let session = match connect(db, vault, s).await {
        Ok(session) => session,
        Err(f @ Failure::HostKeyChanged { .. }) => {
            return Check { status: "host_key_changed", reason: f.to_string(), ..Default::default() };
        }
        Err(f) => return Check { status: "down", reason: f.to_string(), ..Default::default() },
    };
    let started = Instant::now();
    let probed = session.run(PROBE).await;
    let latency = started.elapsed().as_millis().min(u32::MAX as u128) as u32;
    let host_key = Some(session.host_key.clone());
    session.close().await;
    match probed {
        Ok((_, out)) => {
            let (os, arch, engines) = parse_probe(&out);
            Check {
                status: "up",
                reason: String::new(),
                latency_ms: Some(latency),
                host_key,
                os: Some(os),
                arch: Some(arch),
                engines: Some(engines),
            }
        }
        Err(e) => Check { status: "down", reason: format!("logged in, but couldn't run a command: {e}"), host_key, ..Default::default() },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_probe_answer_is_read() {
        let (os, arch, engines) = parse_probe("os=Ubuntu 24.04.1 LTS\narch=x86_64\nengine=docker\nengine=podman\n");
        assert_eq!((os.as_str(), arch.as_str()), ("Ubuntu 24.04.1 LTS", "x86_64"));
        assert_eq!(engines, ["docker", "podman"]);
        assert_eq!(parse_probe("garbage").2.len(), 0);
    }
}
