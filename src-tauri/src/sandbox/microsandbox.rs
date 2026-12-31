//! Microsandbox (#48): every sandbox is a microVM with its own kernel (libkrun: KVM on Linux,
//! Hypervisor.framework on Apple silicon). Driven through the `msb` command.
//!
//! shortcut: drives the `msb` CLI, not the Rust SDK, whose local runtime brings its own SQLite
//! stack and a large dependency tree; move to the SDK if the CLI stops covering what we need.
//!
//! Sandboxes get no network except narrow rules to KALYPSO's gateway port and, for internet
//! sandboxes, the egress proxy's port, both on this machine's loopback. microVMs can't reach each
//! other, so there is no namespace network mode.

use std::collections::HashMap;
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_util::stream::{self, BoxStream};
use futures_util::StreamExt;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};

use super::oci::{container_name, AGENT_UID};
use super::provider::{ExecStream, ProviderInfo, SandboxProvider, SandboxStats};
use super::{NewSandbox, SandboxStatusEvent, SECRETS_DIR};
use crate::error::{KalypsoError, Result};

pub const KIND: &str = "microsandbox";
const AGENT_USER: &str = "10001:10001";
/// How a microVM reaches this machine's loopback (microsandbox adds it to /etc/hosts).
const HOST: &str = "host.microsandbox.internal";
const POLL: std::time::Duration = std::time::Duration::from_secs(2);

type Exits = Arc<Mutex<HashMap<String, Option<i64>>>>;

pub struct MicrosandboxProvider {
    bin: PathBuf,
    /// Exit codes of processes started with a handle, `None` while they run.
    exits: Exits,
    /// Terminal masters by handle, for resizing.
    ttys: Mutex<HashMap<String, OwnedFd>>,
}

impl MicrosandboxProvider {
    /// Available when the machine can run microVMs and `msb` is installed and answers.
    pub async fn detect() -> Option<Self> {
        if !hypervisor() {
            return None;
        }
        let bin = msb_bin()?;
        let out = Command::new(&bin).arg("--version").stdin(Stdio::null()).output().await.ok()?;
        if !out.status.success() {
            return None;
        }
        tracing::info!(bin = %bin.display(), "microsandbox connected");
        Some(Self { bin, exits: Default::default(), ttys: Default::default() })
    }

    fn command(&self) -> Command {
        let mut c = Command::new(&self.bin);
        c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        c
    }

    /// Run an `msb` command that manages sandboxes; its output, or its error as one.
    async fn msb(&self, args: &[&str]) -> Result<String> {
        let out = self.command().args(args).output().await?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(KalypsoError::Runtime(err.trim().trim_start_matches("error: ").trim_start_matches("Error: ").to_string()));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// Run a command in the sandbox as `user` and collect its output.
    async fn run(&self, name: &str, user: &str, cmd: &[&str]) -> Result<(i64, String)> {
        let out = self.command().args(exec_args(name, user, None, &[], "--no-stdin", cmd)).output().await?;
        let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
        text.push_str(&String::from_utf8_lossy(&out.stderr));
        Ok((out.status.code().map(i64::from).unwrap_or(-1), text))
    }

    /// A process whose stdout and stderr come out together; its exit code is kept under the handle.
    fn spawn_tracked(&self, mut c: Command, stdin: bool) -> Result<(ExecStream, String)> {
        if stdin {
            c.stdin(Stdio::piped());
        }
        let mut child = c.spawn()?;
        let input: std::pin::Pin<Box<dyn tokio::io::AsyncWrite + Send>> = match child.stdin.take() {
            Some(i) => Box::pin(i),
            None => Box::pin(tokio::io::sink()),
        };
        let output = stream::select(bytes(child.stdout.take()), bytes(child.stderr.take())).boxed();
        let handle = crate::vault::new_id("msb");
        self.track(&handle, child);
        Ok((ExecStream { output, input }, handle))
    }

    fn track(&self, handle: &str, mut child: Child) {
        self.exits.lock().unwrap().insert(handle.to_string(), None);
        let (exits, handle) = (self.exits.clone(), handle.to_string());
        tokio::spawn(async move {
            let code = child.wait().await.ok().and_then(|s| s.code()).map(i64::from).unwrap_or(-1);
            exits.lock().unwrap().insert(handle, Some(code));
        });
    }

    /// `msb exec` with `env` passed by name, so values never show up in any command line.
    fn exec_command(&self, name: &str, user: &str, cwd: &str, env: &[String], mode: &str, cmd: &[&str]) -> Command {
        let pairs: Vec<(&str, &str)> = env.iter().filter_map(|kv| kv.split_once('=')).collect();
        let keys: Vec<&str> = pairs.iter().map(|(k, _)| *k).collect();
        let mut c = self.command();
        c.args(exec_args(name, user, Some(cwd), &keys, mode, cmd)).envs(pairs);
        c
    }
}

fn exec_args<'a>(name: &'a str, user: &'a str, cwd: Option<&'a str>, env: &[&'a str], mode: &'a str, cmd: &[&'a str]) -> Vec<&'a str> {
    let mut a = vec!["exec", "-q", "-u", user, mode];
    if let Some(cwd) = cwd {
        a.extend(["-w", cwd]);
    }
    for k in env {
        a.extend(["-e", k]);
    }
    a.extend([name, "--"]);
    a.extend(cmd);
    a
}

/// A reader as a stream of chunks. A terminal whose other side closed reads EIO: that's the end.
fn bytes<R: AsyncRead + Send + Unpin + 'static>(r: Option<R>) -> BoxStream<'static, std::io::Result<Vec<u8>>> {
    stream::unfold(r, |r| async move {
        let mut r = r?;
        let mut buf = vec![0u8; 8192];
        match r.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok(buf), Some(r)))
            }
            Err(e) if e.raw_os_error() == Some(libc::EIO) => None,
            Err(e) => Some((Err(e), None)),
        }
    })
    .boxed()
}

