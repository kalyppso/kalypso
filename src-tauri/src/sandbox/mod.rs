//! Sandboxes: KALYPSO's records and rules, independent of the engine.
//! Engine work goes through a [`SandboxProvider`]; see `provider.rs`.

pub mod archive;
pub mod host_bridge;
#[cfg(unix)]
pub mod microsandbox;
pub mod oci;
pub mod provider;
pub mod remote;

use std::sync::Arc;

use futures_util::stream::{self, BoxStream};
use futures_util::StreamExt;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[cfg(test)]
pub(crate) use oci::container_name;
pub use oci::network_name;
pub use provider::{ExecStream, ProviderInfo, SandboxProvider, SandboxStats};

use crate::error::{KalypsoError, Result};
use crate::store::Db;
use crate::vault::{new_id, Vault};

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct SandboxRecord {
    pub id: String,
    pub ns: String,
    pub name: String,
    /// Which provider runs it ("docker", "podman", …).
    pub runtime: String,
    pub image: String,
    pub cpu: f64,
    #[ts(type = "number")]
    pub mem_mb: i64,
    pub network: String,
    pub status: String,
    pub container_id: Option<String>,
    pub created_at: String,
    /// Debug or pentest mode: extra capabilities for its tools (see [`Profile`]).
    pub profile: Profile,
}

#[derive(Debug, Clone, Deserialize, TS)]
#[ts(export)]
pub struct NewSandbox {
    pub name: String,
    pub image: String,
    pub cpu: f64,
    #[ts(type = "number")]
    pub mem_mb: i64,
    pub network: String,
    /// Provider kind; the default provider when omitted.
    #[serde(default)]
    #[ts(optional)]
    pub provider: Option<String>,
    /// Debug or pentest mode (see [`Profile`]); Docker and Podman on this machine only.
    #[serde(default)]
    #[ts(as = "Option<Profile>", optional)]
    pub profile: Profile,
}

/// What a debug sandbox may grant its tools through their file capabilities: eBPF and perf
/// tracing, packet capture, and ptrace.
pub const DEBUG_CAPS: &[&str] = &["BPF", "PERFMON", "NET_RAW", "NET_ADMIN", "SYS_PTRACE"];
/// What a pentest sandbox may grant its tools (nmap, masscan, tcpdump): raw packets.
pub const PENTEST_CAPS: &[&str] = &["NET_RAW", "NET_ADMIN"];

/// Which extra capabilities a sandbox's tools may reach through their file capabilities. Anything
/// but `Standard` is made only after the user says yes, and only on this machine: in a container
/// (Docker, Podman) or a microVM, whose own kernel keeps the capabilities away from yours.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export)]
pub enum Profile {
    #[default]
    Standard,
    Debug,
    Pentest,
}

impl Profile {
    pub fn caps(self) -> &'static [&'static str] {
        match self {
            Profile::Standard => &[],
            Profile::Debug => DEBUG_CAPS,
            Profile::Pentest => PENTEST_CAPS,
        }
    }

    pub fn is_standard(&self) -> bool {
        *self == Profile::Standard
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Profile::Standard => "standard",
            Profile::Debug => "debug",
            Profile::Pentest => "pentest",
        }
    }

    /// The image a sandbox of this profile gets when none is named.
    pub fn image(self) -> &'static str {
        match self {
            Profile::Standard => crate::agent::runtime::RUNNER_IMAGE,
            Profile::Debug => crate::agent::runtime::DEBUG_IMAGE,
            Profile::Pentest => crate::agent::runtime::PENTEST_IMAGE,
        }
    }

    /// What the user is told before a sandbox of this profile is made; `None` for a standard one.
    pub fn why(self) -> Option<&'static str> {
        match self {
            Profile::Standard => None,
            Profile::Debug => Some(
                "its tools (bpftrace, perf, tcpdump, gdb, strace and the like) get eBPF, perf, packet capture and ptrace \
                 (BPF, PERFMON, NET_RAW, NET_ADMIN, SYS_PTRACE). eBPF and perf tracing see the whole host kernel, not only this sandbox; \
                 everything else stays locked down",
            ),
            Profile::Pentest => Some(
                "its scanners (nmap, masscan, tcpdump) get raw packets and packet capture (NET_RAW, NET_ADMIN), \
                 for authorized security testing of targets you own or may test. Only test what you are allowed to; \
                 everything else stays locked down",
            ),
        }
    }

    fn parse(s: &str) -> Profile {
        match s {
            "debug" => Profile::Debug,
            "pentest" => Profile::Pentest,
            _ => Profile::Standard,
        }
    }
}

/// A sandbox changed state in its backend, whoever caused it.
#[derive(Debug, Clone, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct SandboxStatusEvent {
    pub ns: String,
    pub id: String,
    pub status: String,
}

/// The sandbox providers available on this machine. The first is the default.
///
/// Every clone shares one list, so when an engine is started after KALYPSO, [`Runtime::reconnect`]
/// connects it for everyone (the IPC layer, the supervisor, the gateway) without a restart.
#[derive(Clone)]
pub struct Runtime {
    providers: Arc<std::sync::RwLock<Vec<Arc<dyn SandboxProvider>>>>,
    /// KALYPSO is starting the Podman machine right now (#194).
    starting: Arc<std::sync::atomic::AtomicBool>,
}

const NO_ENGINE: &str =
    "no Docker or Podman is running. Start one (Podman Desktop, Docker Desktop, or the Podman socket); KALYPSO connects to it on its own.";

impl Runtime {
    /// The providers on this machine, except those already in `have`. Docker/Podman first: the default.
    async fn detect_providers(have: &[ProviderInfo]) -> Vec<Arc<dyn SandboxProvider>> {
        let mut providers: Vec<Arc<dyn SandboxProvider>> = Vec::new();
        // A server's engine (#72) is no reason to skip the local one.
        if !have.iter().any(|i| i.isolation == "container" && !i.remote) {
            if let Some(p) = oci::OciProvider::detect().await {
                providers.push(Arc::new(p));
            }
        }
        #[cfg(unix)]
        if !have.iter().any(|i| i.kind == microsandbox::KIND) {
            if let Some(p) = microsandbox::MicrosandboxProvider::detect().await {
                providers.push(Arc::new(p));
            }
        }
        providers
    }

    pub async fn detect() -> Self {
        let providers = Self::detect_providers(&[]).await;
        if providers.is_empty() {
            tracing::warn!("no sandbox provider found yet; KALYPSO keeps looking");
        }
        Self::with(providers)
    }

    /// Look for engines that aren't connected: started after KALYPSO, or back after going away.
    /// True when one just connected.
    pub async fn reconnect(&self) -> bool {
        let have: Vec<ProviderInfo> = self.local().iter().map(|p| p.info()).collect();
        let found = Self::detect_providers(&have).await;
        let mut list = self.providers.write().unwrap();
        let mut joined = false;
        for p in found {
            let info = p.info();
            // Connected meanwhile by another caller.
            if list.iter().any(|q| q.handles(&info.kind)) {
                continue;
            }
            // Docker or Podman stays the default; other local engines come before servers' engines.
            let at = if info.isolation == "container" { 0 } else { list.iter().take_while(|q| !q.info().remote).count() };
            list.insert(at, p);
            joined = true;
        }
        joined
    }

    /// Add an engine on a server (#72), replacing one of the same kind.
    pub fn add_remote(&self, p: Arc<dyn SandboxProvider>) {
        let kind = p.info().kind;
        let mut list = self.providers.write().unwrap();
        list.retain(|q| q.info().kind != kind);
        list.push(p);
    }

    /// Whether the engine on a server (`server:<id>`) is connected.
    pub fn has_remote(&self, kind: &str) -> bool {
        self.all().iter().any(|p| p.info().remote && p.handles(kind))
    }

    /// Drop the engine on a server, when it was removed or its session ended.
    pub fn remove_remote(&self, kind: &str) {
        self.providers.write().unwrap().retain(|p| !(p.info().remote && p.handles(kind)));
    }

    /// The provider holding sandbox `id`, for callers without its record: one of `ns`'s servers
    /// if it has the container, else the default. Costs nothing when `ns` has no server connected.
    async fn holder(&self, ns: &str, id: &str) -> Result<Arc<dyn SandboxProvider>> {
        for p in self.all().into_iter().filter(|p| p.info().remote && p.serves(ns)) {
            if p.status(ns, id).await.is_ok() {
                return Ok(p);
            }
        }
        self.default_provider()
    }