fn hypervisor() -> bool {
    if cfg!(target_os = "linux") {
        std::fs::OpenOptions::new().read(true).write(true).open("/dev/kvm").is_ok()
    } else {
        cfg!(all(target_os = "macos", target_arch = "aarch64"))
    }
}

/// `msb` on PATH, or where its installer puts it (a desktop app may not see the new PATH).
fn msb_bin() -> Option<PathBuf> {
    let on_path = std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).map(|d| d.join("msb")).find(|f| f.is_file()));
    on_path.or_else(|| {
        let home = std::env::var_os("MSB_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".microsandbox")))?;
        Some(home.join("bin").join("msb")).filter(|f| f.is_file())
    })
}

/// KALYPSO's status for one of microsandbox's.
fn status_of(s: &str) -> &'static str {
    match s.to_ascii_lowercase().as_str() {
        "running" => "running",
        "paused" => "paused",
        _ => "stopped",
    }
}

/// The namespace and id in a sandbox name from [`container_name`]; ids are `sb-<hex>`.
fn parse_name(name: &str) -> Option<(String, String)> {
    let rest = name.strip_prefix("kalypso-")?;
    let i = rest.rfind("-sb-")?;
    Some((rest[..i].to_string(), rest[i + 1..].to_string()))
}

/// The egress proxy's settings, pointed at its port on this machine instead of the relay.
/// The gateway port a sandbox was made with, from `msb inspect`'s KALYPSO_GATEWAY_URL.
fn baked_port(inspect: &str) -> Option<u16> {
    let rest = &inspect[inspect.find("KALYPSO_GATEWAY_URL")?..];
    let url = &rest[rest.find("http://")?..];
    let port = &url[url.find(&format!("{HOST}:"))? + HOST.len() + 1..];
    port[..port.find(|c: char| !c.is_ascii_digit()).unwrap_or(port.len())].parse().ok()
}

fn egress_env(id: &str, port: u16) -> Vec<(String, String)> {
    let relay = format!("@{}:{}", crate::egress::HOST, crate::egress::RELAY_PORT);
    crate::egress::sandbox_env(id)
        .into_iter()
        .filter_map(|kv| kv.split_once('=').map(|(k, v)| (k.to_string(), v.to_string())))
        .map(|(k, v)| {
            let v = if k.eq_ignore_ascii_case("no_proxy") { format!("{v},{HOST}") } else { v.replace(&relay, &format!("@{HOST}:{port}")) };
            (k, v)
        })
        .collect()
}

#[derive(serde::Deserialize)]
struct Listed {
    name: String,
    status: String,
}

async fn list(bin: &PathBuf) -> Option<Vec<Listed>> {
    let out = Command::new(bin).args(["ls", "--format", "json"]).stdin(Stdio::null()).output().await.ok()?;
    out.status.success().then(|| serde_json::from_slice(&out.stdout).ok()).flatten()
}