    /// Engines on this machine, the default first.
    /// How many engines on this machine are connected.
    pub fn local_count(&self) -> usize {
        self.local().len()
    }

    fn local(&self) -> Vec<Arc<dyn SandboxProvider>> {
        self.all().into_iter().filter(|p| !p.info().remote).collect()
    }

    /// Forget the providers that no longer answer, so [`Runtime::reconnect`] looks again.
    /// True when that leaves no local one. One slow answer isn't an engine that's gone: ask twice.
    pub async fn disconnect_dead(&self) -> bool {
        let mut dead = Vec::new();
        for p in self.all() {
            if !p.alive().await && !p.alive().await {
                dead.push(p);
            }
        }
        if dead.is_empty() {
            return false;
        }
        let mut list = self.providers.write().unwrap();
        list.retain(|p| !dead.iter().any(|d| Arc::ptr_eq(p, d)));
        !list.iter().any(|p| !p.info().remote)
    }

    pub fn none() -> Self {
        Self::with(Vec::new())
    }

    pub fn with(providers: Vec<Arc<dyn SandboxProvider>>) -> Self {
        Self { providers: Arc::new(std::sync::RwLock::new(providers)), starting: Arc::default() }
    }

    fn all(&self) -> Vec<Arc<dyn SandboxProvider>> {
        self.providers.read().unwrap().clone()
    }

    /// Kind of the default provider ("docker", "podman", …), or "none".
    pub fn kind(&self) -> String {
        self.local().first().map(|p| p.info().kind).unwrap_or_else(|| "none".into())
    }

    pub fn starting(&self) -> bool {
        self.starting.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub(crate) fn set_starting(&self, on: bool) {
        self.starting.store(on, std::sync::atomic::Ordering::SeqCst);
    }

    /// [`Self::kind`] for the UI, which also shows "starting".
    pub fn state(&self) -> String {
        if !self.available() && self.starting() {
            return "starting".into();
        }
        self.kind()
    }

    /// Whether an engine on this machine is connected.
    pub fn available(&self) -> bool {
        !self.local().is_empty()
    }

    /// The providers `ns` may use: this machine's, then its own servers'.
    pub fn infos(&self, ns: &str) -> Vec<ProviderInfo> {
        self.all().iter().filter(|p| p.serves(ns)).map(|p| p.info()).collect()
    }

    fn default_provider(&self) -> Result<Arc<dyn SandboxProvider>> {
        self.local().first().cloned().ok_or_else(|| KalypsoError::Runtime(NO_ENGINE.into()))
    }

    /// The provider that owns sandboxes of this kind.
    pub fn provider(&self, kind: &str) -> Result<Arc<dyn SandboxProvider>> {
        if let Some(p) = self.all().into_iter().find(|p| p.handles(kind)) {
            return Ok(p);
        }
        if kind.starts_with(crate::servers::SERVER_KIND) {
            return Err(KalypsoError::Runtime("KALYPSO isn't connected to that server's container engine right now".into()));
        }
        if !self.available() {
            return Err(KalypsoError::Runtime(NO_ENGINE.into()));
        }
        Err(KalypsoError::Runtime(format!("the {kind} provider isn't available on this machine")))
    }

    /// The Docker client, when a Docker/Podman provider is present. Engine-specific test checks only.
    #[cfg(test)]
    pub(crate) fn docker(&self) -> Result<bollard::Docker> {
        self.all()
            .iter()
            .find_map(|p| p.as_any().downcast_ref::<oci::OciProvider>().map(|o| o.docker().clone()))
            .ok_or_else(|| KalypsoError::Runtime("no Docker or Podman found".into()))
    }

    /// Prepare the namespace on every provider (e.g. its internal network).
    pub async fn ensure_network(&self, ns: &str) -> Result<()> {
        if !self.available() {
            return Err(self.default_provider().err().unwrap());
        }
        for p in self.all() {
            match p.prepare_namespace(ns).await {
                // A server that doesn't answer is prepared when it's used.
                Err(e) if p.info().remote => {
                    tracing::warn!(ns, provider = %p.info().label, error = %e, "could not prepare namespace network")
                }
                r => r?,
            }
        }
        Ok(())
    }

    pub async fn remove_network(&self, ns: &str) -> Result<()> {
        for p in self.all() {
            p.teardown_namespace(ns).await?;
        }
        Ok(())
    }

    /// Status changes from every provider, merged. Ends when all of them disconnect.
    pub fn watch(&self) -> Result<BoxStream<'static, SandboxStatusEvent>> {
        if !self.available() {
            return Err(self.default_provider().err().unwrap());
        }
        // Servers' engines are watched on their own (`remote::watch`): they come and go.
        let streams = self.local().iter().map(|p| p.watch()).collect::<Result<Vec<_>>>()?;
        Ok(stream::select_all(streams).boxed())
    }
}

pub fn list(db: &Db, ns: &str) -> Result<Vec<SandboxRecord>> {
    db.with(|c| {
        let mut st = c.prepare(
            "SELECT id, ns, name, runtime, image, cpu, mem_mb, network, status, container_id, created_at, profile
             FROM sandboxes WHERE ns = ?1 ORDER BY created_at, name",
        )?;
        let rows = st.query_map([ns], row_to_record)?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    })
}

fn row_to_record(r: &rusqlite::Row) -> rusqlite::Result<SandboxRecord> {
    Ok(SandboxRecord {
        id: r.get(0)?,
        ns: r.get(1)?,
        name: r.get(2)?,
        runtime: r.get(3)?,
        image: r.get(4)?,
        cpu: r.get(5)?,
        mem_mb: r.get(6)?,
        network: r.get(7)?,
        status: r.get(8)?,
        container_id: r.get(9)?,
        created_at: r.get(10)?,
        profile: Profile::parse(&r.get::<_, String>(11)?),
    })
}

/// The sandbox record, checked to belong to `ns`.
pub fn get(db: &Db, ns: &str, id: &str) -> Result<SandboxRecord> {
    let rec = db
        .with(|c| {
            Ok(c.query_row(
                "SELECT id, ns, name, runtime, image, cpu, mem_mb, network, status, container_id, created_at, profile FROM sandboxes WHERE id = ?1",
                [id],
                row_to_record,
            )
            .optional()?)
        })?
        .ok_or_else(|| KalypsoError::NotFound(format!("sandbox {id}")))?;
    if rec.ns != ns {
        return Err(KalypsoError::WrongNamespace(format!("sandbox {id}"), ns.into()));
    }
    Ok(rec)
}

fn set_status(db: &Db, id: &str, status: &str, container_id: Option<&str>) -> Result<()> {
    db.with(|c| {
        c.execute("UPDATE sandboxes SET status = ?2, container_id = COALESCE(?3, container_id) WHERE id = ?1", (id, status, container_id))?;
        Ok(())
    })
}

pub fn validate(spec: &NewSandbox) -> Result<()> {
    let name_ok =
        !spec.name.is_empty() && spec.name.len() <= 40 && spec.name.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_');
    if !name_ok {
        return Err(KalypsoError::Invalid("sandbox names use letters, digits, - and _ (max 40)".into()));
    }
    if spec.image.trim().is_empty() {
        return Err(KalypsoError::Invalid("image is required".into()));
    }
    // An image reference, never a flag or a host path: `msb create ./dir` boots that host folder as the root (#48).
    if spec.image.starts_with(['-', '.', '/', '~']) {
        return Err(KalypsoError::Invalid("image must be an image reference such as alpine:3.20".into()));
    }
    if !(0.25..=64.0).contains(&spec.cpu) || !(128..=262_144).contains(&spec.mem_mb) {
        return Err(KalypsoError::Invalid("cpu must be 0.25 to 64 and memory 128 MB to 256 GB".into()));
    }
    if !["isolated", "namespace", "internet", "open"].contains(&spec.network.as_str()) {
        return Err(KalypsoError::Invalid(format!("unknown network mode {}", spec.network)));
    }
    Ok(())
}