#[async_trait]
impl SandboxProvider for MicrosandboxProvider {
    fn info(&self) -> ProviderInfo {
        ProviderInfo {
            kind: KIND.into(),
            label: "Microsandbox".into(),
            isolation: "microvm".into(),
            network_modes: vec!["isolated".into(), "internet".into(), "open".into()],
            resource_limits: true,
            remote: false,
        }
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    // Every microVM has its own network already; there is nothing per namespace to set up.
    async fn prepare_namespace(&self, _: &str) -> Result<()> {
        Ok(())
    }

    async fn teardown_namespace(&self, _: &str) -> Result<()> {
        Ok(())
    }

    async fn create(&self, ns: &str, id: &str, spec: &NewSandbox) -> Result<String> {
        let name = container_name(ns, id);
        let (label_ns, label_id) = (format!("kalypso.ns={ns}"), format!("kalypso.sandbox={id}"));
        let (cpus, mem) = ((spec.cpu.ceil() as i64).max(1).to_string(), format!("{}M", spec.mem_mb));
        let secrets = format!("{SECRETS_DIR}:1M:noexec");
        let mut args: Vec<String> = [
            "create",
            "-q",
            "-n",
            &name,
            "--label",
            &label_ns,
            "--label",
            &label_id,
            "-c",
            &cpus,
            "-m",
            &mem,
            "--tmpfs",
            "/tmp:256M",
            "--tmpfs",
            &secrets,
            "--mkdir",
            "/work",
            "-w",
            "/work",
            "--no-net",
        ]
        .map(String::from)
        .to_vec();
        // The agent's skills (#24), read-only.
        if let Some(dir) = crate::skills::mount_source(ns, id)? {
            args.extend(["-v".into(), format!("{dir}:{}:ro", crate::skills::SANDBOX_DIR)]);
        }
        let mut env: Vec<(String, String)> = Vec::new();
        // The model gateway, in every network mode.
        if let Some(port) = crate::gateway::sandbox_port() {
            args.extend(["--net-rule".into(), format!("allow@host:tcp:{port}")]);
            env.push(("KALYPSO_GATEWAY_URL".into(), format!("http://{HOST}:{port}")));
        }
        // Out only through the egress proxy, which checks every host (#33).
        if spec.network == "internet" {
            let Some(port) = crate::egress::tcp_port() else {
                return Err(KalypsoError::Runtime(
                    "the egress proxy isn't running, so internet sandboxes can't start; restart KALYPSO".into(),
                ));
            };
            args.extend(["--net-rule".into(), format!("allow@host:tcp:{port}")]);
            env.extend(egress_env(id, port));
        }
        // Straight out, with DNS, for tools the proxy can't carry (nmap, dig, raw sockets). Your
        // machine and network stay out of reach: only public addresses are allowed.
        if spec.network == "open" {
            args.extend(["--net-rule".into(), "allow@public".into(), "--net-rule".into(), "allow@dns".into()]);
        }
        // shortcut: the ports are fixed when the sandbox is made; if KALYPSO later falls back to
        // other ports (the usual ones taken), make the sandbox again.
        for (k, _) in &env {
            args.extend(["-e".into(), k.clone()]);
        }
        args.push(spec.image.clone());
        let out = self.command().args(&args).envs(env).output().await?;
        if !out.status.success() {
            let _ = self.msb(&["rm", "-f", "-q", &name]).await;
            return Err(KalypsoError::Runtime(String::from_utf8_lossy(&out.stderr).trim().trim_start_matches("error: ").to_string()));
        }
        // `msb create` boots it; sandboxes start out stopped.
        if let Err(e) = self.msb(&["stop", "-q", &name]).await {
            let _ = self.msb(&["rm", "-f", "-q", &name]).await;
            return Err(e);
        }
        Ok(name)
    }

    async fn start(&self, ns: &str, id: &str) -> Result<()> {
        let name = container_name(ns, id);
        self.msb(&["start", "-q", &name]).await?;
        // Hand the work and secrets folders to the agent's user; /tmp is everyone's, as usual.
        let script = format!("chown {AGENT_USER} /work {SECRETS_DIR} && chmod 0750 /work && chmod 0700 {SECRETS_DIR} && chmod 1777 /tmp");
        let (code, out) = self.run(&name, "0", &["sh", "-c", &script]).await?;
        if code != 0 {
            return Err(KalypsoError::Runtime(format!("could not prepare /work for the agent's user: {}", out.trim())));
        }
        Ok(())
    }

    async fn resume(&self, ns: &str, id: &str) -> Result<()> {
        self.msb(&["resume", "-q", &container_name(ns, id)]).await.map(drop)
    }

    async fn pause(&self, ns: &str, id: &str) -> Result<()> {
        self.msb(&["pause", "-q", &container_name(ns, id)]).await.map(drop)
    }

    async fn stop(&self, ns: &str, id: &str) -> Result<()> {
        self.msb(&["stop", "-q", &container_name(ns, id)]).await.map(drop)
    }

    async fn remove(&self, ns: &str, id: &str) -> Result<()> {
        // Not quiet: `-q` hides the "not found" that tells an already-gone sandbox apart.
        match self.msb(&["rm", "-f", &container_name(ns, id)]).await {
            Err(KalypsoError::Runtime(e)) if e.contains("not found") => Ok(()),
            other => other.map(drop),
        }
    }

    async fn status(&self, ns: &str, id: &str) -> Result<&'static str> {
        let out = self.msb(&["status", &container_name(ns, id), "--format", "json"]).await?;
        let v: serde_json::Value = serde_json::from_str(&out).map_err(|e| KalypsoError::Runtime(format!("unreadable msb status: {e}")))?;
        Ok(status_of(v["status"].as_str().unwrap_or("")))
    }