/// Create a sandbox with the requested (or default) provider. It is created stopped.
pub async fn create(db: &Db, rt: &Runtime, ns: &str, mut spec: NewSandbox) -> Result<SandboxRecord> {
    validate(&spec)?;
    let provider = match &spec.provider {
        Some(kind) => rt.provider(kind)?,
        None => rt.default_provider()?,
    };
    let info = provider.info();
    // "namespace" is the default for agents' sandboxes. A provider without a shared network
    // (microsandbox) gives them "isolated": stricter, and the gateway is still reachable.
    if spec.network == "namespace" && !info.network_modes.contains(&spec.network) && info.network_modes.iter().any(|m| m == "isolated") {
        spec.network = "isolated".into();
    }
    if !info.network_modes.contains(&spec.network) {
        return Err(KalypsoError::Invalid(format!("{} sandboxes don't support the {} network mode", info.label, spec.network)));
    }
    if spec.profile != Profile::Standard && (!matches!(info.isolation.as_str(), "container" | "microvm") || info.remote) {
        return Err(KalypsoError::Invalid(format!(
            "{} sandboxes need Docker, Podman or microsandbox on this machine, not {}",
            spec.profile.as_str(),
            info.label
        )));
    }
    let id = new_id("sb");
    db.with(|c| {
        c.execute(
            "INSERT INTO sandboxes (id, ns, name, runtime, image, cpu, mem_mb, network, status, profile) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'creating', ?9)",
            (&id, ns, &spec.name, &info.kind, &spec.image, spec.cpu, spec.mem_mb, &spec.network, spec.profile.as_str()),
        )
        .map_err(|e| match e {
            rusqlite::Error::SqliteFailure(f, _) if f.code == rusqlite::ErrorCode::ConstraintViolation => KalypsoError::Conflict(format!("sandbox {}", spec.name)),
            e => e.into(),
        })?;
        Ok(())
    })?;

    match provider.create(ns, &id, &spec).await {
        Ok(handle) => {
            set_status(db, &id, "stopped", Some(&handle))?;
            db.audit(Some(ns), "user", "sandbox.create", &spec.name)?;
            get(db, ns, &id)
        }
        Err(e) => {
            db.with(|c| Ok(c.execute("DELETE FROM sandboxes WHERE id = ?1", [&id])?))?;
            Err(e)
        }
    }
}

/// Make a sandbox again from its record, keeping its id, so what KALYPSO sets only when it makes
/// one is current again: a microsandbox's gateway and egress ports (they move when another KALYPSO
/// app holds the usual ones). Everything inside it, /work included, is lost; it comes back stopped.
/// Change a sandbox's network. Its rules are set when it is made, so it is made again: /work is lost.
pub async fn set_network(db: &Db, rt: &Runtime, ns: &str, id: &str, network: &str) -> Result<SandboxRecord> {
    let rec = get(db, ns, id)?;
    if !provider_for(rt, &rec)?.info().network_modes.iter().any(|m| m == network) {
        return Err(KalypsoError::Invalid(format!("{} can't have a {network} network", rec.runtime)));
    }
    let set = |n: &str| db.with(|c| Ok(c.execute("UPDATE sandboxes SET network = ?2 WHERE id = ?1", (id, n))?));
    set(network)?;
    remake(db, rt, ns, id, || set(&rec.network).map(drop)).await
}

/// Make a sandbox again with its changed settings; if that fails (an image that can't be pulled),
/// put the old settings back and make it again with them, so the sandbox isn't left gone.
async fn remake(db: &Db, rt: &Runtime, ns: &str, id: &str, restore: impl Fn() -> Result<()>) -> Result<SandboxRecord> {
    match rebuild(db, rt, ns, id).await {
        Ok(rec) => Ok(rec),
        Err(e) => {
            restore()?;
            match rebuild(db, rt, ns, id).await {
                Ok(_) => Err(KalypsoError::Runtime(format!("{e}; it was made again as it was"))),
                Err(again) => Err(KalypsoError::Runtime(format!("{e}; making it again as it was failed too: {again}"))),
            }
        }
    }
}

/// Change a sandbox's toolset: its profile and that profile's image. It is made again: /work is lost.
pub async fn set_profile(db: &Db, rt: &Runtime, ns: &str, id: &str, profile: Profile) -> Result<SandboxRecord> {
    let rec = get(db, ns, id)?;
    let info = provider_for(rt, &rec)?.info();
    if profile != Profile::Standard && (!matches!(info.isolation.as_str(), "container" | "microvm") || info.remote) {
        return Err(KalypsoError::Invalid(format!("{} can't run {} sandboxes", info.label, profile.as_str())));
    }
    let set = |p: Profile, image: &str| {
        db.with(|c| Ok(c.execute("UPDATE sandboxes SET profile = ?2, image = ?3 WHERE id = ?1", (id, p.as_str(), image))?))
    };
    set(profile, profile.image())?;
    db.audit(Some(ns), "user", "sandbox.profile", &format!("{} {}", rec.name, profile.as_str()))?;
    remake(db, rt, ns, id, || set(rec.profile, &rec.image).map(drop)).await
}

pub async fn rebuild(db: &Db, rt: &Runtime, ns: &str, id: &str) -> Result<SandboxRecord> {
    let rec = get(db, ns, id)?;
    let p = provider_for(rt, &rec)?;
    let spec = NewSandbox {
        name: rec.name.clone(),
        image: rec.image.clone(),
        cpu: rec.cpu,
        mem_mb: rec.mem_mb,
        network: rec.network.clone(),
        provider: Some(rec.runtime.clone()),
        profile: rec.profile,
    };
    p.remove(ns, id).await?;
    let handle = p.create(ns, id, &spec).await?;
    set_status(db, id, "stopped", Some(&handle))?;
    db.audit(Some(ns), "user", "sandbox.rebuild", &rec.name)?;
    get(db, ns, id)
}

/// A login shell, bash where there is one.
pub const LOGIN_SHELL: &str = "command -v bash >/dev/null && exec bash -l || exec sh -l";

/// The command that runs `script` in the sandbox from this machine's terminal.
pub async fn shell_command(db: &Db, rt: &Runtime, ns: &str, id: &str, script: &str, tty: bool) -> Result<Vec<String>> {
    let rec = get(db, ns, id)?;
    provider_for(rt, &rec)?
        .shell_command(ns, id, script, tty)
        .await
        .ok_or_else(|| KalypsoError::Invalid(format!("{} runs on another machine: open its shell in the desktop app", rec.name)))
}

/// The provider that runs this sandbox.
fn provider_for(rt: &Runtime, rec: &SandboxRecord) -> Result<Arc<dyn SandboxProvider>> {
    rt.provider(&rec.runtime)
}

/// Make the sandbox again when it was made for gateway ports another KALYPSO run listened on, so
/// it can't reach this one. Only when /work holds nothing but KALYPSO's own files; otherwise ask.
pub async fn fit_ports(db: &Db, rt: &Runtime, ns: &str, id: &str) -> Result<()> {
    let rec = get(db, ns, id)?;
    let p = provider_for(rt, &rec)?;
    if p.made_for_other_ports(ns, id).await {
        let _ = p.start(ns, id).await;
        let (_, files) = p.exec(ns, id, &["sh", "-c", "ls -A /work"], false).await.unwrap_or((1, "?".into()));
        if files.split_whitespace().any(|f| f != ".kalypso") {
            return Err(KalypsoError::Invalid(format!(
                "{} was made for ports KALYPSO no longer listens on, and its /work has files. Copy out what you need, then make it again: R twice on Sandboxes in the terminal app",
                rec.name
            )));
        }
        tracing::info!(sandbox = %rec.name, "made for other gateway ports; making it again");
        rebuild(db, rt, ns, id).await?;
    }
    Ok(())
}

pub async fn start(db: &Db, rt: &Runtime, ns: &str, id: &str) -> Result<SandboxRecord> {
    fit_ports(db, rt, ns, id).await?;
    let rec = get(db, ns, id)?;
    let p = provider_for(rt, &rec)?;
    if rec.status == "paused" {
        p.resume(ns, id).await?;
    } else {
        p.start(ns, id).await?;
    }
    refresh(db, rt, ns, id).await
}

pub async fn pause(db: &Db, rt: &Runtime, ns: &str, id: &str) -> Result<SandboxRecord> {
    let rec = get(db, ns, id)?;
    provider_for(rt, &rec)?.pause(ns, id).await?;
    refresh(db, rt, ns, id).await
}

pub async fn stop(db: &Db, rt: &Runtime, ns: &str, id: &str) -> Result<SandboxRecord> {
    let rec = get(db, ns, id)?;
    provider_for(rt, &rec)?.stop(ns, id).await?;
    refresh(db, rt, ns, id).await
}

pub async fn remove(db: &Db, rt: &Runtime, ns: &str, id: &str) -> Result<()> {
    let rec = get(db, ns, id)?;
    // If the provider is gone (engine stopped or uninstalled), still let the record be deleted, and
    // remove the sandbox itself when its engine is back.
    match provider_for(rt, &rec) {
        Ok(p) => p.remove(ns, id).await?,
        Err(_) => {
            let mut owed = owed_removals(db)?;
            owed.push((rec.runtime.clone(), ns.into(), id.into()));
            db.set_setting(OWED, &serde_json::json!(owed))?;
        }
    }
    db.with(|c| Ok(c.execute("DELETE FROM sandboxes WHERE id = ?1", [id])?))?;
    if let Some(dir) = crate::skills::host_dir(ns, id) {
        let _ = std::fs::remove_dir_all(dir);
    }
    db.audit(Some(ns), "user", "sandbox.delete", &rec.name)
}

/// Read the real state from the provider and store it.
pub async fn refresh(db: &Db, rt: &Runtime, ns: &str, id: &str) -> Result<SandboxRecord> {
    let rec = get(db, ns, id)?;
    let status = provider_for(rt, &rec)?.status(ns, id).await?;
    set_status(db, id, status, None)?;
    get(db, ns, id)
}

/// What a running sandbox uses right now (#21), or `None` when its provider can't tell.
pub async fn stats(rt: &Runtime, rec: &SandboxRecord) -> Result<Option<SandboxStats>> {
    provider_for(rt, rec)?.stats(&rec.ns, &rec.id).await
}

/// Where files you attach in a chat land in a sandbox.
pub const ATTACHMENTS_DIR: &str = "/work/attachments";
/// The largest file you can attach.
pub const MAX_ATTACHMENT: usize = 25 * 1024 * 1024;

/// A file name that is safe on any file system and in a shell: letters, digits, `.`, `-`, `_`.
pub fn safe_file_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let mut out: String = base.chars().map(|c| if c.is_ascii_alphanumeric() || ".-_".contains(c) { c } else { '-' }).collect();
    out = out.trim_matches(|c| c == '.' || c == '-').to_string();
    if out.is_empty() {
        out = "file".into();
    }
    if out.len() > 80 {
        let ext = out.rsplit_once('.').map(|(_, e)| e.to_string()).filter(|e| e.len() <= 8);
        out.truncate(70);
        if let Some(e) = ext {
            out = format!("{out}.{e}");
        }
    }
    out
}

/// Put a file you attached into the sandbox, starting it if it is stopped, and return its path
/// there. Names get a time prefix so two attachments never overwrite each other.
pub async fn attach(db: &Db, rt: &Runtime, ns: &str, id: &str, name: &str, bytes: &[u8]) -> Result<String> {
    if bytes.is_empty() {
        return Err(KalypsoError::Invalid(format!("{name} is empty")));
    }
    if bytes.len() > MAX_ATTACHMENT {
        return Err(KalypsoError::Invalid(format!("{name} is larger than {} MB", MAX_ATTACHMENT / 1024 / 1024)));
    }
    let mut rec = get(db, ns, id)?;
    if rec.status != "running" {
        rec = start(db, rt, ns, id).await?;
    }
    let p = provider_for(rt, &rec)?;
    let file = format!("{}-{}", chrono::Utc::now().format("%Y%m%d-%H%M%S"), safe_file_name(name));
    let path = format!("{ATTACHMENTS_DIR}/{file}");
    // Readable by the agent's user; only KALYPSO writes here.
    let script = format!("mkdir -p {ATTACHMENTS_DIR} && chmod 755 {ATTACHMENTS_DIR} && cat > \"$1\" && chmod 644 \"$1\"");
    let code = p.exec_with_stdin(ns, id, &["sh", "-c", &script, "sh", &path], bytes).await?;
    if code != 0 {
        return Err(KalypsoError::Runtime(format!("could not write {name} into {}", rec.name)));
    }
    db.audit(Some(ns), "user", "sandbox.attach", &format!("{}: {file}", rec.name))?;
    Ok(path)
}

/// Run a command in a sandbox and collect its output. Code that has the record uses its provider directly.
pub async fn exec(rt: &Runtime, ns: &str, id: &str, cmd: &[&str], detach: bool) -> Result<(i64, String)> {
    rt.holder(ns, id).await?.exec(ns, id, cmd, detach).await
}

/// Copy files from one sandbox's `/work` into another's (see [`SandboxProvider::copy_work`]).
pub async fn copy_work(db: &Db, rt: &Runtime, ns: &str, from: &str, to: &str, paths: &[String]) -> Result<()> {
    let rec = get(db, ns, from)?;
    get(db, ns, to)?;
    provider_for(rt, &rec)?.copy_work(ns, from, to, paths).await
}

/// Every regular file in the sandbox's `/work` and its sha256, but KALYPSO's own `.kalypso` folder.
pub async fn work_files(rt: &Runtime, ns: &str, id: &str) -> Result<std::collections::BTreeMap<String, String>> {
    let script = "cd /work && find . -path ./.kalypso -prune -o -type f -print0 | xargs -0 -r sha256sum";
    let (code, out) = exec(rt, ns, id, &["sh", "-c", script], false).await?;
    if code != 0 {
        return Err(KalypsoError::Runtime(format!("could not list /work: {}", out.trim())));
    }
    Ok(parse_sums(&out))
}

/// `sha256sum` lines ("<hash>  ./<path>") as path → hash. Names it had to escape are skipped.
fn parse_sums(out: &str) -> std::collections::BTreeMap<String, String> {
    out.lines()
        .filter_map(|l| {
            let (hash, path) = l.split_once("  ./")?;
            // The names come from inside the sandbox; one that climbs out of /work (a newline in a
            // name can forge a line where sha256sum doesn't escape it) is never a /work file.
            let inside = !path.starts_with('/') && !path.split('/').any(|c| c == "..");
            (inside && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())).then(|| (path.to_string(), hash.to_string()))
        })
        .collect()
}

pub const SECRETS_DIR: &str = "/run/kalypso/secrets";

/// Write the namespace's secrets into the sandbox's in-memory secrets folder,
/// replacing whatever was there. Returns how many were delivered.
pub async fn deliver_secrets(db: &Db, vault: &Vault, rt: &Runtime, ns: &str, id: &str) -> Result<usize> {
    let rec = get(db, ns, id)?;
    let p = provider_for(rt, &rec)?;
    let mut secrets = vault.for_delivery(db, ns, id)?;
    // Model keys stay with the gateway; the sandbox gets a key that only works through it.
    secrets.push(("KALYPSO_GATEWAY_KEY".to_string(), crate::gateway::mint_for_sandbox(db, ns, id, &rec.name)?));
    let (code, out) = p.exec(ns, id, &["sh", "-c", &format!("rm -f {SECRETS_DIR}/*")], false).await?;
    if code != 0 {
        return Err(KalypsoError::Runtime(format!("could not clear secrets in {}: {out}", rec.name)));
    }
    for (key, value) in &secrets {
        // Keys are validated as [A-Z0-9_], so they are safe as file names.
        let script = format!("umask 077 && cat > {SECRETS_DIR}/$1");
        let code = p.exec_with_stdin(ns, id, &["sh", "-c", &script, "sh", key], value.as_bytes()).await?;
        if code != 0 {
            return Err(KalypsoError::Runtime(format!("could not write secret {key} into {}", rec.name)));
        }
    }
    let keys = secrets.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(",");
    db.audit(Some(ns), "kalypso", "secret.deliver", &format!("{}: {keys}", rec.name))?;
    Ok(secrets.len())
}

/// Bring every running sandbox in the namespace up to date after a secret changes.
pub async fn redeliver_running(db: &Db, vault: &Vault, rt: &Runtime, ns: &str) {
    let Ok(all) = list(db, ns) else { return };
    for sb in all.into_iter().filter(|s| s.status == "running") {
        if let Err(e) = deliver_secrets(db, vault, rt, ns, &sb.id).await {
            tracing::warn!(sandbox = %sb.name, error = %e, "could not refresh secrets");
        }
    }
}

/// The sandbox's address on its namespace network, if it is attached to one.
pub async fn namespace_ip(rt: &Runtime, ns: &str, id: &str) -> Result<Option<String>> {
    rt.holder(ns, id).await?.address(ns, id).await
}