    async fn exec(&self, ns: &str, id: &str, cmd: &[&str], detach: bool) -> Result<(i64, String)> {
        let name = container_name(ns, id);
        if detach {
            self.msb(&exec_args(&name, AGENT_USER, None, &[], "-d", cmd)).await?;
            return Ok((0, String::new()));
        }
        self.run(&name, AGENT_USER, cmd).await
    }

    async fn exec_with_stdin(&self, ns: &str, id: &str, cmd: &[&str], input: &[u8]) -> Result<i64> {
        let name = container_name(ns, id);
        let mut child = self.command().args(exec_args(&name, AGENT_USER, None, &[], "--stream", cmd)).stdin(Stdio::piped()).spawn()?;
        let mut stdin = child.stdin.take().expect("piped");
        stdin.write_all(input).await?;
        drop(stdin);
        Ok(child.wait_with_output().await?.status.code().map(i64::from).unwrap_or(-1))
    }

    async fn open_stream(&self, ns: &str, id: &str, cmd: &[&str]) -> Result<ExecStream> {
        let name = container_name(ns, id);
        let mut child = self.command().args(exec_args(&name, AGENT_USER, None, &[], "--stream", cmd)).stdin(Stdio::piped()).spawn()?;
        let input = Box::pin(child.stdin.take().expect("piped"));
        let stdout = child.stdout.take();
        // The stream owns the process: dropping it ends the command.
        let output =
            stream::unfold((bytes(stdout), child), |(mut s, child)| async move { s.next().await.map(|c| (c, (s, child))) }).boxed();
        Ok(ExecStream { output, input })
    }

    async fn open_tty(&self, ns: &str, id: &str, cmd: &[&str], cwd: &str, rows: u16, cols: u16) -> Result<(ExecStream, String)> {
        let (master, slave) = open_pty(rows, cols)?;
        let env = ["TERM=xterm-256color", "COLORTERM=truecolor", "LANG=C.UTF-8"].map(String::from);
        let mut c = self.exec_command(&container_name(ns, id), AGENT_USER, cwd, &env, "-t", cmd);
        c.stdin(slave.try_clone()?).stdout(slave.try_clone()?).stderr(slave);
        // msb gets the terminal as its controlling one, so it sees resizes.
        unsafe {
            c.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = c.spawn()?;
        drop(c); // our copies of the terminal's other side, so reads end when msb exits
        let reader = tokio::fs::File::from_std(std::fs::File::from(master.try_clone()?));
        let writer = tokio::fs::File::from_std(std::fs::File::from(master.try_clone()?));
        let handle = crate::vault::new_id("tty");
        self.ttys.lock().unwrap().insert(handle.clone(), master);
        self.track(&handle, child);
        Ok((ExecStream { output: bytes(Some(reader)), input: Box::pin(writer) }, handle))
    }

    async fn resize_tty(&self, handle: &str, rows: u16, cols: u16) -> Result<()> {
        let ttys = self.ttys.lock().unwrap();
        let Some(fd) = ttys.get(handle) else { return Ok(()) };
        let size = libc::winsize { ws_row: rows.max(1), ws_col: cols.max(1), ws_xpixel: 0, ws_ypixel: 0 };
        if unsafe { libc::ioctl(fd.as_raw_fd(), libc::TIOCSWINSZ as _, &size) } < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(())
    }

    async fn open_process(&self, ns: &str, id: &str, cmd: &[&str], cwd: &str, env: &[String]) -> Result<(ExecStream, String)> {
        self.spawn_tracked(self.exec_command(&container_name(ns, id), AGENT_USER, cwd, env, "--stream", cmd), true)
    }

    async fn agent_group(&self, _: &str, _: &str) -> u32 {
        AGENT_UID
    }

    async fn run_as(&self, ns: &str, id: &str, cmd: &[&str], cwd: &str, env: &[String], user: &str) -> Result<(ExecStream, String)> {
        self.spawn_tracked(self.exec_command(&container_name(ns, id), user, cwd, env, "--no-stdin", cmd), false)
    }

    async fn exit_code(&self, handle: &str) -> Result<Option<i64>> {
        let code = self.exits.lock().unwrap().get(handle).copied().flatten();
        if code.is_some() {
            self.ttys.lock().unwrap().remove(handle);
        }
        Ok(code)
    }

    async fn stats(&self, ns: &str, id: &str) -> Result<Option<SandboxStats>> {
        let out = self.msb(&["metrics", &container_name(ns, id), "--format", "json"]).await?;
        let v: serde_json::Value = serde_json::from_str(&out).map_err(|e| KalypsoError::Runtime(format!("unreadable msb metrics: {e}")))?;
        Ok(v["cpu_percent"].as_f64().zip(v["memory_bytes"].as_u64()).map(|(cpu_pct, mem_bytes)| SandboxStats { cpu_pct, mem_bytes }))
    }

    async fn shell_command(&self, ns: &str, id: &str, script: &str, tty: bool) -> Option<Vec<String>> {
        let name = container_name(ns, id);
        let mut a = vec![self.bin.to_str()?, "exec", "-u", AGENT_USER, "-w", "/work"];
        if tty {
            a.push("-t");
        }
        a.extend([name.as_str(), "--", "sh", "-c", script]);
        Some(a.into_iter().map(String::from).collect())
    }

    async fn made_for_other_ports(&self, ns: &str, id: &str) -> bool {
        let Some(port) = crate::gateway::sandbox_port() else { return false };
        let Ok(out) = self.msb(&["inspect", &container_name(ns, id), "--format", "json"]).await else { return false };
        baked_port(&out).is_some_and(|p| p != port)
    }

    async fn address(&self, _: &str, _: &str) -> Result<Option<String>> {
        Ok(None)
    }

    /// `msb` has no event feed: poll the list and report what changed (everything, the first time).
    fn watch(&self) -> Result<BoxStream<'static, SandboxStatusEvent>> {
        let bin = self.bin.clone();
        Ok(stream::unfold((bin, HashMap::<String, &'static str>::new(), true), |(bin, mut seen, first)| async move {
            if !first {
                tokio::time::sleep(POLL).await;
            }
            let mut events = Vec::new();
            for sb in list(&bin).await.unwrap_or_default() {
                let Some((ns, id)) = parse_name(&sb.name) else { continue };
                let status = status_of(&sb.status);
                if seen.insert(sb.name, status) != Some(status) {
                    events.push(SandboxStatusEvent { ns, id, status: status.into() });
                }
            }
            Some((stream::iter(events), (bin, seen, false)))
        })
        .flatten()
        .boxed())
    }
}