/// Sandboxes deleted here while their engine was away: (provider kind, namespace, id).
const OWED: &str = "sandbox.owed_removals";

fn owed_removals(db: &Db) -> Result<Vec<(String, String, String)>> {
    Ok(db.setting(OWED)?.and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default())
}

/// Remove what was deleted while its engine was away. What still fails is kept for next time.
async fn pay_removals(db: &Db, rt: &Runtime) -> Result<()> {
    let owed = owed_removals(db)?;
    if owed.is_empty() {
        return Ok(());
    }
    let mut left = Vec::new();
    for (kind, ns, id) in owed {
        let done = match rt.provider(&kind) {
            Ok(p) => p.remove(&ns, &id).await,
            Err(e) => Err(e),
        };
        if let Err(e) = done {
            tracing::warn!(sandbox = %id, error = %e, "could not remove a deleted sandbox yet");
            left.push((kind, ns, id));
        }
    }
    db.set_setting(OWED, &serde_json::json!(left))
}

/// Bring every sandbox's stored status in line with the engines, and return what changed (#197).
/// With no engine to run it nothing is running, whatever was stored; a connected engine is asked.
/// A sandbox whose engine answers with an error keeps its status: that isn't an answer.
pub async fn reconcile(db: &Db, rt: &Runtime) -> Result<Vec<SandboxStatusEvent>> {
    if rt.available() {
        pay_removals(db, rt).await?;
    }
    let mut changed = Vec::new();
    for ns in crate::ns::list(db)? {
        for sb in list(db, &ns.id)? {
            let status = match provider_for(rt, &sb) {
                // An unreachable server isn't a stopped sandbox: ask it again once it's back.
                Err(_) if sb.runtime.starts_with(crate::servers::SERVER_KIND) => continue,
                Err(_) if ["running", "paused"].contains(&sb.status.as_str()) => "stopped",
                Err(_) => continue,
                Ok(p) => match p.status(&ns.id, &sb.id).await {
                    Ok(s) => s,
                    Err(e) => {
                        tracing::warn!(sandbox = %sb.name, error = %e, "could not read the sandbox's status");
                        continue;
                    }
                },
            };
            let ev = SandboxStatusEvent { ns: ns.id.clone(), id: sb.id, status: status.into() };
            if apply_event(db, &ev)? {
                changed.push(ev);
            }
        }
    }
    Ok(changed)
}

/// Record a status reported by a provider. Unknown ids (already deleted here) are ignored.
pub fn apply_event(db: &Db, ev: &SandboxStatusEvent) -> Result<bool> {
    let n = db.with(|c| {
        Ok(c.execute("UPDATE sandboxes SET status = ?3 WHERE id = ?1 AND ns = ?2 AND status != ?3", (&ev.id, &ev.ns, &ev.status))?)
    })?;
    Ok(n > 0)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use bollard::container::{InspectContainerOptions, StartContainerOptions};

    #[test]
    fn sums_parse_into_paths() {
        let h = "a".repeat(64);
        let out = format!("{h}  ./src/main.rs\n\\{h}  ./odd\\nname\n{h}  ./two  spaces\n{h}  ./../etc/passwd\n{h}  ./a/../../b\nsha256sum: x: Permission denied\n");
        let m = parse_sums(&out);
        assert_eq!(m.keys().map(String::as_str).collect::<Vec<_>>(), ["src/main.rs", "two  spaces"]);
    }

    fn spec(name: &str) -> NewSandbox {
        NewSandbox {
            name: name.into(),
            image: "docker.io/library/alpine:3.20".into(),
            cpu: 1.0,
            mem_mb: 256,
            network: "namespace".into(),
            provider: None,
            profile: Profile::Standard,
        }
    }

    /// A provider that keeps sandboxes in memory: proves a new backend plugs in
    /// through the trait alone, with no changes to records, IPC or namespaces.
    ///
    /// `exec` answers with the next of `exits` (exit code, output), or `(0, "")` when none
    /// are left, and records each command in `execs`.
    #[derive(Default)]
    pub(crate) struct FakeProvider {
        boxes: std::sync::Mutex<std::collections::HashMap<String, &'static str>>,
        pub(crate) exits: std::sync::Mutex<std::collections::VecDeque<(i64, String)>>,
        pub(crate) execs: std::sync::Mutex<Vec<Vec<String>>>,
        /// The engine went away.
        gone: std::sync::atomic::AtomicBool,
    }

    #[async_trait::async_trait]
    impl SandboxProvider for FakeProvider {
        fn info(&self) -> ProviderInfo {
            ProviderInfo {
                kind: "fake".into(),
                label: "Fake".into(),
                isolation: "microvm".into(),
                network_modes: vec!["isolated".into()],
                resource_limits: false,
                remote: false,
            }
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
        async fn prepare_namespace(&self, _: &str) -> Result<()> {
            Ok(())
        }
        async fn teardown_namespace(&self, _: &str) -> Result<()> {
            Ok(())
        }
        async fn create(&self, _: &str, id: &str, spec: &NewSandbox) -> Result<String> {
            if spec.image.contains("unpullable") {
                return Err(KalypsoError::Runtime("can't pull".into()));
            }
            self.boxes.lock().unwrap().insert(id.into(), "stopped");
            Ok(format!("fake-{id}"))
        }
        async fn start(&self, _: &str, id: &str) -> Result<()> {
            self.boxes.lock().unwrap().insert(id.into(), "running");
            Ok(())
        }
        async fn resume(&self, ns: &str, id: &str) -> Result<()> {
            self.start(ns, id).await
        }
        async fn pause(&self, _: &str, id: &str) -> Result<()> {
            self.boxes.lock().unwrap().insert(id.into(), "paused");
            Ok(())
        }
        async fn stop(&self, _: &str, id: &str) -> Result<()> {
            self.boxes.lock().unwrap().insert(id.into(), "stopped");
            Ok(())
        }
        async fn remove(&self, _: &str, id: &str) -> Result<()> {
            self.boxes.lock().unwrap().remove(id);
            Ok(())
        }
        async fn status(&self, _: &str, id: &str) -> Result<&'static str> {
            self.boxes.lock().unwrap().get(id).copied().ok_or_else(|| KalypsoError::NotFound(id.into()))
        }
        async fn exec(&self, _: &str, _: &str, cmd: &[&str], _: bool) -> Result<(i64, String)> {
            self.execs.lock().unwrap().push(cmd.iter().map(|s| s.to_string()).collect());
            Ok(self.exits.lock().unwrap().pop_front().unwrap_or((0, String::new())))
        }
        async fn exec_with_stdin(&self, _: &str, _: &str, _: &[&str], _: &[u8]) -> Result<i64> {
            Ok(0)
        }
        async fn open_stream(&self, _: &str, _: &str, _: &[&str]) -> Result<ExecStream> {
            Err(KalypsoError::Runtime("no streams in the fake".into()))
        }
        async fn address(&self, _: &str, _: &str) -> Result<Option<String>> {
            Ok(None)
        }
        async fn alive(&self) -> bool {
            !self.gone.load(std::sync::atomic::Ordering::SeqCst)
        }
        fn watch(&self) -> Result<BoxStream<'static, SandboxStatusEvent>> {
            Ok(stream::empty().boxed())
        }
    }

    #[test]
    fn an_engine_connected_later_reaches_every_copy() {
        let rt = Runtime::none();
        let supervisor_copy = rt.clone();
        assert!(!supervisor_copy.available());
        assert_eq!(supervisor_copy.kind(), "none");
        assert!(supervisor_copy.provider("docker").err().unwrap().to_string().contains("connects to it on its own"));
        // What reconnect() does once an engine answers: fill the shared list.
        rt.providers.write().unwrap().push(Arc::new(FakeProvider::default()));
        assert!(supervisor_copy.available(), "clones share the list");
        assert_eq!(supervisor_copy.kind(), "fake");
    }

    #[tokio::test]
    async fn a_lost_engine_stops_its_sandboxes_until_it_is_back() {
        let fake = Arc::new(FakeProvider::default());
        let rt = Runtime::with(vec![fake.clone()]);
        let db = Db::open_in_memory().unwrap();
        db.with(|c| Ok(c.execute("INSERT INTO namespaces (id, name) VALUES ('lab','lab')", [])?)).unwrap();
        let isolated = |n: &str| NewSandbox { network: "isolated".into(), ..spec(n) };
        let up = create(&db, &rt, "lab", isolated("up")).await.unwrap().id;
        let down = create(&db, &rt, "lab", isolated("down")).await.unwrap().id;
        start(&db, &rt, "lab", &up).await.unwrap();
        let status = |id: &str| get(&db, "lab", id).unwrap().status;

        assert!(!rt.disconnect_dead().await, "it answers");
        assert!(reconcile(&db, &rt).await.unwrap().is_empty(), "nothing to correct");

        fake.gone.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(rt.disconnect_dead().await);
        assert!(!rt.available());
        let changed = reconcile(&db, &rt).await.unwrap();
        assert_eq!(changed.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), [up.as_str()]);
        assert_eq!((status(&up).as_str(), status(&down).as_str()), ("stopped", "stopped"));

        // Deleted while the engine is away: the record goes now, the sandbox when it can.
        remove(&db, &rt, "lab", &down).await.unwrap();
        assert!(fake.boxes.lock().unwrap().contains_key(&down));

        // Back, with the sandbox still running: its real state returns.
        rt.providers.write().unwrap().push(fake.clone());
        reconcile(&db, &rt).await.unwrap();
        assert_eq!(status(&up), "running");
        assert!(!fake.boxes.lock().unwrap().contains_key(&down) && owed_removals(&db).unwrap().is_empty());
    }

    #[tokio::test]
    async fn rebuild_makes_it_again_under_the_same_id() {
        let fake = Arc::new(FakeProvider::default());
        let rt = Runtime::with(vec![fake.clone()]);
        let db = Db::open_in_memory().unwrap();
        db.with(|c| Ok(c.execute("INSERT INTO namespaces (id, name) VALUES ('lab','lab')", [])?)).unwrap();
        let b = create(&db, &rt, "lab", NewSandbox { network: "isolated".into(), ..spec("vm") }).await.unwrap();
        start(&db, &rt, "lab", &b.id).await.unwrap();
        let again = rebuild(&db, &rt, "lab", &b.id).await.unwrap();
        assert_eq!((again.id.as_str(), again.name.as_str(), again.network.as_str()), (b.id.as_str(), "vm", "isolated"));
        assert_eq!(again.status, "stopped");
        assert_eq!(list(&db, "lab").unwrap().len(), 1);
        // A network the provider can't give is refused, and the sandbox keeps its own.
        assert_eq!(set_network(&db, &rt, "lab", &b.id, "internet").await.unwrap_err().code(), "invalid");
        assert_eq!(get(&db, "lab", &b.id).unwrap().network, "isolated");

        // The store takes an open network (the CHECK was widened in 0050).
        db.with(|c| Ok(c.execute("UPDATE sandboxes SET network = 'open' WHERE id = ?1", [&b.id])?)).unwrap();
        assert_eq!(get(&db, "lab", &b.id).unwrap().network, "open");

        // A failed remake leaves the sandbox made again as it was, not gone.
        db.with(|c| Ok(c.execute("UPDATE sandboxes SET image = 'x/unpullable' WHERE id = ?1", [&b.id])?)).unwrap();
        fake.boxes.lock().unwrap().clear();
        let err = remake(&db, &rt, "lab", &b.id, || {
            db.with(|c| Ok(c.execute("UPDATE sandboxes SET image = 'x/ok' WHERE id = ?1", [&b.id])?)).map(drop)
        })
        .await
        .unwrap_err();
        assert!(err.to_string().contains("made again as it was"), "{err}");
        assert!(fake.boxes.lock().unwrap().contains_key(&b.id));
    }

    #[tokio::test]
    async fn a_second_provider_plugs_in_through_the_trait() {
        let fake = Arc::new(FakeProvider::default());
        let rt = Runtime::with(vec![fake.clone()]);
        assert_eq!(rt.kind(), "fake");
        assert_eq!(rt.infos("t")[0].isolation, "microvm");
        let db = Db::open_in_memory().unwrap();
        db.with(|c| Ok(c.execute("INSERT INTO namespaces (id, name) VALUES ('lab','lab')", [])?)).unwrap();

        // The provider's capabilities are enforced: no internet here.
        let err = create(&db, &rt, "lab", NewSandbox { network: "internet".into(), ..spec("vm") }).await.unwrap_err();
        assert_eq!(err.code(), "invalid");
        // The default, a namespace network, becomes isolated where there's none.
        let agent_box = create(&db, &rt, "lab", spec("agent")).await.unwrap();
        assert_eq!(agent_box.network, "isolated");
        remove(&db, &rt, "lab", &agent_box.id).await.unwrap();

        let isolated = NewSandbox { network: "isolated".into(), ..spec("vm") };
        let sb = create(&db, &rt, "lab", isolated).await.unwrap();
        assert_eq!((sb.runtime.as_str(), sb.container_id.as_deref()), ("fake", Some(format!("fake-{}", sb.id).as_str())));
        assert_eq!(start(&db, &rt, "lab", &sb.id).await.unwrap().status, "running");
        assert_eq!(pause(&db, &rt, "lab", &sb.id).await.unwrap().status, "paused");
        assert_eq!(start(&db, &rt, "lab", &sb.id).await.unwrap().status, "running");
        assert_eq!(stop(&db, &rt, "lab", &sb.id).await.unwrap().status, "stopped");
        remove(&db, &rt, "lab", &sb.id).await.unwrap();
        assert!(list(&db, "lab").unwrap().is_empty());
        assert!(fake.boxes.lock().unwrap().is_empty());

        // Debug and pentest modes run in a container or microVM on this machine: the fake is a
        // local microVM, so it may; their tools come with them.
        for profile in [Profile::Debug, Profile::Pentest] {
            let elevated = NewSandbox { network: "isolated".into(), profile, ..spec("dbg") };
            let b = create(&db, &rt, "lab", elevated).await.unwrap();
            assert_eq!(b.profile, profile);
            remove(&db, &rt, "lab", &b.id).await.unwrap();
        }

        // Asking for a provider that isn't installed is a clear error.
        let other = NewSandbox { provider: Some("e2b".into()), ..spec("x") };
        assert_eq!(create(&db, &rt, "lab", other).await.unwrap_err().code(), "runtime");
    }

    #[test]
    fn attachment_names_are_safe() {
        assert_eq!(safe_file_name("Screenshot 2026-11-14 at 21.03.png"), "Screenshot-2026-11-14-at-21.03.png");
        assert_eq!(safe_file_name("../../etc/passwd"), "passwd");
        assert_eq!(safe_file_name("C:\\Users\\me\\report (final).pdf"), "report--final-.pdf");
        assert_eq!(safe_file_name("$(rm -rf).txt"), "rm--rf-.txt");
        assert_eq!(safe_file_name("..."), "file");
        let long = format!("{}.pdf", "a".repeat(200));
        let short = safe_file_name(&long);
        assert!(short.len() <= 80 && short.ends_with(".pdf"), "{short}");
    }

    #[test]
    fn validation_rejects_bad_specs() {
        assert!(validate(&spec("ok-name")).is_ok());
        assert_eq!(validate(&spec("bad name!")).unwrap_err().code(), "invalid");
        assert_eq!(validate(&NewSandbox { cpu: 0.0, ..spec("x") }).unwrap_err().code(), "invalid");
        assert_eq!(validate(&NewSandbox { network: "host".into(), ..spec("x") }).unwrap_err().code(), "invalid");
        for image in ["/", "./rootfs", "--net-rule=allow@public", "~/x"] {
            assert_eq!(validate(&NewSandbox { image: image.into(), ..spec("x") }).unwrap_err().code(), "invalid", "{image}");
        }
    }

    #[tokio::test]
    async fn create_without_runtime_fails_cleanly() {
        let db = Db::open_in_memory().unwrap();
        db.with(|c| Ok(c.execute("INSERT INTO namespaces (id, name) VALUES ('work','work')", [])?)).unwrap();
        let err = create(&db, &Runtime::none(), "work", spec("a")).await.unwrap_err();
        assert_eq!(err.code(), "runtime");
        assert!(list(&db, "work").unwrap().is_empty());
    }

    /// Namespace secrets arrive as private files; agent-scoped ones don't; values never
    /// show up in the container's configuration.
    #[tokio::test]
    async fn attached_files_land_in_the_sandbox_readable() {
        if std::env::var("KALYPSO_TEST_RUNTIME").is_err() {
            return;
        }
        let rt = Runtime::detect().await;
        let db = Db::open_in_memory().unwrap();
        let ns = format!("at{}", &new_id("x")[2..8]);
        db.with(|c| Ok(c.execute("INSERT INTO namespaces (id, name) VALUES (?1, ?1)", [&ns])?)).unwrap();
        // Stopped: attaching starts it.
        let sb = create(&db, &rt, &ns, spec("attach")).await.unwrap();
        let bytes = b"\x89PNG\r\n binary \0 and text";
        let path = attach(&db, &rt, &ns, &sb.id, "My screenshot (1).png", bytes).await.unwrap();
        assert!(path.starts_with("/work/attachments/") && path.ends_with("-My-screenshot--1-.png"), "{path}");
        let (code, out) = exec(&rt, &ns, &sb.id, &["sh", "-c", &format!("stat -c %a {path} && wc -c < {path}")], false).await.unwrap();
        assert_eq!(code, 0, "{out}");
        assert!(out.contains("644"), "readable by the agent: {out}");
        assert!(out.contains(&bytes.len().to_string()), "every byte arrives: {out}");
        assert!(attach(&db, &rt, &ns, &sb.id, "empty.txt", b"").await.is_err());
        remove(&db, &rt, &ns, &sb.id).await.unwrap();
    }

    #[tokio::test]
    async fn secrets_are_delivered_as_files() {
        if std::env::var("KALYPSO_TEST_RUNTIME").is_err() {
            return;
        }
        let rt = Runtime::detect().await;
        let db = Db::open_in_memory().unwrap();
        let vault = Vault::ephemeral();
        let ns = format!("sd{}", &new_id("x")[2..8]);
        db.with(|c| Ok(c.execute("INSERT INTO namespaces (id, name) VALUES (?1, ?1)", [&ns])?)).unwrap();
        vault.create_ns_key(&db, &ns).unwrap();
        let token = vault.set(&db, &ns, "API_TOKEN", "tok-123 with spaces\nand a newline", "namespace").unwrap();
        vault.set(&db, &ns, "AGENT_ONLY", "not-for-everyone", "agent").unwrap();
        vault.set(&db, &ns, "ANTHROPIC_API_KEY", "sk-ant-model-key", "gateway").unwrap();

        let sb = create(&db, &rt, &ns, spec("vaulted")).await.unwrap();
        start(&db, &rt, &ns, &sb.id).await.unwrap();
        // API_TOKEN plus the sandbox's own gateway key.
        assert_eq!(deliver_secrets(&db, &vault, &rt, &ns, &sb.id).await.unwrap(), 2);
        let (_, gk) = exec(&rt, &ns, &sb.id, &["cat", &format!("{SECRETS_DIR}/KALYPSO_GATEWAY_KEY")], false).await.unwrap();
        assert!(gk.starts_with("kx_"));
        let (_, listing) = exec(&rt, &ns, &sb.id, &["sh", "-c", &format!("cat {SECRETS_DIR}/*")], false).await.unwrap();
        assert!(!listing.contains("sk-ant-model-key"), "model keys must stay with the gateway");

        let (_, body) = exec(&rt, &ns, &sb.id, &["cat", &format!("{SECRETS_DIR}/API_TOKEN")], false).await.unwrap();
        assert_eq!(body, "tok-123 with spaces\nand a newline");
        let (_, mode) = exec(&rt, &ns, &sb.id, &["stat", "-c", "%a", &format!("{SECRETS_DIR}/API_TOKEN")], false).await.unwrap();
        assert_eq!(mode.trim(), "600");
        let (missing, _) = exec(&rt, &ns, &sb.id, &["test", "-e", &format!("{SECRETS_DIR}/AGENT_ONLY")], false).await.unwrap();
        assert_ne!(missing, 0, "agent-scoped secrets must not reach every sandbox");

        let inspect = rt.docker().unwrap().inspect_container(&container_name(&ns, &sb.id), None::<InspectContainerOptions>).await.unwrap();
        assert!(!serde_json::to_string(&inspect).unwrap().contains("tok-123"), "secret leaked into container config");

        // Deleting the secret and redelivering removes the file.
        vault.delete(&db, &ns, &token.id).unwrap();
        redeliver_running(&db, &vault, &rt, &ns).await;
        let (gone, _) = exec(&rt, &ns, &sb.id, &["test", "-e", &format!("{SECRETS_DIR}/API_TOKEN")], false).await.unwrap();
        assert_ne!(gone, 0);
        remove(&db, &rt, &ns, &sb.id).await.unwrap();
        rt.remove_network(&ns).await.unwrap();
    }

    /// A sandbox with no network at all reaches a model only through the gateway socket,
    /// and the provider key never enters it.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn sandbox_reaches_the_model_gateway_through_its_socket() {
        use crate::gateway::{pricing::Pricing, summary, Gateway};
        use std::sync::Arc;
        if std::env::var("KALYPSO_TEST_RUNTIME").is_err() {
            return;
        }
        let rt = Runtime::detect().await;
        let db = Arc::new(Db::open_in_memory().unwrap());
        let vault = Arc::new(Vault::ephemeral());
        let ns = format!("gw{}", &new_id("x")[2..8]);
        db.with(|c| Ok(c.execute("INSERT INTO namespaces (id, name) VALUES (?1, ?1)", [&ns])?)).unwrap();
        vault.create_ns_key(&db, &ns).unwrap();

        // A stand-in for the provider that echoes the key it was given.
        let up = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up_url = format!("http://{}", up.local_addr().unwrap());
        let app = axum::Router::new().fallback(|h: axum::http::HeaderMap| async move {
            let key = h.get("x-api-key").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
            axum::Json(serde_json::json!({"model": "claude-opus-5-5", "saw_key": key, "usage": {"input_tokens": 10, "output_tokens": 5}}))
        });
        tokio::spawn(async move { axum::serve(up, app).await.unwrap() });
        vault.set(&db, &ns, "ANTHROPIC_API_KEY", "sk-ant-model-key", "gateway").unwrap();
        vault.set(&db, &ns, "ANTHROPIC_BASE_URL", &up_url, "gateway").unwrap();

        let gw = Gateway::new(db.clone(), vault.clone(), Pricing::builtin());
        // Never removed while tests run: other sandboxes created meanwhile mount it too.
        gw.listen_unix(std::env::temp_dir().join(format!("kalypso-gw-test-{}", std::process::id()))).await.unwrap();

        let mut s = spec("modelcaller");
        s.image = "docker.io/curlimages/curl:8.10.1".into();
        s.network = "isolated".into();
        let sb = create(&db, &rt, &ns, s).await.unwrap();
        start(&db, &rt, &ns, &sb.id).await.unwrap();
        deliver_secrets(&db, &vault, &rt, &ns, &sb.id).await.unwrap();

        let script = format!(
            "curl -sS --unix-socket {}/gateway.sock -H \"x-api-key: $(cat {SECRETS_DIR}/KALYPSO_GATEWAY_KEY)\" \
             -H 'content-type: application/json' -d '{{\"model\":\"claude-opus-5-5\"}}' {}/anthropic/v1/messages",
            crate::gateway::SANDBOX_SOCKET_DIR,
            crate::gateway::SANDBOX_URL,
        );
        let (code, body) = exec(&rt, &ns, &sb.id, &["sh", "-c", &script], false).await.unwrap();
        assert_eq!(code, 0, "{body}");
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["saw_key"], "sk-ant-model-key");
        let (_, everywhere) =
            exec(&rt, &ns, &sb.id, &["sh", "-c", "grep -rl sk-ant-model-key /run /tmp /work 2>/dev/null; true"], false).await.unwrap();
        assert_eq!(everywhere.trim(), "", "provider key found inside the sandbox");

        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(summary(&db, Some(&ns), 1).unwrap().totals.requests, 1);
        remove(&db, &rt, &ns, &sb.id).await.unwrap();
    }

    /// A port inside a sandbox on an internal network is reachable on 127.0.0.1 through a forward.
    #[tokio::test]
    async fn port_forward_reaches_a_server_inside() {
        if std::env::var("KALYPSO_TEST_RUNTIME").is_err() {
            return;
        }
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let rt = Runtime::detect().await;
        let db = Db::open_in_memory().unwrap();
        let ns = format!("pf{}", &new_id("x")[2..8]);
        db.with(|c| Ok(c.execute("INSERT INTO namespaces (id, name) VALUES (?1, ?1)", [&ns])?)).unwrap();
        let sb = create(&db, &rt, &ns, spec("web")).await.unwrap();
        start(&db, &rt, &ns, &sb.id).await.unwrap();
        let server = "while true; do printf 'HTTP/1.0 200 OK\\r\\n\\r\\nhello from the sandbox' | nc -l -p 8080; done";
        exec(&rt, &ns, &sb.id, &["sh", "-c", server], true).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;

        let fwd = crate::forward::Forwards::default();
        let f = fwd.open(rt.provider(&sb.runtime).unwrap(), &ns, &sb.id, 8080).await.unwrap();
        assert_eq!(fwd.open(rt.provider(&sb.runtime).unwrap(), &ns, &sb.id, 8080).await.unwrap(), f);

        let mut conn = tokio::net::TcpStream::connect(("127.0.0.1", f.host_port)).await.unwrap();
        conn.write_all(b"GET / HTTP/1.0\r\n\r\n").await.unwrap();
        let mut got = Vec::new();
        let read = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let mut buf = [0u8; 1024];
            while !String::from_utf8_lossy(&got).contains("hello") {
                let n = conn.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                got.extend_from_slice(&buf[..n]);
            }
        })
        .await;
        assert!(read.is_ok(), "timed out; got {:?}", String::from_utf8_lossy(&got));
        assert!(String::from_utf8_lossy(&got).contains("hello from the sandbox"));

        fwd.close_sandbox(&sb.id);
        assert!(fwd.list(&ns).is_empty());
        remove(&db, &rt, &ns, &sb.id).await.unwrap();
        rt.remove_network(&ns).await.unwrap();
    }

    /// Two sandboxes in one namespace can talk; a sandbox in another namespace cannot.
    /// Runs against a real Docker or Podman. Opt in with KALYPSO_TEST_RUNTIME=1.
    #[tokio::test]
    async fn namespaces_cannot_reach_each_other() {
        if std::env::var("KALYPSO_TEST_RUNTIME").is_err() {
            return;
        }
        let rt = Runtime::detect().await;
        let db = Db::open_in_memory().unwrap();
        let (a, b) = (format!("ia{}", &new_id("x")[2..8]), format!("ib{}", &new_id("x")[2..8]));
        for ns in [&a, &b] {
            db.with(|c| Ok(c.execute("INSERT INTO namespaces (id, name) VALUES (?1, ?1)", [ns])?)).unwrap();
        }
        let server = create(&db, &rt, &a, spec("server")).await.unwrap();
        let neighbour = create(&db, &rt, &a, spec("neighbour")).await.unwrap();
        let outsider = create(&db, &rt, &b, spec("outsider")).await.unwrap();
        for (ns, sb) in [(&a, &server), (&a, &neighbour), (&b, &outsider)] {
            start(&db, &rt, ns, &sb.id).await.unwrap();
        }

        // A tiny TCP server in namespace A.
        exec(&rt, &a, &server.id, &["sh", "-c", "while true; do echo hi | nc -l -p 8080; done"], true).await.unwrap();
        let ip = namespace_ip(&rt, &a, &server.id).await.unwrap().expect("server has an address on its namespace network");
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;

        let probe = format!("nc -w 2 {ip} 8080 </dev/null");
        let (same_ns, out) = exec(&rt, &a, &neighbour.id, &["sh", "-c", &probe], false).await.unwrap();
        assert_eq!(same_ns, 0, "same-namespace sandboxes should connect: {out}");
        let (other_ns, _) = exec(&rt, &b, &outsider.id, &["sh", "-c", &probe], false).await.unwrap();
        assert_ne!(other_ns, 0, "a sandbox in another namespace reached {ip}:8080");

        for (ns, sb) in [(&a, &server), (&a, &neighbour), (&b, &outsider)] {
            remove(&db, &rt, ns, &sb.id).await.unwrap();
        }
        rt.remove_network(&a).await.unwrap();
        rt.remove_network(&b).await.unwrap();
    }

    /// Changes made outside KALYPSO (here: straight through the engine API) arrive as events.
    #[tokio::test]
    async fn engine_events_reach_the_watcher() {
        if std::env::var("KALYPSO_TEST_RUNTIME").is_err() {
            return;
        }
        let rt = Runtime::detect().await;
        let db = Db::open_in_memory().unwrap();
        let ns = format!("ev{}", &new_id("x")[2..8]);
        db.with(|c| Ok(c.execute("INSERT INTO namespaces (id, name) VALUES (?1, ?1)", [&ns])?)).unwrap();
        let sb = create(&db, &rt, &ns, spec("watched")).await.unwrap();

        let mut events = Box::pin(rt.watch().unwrap());
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        rt.docker().unwrap().start_container(&container_name(&ns, &sb.id), None::<StartContainerOptions<String>>).await.unwrap();

        let got = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let ev = events.next().await.expect("event stream ended");
                if ev.id == sb.id && ev.status == "running" {
                    return ev;
                }
            }
        })
        .await
        .expect("no start event within 10s");
        assert_eq!(got.ns, ns);
        assert!(apply_event(&db, &got).unwrap());
        assert_eq!(list(&db, &ns).unwrap()[0].status, "running");

        remove(&db, &rt, &ns, &sb.id).await.unwrap();
        rt.remove_network(&ns).await.unwrap();
    }

    /// Runs against a real Docker or Podman. Opt in with KALYPSO_TEST_RUNTIME=1.
    #[tokio::test]
    async fn lifecycle_against_real_runtime() {
        if std::env::var("KALYPSO_TEST_RUNTIME").is_err() {
            return;
        }
        let rt = Runtime::detect().await;
        assert!(rt.available(), "no runtime reachable");
        let db = Db::open_in_memory().unwrap();
        let ns = format!("t{}", &new_id("x")[2..8]);
        db.with(|c| Ok(c.execute("INSERT INTO namespaces (id, name) VALUES (?1, ?1)", [&ns])?)).unwrap();

        let sb = create(&db, &rt, &ns, spec("box")).await.unwrap();
        assert_eq!(sb.status, "stopped");
        assert_eq!(start(&db, &rt, &ns, &sb.id).await.unwrap().status, "running");

        // Hardening is applied.
        let info = rt.docker().unwrap().inspect_container(&container_name(&ns, &sb.id), None::<InspectContainerOptions>).await.unwrap();
        let hc = info.host_config.unwrap();
        assert_eq!(hc.readonly_rootfs, Some(true));
        assert_eq!(hc.security_opt.unwrap_or_default(), vec!["no-new-privileges".to_string()]);
        // Processes run as the agent's user, can use /work, and have no capabilities at all (#209).
        let (code, out) =
            exec(&rt, &ns, &sb.id, &["sh", "-c", "id -u; touch /work/ok && echo wrote; grep CapEff /proc/self/status"], false)
                .await
                .unwrap();
        assert_eq!(code, 0, "{out}");
        assert!(out.lines().next() == Some("10001"), "runs as {out}");
        assert!(out.contains("wrote"), "{out}");
        assert!(out.contains("CapEff:\t0000000000000000"), "{out}");
        let (code, _) = exec(&rt, &ns, &sb.id, &["sh", "-c", "touch /etc/x || chown 0 /work"], false).await.unwrap();
        assert_ne!(code, 0, "the agent's user changed the system or took /work back");
        // Docker reports the network in NetworkMode, Podman in NetworkSettings; check attachment.
        let nets = info.network_settings.and_then(|n| n.networks).unwrap_or_default();
        assert!(nets.contains_key(&network_name(&ns)), "attached to {:?}", nets.keys());
        let net = rt.docker().unwrap().inspect_network::<String>(&network_name(&ns), None).await.unwrap();
        assert_eq!(net.internal, Some(true), "namespace network must have no route out");

        assert_eq!(pause(&db, &rt, &ns, &sb.id).await.unwrap().status, "paused");
        assert_eq!(start(&db, &rt, &ns, &sb.id).await.unwrap().status, "running");
        assert_eq!(stop(&db, &rt, &ns, &sb.id).await.unwrap().status, "stopped");
        remove(&db, &rt, &ns, &sb.id).await.unwrap();
        rt.remove_network(&ns).await.unwrap();
        assert!(list(&db, &ns).unwrap().is_empty());
    }
}