fn open_pty(rows: u16, cols: u16) -> Result<(OwnedFd, OwnedFd)> {
    use std::os::fd::FromRawFd;
    let (mut master, mut slave) = (-1, -1);
    let mut size = libc::winsize { ws_row: rows.max(1), ws_col: cols.max(1), ws_xpixel: 0, ws_ypixel: 0 };
    if unsafe { libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::addr_of_mut!(size)) } < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    // Ours alone: no other process KALYPSO starts inherits them.
    for fd in [master, slave] {
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    Ok(unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) })
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_the_gateway_port_a_sandbox_was_made_with() {
        let j = r#"{"active_config":{"env":["A=1","KALYPSO_GATEWAY_URL=http://host.microsandbox.internal:47822","B=2"]}}"#;
        assert_eq!(super::baked_port(j), Some(47822));
        assert_eq!(super::baked_port(r#"{"env":[]}"#), None);
    }

    use super::*;
    use crate::sandbox::{self as sb, Runtime};
    use crate::store::Db;

    #[test]
    fn names_and_statuses_map_back() {
        let name = container_name("team-a", "sb-12ab");
        assert_eq!(parse_name(&name), Some(("team-a".into(), "sb-12ab".into())));
        assert_eq!(parse_name("someone-elses"), None);
        assert_eq!((status_of("Running"), status_of("paused"), status_of("crashed")), ("running", "paused", "stopped"));
    }

    #[test]
    fn egress_goes_to_the_proxy_port_on_this_machine() {
        crate::egress::init_secret(&Db::open_in_memory().unwrap()).unwrap();
        let env = egress_env("sb-1", 4242);
        let proxy = env.iter().find(|(k, _)| k == "HTTPS_PROXY").map(|(_, v)| v.as_str()).unwrap_or_default();
        assert!(proxy.ends_with(&format!("@{HOST}:4242")), "{proxy}");
        assert!(env.iter().any(|(k, v)| k.eq_ignore_ascii_case("no_proxy") && v.contains(HOST)));
    }

    /// Only Microsandbox, so every `sandbox::` call (and its default) goes to a microVM.
    async fn setup(nss: &[&str]) -> Option<(Runtime, Db)> {
        if std::env::var("KALYPSO_TEST_MICROSANDBOX").is_err() {
            return None;
        }
        let p = MicrosandboxProvider::detect().await.expect("no KVM or msb on this machine");
        let db = Db::open_in_memory().unwrap();
        for ns in nss {
            db.with(|c| Ok(c.execute("INSERT INTO namespaces (id, name) VALUES (?1, ?1)", [ns])?)).unwrap();
        }
        Some((Runtime::with(vec![Arc::new(p)]), db))
    }

    fn spec(name: &str) -> NewSandbox {
        NewSandbox {
            name: name.into(),
            image: "docker.io/library/alpine:3.20".into(),
            cpu: 1.0,
            mem_mb: 256,
            network: "isolated".into(),
            provider: Some(KIND.into()),
            profile: Default::default(),
        }
    }

    fn ns(prefix: &str) -> String {
        format!("{prefix}{}", &crate::vault::new_id("x")[2..8])
    }

    /// Runs against a real Microsandbox. Opt in with KALYPSO_TEST_MICROSANDBOX=1.
    #[tokio::test]
    async fn lifecycle_against_microsandbox() {
        let ns = ns("mt");
        let Some((rt, db)) = setup(&[&ns]).await else { return };
        let mut events = Box::pin(rt.watch().unwrap());

        let rec = sb::create(&db, &rt, &ns, spec("vm")).await.unwrap();
        assert_eq!((rec.runtime.as_str(), rec.status.as_str()), (KIND, "stopped"));
        assert_eq!(sb::start(&db, &rt, &ns, &rec.id).await.unwrap().status, "running");

        // Its own kernel, the agent's user, a writable /work and nothing else writable.
        let (code, out) = sb::exec(&rt, &ns, &rec.id, &["sh", "-c", "uname -r; id -u; touch /work/ok && echo wrote"], false).await.unwrap();
        assert_eq!(code, 0, "{out}");
        let lines: Vec<&str> = out.lines().collect();
        let host_kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
        assert_ne!(lines[0], host_kernel.trim(), "shares the host kernel");
        assert_eq!(lines[1], "10001", "runs as {out}");
        assert!(out.contains("wrote"), "{out}");
        let (code, _) = sb::exec(&rt, &ns, &rec.id, &["sh", "-c", "touch /etc/x || chown 0 /work"], false).await.unwrap();
        assert_ne!(code, 0, "the agent's user changed the system or took /work back");
        let (code, out) = sb::exec(&rt, &ns, &rec.id, &["sh", "-c", &format!("stat -c %a:%u {SECRETS_DIR}")], false).await.unwrap();
        assert_eq!((code, out.trim()), (0, "700:10001"));

        // Secrets land in the in-memory folder, private to the agent's user.
        let vault = crate::vault::Vault::ephemeral();
        vault.create_ns_key(&db, &ns).unwrap();
        vault.set(&db, &ns, "API_TOKEN", "tok-123\nline two", "namespace").unwrap();
        assert_eq!(sb::deliver_secrets(&db, &vault, &rt, &ns, &rec.id).await.unwrap(), 2);
        let token = format!("{SECRETS_DIR}/API_TOKEN");
        let (_, body) = sb::exec(&rt, &ns, &rec.id, &["cat", &token], false).await.unwrap();
        assert_eq!(body, "tok-123\nline two");
        let (_, mode) = sb::exec(&rt, &ns, &rec.id, &["stat", "-c", "%a", &token], false).await.unwrap();
        assert_eq!(mode.trim(), "600");

        // A terminal with the size asked for (#19).
        let p = rt.provider(KIND).unwrap();
        let (mut tty, handle) = p.open_tty(&ns, &rec.id, &["sh", "-c", "stty size"], "/work", 30, 100).await.unwrap();
        let mut seen = Vec::new();
        while let Some(Ok(chunk)) = tty.output.next().await {
            seen.extend(chunk);
        }
        assert!(String::from_utf8_lossy(&seen).contains("30 100"), "{}", String::from_utf8_lossy(&seen));
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert_eq!(p.exit_code(&handle).await.unwrap(), Some(0));

        // Status changes arrive as events (#9).
        let running = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let ev = events.next().await.expect("event stream ended");
                if ev.id == rec.id && ev.status == "running" {
                    return ev;
                }
            }
        })
        .await
        .expect("no running event within 10s");
        assert_eq!(running.ns, ns);

        assert_eq!(sb::pause(&db, &rt, &ns, &rec.id).await.unwrap().status, "paused");
        assert_eq!(sb::start(&db, &rt, &ns, &rec.id).await.unwrap().status, "running");
        assert_eq!(sb::stop(&db, &rt, &ns, &rec.id).await.unwrap().status, "stopped");
        sb::remove(&db, &rt, &ns, &rec.id).await.unwrap();
        assert!(sb::list(&db, &ns).unwrap().is_empty());
        assert!(p.remove(&ns, &rec.id).await.is_ok(), "removing twice is fine");
    }

    /// A microVM reaches no other sandbox, in its namespace or another, and nothing outside.
    /// Runs against a real Microsandbox. Opt in with KALYPSO_TEST_MICROSANDBOX=1.
    #[tokio::test]
    async fn microvms_cannot_reach_each_other() {
        let (a, b) = (ns("ma"), ns("mb"));
        let Some((rt, db)) = setup(&[&a, &b]).await else { return };
        let server = sb::create(&db, &rt, &a, spec("server")).await.unwrap();
        let neighbour = sb::create(&db, &rt, &a, spec("neighbour")).await.unwrap();
        let outsider = sb::create(&db, &rt, &b, spec("outsider")).await.unwrap();
        for (ns, s) in [(&a, &server), (&a, &neighbour), (&b, &outsider)] {
            sb::start(&db, &rt, ns, &s.id).await.unwrap();
        }

        sb::exec(&rt, &a, &server.id, &["sh", "-c", "while true; do echo hi | nc -l -p 8080; done"], true).await.unwrap();
        let (_, out) = sb::exec(&rt, &a, &server.id, &["sh", "-c", "ip -4 -o addr show eth0"], false).await.unwrap();
        let ip = out.split_whitespace().nth(3).and_then(|c| c.split('/').next()).expect("server has an address").to_string();
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        let (code, out) = sb::exec(&rt, &a, &server.id, &["sh", "-c", "nc -w 2 127.0.0.1 8080 </dev/null"], false).await.unwrap();
        assert!(code == 0 && out.contains("hi"), "the server isn't listening: {out}");

        let probe = format!("nc -w 2 {ip} 8080 </dev/null");
        for (ns, s) in [(&a, &neighbour), (&b, &outsider)] {
            let (code, out) = sb::exec(&rt, ns, &s.id, &["sh", "-c", &probe], false).await.unwrap();
            assert!(code != 0 && !out.contains("hi"), "{} reached {ip}:8080", s.name);
        }
        let (code, _) = sb::exec(&rt, &b, &outsider.id, &["sh", "-c", "nc -w 2 1.1.1.1 443 </dev/null"], false).await.unwrap();
        assert_ne!(code, 0, "an isolated microVM reached the internet");

        for (ns, s) in [(&a, &server), (&a, &neighbour), (&b, &outsider)] {
            sb::remove(&db, &rt, ns, &s.id).await.unwrap();
        }
    }
}
