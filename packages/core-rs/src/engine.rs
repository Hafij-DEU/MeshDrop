//! The engine (Phase 6), a port of `packages/core/src/engine.ts`: it ties identity, trust, the
//! receiver, discovery, sending and folder sync together, with the same methods, errors and events.
//!
//! Sessions 1 and 2: start/stop, peers, send/resume/outbox, pairing (probe, manual, pair links), the
//! device view, auto-resume, photo backups, folder sync, and the mesh: hub init, invites, joins,
//! the hub link (relay and held routes, relay hubs with failover), revocation and recovery. The guest
//! tier, links, watch, LocalSend, reach and Bluetooth (session 3) are not wired yet.

use crate::books::{system_clock, Consume, InviteBook, PairBook};
use crate::canonical::{self, JVal};
use crate::hub_client::{HubClient, HubOptions, RelayTransport};
use crate::hub_server::{HubServer, HubServerOptions};
use crate::pairing::{JoinHandler, ManualTrust};
use crate::relays::RelayStore;
use crate::discovery::{self, Announce, Discovery, PeerInfo};
use crate::identity::{device_id_of, pem_encode, Identity};
use crate::inbox::Inbox;
use crate::members::MembershipStore;
use crate::mesh::Addr;
use crate::receiver::{self, Receiver};
use crate::sender::{self, BoxFut, Outbox, SendItem, SendOptions, SendResult, Target, Transport};
use crate::sync::{self, SyncFolderConfig, SyncStore};
use crate::trust::{TrustSource, TrustStore, TrustedDevice};
use crate::bt::{BtLinks, LinkMode, LinkPolicy};
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::{Duration, Instant};

pub const DEFAULT_MESH_PORT: u16 = 53318;
const MAX_ALIAS_CHARS: usize = 64;
const AUTO_RESUME_INTERVAL_MS: u64 = 30_000;
const SYNC_INTERVAL: Duration = Duration::from_secs(60);
const SYNC_DEBOUNCE: Duration = Duration::from_millis(2000);
const SCAN_MAX_ADDRESSES: usize = 512;
const PAIR_TIMEOUT: Duration = Duration::from_millis(5000);
/// While idle, periodic work runs this rarely.
const IDLE_SYNC: Duration = Duration::from_secs(15 * 60);
const IDLE_REPROBE: Duration = Duration::from_secs(5 * 60);
const REPROBE_TIMEOUT: Duration = Duration::from_millis(2000);
const DEVICE_TYPES: [&str; 3] = ["desktop", "mobile", "headless"];
const PULL_INTERVAL_MS: u64 = 60_000;
const INVITE_POLL: Duration = Duration::from_millis(1000);
const PENDING_RETRY: Duration = Duration::from_millis(10_000);
const INVITE_GROUP_USES: u32 = 20;
const HELD_FRAME_OVERHEAD: u64 = 32 * 1024;
const DEFAULT_GUEST_PORT: u16 = 53320;
/// How long a send waits for an on-demand Bluetooth dial when no other path is there.
const BT_DIAL_TIMEOUT_MS: u64 = 8000;

#[derive(Default)]
struct LsState {
    rx: Mutex<Option<Arc<crate::localsend::LocalSendReceiver>>>,
    disc: Mutex<Option<Arc<crate::localsend::LocalSendDiscovery>>>,
    port: AtomicU16,
}

type ConnectedCb = Arc<dyn Fn(String) + Send + Sync>;

#[derive(Default)]
struct BtState {
    links: Mutex<Option<Arc<BtLinks>>>,
    policy: Mutex<LinkPolicy>,
    quiet: Arc<AtomicBool>,
    on_conn: Arc<Mutex<Option<crate::bt::OnConn>>>,
    connected: Arc<Mutex<Option<ConnectedCb>>>,
    stopping: Stopping,
}

/// The app's Bluetooth radio (RFCOMM), reached through the request bridge: each connection is a
/// loopback pipe the app joins to its socket.
struct JsRadio {
    ask: crate::jsbridge::Emit,
    quiet: Arc<AtomicBool>,
    on_conn: Arc<Mutex<Option<crate::bt::OnConn>>>,
    connected: Arc<Mutex<Option<ConnectedCb>>>,
    stopping: Stopping,
}

/// The app is still closing its listening socket: a new one must wait for that.
type Stopping = Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>;

/// What an RFCOMM pipe may hold: the radio takes some 200 KB/s, and what waits here cannot be overtaken.
const RADIO_BUFFER: usize = 8 * 1024;

impl crate::bt::BtPlatform for JsRadio {
    fn bonded(&self) -> BoxFut<'static, Result<Vec<crate::bt::BtBonded>>> {
        let ask = self.ask.clone();
        Box::pin(async move {
            let v = crate::jsbridge::ask(&ask, json!({ "op": "btBonded" }), Duration::from_secs(30)).await?;
            Ok(v.as_array()
                .map(|a| a.iter().filter_map(|b| Some(crate::bt::BtBonded { address: b["address"].as_str()?.into(), name: b["name"].as_str().unwrap_or_default().into() })).collect())
                .unwrap_or_default())
        })
    }

    fn dial(&self, address: &str) -> BoxFut<'static, Result<crate::bt::BoxIo>> {
        let (ask, address) = (self.ask.clone(), address.to_string());
        Box::pin(async move {
            let (token, rx) = crate::jsbridge::expect();
            if let Err(e) = crate::jsbridge::ask(&ask, json!({ "op": "btDial", "address": address, "token": token }), Duration::from_secs(60)).await {
                crate::jsbridge::forget(&token);
                return Err(e);
            }
            let s = crate::jsbridge::connected(&token, rx, Duration::from_secs(10)).await?;
            let _ = s.set_nodelay(true);
            crate::jsbridge::small_send_buffer(&s, RADIO_BUFFER);
            Ok(Box::new(s) as crate::bt::BoxIo)
        })
    }

    fn listen(&self, on_conn: crate::bt::OnConn) -> BoxFut<'static, Result<()>> {
        *self.on_conn.lock().unwrap() = Some(on_conn);
        let ask = self.ask.clone();
        Box::pin(async move {
            crate::jsbridge::ask(&ask, json!({ "op": "btListen" }), Duration::from_secs(30)).await?;
            Ok(())
        })
    }

    fn stop(&self) {
        self.on_conn.lock().unwrap().take();
        self.connected.lock().unwrap().take();
        let ask = self.ask.clone();
        let job = crate::runtime().spawn(async move {
            let _ = crate::jsbridge::ask(&ask, json!({ "op": "btStop" }), Duration::from_secs(5)).await;
        });
        *self.stopping.lock().unwrap() = Some(job);
    }

    fn quiet(&self) -> bool {
        self.quiet.load(Ordering::SeqCst)
    }

    fn on_connected(&self, cb: Arc<dyn Fn(String) + Send + Sync>) {
        *self.connected.lock().unwrap() = Some(cb);
    }
}

/// Runs the reach CLIs (tailscale, cloudflared) through the app: a test seam (`reach.runner`).
struct JsRunner {
    ask: crate::jsbridge::Emit,
}

impl crate::reach::Runner for JsRunner {
    fn run<'a>(&'a self, cmd: &'a str, args: &'a [String], timeout: Option<Duration>) -> BoxFut<'a, crate::reach::RunResult> {
        Box::pin(async move {
            let mut q = json!({ "op": "reachRun", "cmd": cmd, "args": args });
            if let Some(t) = timeout {
                q["timeoutMs"] = json!(t.as_millis() as u64);
            }
            match crate::jsbridge::ask(&self.ask, q, timeout.unwrap_or(Duration::from_secs(30)) + Duration::from_secs(5)).await {
                Ok(v) => crate::reach::RunResult { code: v["code"].as_i64().unwrap_or(1) as i32, stdout: v["stdout"].as_str().unwrap_or_default().into(), stderr: v["stderr"].as_str().unwrap_or_default().into() },
                Err(e) => crate::reach::RunResult { code: 1, stdout: String::new(), stderr: e.to_string() },
            }
        })
    }

    fn spawn(&self, cmd: &str, args: &[String]) -> std::io::Result<tokio::process::Child> {
        crate::reach::ExecRunner::default().spawn(cmd, args)
    }
}

fn policy_json(p: &LinkPolicy) -> Value {
    json!({ "bluetooth": p.bluetooth, "allBluetooth": p.all_bluetooth, "deviceLinks": p.device_links.iter().map(|(k, m)| (k.clone(), json!(m.as_str()))).collect::<Map<String, Value>>() })
}
const DEFAULT_GUEST_MINUTES: f64 = 60.0;
const MIN_GUEST_MINUTES: f64 = 5.0;
const MAX_GUEST_MINUTES: f64 = 24.0 * 60.0;
/// Sealed bytes per upload request of a link made on this member (M9b).
const MEMBER_LINK_SLICE: u64 = 1024 * 1024;

/// The LAN guest session and room (M5a, M11), shared with the guest server's closures.
#[derive(Default)]
struct GuestState {
    book: Arc<crate::guest::GuestBook>,
    uploads: Mutex<Option<Arc<crate::guest::GuestUploads>>>,
    shared: Mutex<Vec<crate::guest::SharedFile>>,
    url: Mutex<Option<String>>,
    timer: Mutex<Option<tokio::task::JoinHandle<()>>>,
    room: Mutex<Option<Arc<crate::guest::Room>>>,
    room_url: Mutex<Option<String>>,
    room_timer: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

/// The mesh state, which joins, revocation and recovery replace while the engine runs.
type MeshCell = Arc<RwLock<Option<Arc<MembershipStore>>>>;

fn now_ms() -> u64 {
    crate::guest::now_ms()
}

// ---- errors the app tells apart ---------------------------------------------------------------

/// An error with a name and data the JavaScript side turns back into its own class
/// (`UnknownDeviceError`, `UnknownOutboxEntryError`).
#[derive(Debug)]
pub struct NamedError {
    pub name: &'static str,
    pub message: String,
    pub data: Value,
}

impl std::fmt::Display for NamedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for NamedError {}

fn unknown_device(query: &str, reason: &'static str, matches: Vec<String>) -> anyhow::Error {
    let what = match reason {
        "invalid" => "expected at least 4 hex characters of a device id".to_string(),
        "unknown" => "no trusted device has this id prefix".to_string(),
        _ => format!("matches {} trusted devices ({})", matches.len(), matches.iter().map(|m| &m[..8.min(m.len())]).collect::<Vec<_>>().join(", ")),
    };
    NamedError { name: "UnknownDeviceError", message: format!("unknown device \"{query}\": {what}"), data: json!({ "query": query, "reason": reason, "matches": matches }) }.into()
}

fn unknown_outbox(query: &str, reason: &'static str, matches: Vec<String>) -> anyhow::Error {
    let message = if reason == "unknown" { format!("no outbox entry matches \"{query}\"") } else { format!("\"{query}\" matches {} outbox entries ({})", matches.len(), matches.join(", ")) };
    NamedError { name: "UnknownOutboxEntryError", message, data: json!({ "query": query, "reason": reason }) }.into()
}

/// A send that failed for a reason another path might not hit (network, timeout, 5xx).
pub fn is_transient_error(error: Option<&str>) -> bool {
    let Some(e) = error.filter(|e| !e.is_empty()) else { return false };
    let b = e.as_bytes();
    if e.starts_with("http-4") && b.len() >= 8 && b[6].is_ascii_digit() && b[7].is_ascii_digit() {
        return false;
    }
    !["source-changed", "pin-mismatch", "bad-response", "no-route", "already-running", "target-mismatch", "target-unresolved", "corrupt-entry"].contains(&e)
}

// ---- trust that follows other processes' writes -----------------------------------------------

fn file_sig(file: &Path) -> String {
    match std::fs::metadata(file) {
        #[cfg(unix)]
        Ok(st) => {
            use std::os::unix::fs::MetadataExt;
            format!("{}:{}:{}", st.ino(), st.size(), st.mtime_nsec() + st.mtime() * 1_000_000_000)
        }
        #[cfg(not(unix))]
        Ok(st) => format!("{}:{:?}", st.len(), st.modified().ok()),
        Err(_) => "none".into(),
    }
}

/// `LiveTrustStore`: re-reads trust.json whenever it changed on disk (a `meshdrop pair` in another
/// process), keeping the last good state when the file is corrupt.
pub struct LiveTrust {
    file: PathBuf,
    st: Mutex<(TrustStore, String)>,
}

impl LiveTrust {
    pub fn open(file: &Path) -> Result<LiveTrust> {
        let sig = file_sig(file);
        Ok(LiveTrust { file: file.into(), st: Mutex::new((TrustStore::open(file)?, sig)) })
    }

    fn with<T>(&self, f: impl FnOnce(&mut TrustStore) -> T) -> T {
        let mut g = self.st.lock().unwrap();
        let sig = file_sig(&self.file);
        if sig != g.1 {
            if let Ok(s) = TrustStore::open(&self.file) {
                *g = (s, sig);
            }
        }
        f(&mut g.0)
    }

    pub fn list(&self) -> Vec<TrustedDevice> {
        self.with(|s| s.list())
    }

    pub fn add(&self, d: &Value) -> Result<()> {
        let r = self.with(|s| s.add(d));
        self.st.lock().unwrap().1 = file_sig(&self.file);
        r
    }

    pub fn remove(&self, id: &str) -> Result<()> {
        let r = self.with(|s| s.remove(id));
        self.st.lock().unwrap().1 = file_sig(&self.file);
        r
    }
}

impl TrustSource for LiveTrust {
    fn is_trusted(&self, id: &str) -> bool {
        self.with(|s| s.is_trusted(id))
    }
    fn get(&self, id: &str) -> Option<TrustedDevice> {
        self.with(|s| TrustSource::get(s, id))
    }
}

impl ManualTrust for LiveTrust {
    fn add(&self, d: &Value) -> Result<()> {
        LiveTrust::add(self, d)
    }
    fn remove(&self, device_id: &str) -> Result<()> {
        LiveTrust::remove(self, device_id)
    }
}

/// Mesh members first, then manually paired devices; never a revoked one.
struct EngineTrust {
    mesh: MeshCell,
    manual: Arc<LiveTrust>,
}

impl TrustSource for EngineTrust {
    fn is_trusted(&self, id: &str) -> bool {
        if let Some(m) = self.mesh.read().unwrap().as_ref() {
            if m.is_trusted(id) {
                return true;
            }
            if m.is_revoked(id) {
                return false;
            }
        }
        self.manual.is_trusted(id)
    }
    fn get(&self, id: &str) -> Option<TrustedDevice> {
        if let Some(m) = self.mesh.read().unwrap().as_ref() {
            if let Some(d) = TrustSource::get(m.as_ref(), id) {
                return Some(d);
            }
            if m.is_revoked(id) {
                return None;
            }
        }
        self.manual.get(id)
    }
}

// ---- manual peer addresses --------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
struct ManualAddr {
    device_id: String,
    host: String,
    port: u16,
}

fn hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

fn read_manual(file: &Path) -> Vec<ManualAddr> {
    let Some(j) = std::fs::read(file).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else { return vec![] };
    let Some(peers) = j.get("peers").and_then(Value::as_array) else { return vec![] };
    peers
        .iter()
        .filter_map(|p| {
            let id = p.get("deviceId")?.as_str().filter(|d| hex64(d))?;
            let host = p.get("host")?.as_str().filter(|h| !h.is_empty())?;
            let port = p.get("port")?.as_f64().filter(|n| n.fract() == 0.0 && (1.0..=65535.0).contains(n))?;
            Some(ManualAddr { device_id: id.into(), host: host.into(), port: port as u16 })
        })
        .collect()
}

fn write_manual(file: &Path, peers: &[ManualAddr]) -> Result<()> {
    let list: Vec<Value> = peers.iter().map(|p| json!({ "deviceId": p.device_id, "host": p.host, "port": p.port })).collect();
    let text = serde_json::to_string_pretty(&json!({ "peers": list }))? + "\n";
    crate::trust::write_file_atomic(file, text.as_bytes(), false)
}

// ---- helpers ----------------------------------------------------------------------------------

/// At most 64 UTF-16 units, never splitting a code point.
fn truncate_alias(alias: &str) -> String {
    let mut out = String::new();
    let mut n = 0;
    for ch in alias.chars() {
        if n + ch.len_utf16() > MAX_ALIAS_CHARS {
            break;
        }
        n += ch.len_utf16();
        out.push(ch);
    }
    out
}

fn host_name() -> String {
    #[cfg(unix)]
    {
        extern "C" {
            fn gethostname(name: *mut std::ffi::c_char, len: usize) -> i32;
        }
        let mut buf = [0u8; 256];
        // SAFETY: gethostname writes at most len bytes into buf.
        if unsafe { gethostname(buf.as_mut_ptr().cast(), buf.len()) } == 0 {
            let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            return String::from_utf8_lossy(&buf[..end]).into_owned();
        }
    }
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "localhost".into())
}

/// The folder name for a device's photo backups: its name, never a path or "." / "..".
pub fn backup_folder_name(alias: &str) -> String {
    let n: String = alias.chars().map(|c| if c == '/' || c == '\\' || (c as u32) <= 0x1f { '_' } else { c }).collect();
    let n = crate::guest::js_trim(&n).to_string();
    if n.is_empty() || n.chars().all(|c| c == '.') {
        "phone".into()
    } else {
        n
    }
}

fn ipv4s() -> Vec<std::net::Ipv4Addr> {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|i| !i.is_loopback())
        .filter_map(|i| match i.ip() {
            std::net::IpAddr::V4(a) => Some(a),
            _ => None,
        })
        .collect()
}

fn default_lan_addrs(port: u16) -> Vec<Addr> {
    ipv4s().into_iter().take(8).map(|a| Addr { host: a.to_string(), port }).collect()
}

fn default_subnets() -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for a in ipv4s() {
        let o = a.octets();
        let s = format!("{}.{}.{}.0/24", o[0], o[1], o[2]);
        if !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

/// Host addresses of an IPv4 CIDR from /24 to /30.
fn expand_cidr(cidr: &str) -> Vec<String> {
    let Some((ip, bits)) = cidr.split_once('/') else { return vec![] };
    let Ok(bits) = bits.parse::<u32>() else { return vec![] };
    if !(24..=30).contains(&bits) || bits.to_string().len() != 2 {
        return vec![];
    }
    let parts: Vec<&str> = ip.split('.').collect();
    if parts.len() != 4 || parts.iter().any(|p| p.is_empty() || p.len() > 3 || !p.bytes().all(|c| c.is_ascii_digit())) {
        return vec![];
    }
    let n: Vec<u32> = parts.iter().map(|p| p.parse::<u32>().unwrap_or(0)).collect();
    let base = (n[0] << 24 | (n[1] & 255) << 16 | (n[2] & 255) << 8 | (n[3] & 255)) as u64;
    let size = 1u64 << (32 - bits);
    let net = base & !(size - 1);
    (1..size - 1).map(|i| std::net::Ipv4Addr::from((net + i) as u32).to_string()).collect()
}

/// A transport for a device that is away: every request fails 'offline'.
struct Offline;

impl Transport for Offline {
    fn kind(&self) -> &'static str {
        "lan"
    }
    fn request<'a>(&'a self, _m: &'a str, _p: &'a str, _b: bytes::Bytes, _c: Option<&'a str>, _t: Duration) -> BoxFut<'a, anyhow::Result<crate::tls::PinnedResponse>> {
        Box::pin(async { Err(anyhow!("offline")) })
    }
}

// ---- options ----------------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct DiscoveryOverrides {
    pub group: Option<std::net::Ipv4Addr>,
    pub port: Option<u16>,
    pub interval_ms: Option<u64>,
    pub ttl_ms: Option<u64>,
    pub iface: Option<std::net::Ipv4Addr>,
}

#[derive(Debug, Clone)]
pub struct EngineOptions {
    pub home: Option<PathBuf>,
    /// The identity (`{keyPkcs8, certDer}`, base64) when the app keeps it; None: files under `home`.
    pub identity: Option<crate::identity::GivenIdentity>,
    /// Finished files go to the app (`appfiles`); `inbox` then only holds partial data.
    pub inbox_sink: bool,
    pub inbox: Option<PathBuf>,
    pub backup_dir: Option<PathBuf>,
    pub port: Option<u16>,
    pub alias: Option<String>,
    pub device_type: Option<String>,
    pub serve: bool,
    /// None: discovery off (manual peers only).
    pub discovery: Option<DiscoveryOverrides>,
    pub partial_max_age_ms: Option<u64>,
    pub lan_addrs: Option<Vec<Addr>>,
    pub auto_resume: Option<bool>,
    pub client_discovery: bool,
    pub hub_ingress_port: Option<u16>,
    pub held_quota_bytes: Option<u64>,
    pub held_ttl_ms: Option<u64>,
    pub hub_backoff_ms: Option<Vec<u64>>,
    pub hub_failback_ms: Option<u64>,
    pub hub_drain_ms: Option<u64>,
    /// Re-probe paired devices this often and forget those that are gone (None: only on start).
    pub manual_reprobe_ms: Option<u64>,
    /// Poll the home folder every second for what the CLI wrote (invites, joins, hub requests).
    pub cli_poll: bool,
    pub allow_loopback_hub_urls: bool,
    /// The LAN guest server's port (default 53320); `guest_off`: no guest server.
    pub guest_port: Option<u16>,
    pub guest_off: bool,
    pub link_quota_bytes: Option<u64>,
    /// LocalSend interop options (`{port, multicastPort, iface, answerTimeoutMs}`); None: off.
    pub localsend: Option<Value>,
    /// Internet reach seams (`acmeDirectory`, `duckdnsUrl`, `propagationMs`, `detect`, `jsRunner`).
    pub reach: Value,
    /// Bluetooth links through the app's radio (`{policy, tickMs, idleMs, backoffMs, pingMs, dialTimeoutMs}`); None: no Bluetooth.
    pub bt: Option<Value>,
}

impl EngineOptions {
    /// From the JavaScript `EngineOptions` object.
    pub fn from_json(v: &Value) -> Result<EngineOptions> {
        let path = |k: &str| v.get(k).and_then(Value::as_str).map(PathBuf::from);
        let port = match v.get("port") {
            None | Some(Value::Null) => None,
            Some(p) => {
                let n = p.as_f64().filter(|n| n.fract() == 0.0 && (0.0..=65535.0).contains(n)).ok_or_else(|| anyhow!("invalid port {}", js_string_of(p)))?;
                Some(n as u16)
            }
        };
        let device_type = match v.get("deviceType") {
            None | Some(Value::Null) => None,
            Some(t) => {
                let s = t.as_str().filter(|s| DEVICE_TYPES.contains(s)).ok_or_else(|| anyhow!("invalid deviceType {}", js_string_of(t)))?;
                Some(s.to_string())
            }
        };
        let ip = |x: Option<&Value>| x.and_then(Value::as_str).and_then(|s| s.parse().ok());
        let discovery = match v.get("discovery") {
            Some(Value::Bool(false)) => None,
            Some(d) if d.is_object() => Some(DiscoveryOverrides {
                group: ip(d.get("group")),
                port: d.get("port").and_then(Value::as_u64).map(|p| p as u16),
                interval_ms: d.get("intervalMs").and_then(Value::as_u64),
                ttl_ms: d.get("ttlMs").and_then(Value::as_u64),
                iface: ip(d.get("iface")),
            }),
            _ => Some(DiscoveryOverrides::default()),
        };
        let identity = match v.get("identity") {
            None | Some(Value::Null) => None,
            Some(i) => {
                use base64::Engine as _;
                let part = |k: &str| i.get(k).and_then(Value::as_str).and_then(|s| base64::engine::general_purpose::STANDARD.decode(s).ok()).ok_or_else(|| anyhow!("invalid identity.{k}"));
                Some(crate::identity::GivenIdentity { pkcs8: part("keyPkcs8")?, cert_der: part("certDer")? })
            }
        };
        Ok(EngineOptions {
            home: path("home"),
            identity,
            inbox_sink: v.get("inboxSink") == Some(&json!(true)),
            inbox: path("inbox"),
            backup_dir: path("backupDir"),
            port,
            alias: v.get("alias").and_then(Value::as_str).map(str::to_string),
            device_type,
            serve: v.get("serve").and_then(Value::as_bool) != Some(false),
            discovery,
            partial_max_age_ms: v.get("partialMaxAgeMs").and_then(Value::as_u64),
            lan_addrs: v.get("lanAddrs").and_then(Value::as_array).map(|a| {
                a.iter().filter_map(|x| Some(Addr { host: x.get("host")?.as_str()?.into(), port: x.get("port")?.as_u64()? as u16 })).collect()
            }),
            auto_resume: v.get("autoResume").and_then(Value::as_bool),
            client_discovery: v.get("clientDiscovery").and_then(Value::as_bool).unwrap_or(false),
            hub_ingress_port: v.pointer("/hub/ingressPort").and_then(Value::as_u64).map(|p| p as u16),
            held_quota_bytes: v.pointer("/hub/heldQuotaBytes").and_then(Value::as_u64),
            held_ttl_ms: v.pointer("/hub/heldTtlMs").and_then(Value::as_u64),
            hub_backoff_ms: v.get("hubBackoffMs").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_u64).collect()),
            hub_failback_ms: v.get("hubFailbackMs").and_then(Value::as_u64),
            hub_drain_ms: v.get("hubDrainMs").and_then(Value::as_u64),
            manual_reprobe_ms: v.get("manualReprobeMs").and_then(Value::as_u64).filter(|ms| *ms > 0),
            cli_poll: v.get("cliPoll") != Some(&json!(false)),
            allow_loopback_hub_urls: v.get("allowLoopbackHubUrls").and_then(Value::as_bool).unwrap_or(false),
            guest_port: v.pointer("/guest/port").and_then(Value::as_u64).map(|p| p as u16),
            guest_off: v.get("guest") == Some(&json!(false)),
            link_quota_bytes: v.get("linkQuotaBytes").and_then(Value::as_u64),
            localsend: if v.get("localsend") == Some(&json!(false)) { None } else { Some(v.get("localsend").filter(|x| x.is_object()).cloned().unwrap_or(json!({}))) },
            reach: v.get("reach").filter(|x| x.is_object()).cloned().unwrap_or(json!({})),
            bt: v.get("bt").filter(|x| x.is_object()).cloned(),
        })
    }
}

// ---- the engine -------------------------------------------------------------------------------

pub type EventSink = Arc<dyn Fn(Value) + Send + Sync>;

struct Running {
    port: u16,
    serving: bool,
    discovery: Discovery,
    /// Set on stop: in-flight sends end 'cancelled' (resumable).
    cancel: Arc<AtomicBool>,
    shutdown: tokio::sync::watch::Sender<bool>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    /// The main hub (this device holds the root key) or a relay hub this device runs.
    hub: Option<Arc<HubServer>>,
    relay_hub: Option<Arc<HubServer>>,
    ingress_port: u16,
    client: Mutex<Option<HubClient>>,
    join: Arc<JoinHandler>,
    /// The LAN guest server's port (0: none, its port was taken).
    guest_port: u16,
}

#[derive(Clone, PartialEq)]
enum Route {
    Lan(String, u16),
    /// A Bluetooth link's local listeners (normal, priority) into the device's mesh port.
    Bt(u16, u16),
    Relay,
    Held,
    Unreachable,
}

/// Sends, rounds and resumes in progress; stop() waits for them.
#[derive(Default)]
struct Inflight {
    count: AtomicUsize,
    idle: tokio::sync::Notify,
}

struct InflightGuard(Arc<Inflight>);

impl Drop for InflightGuard {
    fn drop(&mut self) {
        if self.0.count.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.0.idle.notify_waiters();
        }
    }
}

pub struct Engine {
    pub id: Arc<Identity>,
    pub home: PathBuf,
    pub inbox_dir: PathBuf,
    pub alias: String,
    pub device_type: String,
    opts: EngineOptions,
    trust: Arc<LiveTrust>,
    trust_source: Arc<EngineTrust>,
    mesh: MeshCell,
    /// PKCS#8 of the mesh root key (the main hub only).
    root_key: Mutex<Option<Vec<u8>>>,
    invites: Arc<Mutex<InviteBook>>,
    relay_store: Arc<RelayStore>,
    last_invite_secret: Mutex<String>,
    last_pull: Mutex<HashMap<String, u64>>,
    /// Sends requests to the app (`jsbridge::ask`); None: no app answers (app messages get 404).
    requester: Mutex<Option<crate::jsbridge::Emit>>,
    app_on: AtomicBool,
    /// Device files: the core answers `{kind:'fs'}` messages itself and asks the app only which folders.
    fs_on: AtomicBool,
    stream_on: AtomicBool,
    /// LAN addresses the app set (its `lanAddrs` option, re-read on start); overrides the options.
    lan_set: RwLock<Option<Vec<Addr>>>,
    /// Idle (a phone's screen is off): periodic work slows down; receiving and the hub link do not.
    idle: AtomicBool,
    guest: Arc<GuestState>,
    watch_rooms: std::sync::OnceLock<Arc<crate::watch::WatchRooms>>,
    watch_handler: std::sync::OnceLock<Arc<crate::watch::WatchHandler>>,
    link_store: std::sync::OnceLock<Arc<crate::links::LinkStore>>,
    /// Uploads into links (one store per link id).
    link_uploads: Arc<Mutex<HashMap<String, Arc<crate::guest::GuestUploads>>>>,
    ls: LsState,
    reach_mgr: Mutex<Option<Arc<crate::reach::ReachManager>>>,
    bt: BtState,
    inbox: Arc<Inbox>,
    outbox: Arc<Outbox>,
    manual_file: PathBuf,
    sync_store: Arc<SyncStore>,
    sink: Mutex<Option<EventSink>>,
    book: Mutex<Option<Arc<crate::book::Book>>>,
    running: Mutex<Option<Arc<Running>>>,
    life: tokio::sync::Mutex<()>,
    accepting: Arc<AtomicBool>,
    pair_book: Mutex<PairBook>,
    inflight: Arc<Inflight>,
    last_auto_resume: Mutex<HashMap<String, u64>>,
    auto_resuming: Mutex<HashMap<String, bool>>,
    backup_sessions: Mutex<HashMap<String, String>>,
    sync_last: Mutex<HashMap<String, Value>>,
    sync_runs: Mutex<HashMap<String, tokio::sync::watch::Receiver<bool>>>,
    sync_again: Mutex<HashSet<String>>,
    sync_watchers: Mutex<Vec<notify::RecommendedWatcher>>,
    sync_debounce: Mutex<HashMap<String, tokio::task::JoinHandle<()>>>,
    me: Weak<Engine>,
}

impl Engine {
    /// Loads (or creates) the identity under `home`. Opens no sockets: call start().
    pub fn create(opts: EngineOptions) -> Result<Arc<Engine>> {
        let home = opts.home.clone().unwrap_or_else(crate::identity::config_dir);
        let mut b = std::fs::DirBuilder::new();
        b.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
        b.create(&home)?;
        let id = Arc::new(match &opts.identity {
            Some(g) => crate::identity::from_given(g)?,
            None => crate::identity::load_or_create(&home)?,
        });
        let mesh: MeshCell = Arc::new(RwLock::new(MembershipStore::load(&home)?.map(Arc::new)));
        let root_key = if crate::rootkey::has_root_key(&home) { Some(crate::rootkey::load_or_create_root_key(&home)?) } else { None };
        let trust = Arc::new(LiveTrust::open(&home.join("trust.json"))?);
        let inbox_dir = opts.inbox.clone().unwrap_or_else(|| home_dir().join("Downloads").join("MeshDrop"));
        let alias = truncate_alias(&opts.alias.clone().unwrap_or_else(host_name));
        Ok(Arc::new_cyclic(|me| Engine {
            trust_source: Arc::new(EngineTrust { mesh: mesh.clone(), manual: trust.clone() }),
            inbox: Arc::new(if opts.inbox_sink {
                let me = me.clone();
                Inbox::with_sink(&inbox_dir, Arc::new(crate::appfiles::AppSink(Box::new(move || me.upgrade().and_then(|e: Arc<Engine>| e.requester())))))
            } else {
                Inbox::new(&inbox_dir)
            }),
            outbox: Arc::new(Outbox::new(home.join("outbox"))),
            manual_file: home.join("manual-peers.json"),
            sync_store: {
                let me = me.clone();
                Arc::new(sync::SyncStore::with_opener(&home, Box::new(move |folder| {
                    let emit = me.upgrade().and_then(|e: Arc<Engine>| e.requester())?;
                    Some(Arc::new(crate::appfiles::AppTree { emit, folder: folder.into() }) as Arc<dyn sync::SyncTree>)
                })))
            },
            relay_store: Arc::new(RelayStore::new(&home)),
            root_key: Mutex::new(root_key),
            invites: Arc::new(Mutex::new(InviteBook::new(system_clock()))),
            last_invite_secret: Mutex::new(String::new()),
            last_pull: Mutex::new(HashMap::new()),
            requester: Mutex::new(None),
            app_on: AtomicBool::new(false),
            fs_on: AtomicBool::new(false),
            stream_on: AtomicBool::new(false),
            lan_set: RwLock::new(None),
            idle: AtomicBool::new(false),
            guest: Arc::new(GuestState::default()),
            watch_rooms: std::sync::OnceLock::new(),
            watch_handler: std::sync::OnceLock::new(),
            link_store: std::sync::OnceLock::new(),
            link_uploads: Arc::new(Mutex::new(HashMap::new())),
            ls: LsState::default(),
            reach_mgr: Mutex::new(None),
            bt: BtState { policy: Mutex::new(opts.bt.as_ref().and_then(|b| b.get("policy")).map(LinkPolicy::from_json).unwrap_or_default()), ..Default::default() },
            device_type: opts.device_type.clone().unwrap_or_else(|| "desktop".into()),
            id,
            home,
            inbox_dir,
            alias,
            opts,
            trust,
            mesh,
            sink: Mutex::new(None),
            book: Mutex::new(None),
            running: Mutex::new(None),
            life: tokio::sync::Mutex::new(()),
            accepting: Arc::new(AtomicBool::new(true)),
            pair_book: Mutex::new(PairBook::new(system_clock())),
            inflight: Arc::new(Inflight::default()),
            last_auto_resume: Mutex::new(HashMap::new()),
            auto_resuming: Mutex::new(HashMap::new()),
            backup_sessions: Mutex::new(HashMap::new()),
            sync_last: Mutex::new(HashMap::new()),
            sync_runs: Mutex::new(HashMap::new()),
            sync_again: Mutex::new(HashSet::new()),
            sync_watchers: Mutex::new(vec![]),
            sync_debounce: Mutex::new(HashMap::new()),
            me: me.clone(),
        }))
    }

    fn arc(&self) -> Arc<Engine> {
        self.me.upgrade().expect("engine alive")
    }

    pub fn set_sink(&self, sink: Option<EventSink>) {
        *self.sink.lock().unwrap() = sink;
    }

    /// Keeps this engine's transfers in the app's book from now on.
    pub fn bind_book(&self, b: Option<Arc<crate::book::Book>>) {
        *self.book.lock().unwrap() = b;
    }

    /// The book's transfer rows, with the devices' names.
    pub fn name_book_rows(&self) {
        let Some(b) = self.book.lock().unwrap().clone() else { return };
        b.name_rows(|_| {
            let name = |d: Value| Some((d["deviceId"].as_str()?.to_string(), d["alias"].as_str()?.to_string()));
            self.devices().into_iter().filter_map(name).collect()
        });
    }

    /// The unfinished sends as the app shows them; the book's rows follow them.
    pub fn book_outbox(&self) -> Result<Value> {
        self.name_book_rows();
        let b = self.book.lock().unwrap().clone().ok_or_else(|| anyhow!("no book"))?;
        Ok(b.set_outbox(&self.list_outbox()))
    }

    fn emit(&self, e: Value) {
        let book = self.book.lock().unwrap().clone();
        if let Some(b) = book {
            let tick = || self.pass_on(json!({ "source": "rows", "type": "changed" }));
            if !b.event(&e, tick) {
                return;
            }
        }
        self.pass_on(e);
    }

    fn pass_on(&self, e: Value) {
        let s = self.sink.lock().unwrap().clone();
        if let Some(s) = s {
            s(e);
        }
    }

    fn track(&self) -> InflightGuard {
        self.inflight.count.fetch_add(1, Ordering::SeqCst);
        InflightGuard(self.inflight.clone())
    }

    fn running(&self) -> Option<Arc<Running>> {
        self.running.lock().unwrap().clone()
    }

    fn require_running(&self) -> Result<Arc<Running>> {
        self.running().ok_or_else(|| anyhow!("engine not started"))
    }

    /// Mesh port: the bound port once started, else the configured one.
    pub fn port(&self) -> u16 {
        self.running().map(|r| r.port).or(self.opts.port).unwrap_or(DEFAULT_MESH_PORT)
    }

    /// The manually paired devices (trust.json, re-read when another process changed it).
    pub fn trust_list(&self) -> Vec<TrustedDevice> {
        self.trust.list()
    }

    pub fn trust_add(&self, d: &Value) -> Result<()> {
        self.trust.add(d)
    }

    pub fn trust_remove(&self, id: &str) -> Result<()> {
        self.trust.remove(id)
    }

    pub fn trust_get(&self, id: &str) -> Option<TrustedDevice> {
        self.trust.get(id)
    }

    pub fn backup_dir(&self) -> PathBuf {
        self.opts.backup_dir.clone().unwrap_or_else(|| home_dir().join("Pictures").join("MeshDrop Backup"))
    }

    pub fn receiving(&self) -> bool {
        self.accepting.load(Ordering::SeqCst)
    }

    pub fn set_receiving(&self, on: bool) {
        self.accepting.store(on, Ordering::SeqCst);
    }

    fn mesh(&self) -> Option<Arc<MembershipStore>> {
        self.mesh.read().unwrap().clone()
    }

    pub fn set_lan_addrs(&self, a: Option<Vec<Addr>>) {
        *self.lan_set.write().unwrap() = a;
    }

    fn lan_addrs(&self, port: u16) -> Vec<Addr> {
        if let Some(a) = self.lan_set.read().unwrap().clone() {
            return a;
        }
        self.opts.lan_addrs.clone().unwrap_or_else(|| default_lan_addrs(port))
    }

    fn peers_raw(&self) -> Vec<PeerInfo> {
        self.running().map(|r| r.discovery.peers()).unwrap_or_default()
    }

    fn peer(&self, id: &str) -> Option<PeerInfo> {
        self.peers_raw().into_iter().find(|p| p.announce.device_id == id)
    }

    // ---- start / stop -------------------------------------------------------------------------

    /// Starts the receiver server (unless serve: false) and discovery, and re-probes manual peers.
    pub async fn start(&self) -> Result<()> {
        let _g = self.life.lock().await;
        if self.running().is_some() {
            return Ok(());
        }
        let mut port = self.opts.port.unwrap_or(DEFAULT_MESH_PORT);
        let (shutdown, _) = tokio::sync::watch::channel(false);
        let mut tasks = vec![];
        let mut bound = None;
        let serving = self.opts.serve;
        if serving {
            let (inbox, max_age) = (self.inbox.clone(), self.opts.partial_max_age_ms);
            let _ = tokio::task::spawn_blocking(move || inbox.prune(max_age.map(Duration::from_millis))).await;
            let listener = match tokio::net::TcpListener::bind(("::", port)).await {
                Ok(l) => l,
                Err(_) => tokio::net::TcpListener::bind(("0.0.0.0", port)).await?,
            };
            port = listener.local_addr()?.port();
            bound = Some(listener);
        }
        let discovery = self.make_discovery(port, serving)?;
        if self.opts.discovery.is_some() && (serving || self.opts.client_discovery) {
            discovery.start();
        }
        // The hub (root key) or a relay hub (named in the relay list) shares the mesh port.
        let (mut hub, mut relay_hub, mut ingress_port) = (None, None, 0);
        if let Some(listener) = bound {
            let mesh = self.mesh();
            let root = self.root_pair();
            if let (Some(root), Some(m)) = (root, mesh.clone()) {
                let h = self.make_hub(Some(root), m, port);
                match h.listen_ingress(self.opts.hub_ingress_port.unwrap_or(crate::hub_server::DEFAULT_INGRESS_PORT)).await {
                    Ok(p) => ingress_port = p,
                    Err(e) => {
                        h.close().await;
                        discovery.stop();
                        return Err(e);
                    }
                }
                hub = Some(h);
            } else if let (Some(m), true) = (mesh, self.is_named_relay()) {
                let h = self.make_hub(None, m, port);
                // a taken ingress port: the relay still serves on the LAN port
                ingress_port = h.listen_ingress(self.opts.hub_ingress_port.unwrap_or(crate::hub_server::DEFAULT_INGRESS_PORT)).await.unwrap_or(0);
                relay_hub = Some(h);
            }
            let rx = Receiver::new(self.receiver_options(true));
            let me = self.me.clone();
            let stream: StreamHook = Arc::new(move |peer, req| {
                let me = me.clone();
                Box::pin(async move {
                    match me.upgrade() {
                        Some(e) => e.on_stream(peer, req).await,
                        None => crate::guest::json_resp(404, &json!({ "error": "not-found" })),
                    }
                })
            });
            tasks.push(tokio::spawn(serve_mesh(listener, rx, self.id.clone(), shutdown.subscribe(), hub.clone().or(relay_hub.clone()), stream)));
        }
        let self_guest_server = self.guest_server();
        let join = Arc::new(self.join_handler(hub.clone()));
        // The guest server is optional: a taken port leaves guest sessions unavailable, never the receiver.
        let mut guest_port = 0;
        if serving && !self.opts.guest_off {
            let _ = std::fs::remove_dir_all(self.home.join("guest-partial")); // left by a crash: no session survives a restart
            let want = self.opts.guest_port.unwrap_or(DEFAULT_GUEST_PORT);
            let bound = match tokio::net::TcpListener::bind(("::", want)).await {
                Ok(l) => Ok(l),
                Err(_) => tokio::net::TcpListener::bind(("0.0.0.0", want)).await,
            };
            if let Ok(l) = bound {
                guest_port = l.local_addr().map(|a| a.port()).unwrap_or(0);
                tasks.push(tokio::spawn(async move {
                    let _ = self_guest_server.serve(l).await;
                }));
            }
        }
        if serving {
            if let Some(lo) = self.opts.localsend.clone() {
                if let Some(t) = self.start_localsend(&lo).await {
                    tasks.push(t);
                }
            }
        }
        if let Some(h) = hub.clone() {
            self.start_reach(h, ingress_port);
        }
        let r = Arc::new(Running {
            port,
            serving,
            discovery: discovery.clone(),
            cancel: Arc::new(AtomicBool::new(false)),
            shutdown,
            tasks: Mutex::new(tasks),
            hub,
            relay_hub,
            ingress_port,
            client: Mutex::new(None),
            join,
            guest_port,
        });
        *self.running.lock().unwrap() = Some(r.clone());
        if serving {
            if let Some(b) = self.opts.bt.clone() {
                self.start_bt(&b, port).await;
            }
        }
        if serving {
            if self.mesh().is_some() {
                self.start_client();
            }
            let me = self.me.clone();
            let cli_poll = self.opts.cli_poll;
            r.tasks.lock().unwrap().push(tokio::spawn(async move {
                if !cli_poll {
                    return;
                }
                let mut every = tokio::time::interval(INVITE_POLL);
                loop {
                    every.tick().await;
                    let Some(e) = me.upgrade() else { return };
                    e.sync_invite();
                    e.pick_up_mesh();
                    e.apply_hub_requests().await;
                }
            }));
            let me = self.me.clone();
            r.tasks.lock().unwrap().push(tokio::spawn(async move {
                let mut every = tokio::time::interval(PENDING_RETRY);
                loop {
                    every.tick().await;
                    let Some(e) = me.upgrade() else { return };
                    e.finish_pending_join().await;
                }
            }));
            let me = self.me.clone();
            r.tasks.lock().unwrap().push(tokio::spawn(async move {
                let mut every = tokio::time::interval_at(tokio::time::Instant::now() + SYNC_INTERVAL, SYNC_INTERVAL);
                let mut last: Option<Instant> = None;
                loop {
                    every.tick().await;
                    let Some(e) = me.upgrade() else { return };
                    if e.idle_skip(last, IDLE_SYNC) {
                        continue;
                    }
                    last = Some(Instant::now());
                    e.sync_present();
                }
            }));
            // Paired devices come back by themselves after a blip (no multicast to announce them).
            if let Some(ms) = self.opts.manual_reprobe_ms {
                let (me, every) = (self.me.clone(), Duration::from_millis(ms));
                r.tasks.lock().unwrap().push(tokio::spawn(async move {
                    let mut last: Option<Instant> = None;
                    loop {
                        tokio::time::sleep(every).await;
                        let Some(e) = me.upgrade() else { return };
                        if e.idle_skip(last, IDLE_REPROBE) {
                            continue;
                        }
                        last = Some(Instant::now());
                        e.reprobe_manual().await;
                    }
                }));
            }
            self.restart_sync_watch();
        }
        // Manually paired devices are not announced by multicast: look them up at their last address.
        let trusted: HashSet<String> = self.trust.list().into_iter().map(|d| d.device_id).collect();
        let probes = read_manual(&self.manual_file).into_iter().filter(|m| trusted.contains(&m.device_id)).map(|m| {
            let d = discovery.clone();
            async move {
                let _ = d.probe(&m.host, m.port, REPROBE_TIMEOUT).await;
            }
        });
        futures_util::future::join_all(probes).await;
        Ok(())
    }

    fn idle_skip(&self, last: Option<Instant>, every: Duration) -> bool {
        self.idle.load(Ordering::SeqCst) && last.is_some_and(|t| t.elapsed() < every)
    }

    /// Idle on: periodic sync rounds and re-probing slow down. Off: both run at once.
    pub fn set_idle(&self, on: bool) {
        let was = self.idle.swap(on, Ordering::SeqCst);
        if was && !on && self.running().is_some() {
            let e = self.arc();
            tokio::spawn(async move {
                e.reprobe_manual().await;
                e.sync_present();
            });
        }
    }

    /// After a network change: discovery re-binds on the current interfaces, paired devices are looked
    /// up again, and the hub link is made anew.
    pub fn network_changed(&self) {
        let Some(r) = self.running() else { return };
        if self.opts.discovery.is_some() && (r.serving || self.opts.client_discovery) {
            r.discovery.restart();
        }
        let e = self.arc();
        tokio::spawn(async move { e.reprobe_manual().await });
        if let Some(c) = self.client() {
            c.relink();
        }
    }

    /// Looks up every paired device at its last address. One that neither a probe nor an announce
    /// refreshed meanwhile is forgotten: manual peers never expire, so its old address would keep it
    /// "on the LAN" and win over the other paths.
    async fn reprobe_manual(&self) {
        let Some(r) = self.running() else { return };
        let started = now_ms();
        let trusted: HashSet<String> = self.trust.list().into_iter().map(|d| d.device_id).collect();
        let mut addrs: HashSet<(String, u16)> = read_manual(&self.manual_file).into_iter().filter(|m| trusted.contains(&m.device_id)).map(|m| (m.host, m.port)).collect();
        addrs.extend(r.discovery.peers().into_iter().filter(|p| p.manual && self.trust_source.is_trusted(&p.announce.device_id)).map(|p| (p.host, p.announce.port)));
        futures_util::future::join_all(addrs.iter().map(|(h, p)| r.discovery.probe(h, *p, REPROBE_TIMEOUT))).await;
        for p in r.discovery.peers() {
            if p.manual && p.last_seen < started && self.trust_source.is_trusted(&p.announce.device_id) {
                r.discovery.forget(&p.announce.device_id);
            }
        }
    }

    fn make_discovery(&self, port: u16, announce: bool) -> Result<Discovery> {
        let self_ = Announce { device_id: self.id.device_id.clone(), alias: self.alias.encode_utf16().collect(), device_type: self.device_type.clone(), port: if port == 0 { DEFAULT_MESH_PORT } else { port } };
        let me = self.me.clone();
        let mut o = discovery::Options::new(
            self_,
            Box::new(move |ev| {
                let Some(e) = me.upgrade() else { return };
                match ev {
                    discovery::Event::Peer(p) => {
                        e.emit(json!({ "source": "discovery", "type": "peer", "peer": p.to_json() }));
                        let id = p.announce.device_id.clone();
                        let e2 = e.clone();
                        let id2 = id.clone();
                        let (e3, p3) = (e.clone(), p.clone());
                        tokio::spawn(async move { e3.maybe_pull(&p3).await });
                        tokio::spawn(async move { e2.maybe_auto_resume(&id2).await });
                        if e.sync_store.config().iter().any(|f| f.partners.contains(&id)) {
                            e.schedule_sync(None, &id, Duration::from_millis(1000));
                        }
                    }
                    discovery::Event::Lost(p) => e.emit(json!({ "source": "discovery", "type": "lost", "peer": p.to_json() })),
                    discovery::Event::Error(_) => {}
                }
            }),
        );
        if let Some(d) = &self.opts.discovery {
            if let Some(g) = d.group {
                o.group = g;
            }
            if let Some(p) = d.port {
                o.port = p;
            }
            if let Some(i) = d.interval_ms {
                o.interval = Duration::from_millis(i);
            }
            if let Some(t) = d.ttl_ms {
                o.ttl = Duration::from_millis(t);
            }
            o.iface = d.iface;
        }
        o.announce = announce;
        let ts = self.trust_source.clone();
        o.is_trusted = Some(Box::new(move |id| ts.is_trusted(id)));
        Discovery::new(o)
    }

    /// `lan`: the LAN server's receiver (folder sync never goes through the hub).
    fn receiver_options(&self, lan: bool) -> receiver::Options {
        let me = self.me.clone();
        let me2 = self.me.clone();
        let me3 = self.me.clone();
        let me4 = self.me.clone();
        let me5 = self.me.clone();
        let me6 = self.me.clone();
        let accepting = self.accepting.clone();
        let mesh = self.mesh.clone();
        receiver::Options {
            id: self.id.clone(),
            trust: self.trust_source.clone(),
            inbox: self.inbox.clone(),
            on_event: Box::new(move |e| {
                if let Some(en) = me.upgrade() {
                    en.on_receiver_event(e);
                }
            }),
            alias: Some(self.alias.clone()),
            device_type: Some(self.device_type.clone()),
            membership: Some(Box::new(move || mesh.read().unwrap().as_ref().map(|m| m.current_json()))),
            accepting: Some(Box::new(move || accepting.load(Ordering::SeqCst))),
            on_join: Some(Box::new(move |peer, body| {
                let me = me4.clone();
                Box::pin(async move {
                    match me.upgrade() {
                        Some(e) => e.on_join(&peer, &body).await,
                        None => (404, json!({ "error": "not-found" })),
                    }
                })
            })),
            on_pair: Some(Box::new(move |peer, body| {
                let r = me2.upgrade().map(|e| e.on_pair(&peer, &body)).unwrap_or((404, json!({ "error": "not-found" })));
                Box::pin(async move { r })
            })),
            on_app: Some(Box::new(move |peer, msg| {
                let me = me5.clone();
                Box::pin(async move {
                    match me.upgrade() {
                        Some(e) => e.on_app(&peer, msg).await,
                        None => (404, json!({ "error": "not-found" })),
                    }
                })
            })),
            on_links: Some(Box::new(move |peer, method, seg, body| {
                let me = me6.clone();
                Box::pin(async move {
                    match me.upgrade() {
                        Some(e) => e.member_link_routes(&peer, &method, &seg, body).await,
                        None => (404, json!({ "error": "not-found" })),
                    }
                })
            })),
            on_sync: lan.then(|| {
                sync::routes(
                    self.sync_store.clone(),
                    Arc::new(move |peer: &str, folder: Option<&str>| {
                        if let Some(e) = me3.upgrade() {
                            e.schedule_sync(folder.map(str::to_string), peer, Duration::from_millis(300));
                        }
                    }),
                )
            }),
        }
    }

    /// Closes the server and discovery and aborts in-flight sends (they end 'cancelled' and stay in
    /// the outbox, resumable). Resolves once those sends have settled. Idempotent.
    pub async fn stop(&self) {
        let _g = self.life.lock().await;
        let Some(r) = self.running.lock().unwrap().take() else { return };
        r.cancel.store(true, Ordering::SeqCst);
        let _ = r.shutdown.send(true);
        for t in r.tasks.lock().unwrap().drain(..) {
            t.abort();
        }
        self.sync_watchers.lock().unwrap().clear();
        for (_, t) in self.sync_debounce.lock().unwrap().drain() {
            t.abort();
        }
        let links = self.bt.links.lock().unwrap().take();
        if let Some(l) = links {
            l.stop();
        }
        let client = r.client.lock().unwrap().take();
        if let Some(c) = client {
            c.stop();
        }
        let reach = self.reach_mgr.lock().unwrap().take();
        if let Some(m) = reach {
            m.stop(false).await;
        }
        self.end_guest(false).await;
        self.room_end().await;
        if let Some(w) = self.watch_rooms.get() {
            w.stop().await;
        }
        let disc = self.ls.disc.lock().unwrap().take();
        if let Some(d) = disc {
            d.stop();
        }
        self.ls.rx.lock().unwrap().take();
        if let Some(h) = &r.hub {
            h.close().await;
        }
        if let Some(h) = &r.relay_hub {
            h.close().await;
        }
        r.discovery.stop();
        loop {
            let idle = self.inflight.idle.notified();
            if self.inflight.count.load(Ordering::SeqCst) == 0 {
                break;
            }
            idle.await;
        }
    }

    // ---- peers and trust ----------------------------------------------------------------------

    /// Current discovery peers, each marked trusted or not.
    pub fn peers(&self) -> Value {
        Value::Array(
            self.peers_raw()
                .iter()
                .map(|p| {
                    let mut v = p.to_json();
                    match self.trust_source.get(&p.announce.device_id) {
                        Some(t) => {
                            v["trusted"] = json!(true);
                            v["trustedAlias"] = json!(t.alias);
                        }
                        None => v["trusted"] = json!(false),
                    }
                    v
                })
                .collect(),
        )
    }

    /// Every device this one may send to: mesh members and manually paired devices, never itself.
    fn trusted_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = vec![];
        let mut push = |id: String| {
            if !ids.contains(&id) {
                ids.push(id);
            }
        };
        for d in self.trust.list() {
            push(d.device_id);
        }
        for m in self.mesh_members() {
            if let Some(id) = m.get("deviceId").and_then(Value::as_str) {
                push(id.into());
            }
        }
        ids.into_iter().filter(|id| *id != self.id.device_id && self.trust_source.is_trusted(id)).collect()
    }

    fn mesh_members(&self) -> Vec<Value> {
        let Some(m) = self.mesh() else { return vec![] };
        let c = m.current_json();
        c.pointer("/list/members").or_else(|| c.get("members")).and_then(Value::as_array).cloned().unwrap_or_default()
    }

    /// Resolves a unique prefix (>= 4 hex chars, case-insensitive) of a trusted device id.
    pub fn resolve_device_id(&self, query: &str) -> Result<String> {
        let q = query.to_lowercase();
        if !(4..=64).contains(&q.len()) || !q.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')) {
            return Err(unknown_device(query, "invalid", vec![]));
        }
        let matches: Vec<String> = self.trusted_ids().into_iter().filter(|id| id.starts_with(&q)).collect();
        match matches.len() {
            0 => Err(unknown_device(query, "unknown", vec![])),
            1 => Ok(matches.into_iter().next().unwrap()),
            _ => Err(unknown_device(query, "ambiguous", matches)),
        }
    }

    fn directory(&self) -> Vec<Value> {
        let Some(r) = self.running() else { return vec![] };
        let d = match &r.hub {
            Some(h) => h.directory(),
            None => r.client.lock().unwrap().as_ref().map(|c| c.directory()).unwrap_or(Value::Null),
        };
        d.as_array().cloned().unwrap_or_default()
    }

    fn client(&self) -> Option<HubClient> {
        self.running().and_then(|r| r.client.lock().unwrap().clone())
    }

    fn hub_online(&self) -> bool {
        self.client().is_some_and(|c| c.state() == "online")
    }

    /// How to reach `id` now: the LAN if discovery knows it (or one of its directory addresses
    /// answers), else the hub relay if it is online there, else held on the hub, else unreachable.
    async fn route(&self, id: &str) -> Route {
        let Some(r) = self.running() else { return Route::Unreachable };
        let mode = self.link_mode_of(id);
        let via_hub = self.mesh().is_some_and(|m| m.is_trusted(id)); // only mesh members go through the hub
        let dir = self.directory().into_iter().find(|d| d["deviceId"] == id);
        let mut peer = if mode == LinkMode::Bt { None } else { self.peer(id) };
        if peer.is_none() && mode != LinkMode::Bt {
            for a in dir.as_ref().and_then(|d| d["lanAddrs"].as_array().cloned()).unwrap_or_default() {
                let (Some(h), Some(p)) = (a["host"].as_str(), a["port"].as_u64()) else { continue };
                let _ = r.discovery.probe(h, p as u16, REPROBE_TIMEOUT).await;
                peer = self.peer(id);
                if peer.is_some() {
                    break;
                }
            }
        }
        if let Some(p) = peer {
            return Route::Lan(p.host, p.announce.port);
        }
        if mode != LinkMode::Wifi {
            if let Some(links) = self.bt_links() {
                let l = match links.link(id) {
                    Some(l) => Some(l),
                    None => links.ensure(id, Duration::from_millis(self.opts.bt.as_ref().and_then(|b| b["dialTimeoutMs"].as_u64()).unwrap_or(BT_DIAL_TIMEOUT_MS))).await,
                };
                if let Some((normal, priority)) = l.and_then(|l| l.ports()) {
                    return Route::Bt(normal, priority);
                }
            }
        }
        if mode != LinkMode::Bt && via_hub && self.hub_online() {
            return if dir.is_some_and(|d| d["online"] == true) { Route::Relay } else { Route::Held };
        }
        Route::Unreachable
    }

    fn target_of(&self, id: &str, route: &Route) -> Option<Target> {
        let t = self.trust_source.get(id)?;
        let (host, port) = match route {
            Route::Lan(h, p) => (h.clone(), *p),
            Route::Bt(p, _) => ("127.0.0.1".into(), *p),
            _ => (String::new(), 0),
        };
        Some(Target { device_id: id.into(), host, port, point: t.point().ok()? })
    }

    /// The transport for a route; None: the LAN transport the sender makes itself.
    fn transport_for(&self, route: &Route, to: &str, hold_bytes: u64) -> (Option<Arc<dyn Transport>>, Option<String>) {
        match route {
            Route::Lan(..) | Route::Bt(..) => (None, None),
            Route::Relay | Route::Held => match self.client() {
                Some(c) => (Some(Arc::new(RelayTransport::new(self.id.clone(), c, to, (*route == Route::Held).then_some(hold_bytes)))), None),
                None => (Some(Arc::new(Offline)), Some("no-route".into())),
            },
            Route::Unreachable => (Some(Arc::new(Offline)), Some("offline".into())),
        }
    }

    // ---- sending ------------------------------------------------------------------------------

    fn progress_cb(&self, device: &str, tag: Option<String>) -> Arc<dyn Fn(&str, u32, u64, u64) + Send + Sync> {
        let (me, device) = (self.me.clone(), device.to_string());
        Arc::new(move |sid: &str, file: u32, sent: u64, total: u64| {
            if let Some(e) = me.upgrade() {
                let mut v = json!({ "source": "sender", "type": "progress", "deviceId": device, "sessionId": sid, "fileId": file, "sent": sent, "total": total });
                if let Some(t) = &tag {
                    v["tag"] = json!(t);
                }
                e.emit(v);
            }
        })
    }

    fn emit_result(&self, r: &SendResult, tag: Option<&str>) {
        let mut v = json!({ "source": "sender", "type": "result" });
        if let Value::Object(m) = r.to_json() {
            v.as_object_mut().unwrap().extend(m);
        }
        if let Some(t) = tag {
            v["tag"] = json!(t);
        }
        self.emit(v);
    }

    /// Sends `items` to each device (unique trusted id prefixes) or to every trusted device present
    /// (`ids` None). A trusted device that is away fails 'offline' and waits in the outbox.
    pub async fn send(&self, ids: Option<Vec<String>>, items: Vec<SendItem>, o: SendFlags) -> Result<Vec<SendResult>> {
        let r = self.require_running()?;
        let ids: Vec<String> = match ids {
            None => {
                let mut present: HashSet<String> = r.discovery.peers().into_iter().map(|p| p.announce.device_id).filter(|id| self.link_mode_of(id) != LinkMode::Bt).collect();
                for d in self.directory() {
                    let id = d["deviceId"].as_str().unwrap_or_default();
                    if d["online"] == true && self.link_mode_of(id) != LinkMode::Bt {
                        present.insert(id.to_string());
                    }
                }
                present.extend(self.bt_linked());
                let ids: Vec<String> = self.trusted_ids().into_iter().filter(|id| present.contains(id)).collect();
                if ids.is_empty() {
                    return Ok(vec![]);
                }
                ids
            }
            Some(q) => q.iter().map(|x| self.resolve_device_id(x)).collect::<Result<_>>()?,
        };
        let _guard = self.track();
        let mut unique: Vec<String> = vec![];
        for id in &ids {
            if !unique.contains(id) {
                unique.push(id.clone());
            }
        }
        let mut routes: HashMap<String, Route> = HashMap::new();
        for id in &unique {
            routes.insert(id.clone(), self.route(id).await);
        }
        let opener = self.ref_opener();
        let options = |id: &str, route: &Route, hold: u64| {
            let (transport, fail_with) = self.transport_for(route, id, hold);
            SendOptions {
                outbox: Some(self.outbox.clone()),
                cancel: Some(r.cancel.clone()),
                on_progress: Some(self.progress_cb(id, o.tag.clone())),
                backup: o.backup,
                clipboard_files: o.clipboard_files,
                burn: o.burn,
                print: o.print,
                transport,
                fail_with,
                opener: opener.clone(),
                ..Default::default()
            }
        };
        let prepared = tokio::task::block_in_place(|| sender::prepare_items(&items, Some(&r.cancel), opener.as_deref()));
        let mut by_id: HashMap<String, SendResult> = HashMap::new();
        match prepared {
            Err(e) => {
                let cancelled = r.cancel.load(Ordering::SeqCst);
                for id in &unique {
                    by_id.insert(id.clone(), SendResult { device_id: id.clone(), status: if cancelled { "cancelled" } else { "failed" }, session_id: String::new(), error: if cancelled { None } else { Some(e.code()) } });
                }
            }
            Ok(p) => {
                let hold_bytes = estimate_hold_bytes(&p);
                let jobs = unique.iter().filter_map(|id| {
                    let route = routes[id].clone();
                    let t = self.target_of(id, &route)?;
                    let so = options(id, &route, hold_bytes);
                    let (id_arc, p) = (self.id.clone(), &p);
                    Some(async move { sender::send_prepared(id_arc, &t, p, &so).await })
                });
                let sent = futures_util::future::join_all(jobs).await;
                for mut res in sent {
                    // A LAN attempt that failed for a transient reason resumes the same session over
                    // the hub once; a relay that found the target gone leaves it on the hub instead.
                    let was = routes.get(&res.device_id).cloned();
                    let lan_hiccup = matches!(was, Some(Route::Lan(..) | Route::Bt(..))) && is_transient_error(res.error.as_deref());
                    let relay_gone = was == Some(Route::Relay) && res.error.as_deref() == Some("http-503 offline");
                    let member = self.mesh().is_some_and(|m| m.is_trusted(&res.device_id));
                    if res.status == "failed" && self.hub_online() && member && self.link_mode_of(&res.device_id) != LinkMode::Bt && (lan_hiccup || relay_gone) {
                        let online = self.directory().into_iter().any(|d| d["deviceId"] == res.device_id.as_str() && d["online"] == true);
                        let route = if online && !relay_gone { Route::Relay } else { Route::Held };
                        let hb = if route == Route::Held { hold_bytes } else { 0 };
                        if let Some(t) = self.target_of(&res.device_id, &route) {
                            let so = options(&res.device_id, &route, hb);
                            res = sender::send_prepared(self.id.clone(), &t, &p, &so).await;
                        }
                    }
                    by_id.insert(res.device_id.clone(), res);
                }
            }
        }
        let out: Vec<SendResult> = ids.iter().map(|id| by_id.get(id).cloned().unwrap_or(SendResult { device_id: id.clone(), status: "failed", session_id: String::new(), error: Some("offline".into()) })).collect();
        let mut seen = HashSet::new();
        for res in &out {
            if seen.insert(res.device_id.clone()) {
                self.emit_result(res, o.tag.as_deref());
            }
        }
        Ok(out)
    }

    /// Resumes every unfinished send in the outbox; entries whose device is not trusted or not
    /// reachable stay and are reported failed 'target-unresolved'.
    pub async fn resume_pending(&self) -> Result<Vec<SendResult>> {
        let r = self.require_running()?;
        let _guard = self.track();
        let (entries, corrupt) = self.scan_outbox();
        let mut routes: HashMap<String, Route> = HashMap::new();
        for e in &entries {
            let dev = e["target"]["deviceId"].as_str().unwrap_or_default().to_string();
            if !routes.contains_key(&dev) {
                let route = self.route(&dev).await;
                routes.insert(dev, route);
            }
        }
        let jobs = entries.into_iter().map(|e| {
            let sid = e["sessionId"].as_str().unwrap_or_default().to_string();
            let dev = e["target"]["deviceId"].as_str().unwrap_or_default().to_string();
            // held mode only for a fresh upload; a resumed entry goes live (relay) or over the LAN
            let route = match routes.get(&dev).cloned().unwrap_or(Route::Unreachable) {
                Route::Held => Route::Relay,
                x => x,
            };
            let r = r.clone();
            async move {
                let t = if route != Route::Unreachable { self.target_of(&dev, &route) } else { None };
                let Some(t) = t else { return SendResult { device_id: dev, status: "failed", session_id: sid, error: Some("target-unresolved".into()) } };
                let (transport, fail_with) = self.transport_for(&route, &dev, 0);
                let so = SendOptions { cancel: Some(r.cancel.clone()), on_progress: Some(self.progress_cb(&dev, None)), transport, fail_with, opener: self.ref_opener(), ..Default::default() };
                sender::resume_entry(self.id.clone(), &self.outbox, &sid, &t, &so).await
            }
        });
        let mut results = futures_util::future::join_all(jobs).await;
        for sid in corrupt {
            results.push(SendResult { device_id: String::new(), status: "failed", session_id: sid, error: Some("corrupt-entry".into()) });
        }
        for res in &results {
            self.emit_result(res, None);
        }
        Ok(results)
    }

    /// Valid outbox entries (oldest first) and the session ids of unreadable ones.
    fn scan_outbox(&self) -> (Vec<Value>, Vec<String>) {
        let entries = self.outbox.list();
        let good: HashSet<String> = entries.iter().filter_map(|e| e["sessionId"].as_str().map(str::to_string)).collect();
        let mut corrupt: Vec<String> = std::fs::read_dir(&self.outbox.dir)
            .map(|rd| rd.flatten().filter_map(|d| d.file_name().to_str().and_then(|n| n.strip_suffix(".json")).map(str::to_string)).collect())
            .unwrap_or_default();
        corrupt.retain(|s| s.len() == 22 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') && !good.contains(s));
        corrupt.sort();
        (entries, corrupt)
    }

    fn outbox_item(&self, e: &Value) -> Value {
        let files = e["manifest"]["files"].as_array().cloned().unwrap_or_default();
        let last = e.get("lastError").and_then(Value::as_str);
        let mut v = json!({
            "sessionId": e["sessionId"], "deviceId": e["target"]["deviceId"], "createdAt": e["createdAt"], "files": files.len(),
            "bytes": files.iter().map(|f| f["size"].as_f64().unwrap_or(0.0)).sum::<f64>(),
            "text": e["manifest"].get("text").is_some_and(|t| !t.is_null()),
            "waiting": last == Some("cancelled") || is_transient_error(last),
        });
        if let Some(l) = last {
            v["lastError"] = json!(l);
        }
        if let Some(t) = self.trust.get(e["target"]["deviceId"].as_str().unwrap_or_default()) {
            v["alias"] = json!(t.alias);
        }
        v["bytes"] = int_if_whole(v["bytes"].as_f64().unwrap_or(0.0));
        v["createdAt"] = int_if_whole(v["createdAt"].as_f64().unwrap_or(0.0));
        v
    }

    /// Unfinished sends, oldest first. Works without start().
    pub fn list_outbox(&self) -> Value {
        Value::Array(self.outbox.list().iter().map(|e| self.outbox_item(e)).collect())
    }

    /// Removes an unfinished send (`query` may be a unique prefix) and posts a best-effort cancel.
    pub async fn remove_outbox(&self, query: &str) -> Result<Value> {
        let entries = self.outbox.list();
        let sid_of = |e: &Value| e["sessionId"].as_str().unwrap_or_default().to_string();
        let exact: Vec<&Value> = entries.iter().filter(|e| sid_of(e) == query).collect();
        let matches: Vec<&Value> = if !exact.is_empty() { exact } else { entries.iter().filter(|e| !query.is_empty() && sid_of(e).starts_with(query)).collect() };
        if matches.is_empty() {
            return Err(unknown_outbox(query, "unknown", vec![]));
        }
        if matches.len() > 1 {
            return Err(unknown_outbox(query, "ambiguous", matches.iter().map(|e| sid_of(e)).collect()));
        }
        let e = matches[0].clone();
        let sid = sid_of(&e);
        if sender::is_session_active(&sid) {
            bail!("outbox entry {sid} is being sent right now; stop that send first");
        }
        self.outbox.remove(&sid).map_err(|x| anyhow!(x.code()))?;
        let dev = e["target"]["deviceId"].as_str().unwrap_or_default().to_string();
        let bt = self.bt_links().and_then(|l| l.link(&dev)).and_then(|l| l.ports());
        let (host, port) = match (self.peer(&dev).filter(|_| self.link_mode_of(&dev) != LinkMode::Bt), bt) {
            (Some(p), _) => (p.host.clone(), p.announce.port),
            (None, Some((n, _))) if e["target"]["host"].is_null() => ("127.0.0.1".to_string(), n),
            _ => (e["target"]["host"].as_str().unwrap_or_default().to_string(), e["target"]["port"].as_u64().unwrap_or(0) as u16),
        };
        let cancelled = if host.is_empty() || port == 0 {
            false
        } else {
            match sender::Lan::new(&self.id, &host, port, &dev, Duration::from_millis(5000)) {
                Ok(l) => sender::post_cancel_via(&(Arc::new(l) as Arc<dyn Transport>), &sid).await,
                Err(_) => false,
            }
        };
        Ok(json!({ "removed": self.outbox_item(&e), "cancelled": cancelled }))
    }

    // ---- pairing ------------------------------------------------------------------------------

    /// The device at host:port without trusting it: its id, its name and the pairing code.
    pub async fn pair_probe(&self, host: &str, port: f64) -> Result<Value> {
        let r = self.require_running()?;
        let port = check_port(port)?;
        let (device_id, _) = fetch_peer_cert(host, port, PAIR_TIMEOUT).await?;
        if device_id == self.id.device_id {
            bail!("pair: that is this device; you cannot pair with yourself");
        }
        let _ = r.discovery.probe(host, port, PAIR_TIMEOUT).await;
        let alias = r.discovery.peers().into_iter().find(|p| p.announce.device_id == device_id).map(|p| String::from_utf16_lossy(&p.announce.alias)).unwrap_or_else(|| host.to_string());
        let code = crate::trust::pairing_code(&self.id.device_id, &device_id);
        Ok(json!({ "deviceId": device_id, "alias": alias, "code": code }))
    }

    pub fn pairing_code(&self, device_id: &str) -> String {
        crate::trust::pairing_code(&self.id.device_id, device_id)
    }

    /// Trusts the device at host:port (`expect`: the device whose code the user checked).
    pub async fn pair_manual(&self, host: &str, port: f64, alias: &str, expect: Option<&str>) -> Result<Value> {
        let r = self.require_running()?;
        let port = check_port(port)?;
        let (device_id, der) = fetch_peer_cert(host, port, PAIR_TIMEOUT).await?;
        if device_id == self.id.device_id {
            bail!("pair: that is this device; you cannot pair with yourself");
        }
        if expect.is_some_and(|x| x != device_id) {
            bail!("pair: another device answered at that address than the one whose code you checked");
        }
        let point = crate::x509::parse_cert(&der).and_then(|(_, spki, _)| crate::x509::spki_point(spki))?;
        let pem = pem_encode("PUBLIC KEY", &crate::x509::spki_der(&point));
        r.discovery.probe(host, port, PAIR_TIMEOUT).await?;
        let peer = r.discovery.peers().into_iter().find(|p| p.announce.device_id == device_id);
        if !peer.is_some_and(|p| p.host == host && p.announce.port == port) {
            bail!("pair: {host}:{port} presented a different certificate on the second connection");
        }
        self.trust.add(&json!({ "deviceId": device_id, "alias": alias, "publicKeyPem": pem, "addedAt": now_ms() }))?;
        let mut manual: Vec<ManualAddr> = read_manual(&self.manual_file).into_iter().filter(|m| m.device_id != device_id).collect();
        manual.push(ManualAddr { device_id: device_id.clone(), host: host.into(), port });
        write_manual(&self.manual_file, &manual)?;
        Ok(self.trust.get(&device_id).map(|d| d.to_json()).unwrap_or(Value::Null))
    }

    /// A one-time link (10 min) a phone redeems to pair with this device.
    pub fn create_pair_link(&self) -> Result<Value> {
        self.require_running()?;
        let lan = self.lan_addrs(self.port());
        if lan.is_empty() {
            bail!("pair link: this device has no LAN address");
        }
        let link = self.pair_book.lock().unwrap().create(&self.id.device_id, &self.alias, &lan);
        Ok(json!({ "uri": crate::mesh::pair_link_uri(&link), "expiresAt": link.expires_at }))
    }

    pub fn end_pair_link(&self) {
        self.pair_book.lock().unwrap().clear();
    }

    /// This device's side of `POST /mesh/v1/pair`.
    fn on_pair(&self, peer: &str, body: &Value) -> (u16, Value) {
        let n = match crate::pairing::check_newcomer(peer, body) {
            Ok(n) if peer != self.id.device_id => n,
            Ok(_) => return (400, json!({ "error": "bad-request" })),
            Err(e) => return e,
        };
        let r = self.pair_book.lock().unwrap().consume(peer, &self.id.device_id, &n.proof);
        if r != Consume::Ok {
            return (403, json!({ "error": r.as_str() }));
        }
        if self.trust.add(&json!({ "deviceId": peer, "alias": n.alias, "publicKeyPem": n.public_key_pem, "addedAt": now_ms() })).is_err() {
            return (500, json!({ "error": "internal" }));
        }
        self.emit(json!({ "source": "pair", "type": "paired", "deviceId": peer, "alias": n.alias }));
        (200, json!({ "alias": self.alias }))
    }

    /// The phone side: redeems a pair link, then trusts its owner in turn.
    pub async fn pair_by_link(&self, uri: &str, alias: Option<&str>) -> Result<Value> {
        self.require_running()?;
        let link = crate::mesh::parse_pair_link_uri(uri.trim())?;
        let (owner, a) = crate::pairing::pair_by_link(&self.id, uri, alias.unwrap_or(&self.alias)).await?;
        self.pair_manual(&a.host, a.port as f64, &link.alias, Some(&owner)).await
    }

    // ---- the device view ----------------------------------------------------------------------

    /// Every device worth showing: mesh members, paired devices and LAN peers (never this one).
    pub fn devices(&self) -> Vec<Value> {
        let me = &self.id.device_id;
        let peers = self.peers_raw();
        let mut out: Vec<(String, Map<String, Value>)> = vec![];
        let dir = self.directory();
        let hub_online = self.hub_online();
        let dir_of = |id: &str| dir.iter().find(|d| d["deviceId"] == id).cloned();
        let bt = self.bt_linked();
        let reach = |id: &str, via_hub: bool| {
            let mode = self.link_mode_of(id);
            if mode != LinkMode::Bt && peers.iter().any(|p| p.announce.device_id == id) {
                "lan"
            } else if mode != LinkMode::Wifi && bt.iter().any(|b| b == id) {
                "bt"
            } else if mode != LinkMode::Bt && via_hub && hub_online && dir_of(id).is_some_and(|d| d["online"] == true) {
                "hub"
            } else {
                "offline"
            }
        };
        let dev = |id: &str, alias: &str, role: &str, trusted: bool, reach: &str| {
            let mut m = Map::new();
            m.insert("deviceId".into(), json!(id));
            m.insert("alias".into(), json!(alias));
            m.insert("role".into(), json!(role));
            m.insert("trusted".into(), json!(trusted));
            m.insert("reach".into(), json!(reach));
            m
        };
        for m in self.mesh_members() {
            let Some(id) = m.get("deviceId").and_then(Value::as_str) else { continue };
            if id == me {
                continue;
            }
            let role = if m.get("role").and_then(Value::as_str) == Some("hub") { "hub" } else { "member" };
            out.push((id.into(), dev(id, m.get("alias").and_then(Value::as_str).unwrap_or_default(), role, true, reach(id, true))));
        }
        for t in self.trust.list() {
            if t.device_id == *me || out.iter().any(|(k, _)| *k == t.device_id) || !self.trust_source.is_trusted(&t.device_id) {
                continue;
            }
            out.push((t.device_id.clone(), dev(&t.device_id, &t.alias, "paired", true, reach(&t.device_id, false))));
        }
        for p in &peers {
            let id = &p.announce.device_id;
            if id == me {
                continue;
            }
            if let Some((_, cur)) = out.iter_mut().find(|(k, _)| k == id) {
                cur.insert("deviceType".into(), json!(p.announce.device_type));
                cur.insert("lastSeen".into(), json!(p.last_seen));
                cur.insert("host".into(), json!(p.host));
            } else if !self.mesh().is_some_and(|m| m.is_revoked(id)) {
                let mut m = dev(id, &String::from_utf16_lossy(&p.announce.alias), "nearby", false, "lan");
                m.insert("deviceType".into(), json!(p.announce.device_type));
                m.insert("lastSeen".into(), json!(p.last_seen));
                m.insert("host".into(), json!(p.host));
                m.insert("port".into(), json!(p.announce.port));
                out.push((id.clone(), m));
            }
        }
        for (id, m) in out.iter_mut() {
            if !m.contains_key("lastSeen") {
                if let Some(ls) = dir_of(id).and_then(|d| d["lastSeen"].as_u64()).filter(|n| *n > 0) {
                    m.insert("lastSeen".into(), json!(ls));
                }
            }
        }
        for p in self.ls.disc.lock().unwrap().as_ref().map(|d| d.peers()).unwrap_or_default() {
            if out.iter().any(|(k, _)| *k == p.fingerprint) || p.fingerprint == *me {
                continue;
            }
            let mut m = dev(&p.fingerprint, &p.alias, "localsend", false, "lan");
            m.insert("deviceType".into(), json!(p.device_type.clone().unwrap_or_else(|| "mobile".into())));
            m.insert("lastSeen".into(), json!(p.last_seen));
            out.push((p.fingerprint.clone(), m));
        }
        out.into_iter().map(|(_, m)| Value::Object(m)).collect()
    }

    fn alias_of(&self, id: &str) -> Option<String> {
        self.devices().into_iter().find(|d| d["deviceId"] == id).and_then(|d| d["alias"].as_str().map(str::to_string))
    }

    /// Looks for a MeshDrop device at host:port (it shows up as nearby until paired).
    pub async fn add_nearby(&self, host: &str, port: u16) -> Result<()> {
        let r = self.require_running()?;
        r.discovery.probe(host, port, PAIR_TIMEOUT).await?;
        if let Some(p) = r.discovery.peers().into_iter().find(|x| x.host == host && x.announce.port == port) {
            let e = self.arc();
            tokio::spawn(async move { e.maybe_auto_resume(&p.announce.device_id).await });
        }
        Ok(())
    }

    /// Unpairs a manually paired device: trust, saved address, unfinished sends and sync partnership go.
    pub fn unpair(&self, query: &str) -> Result<()> {
        let id = self.resolve_device_id(query)?;
        if self.mesh().is_some_and(|m| m.is_trusted(&id)) {
            bail!("This device is in your mesh: remove it on the hub PC (More → Mesh → Revoke).");
        }
        self.trust.remove(&id)?;
        write_manual(&self.manual_file, &read_manual(&self.manual_file).into_iter().filter(|m| m.device_id != id).collect::<Vec<_>>())?;
        for o in self.outbox.list() {
            if o["target"]["deviceId"] == id.as_str() {
                let _ = self.outbox.remove(o["sessionId"].as_str().unwrap_or_default());
            }
        }
        let folders = self.sync_store.config();
        if folders.iter().any(|f| f.partners.contains(&id)) {
            let next: Vec<SyncFolderConfig> = folders.into_iter().map(|f| SyncFolderConfig { partners: f.partners.into_iter().filter(|p| *p != id).collect(), ..f }).collect();
            self.sync_store.set_config(&next)?;
        }
        Ok(())
    }

    /// Drops a device from the LAN peer table (still trusted; it reappears when seen).
    pub fn forget_peer(&self, id: &str) {
        if let Some(r) = self.running() {
            r.discovery.forget(id);
        }
    }

    /// Probes this device's /24 networks (or `subnets`) on the mesh port(s); how many new devices.
    pub async fn scan_subnet(&self, subnets: Option<Vec<String>>, ports: Option<Vec<u16>>, timeout_ms: Option<u64>, concurrency: Option<usize>) -> Result<usize> {
        let r = self.require_running()?;
        let ports = ports.unwrap_or_else(|| if r.port == DEFAULT_MESH_PORT { vec![DEFAULT_MESH_PORT] } else { vec![DEFAULT_MESH_PORT, r.port] });
        let mut hosts = vec![];
        for cidr in subnets.unwrap_or_else(default_subnets) {
            for h in expand_cidr(&cidr) {
                if hosts.len() < SCAN_MAX_ADDRESSES {
                    hosts.push(h);
                }
            }
        }
        let before: HashSet<String> = r.discovery.peers().into_iter().map(|p| p.announce.device_id).collect();
        let jobs: Vec<(String, u16)> = hosts.iter().flat_map(|h| ports.iter().map(move |p| (h.clone(), *p))).collect();
        let timeout = Duration::from_millis(timeout_ms.unwrap_or(400));
        let next = Arc::new(AtomicUsize::new(0));
        let jobs = Arc::new(jobs);
        let workers = (0..concurrency.unwrap_or(32).min(jobs.len())).map(|_| {
            let (next, jobs, d, r2) = (next.clone(), jobs.clone(), r.discovery.clone(), r.clone());
            let me = self.me.clone();
            async move {
                loop {
                    let still = me.upgrade().and_then(|e| e.running()).is_some_and(|cur| Arc::ptr_eq(&cur, &r2));
                    let i = next.fetch_add(1, Ordering::SeqCst);
                    if !still || i >= jobs.len() {
                        return;
                    }
                    let _ = d.probe(&jobs[i].0, jobs[i].1, timeout).await;
                }
            }
        });
        futures_util::future::join_all(workers).await;
        Ok(r.discovery.peers().into_iter().filter(|p| !before.contains(&p.announce.device_id) && p.announce.device_id != self.id.device_id).count())
    }

    // ---- auto-resume --------------------------------------------------------------------------

    /// A device showed up: resume its unfinished sends that ended by a pause or a transient failure.
    async fn maybe_auto_resume(&self, id: &str) {
        let Some(r) = self.running() else { return };
        if !r.serving || self.opts.auto_resume == Some(false) {
            return;
        }
        let last = self.last_auto_resume.lock().unwrap().get(id).copied().unwrap_or(0);
        if now_ms().saturating_sub(last) < AUTO_RESUME_INTERVAL_MS {
            return;
        }
        {
            let mut g = self.auto_resuming.lock().unwrap();
            if let Some(again) = g.get_mut(id) {
                *again = true;
                return;
            }
            g.insert(id.into(), false);
        }
        loop {
            self.auto_resuming.lock().unwrap().insert(id.into(), false);
            let resumed = self.auto_resume(&r, id).await;
            let again = self.auto_resuming.lock().unwrap().get(id).copied() == Some(true);
            let same = self.running().is_some_and(|c| Arc::ptr_eq(&c, &r));
            if resumed || !again || !same {
                break;
            }
        }
        self.auto_resuming.lock().unwrap().remove(id);
    }

    async fn auto_resume(&self, r: &Arc<Running>, id: &str) -> bool {
        let entries: Vec<Value> = self
            .outbox
            .list()
            .into_iter()
            .filter(|e| {
                let last = e.get("lastError").and_then(Value::as_str);
                e["target"]["deviceId"] == id && !sender::is_session_active(e["sessionId"].as_str().unwrap_or_default()) && last.is_some() && (last == Some("cancelled") || is_transient_error(last))
            })
            .collect();
        if entries.is_empty() {
            return false;
        }
        if self.trust_source.get(id).is_none() {
            return false;
        }
        let route = match self.route(id).await {
            Route::Unreachable => return false,
            Route::Held => Route::Relay,
            x => x,
        };
        let Some(t) = self.target_of(id, &route) else { return false };
        self.last_auto_resume.lock().unwrap().insert(id.into(), now_ms());
        let _guard = self.track();
        for e in entries {
            let (transport, fail_with) = self.transport_for(&route, id, 0);
            let so = SendOptions { cancel: Some(r.cancel.clone()), on_progress: Some(self.progress_cb(id, None)), transport, fail_with, opener: self.ref_opener(), ..Default::default() };
            let res = sender::resume_entry(self.id.clone(), &self.outbox, e["sessionId"].as_str().unwrap_or_default(), &t, &so).await;
            self.emit_result(&res, None);
        }
        true
    }

    // ---- receiver events ----------------------------------------------------------------------

    /// Receiver events go out as they are, except a finished photo backup: its files move to
    /// <backupDir>/<sender name>/ first and the event says `backup: true`.
    fn on_receiver_event(&self, e: Value) {
        let ty = e["type"].as_str().unwrap_or_default();
        let sid = e["sessionId"].as_str().unwrap_or_default().to_string();
        if ty == "offer" && e["manifest"]["backup"] == true {
            self.backup_sessions.lock().unwrap().insert(sid.clone(), e["from"].as_str().unwrap_or_default().into());
        }
        let backup = ty == "received" && self.backup_sessions.lock().unwrap().remove(&sid).is_some();
        let mut out = json!({ "source": "receiver" });
        if let Value::Object(m) = &e {
            out.as_object_mut().unwrap().extend(m.clone());
        }
        if backup && !self.opts.inbox_sink {
            let from = e["from"].as_str().unwrap_or_default();
            let alias = backup_folder_name(&self.alias_of(from).unwrap_or_else(|| from.chars().take(8).collect()));
            let files: Vec<Value> = e["files"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .map(|f| {
                    let p = f.as_str().unwrap_or_default();
                    let landed = (|| -> Result<PathBuf> {
                        let dir = crate::uploads::ensure_dir(&self.backup_dir(), &[alias.as_str()])?;
                        let name = Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        let to = crate::uploads::land(Path::new(p), &dir, &name)?;
                        Ok(to)
                    })();
                    match landed {
                        Ok(to) => json!(to.to_string_lossy()),
                        Err(_) => f.clone(),
                    }
                })
                .collect();
            out["files"] = Value::Array(files);
            out["backup"] = json!(true);
        }
        self.emit(out);
    }

    // ---- folder sync --------------------------------------------------------------------------

    pub fn sync_config(&self) -> Value {
        json!({ "folders": self.sync_store.config().iter().map(SyncFolderConfig::to_json).collect::<Vec<_>>() })
    }

    /// Adds or changes a synced folder (`previous`: renames an existing entry).
    pub fn sync_put(&self, name: Option<&str>, folder: &str, partners: &[String], previous: Option<&str>) -> Result<Value> {
        let f = crate::guest::js_trim(folder);
        let picked = self.sync_store.tree(f);
        if picked.is_none() && !Path::new(f).is_absolute() {
            bail!("Choose a folder (a full path).");
        }
        // a picked folder is the app's reference: not a path to compare or create
        let folder = if picked.is_some() { PathBuf::from(f) } else { normalize(Path::new(f)) };
        if folder == Path::new("/") || folder == normalize(&home_dir()) {
            bail!("Choose a dedicated folder for syncing, not your home folder.");
        }
        let overlaps = |x: &Path| folder == x || folder.starts_with(x) || x.starts_with(&folder);
        if overlaps(&normalize(&self.inbox_dir)) {
            bail!("The sync folder must be separate from the folder received files go to.");
        }
        let name = crate::guest::js_trim(&name.map(str::to_string).unwrap_or_else(|| sync::default_sync_name(&folder.to_string_lossy()))).to_string();
        if !sync::valid_sync_name(&name) {
            bail!("A sync name is 1–64 characters, without \"/\".");
        }
        let key = previous.unwrap_or(&name).to_string();
        let cfg = self.sync_store.config();
        let others: Vec<&SyncFolderConfig> = cfg.iter().filter(|x| x.name != key).collect();
        if others.iter().any(|x| x.name == name) {
            bail!("Another synced folder is already called \"{name}\".");
        }
        if others.iter().any(|x| overlaps(&normalize(Path::new(&x.folder)))) {
            bail!("That folder is inside (or holds) another synced folder.");
        }
        if others.len() >= sync::MAX_SYNC_FOLDERS {
            bail!("At most {} synced folders.", sync::MAX_SYNC_FOLDERS);
        }
        match &picked {
            Some(t) => tokio::task::block_in_place(|| t.check())?,
            None => std::fs::create_dir_all(&folder)?,
        }
        let saved = cfg.iter().find(|x| x.name == key).map(|x| x.partners.clone()).unwrap_or_default();
        let trusted: HashSet<String> = self.trusted_ids().into_iter().collect();
        let mut list: Vec<String> = vec![];
        for q in partners.iter().filter(|q| trusted.contains(*q) || !saved.contains(q)) {
            let id = self.resolve_device_id(q)?;
            if !list.contains(&id) {
                list.push(id);
            }
        }
        let entry = SyncFolderConfig { name: name.clone(), folder: folder.to_string_lossy().into_owned(), partners: list.clone() };
        let mut folders = cfg.clone();
        match folders.iter().position(|x| x.name == key) {
            Some(i) => folders[i] = entry.clone(),
            None => folders.push(entry.clone()),
        }
        self.sync_store.set_config(&folders)?;
        if previous.is_some_and(|p| p != name) {
            self.sync_store.forget(previous.unwrap());
        }
        self.restart_sync_watch();
        for p in &list {
            self.schedule_sync(Some(name.clone()), p, Duration::from_millis(500));
        }
        Ok(entry.to_json())
    }

    /// Stops syncing a folder (its files stay).
    pub fn sync_remove(&self, name: &str) -> Result<()> {
        let folders: Vec<SyncFolderConfig> = self.sync_store.config().into_iter().filter(|f| f.name != name).collect();
        self.sync_store.set_config(&folders)?;
        self.sync_store.forget(name);
        self.restart_sync_watch();
        Ok(())
    }

    /// Each folder and, per partner, whether it is on the LAN now and how its last round went.
    pub fn sync_status(&self) -> Value {
        let present: HashSet<String> = self.peers_raw().into_iter().map(|p| p.announce.device_id).collect();
        let devs = self.devices();
        let folders: Vec<Value> = self
            .sync_store
            .config()
            .iter()
            .map(|f| {
                let partners: Vec<Value> = f
                    .partners
                    .iter()
                    .map(|id| {
                        let key = format!("{}\0{id}", f.name);
                        let mut v = Map::new();
                        v.insert("deviceId".into(), json!(id));
                        if let Some(a) = devs.iter().find(|d| d["deviceId"] == id.as_str()).and_then(|d| d["alias"].as_str()) {
                            v.insert("alias".into(), json!(a));
                        }
                        v.insert("present".into(), json!(present.contains(id)));
                        v.insert("syncing".into(), json!(self.sync_runs.lock().unwrap().contains_key(&key)));
                        if let Some(l) = self.sync_last.lock().unwrap().get(&key) {
                            v.insert("last".into(), l.clone());
                        }
                        Value::Object(v)
                    })
                    .collect();
                json!({ "name": f.name, "folder": f.folder, "partners": partners })
            })
            .collect();
        json!({ "folders": folders })
    }

    /// Runs a round now with every partner on the LAN, for one folder or all of them.
    pub async fn sync_now(&self, name: Option<&str>) -> Result<()> {
        let r = self.require_running()?;
        let present: HashSet<String> = r.discovery.peers().into_iter().map(|p| p.announce.device_id).collect();
        let mut jobs = vec![];
        for f in self.sync_store.config() {
            if name.is_some_and(|n| n != f.name) {
                continue;
            }
            for p in &f.partners {
                if present.contains(p) {
                    jobs.push(self.run_sync(&f.name, p));
                }
            }
        }
        futures_util::future::join_all(jobs).await;
        Ok(())
    }

    fn sync_present(&self) {
        let present: HashSet<String> = self.peers_raw().into_iter().map(|p| p.announce.device_id).collect();
        for f in self.sync_store.config() {
            for p in &f.partners {
                if present.contains(p) {
                    tokio::spawn(self.run_sync(&f.name, p));
                }
            }
        }
    }

    /// Rounds with `partner` after `delay`: for folder `name`, or every folder shared with it.
    fn schedule_sync(&self, name: Option<String>, partner: &str, delay: Duration) {
        let (me, partner) = (self.me.clone(), partner.to_string());
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let Some(e) = me.upgrade() else { return };
            for f in e.sync_store.config() {
                if name.as_ref().is_none_or(|n| *n == f.name) && f.partners.contains(&partner) {
                    tokio::spawn(e.run_sync(&f.name, &partner));
                }
            }
        });
    }

    /// One round at a time per (folder, partner); a request during a round runs one more after it.
    fn run_sync(&self, name: &str, partner: &str) -> BoxFut<'static, ()> {
        let key = format!("{name}\0{partner}");
        let existing = self.sync_runs.lock().unwrap().get(&key).cloned();
        let mut rx = match existing {
            Some(rx) => {
                self.sync_again.lock().unwrap().insert(key);
                rx
            }
            None => {
                let (tx, rx) = tokio::sync::watch::channel(false);
                self.sync_runs.lock().unwrap().insert(key.clone(), rx.clone());
                let (e, name, partner) = (self.arc(), name.to_string(), partner.to_string());
                tokio::spawn(async move {
                    let _guard = e.track();
                    loop {
                        e.sync_again.lock().unwrap().remove(&key);
                        e.sync_once(&name, &partner).await;
                        if !(e.sync_again.lock().unwrap().contains(&key) && e.running().is_some()) {
                            break;
                        }
                    }
                    e.sync_runs.lock().unwrap().remove(&key);
                    let _ = tx.send(true);
                });
                rx
            }
        };
        Box::pin(async move {
            let _ = rx.wait_for(|done| *done).await;
        })
    }

    async fn sync_once(&self, name: &str, partner: &str) {
        let Some(r) = self.running() else { return };
        let Some(f) = self.sync_store.config().into_iter().find(|x| x.name == name) else { return };
        if !r.serving || !f.partners.iter().any(|p| p == partner) || !self.trust_source.is_trusted(partner) {
            return;
        }
        let Some(peer) = self.peer(partner) else { return }; // LAN only
        let alias = self.alias_of(partner).unwrap_or_else(|| partner.chars().take(8).collect());
        let key = format!("{name}\0{partner}");
        let transport: Arc<dyn Transport> = match sender::Lan::new(&self.id, &peer.host, peer.announce.port, partner, crate::tls::DEFAULT_CONNECT_TIMEOUT) {
            Ok(l) => Arc::new(l),
            Err(e) => {
                self.sync_failed(&key, name, partner, e.to_string());
                return;
            }
        };
        let o = sync::RoundOptions {
            folder: PathBuf::from(&f.folder),
            name: name.into(),
            store: self.sync_store.clone(),
            transport,
            self_id: self.id.device_id.clone(),
            partner: partner.into(),
            partner_alias: alias,
            cancel: Some(r.cancel.clone()),
            now: None,
        };
        match sync::sync_round(&o).await {
            Ok(res) => {
                let errors = res.errors.len();
                self.sync_last.lock().unwrap().insert(key, json!({ "at": now_ms(), "pulled": res.pulled, "deleted": res.deleted, "conflicts": res.conflicts, "errors": errors }));
                self.emit(json!({ "source": "sync", "type": "round", "folder": name, "partner": partner, "pulled": res.pulled, "deleted": res.deleted, "conflicts": res.conflicts, "errors": errors }));
                // no watcher on a picked folder: tell the partner of this device's own changes now
                if self.sync_store.tree(&f.folder).is_some() && (res.local_changed || res.pulled + res.deleted + res.conflicts > 0) {
                    self.poke(&peer, name).await;
                }
            }
            Err(e) => {
                if r.cancel.load(Ordering::SeqCst) {
                    return;
                }
                self.sync_failed(&key, name, partner, e.to_string());
            }
        }
    }

    fn sync_failed(&self, key: &str, name: &str, partner: &str, error: String) {
        self.sync_last.lock().unwrap().insert(key.into(), json!({ "at": now_ms(), "pulled": 0, "deleted": 0, "conflicts": 0, "errors": 0, "error": error }));
        self.emit(json!({ "source": "sync", "type": "error", "folder": name, "partner": partner, "error": error }));
    }

    /// Watches each folder: a local change pokes its partners (they pull), 2 s after the last change.
    fn restart_sync_watch(&self) {
        use notify::Watcher;
        self.sync_watchers.lock().unwrap().clear();
        for (_, t) in self.sync_debounce.lock().unwrap().drain() {
            t.abort();
        }
        let Some(r) = self.running() else { return };
        if !r.serving {
            return;
        }
        let rt = tokio::runtime::Handle::current();
        for f in self.sync_store.config().into_iter().filter(|f| Path::new(&f.folder).is_absolute()) {
            let (me, name, root) = (self.me.clone(), f.name.clone(), PathBuf::from(&f.folder));
            let root2 = root.clone();
            let rt = rt.clone();
            let w = notify::recommended_watcher(move |ev: notify::Result<notify::Event>| {
                let Ok(ev) = ev else { return };
                let all_ignored = !ev.paths.is_empty()
                    && ev.paths.iter().all(|p| p.strip_prefix(&root2).ok().map(|rel| rel.to_string_lossy().replace('\\', "/")).is_some_and(|rel| !rel.is_empty() && sync::ignored(&rel)));
                if all_ignored {
                    return;
                }
                let Some(e) = me.upgrade() else { return };
                let (me2, name2) = (e.me.clone(), name.clone());
                let _enter = rt.enter();
                let t = tokio::spawn(async move {
                    tokio::time::sleep(SYNC_DEBOUNCE).await;
                    if let Some(e) = me2.upgrade() {
                        e.poke_partners(&name2).await;
                    }
                });
                let old = e.sync_debounce.lock().unwrap().insert(name.clone(), t);
                if let Some(old) = old {
                    old.abort();
                }
            });
            if let Ok(mut w) = w {
                if w.watch(&root, notify::RecursiveMode::Recursive).is_ok() {
                    self.sync_watchers.lock().unwrap().push(w);
                }
            }
        }
    }

    async fn poke_partners(&self, name: &str) {
        let Some(f) = self.sync_store.config().into_iter().find(|x| x.name == name) else { return };
        for p in self.peers_raw() {
            if !f.partners.contains(&p.announce.device_id) {
                continue;
            }
            self.poke(&p, name).await;
        }
    }

    /// "I changed": the partner pulls soon.
    async fn poke(&self, p: &PeerInfo, name: &str) {
        if let Ok(l) = sender::Lan::new(&self.id, &p.host, p.announce.port, &p.announce.device_id, crate::tls::DEFAULT_CONNECT_TIMEOUT) {
            let _ = l.request("POST", &format!("/mesh/v1/sync/poke?f={}", crate::reach::form(name)), bytes::Bytes::new(), None, Duration::from_secs(10)).await;
        }
    }
}

/// Flags of `send`.
#[derive(Debug, Clone, Default)]
pub struct SendFlags {
    pub tag: Option<String>,
    pub backup: bool,
    pub clipboard_files: bool,
    pub burn: bool,
    pub print: bool,
}

/// `String(v)` of JavaScript for a JSON value.
fn js_string_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.as_f64().map(|f| int_if_whole(f).to_string()).unwrap_or_default(),
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Array(_) => v.as_array().unwrap().iter().map(|x| if x.is_null() { String::new() } else { js_string_of(x) }).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

fn int_if_whole(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9.007_199_254_740_992e15 {
        json!(n as i64)
    } else {
        json!(n)
    }
}

fn check_port(port: f64) -> Result<u16> {
    if port.fract() != 0.0 || !(1.0..=65535.0).contains(&port) {
        bail!("pair: invalid port {}", js_string_of(&json!(port)));
    }
    Ok(port as u16)
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

/// `path.resolve` for an absolute path: `.` and `..` folded, no trailing separator.
fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// Unpinned TLS 1.3 handshake without a client certificate: (device id, certificate DER).
async fn fetch_peer_cert(host: &str, port: u16, timeout: Duration) -> Result<(String, Vec<u8>)> {
    let fut = async {
        let tcp = tokio::net::TcpStream::connect((host, port)).await?;
        let name = rustls::pki_types::ServerName::try_from(host.to_string()).unwrap_or_else(|_| rustls::pki_types::ServerName::try_from("meshdrop").unwrap());
        let conn = tokio_rustls::TlsConnector::from(crate::tls::anonymous_client_config()?).connect(name, tcp).await?;
        let der = conn.get_ref().1.peer_certificates().and_then(|c| c.first()).map(|c| c.as_ref().to_vec()).filter(|d| !d.is_empty()).ok_or_else(|| anyhow!("pair: peer presented no certificate"))?;
        anyhow::Ok((device_id_of(&der), der))
    };
    match tokio::time::timeout(timeout, fut).await {
        Ok(r) => r,
        Err(_) => bail!("pair: {host}:{port} timed out after {} ms", timeout.as_millis()),
    }
}

/// Bytes a held session may store on the hub: ciphertext (plaintext + 16 per chunk) plus framing.
fn estimate_hold_bytes(p: &sender::Prepared) -> u64 {
    let (bytes, frames) = p.hold_shape();
    bytes + frames * HELD_FRAME_OVERHEAD + crate::chunk::CHUNK_SIZE as u64
}

fn jv(v: &Value) -> JVal {
    canonical::parse(&v.to_string()).expect("serde JSON parses")
}

fn sv(v: &JVal) -> Value {
    let mut t = String::new();
    canonical::stringify(v, &mut t);
    serde_json::from_str(&t).unwrap_or(Value::Null)
}

/// A relayed request's handler: the receiver answers it.
fn relay_handler(rx: Arc<Receiver>) -> crate::hub_client::Handler {
    Arc::new(move |peer, method, path, ctype, body| {
        let rx = rx.clone();
        Box::pin(async move { crate::relay_to_receiver(rx, peer, method, path, ctype, body).await })
    })
}

// ---- the mesh: hub, link, invites, joins, relays, recovery ---------------------------------------

impl Engine {
    fn root_pair(&self) -> Option<Arc<ring::signature::EcdsaKeyPair>> {
        let der = self.root_key.lock().unwrap().clone()?;
        crate::identity::key_from_pkcs8(&der).ok().map(Arc::new)
    }

    fn own_key_pem(&self) -> String {
        pem_encode("PUBLIC KEY", &crate::x509::spki_der(canonical::public_point(&self.id.key)))
    }

    fn make_hub(&self, root: Option<Arc<ring::signature::EcdsaKeyPair>>, members: Arc<MembershipStore>, port: u16) -> Arc<HubServer> {
        let mut o = HubServerOptions::new(self.id.clone(), members);
        o.root_key = root;
        o.invites = Some(self.invites.clone());
        o.held = Some(Arc::new(crate::held::HeldStore::new(self.home.join("hub").join("held"), self.opts.held_quota_bytes, self.opts.held_ttl_ms, system_clock())));
        let me = self.me.clone();
        o.hub_lan = Box::new(move || me.upgrade().map(|e| e.lan_addrs(port)).unwrap_or_default());
        let rs = self.relay_store.clone();
        o.relays = Some(Box::new(move || rs.current()));
        // requests for this very device while it has no link of its own here
        o.local = Some(relay_handler(Receiver::new(self.receiver_options(false))));
        o.ingress_http = Some(self.ingress_route());
        HubServer::new(o)
    }

    fn join_handler(&self, hub: Option<Arc<HubServer>>) -> JoinHandler {
        let mesh = self.mesh.clone();
        let me = self.me.clone();
        JoinHandler {
            id: self.id.clone(),
            invites: self.invites.clone(),
            members: Box::new(move || mesh.read().unwrap().clone()),
            hub: hub.map(|h| -> crate::pairing::HubSigner { Box::new(move |n: &crate::pairing::Newcomer| h.add_member(&n.device_id, &n.alias, &n.public_key_pem).map(|v| jv(&v))) }),
            manual_trust: self.trust.clone(),
            queued: Mutex::new(HashMap::new()),
            hub_client: Some(Box::new(move || me.upgrade().and_then(|e| e.client()))),
        }
    }

    /// `POST join`: an invite redeemed over the LAN.
    async fn on_join(&self, peer: &str, body: &Value) -> (u16, Value) {
        self.sync_invite();
        let Some(r) = self.running() else { return (404, json!({ "error": "not-found" })) };
        let res = r.join.handle(peer, body).await;
        if res.0 == 200 {
            self.mark_invite_used(); // single use, also across restarts
        }
        res
    }

    fn read_hub_addr(&self) -> Option<Addr> {
        let j: Value = serde_json::from_slice(&std::fs::read(self.home.join("hub-addr.json")).ok()?).ok()?;
        let (id, host, port) = (j["deviceId"].as_str()?, j["host"].as_str()?, j["port"].as_u64()?);
        let hub = self.mesh()?.hub().0;
        (id == hub).then(|| Addr { host: host.into(), port: port as u16 })
    }

    fn write_hub_addr(&self, device_id: &str, a: &Addr) {
        let _ = crate::trust::write_file_atomic(&self.home.join("hub-addr.json"), json!({ "deviceId": device_id, "host": a.host, "port": a.port }).to_string().as_bytes(), false);
    }

    /// Starts the link to the hub (the hub device links to itself over loopback).
    fn start_client(&self) {
        let Some(r) = self.running() else { return };
        let Some(members) = self.mesh() else { return };
        if !r.serving || r.client.lock().unwrap().is_some() {
            return;
        }
        let handler = relay_handler(Receiver::new(self.receiver_options(false)));
        let me = self.me.clone();
        let mut o = HubOptions::new(
            self.id.clone(),
            members,
            handler,
            Box::new(move |e| {
                if let Some(en) = me.upgrade() {
                    en.on_client_event(e);
                }
            }),
        );
        let port = r.port;
        let me = self.me.clone();
        o.lan_addrs = Box::new(move || me.upgrade().map(|e| e.lan_addrs(port)).unwrap_or_default());
        let is_hub = r.hub.is_some();
        let me = self.me.clone();
        o.hub_lan = Some(Box::new(move || {
            if is_hub {
                return Some(Addr { host: "127.0.0.1".into(), port });
            }
            let e = me.upgrade()?;
            let hub_id = e.mesh()?.hub().0;
            match e.peer(&hub_id) {
                Some(p) => Some(Addr { host: p.host, port: p.announce.port }),
                None => e.read_hub_addr(), // not announced: the address we last reached it at
            }
        }));
        if let Some(b) = &self.opts.hub_backoff_ms {
            if !b.is_empty() {
                o.backoff_ms = b.clone();
            }
        }
        let me = self.me.clone();
        o.relays = Some(Box::new(move || {
            let Some(l) = me.upgrade().and_then(|e| e.relay_list()) else { return vec![] };
            l["relays"].as_array().cloned().unwrap_or_default().iter().map(|r| (r["deviceId"].as_str().unwrap_or_default().to_string(), r["urls"].as_array().cloned().unwrap_or_default().iter().filter_map(|u| u.as_str().map(str::to_string)).collect())).collect()
        }));
        if let Some(ms) = self.opts.hub_failback_ms {
            o.failback = Duration::from_millis(ms);
        }
        if let Some(ms) = self.opts.hub_drain_ms {
            o.drain = Duration::from_millis(ms);
        }
        let client = HubClient::new(o);
        *r.client.lock().unwrap() = Some(client.clone());
        client.start();
    }

    fn mesh_event(&self, ty: &str, extra: Value) {
        let mut v = json!({ "source": "mesh", "type": ty });
        if let Value::Object(m) = extra {
            v.as_object_mut().unwrap().extend(m);
        }
        self.emit(v);
    }

    fn on_client_event(&self, e: Value) {
        match e["type"].as_str().unwrap_or_default() {
            "online" => {
                self.mesh_event("online", json!({}));
                self.last_invite_secret.lock().unwrap().clear(); // re-register with the (possibly new) hub
                self.sync_invite();
                if let (Some(r), Some(c)) = (self.running(), self.client()) {
                    tokio::spawn(async move { r.join.flush(&c).await });
                }
            }
            "offline" => self.mesh_event("offline", json!({})),
            "membership" => {
                let version = e["s"]["list"]["version"].clone();
                self.mesh_event("membership", json!({ "version": version }));
                if let Some(h) = self.running().and_then(|r| r.relay_hub.clone()) {
                    h.set_membership(&e["s"]); // a relay hub hands the main hub's lists on
                }
            }
            "relays" => self.on_relays(&e["s"]),
            "directory" => {
                self.mesh_event("directory", json!({}));
                for d in e["devices"].as_array().cloned().unwrap_or_default() {
                    if d["online"] == true {
                        if let Some(id) = d["deviceId"].as_str().map(str::to_string) {
                            let en = self.arc();
                            tokio::spawn(async move { en.maybe_auto_resume(&id).await });
                        }
                    }
                }
            }
            "revoked" => {
                let en = self.arc();
                tokio::spawn(async move { en.leave_mesh().await });
            }
            "invite-used" => {
                self.invites.lock().unwrap().mark_used(&self.id.device_id);
                self.mark_invite_used();
            }
            t @ ("held-delivered" | "held-failed") => {
                let mut extra = serde_json::Map::new();
                for k in ["to", "sessionId", "files", "status", "error"] {
                    if let Some(v) = e["m"].get(k).filter(|v| !v.is_null()) {
                        extra.insert(k.into(), v.clone());
                    }
                }
                self.mesh_event(t, Value::Object(extra));
            }
            _ => {}
        }
    }

    /// This device was revoked: drop the mesh state (the identity stays) and tell the app once.
    async fn leave_mesh(&self) {
        if self.mesh().is_none() {
            return;
        }
        if let Some(c) = self.running().and_then(|r| r.client.lock().unwrap().take()) {
            c.stop();
        }
        *self.mesh.write().unwrap() = None;
        let _ = std::fs::remove_dir_all(self.home.join("mesh"));
        self.mesh_event("revoked", json!({}));
    }

    /// While the hub is unreachable, a peer with a newer list version shares it over the LAN.
    async fn maybe_pull(&self, p: &PeerInfo) {
        if !self.running().is_some_and(|r| r.serving) {
            return;
        }
        let Some(mesh) = self.mesh() else { return };
        if self.hub_online() {
            return;
        }
        {
            let mut lp = self.last_pull.lock().unwrap();
            if now_ms().saturating_sub(lp.get(&p.announce.device_id).copied().unwrap_or(0)) < PULL_INTERVAL_MS {
                return;
            }
            lp.insert(p.announce.device_id.clone(), now_ms());
        }
        if let Ok("updated") = crate::pairing::pull_membership(&self.id, &mesh, &p.announce.device_id, &p.host, p.announce.port).await {
            self.mesh_event("membership", json!({ "version": mesh.version() as u64 }));
            if mesh.is_revoked(&self.id.device_id) {
                self.leave_mesh().await;
            }
        }
    }

    fn read_invite(&self) -> Option<Value> {
        let j: Value = serde_json::from_slice(&std::fs::read(self.home.join("invite.json")).ok()?).ok()?;
        (j["secret"].is_string() && j["expiresAt"].is_number()).then_some(j)
    }

    /// The invite in invite.json was redeemed: it must never be registered again.
    fn mark_invite_used(&self) {
        let Some(mut cur) = self.read_invite() else { return };
        // a group invite counts its uses in the invite book; one redemption does not end it
        if cur["used"] != true && cur["uses"].as_f64().unwrap_or(1.0) <= 1.0 {
            cur["used"] = json!(true);
            let _ = crate::trust::write_file_atomic(&self.home.join("invite.json"), cur.to_string().as_bytes(), false);
        }
    }

    /// Registers an invite written by another process on this home, with its remaining lifetime.
    fn sync_invite(&self) {
        let Some(mesh) = self.mesh() else { return };
        let Some(j) = self.read_invite() else { return };
        let secret = j["secret"].as_str().unwrap_or_default().to_string();
        let expires = j["expiresAt"].as_f64().unwrap_or(0.0);
        if j["used"] == true || now_ms() as f64 >= expires || *self.last_invite_secret.lock().unwrap() == secret {
            return;
        }
        let Ok(raw) = base64::Engine::decode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, secret.trim_end_matches('=')) else { return };
        if raw.len() != 16 {
            return;
        }
        *self.last_invite_secret.lock().unwrap() = secret;
        let uses = j["uses"].as_f64().unwrap_or(1.0);
        let invite = crate::mesh::Invite { secret: raw, inviter: self.id.device_id.clone(), mesh: crate::pairing::mesh_id(&mesh.anchor), lan: vec![], hub_urls: vec![], expires_at: expires as u64 };
        let _ = self.invites.lock().unwrap().register(&invite, expires - now_ms() as f64, uses);
        if let Some(c) = self.client() {
            c.register_invite(&invite, uses as u32);
        }
    }

    /// A join run by another process on this home: load the new mesh and link to the hub.
    fn pick_up_mesh(&self) {
        if self.mesh().is_some() || !self.home.join("mesh").join("membership.json").exists() {
            return;
        }
        if let Ok(Some(m)) = MembershipStore::load(&self.home) {
            let version = m.version() as u64;
            *self.mesh.write().unwrap() = Some(Arc::new(m));
            self.mesh_event("joined", json!({ "version": version }));
            self.start_client();
        }
    }

    async fn finish_pending_join(&self) {
        if self.mesh().is_some() || !self.home.join("mesh-pending.json").exists() {
            return;
        }
        if let Ok(m) = crate::pairing::complete_join(&self.id, &self.home).await {
            let version = m.version() as u64;
            *self.mesh.write().unwrap() = Some(Arc::new(m));
            self.mesh_event("joined", json!({ "version": version }));
            self.start_client();
        }
    }

    /// Hub administration asked for by another process on this home (`meshdrop hub revoke`):
    /// <home>/hub/requests/<id>.json, answered in <id>.done.json.
    async fn apply_hub_requests(&self) {
        if !self.running().is_some_and(|r| r.hub.is_some()) {
            return;
        }
        let dir = self.home.join("hub").join("requests");
        let Ok(rd) = std::fs::read_dir(&dir) else { return };
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            let Some(id) = n.strip_suffix(".json").filter(|id| !id.ends_with(".done") && (8..=32).contains(&id.len()) && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')) else { continue };
            let id = id.to_string();
            let file = dir.join(&n);
            let req: Value = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
            let result = match (req["op"].as_str(), req["prefix"].as_str(), req["relays"].as_array()) {
                (Some("relays"), _, Some(raw)) => match self.resolve_relays(raw).and_then(|rs| self.relays_set(&rs)) {
                    Ok(rs) => json!({ "ok": true, "relays": rs.len() }),
                    Err(e) => json!({ "ok": false, "error": e.to_string() }),
                },
                (Some("revoke"), Some(prefix), _) => match self.revoke(prefix).await {
                    Ok(s) => json!({ "ok": true, "version": s["list"]["version"] }),
                    Err(e) => json!({ "ok": false, "error": e.to_string() }),
                },
                _ => json!({ "ok": false, "error": "bad request" }),
            };
            let _ = std::fs::remove_file(&file);
            let _ = crate::trust::write_file_atomic(&dir.join(format!("{id}.done.json")), result.to_string().as_bytes(), false);
        }
    }

    /// Hub URLs must be wss://; ws:// to this machine only when allowed (tests, local tunnels).
    fn check_hub_urls(&self, urls: &[String]) -> Result<()> {
        for u in urls {
            let bad = || anyhow!("invalid hub URL {}: expected wss://…", json!(u));
            let p = url::Url::parse(u).map_err(|_| bad())?;
            let loopback = matches!(p.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
            if p.scheme() == "wss" && u.len() <= 512 {
                continue;
            }
            if p.scheme() == "ws" && loopback && self.opts.allow_loopback_hub_urls {
                continue;
            }
            return Err(bad());
        }
        Ok(())
    }

    /// Makes this device the hub of a new mesh (root key + list v1). Call before start().
    pub fn hub_init(&self, urls: &[String]) -> Result<Value> {
        self.check_hub_urls(urls)?;
        if self.running().is_some() {
            bail!("hub init: stop the engine first");
        }
        if self.mesh().is_some() || crate::rootkey::has_root_key(&self.home) {
            bail!("hub init: this device is already in a mesh");
        }
        let der = crate::rootkey::load_or_create_root_key(&self.home)?;
        let root = crate::identity::key_from_pkcs8(&der)?;
        let anchor = canonical::public_point(&root).to_vec();
        let now = now_ms();
        let list = json!({
            "v": 1, "mesh": crate::pairing::mesh_id(&anchor), "version": 1, "issuedAt": now,
            "hub": { "deviceId": self.id.device_id, "urls": urls },
            "members": [{ "deviceId": self.id.device_id, "alias": self.alias, "publicKeyPem": self.own_key_pem(), "role": "hub", "addedAt": now }],
            "revoked": [],
        });
        let s = crate::mesh::sign_list(&jv(&list), &root)?;
        let store = MembershipStore::init(&self.home, &anchor, &s)?;
        *self.mesh.write().unwrap() = Some(Arc::new(store));
        *self.root_key.lock().unwrap() = Some(der);
        Ok(sv(&s))
    }

    fn require_hub(&self) -> Result<Arc<HubServer>> {
        self.running().and_then(|r| r.hub.clone()).ok_or_else(|| anyhow!("this device is not a running hub"))
    }

    /// Hub only: the public wss:// URLs devices use to reach the hub from outside the LAN.
    pub fn set_hub_urls(&self, urls: &[String]) -> Result<Value> {
        self.check_hub_urls(urls)?;
        self.require_hub()?.set_urls(urls)
    }

    /// The hub's loopback ingress port (for tunnels), 0 if this is not a running hub.
    pub fn hub_ingress_port(&self) -> u16 {
        self.running().map(|r| r.ingress_port).unwrap_or(0)
    }

    pub fn hub_directory(&self) -> Value {
        Value::Array(self.directory())
    }

    /// A QR invite: single use for 5 min, or with `group` one QR for up to 20 devices for 15 min.
    pub fn create_invite(&self, group: bool) -> Result<Value> {
        let Some(mesh) = self.mesh() else { bail!("invite: this device is not in a mesh (run `meshdrop hub init` or join one)") };
        let (_, urls) = mesh.hub();
        let uses = if group { INVITE_GROUP_USES } else { 1 };
        let invite = self.invites.lock().unwrap().create(&self.id.device_id, &crate::pairing::mesh_id(&mesh.anchor), &self.lan_addrs(self.port()), &urls, uses as f64);
        let secret = base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, &invite.secret);
        crate::trust::write_file_atomic(&self.home.join("invite.json"), json!({ "secret": secret, "expiresAt": invite.expires_at, "used": false, "uses": uses }).to_string().as_bytes(), false)?;
        *self.last_invite_secret.lock().unwrap() = secret;
        if let Some(c) = self.client() {
            c.register_invite(&invite, uses);
        }
        let lan: Vec<Value> = invite.lan.iter().map(|a| json!({ "host": a.host, "port": a.port })).collect();
        Ok(json!({
            "invite": { "inviter": invite.inviter, "mesh": invite.mesh, "lan": lan, "hubUrls": invite.hub_urls, "expiresAt": invite.expires_at },
            "uri": crate::mesh::invite_uri(&invite),
        }))
    }

    /// Redeems a QR invite: over the LAN if it has addresses, else (or if that fails) through the hub.
    pub async fn join(&self, uri: &str, alias: Option<&str>) -> Result<&'static str> {
        if self.mesh().is_some() {
            bail!("join: this device is already in a mesh");
        }
        let invite = crate::mesh::parse_invite_uri(uri)?;
        let name = alias.unwrap_or(&self.alias).to_string();
        let lan = async {
            if invite.lan.is_empty() {
                bail!("no LAN address");
            }
            crate::pairing::join_via_lan(&self.id, uri, &name, &self.home).await
        };
        let status = match lan.await {
            Ok(crate::pairing::Joined::Member) => {
                // the inviter answered at this address; if it is the hub, remember where it lives
                if let (Some(a), Ok(Some(m))) = (invite.lan.first(), MembershipStore::load(&self.home)) {
                    if m.hub().0 == invite.inviter {
                        self.write_hub_addr(&invite.inviter, a);
                    }
                }
                "member"
            }
            Ok(crate::pairing::Joined::Provisional) => "provisional",
            Err(e) => {
                if invite.hub_urls.is_empty() || e.to_string().starts_with("join refused") {
                    return Err(e);
                }
                crate::hub_client::join_via_hub(&self.id, uri, &name, &self.home).await?;
                "member"
            }
        };
        if status == "member" {
            let m = MembershipStore::load(&self.home)?.map(Arc::new);
            let version = m.as_ref().map(|m| m.version() as u64).unwrap_or(0);
            *self.mesh.write().unwrap() = m;
            self.mesh_event("joined", json!({ "version": version }));
            self.start_client();
        }
        Ok(status)
    }

    /// The devices in this mesh (empty if none).
    pub fn members(&self) -> Value {
        Value::Array(self.mesh_members())
    }

    /// Hub only: removes a device (unique id prefix) from the mesh for good.
    pub async fn revoke(&self, prefix: &str) -> Result<Value> {
        let hub = self.require_hub()?;
        let q = prefix.to_lowercase();
        if !(4..=64).contains(&q.len()) || !q.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')) {
            return Err(unknown_device(prefix, "invalid", vec![]));
        }
        let matches: Vec<String> = self.mesh_members().iter().filter_map(|m| m["deviceId"].as_str().map(str::to_string)).filter(|id| id.starts_with(&q)).collect();
        match matches.len() {
            0 => Err(unknown_device(prefix, "unknown", vec![])),
            1 => hub.revoke(&matches[0]).await,
            _ => Err(unknown_device(prefix, "ambiguous", matches)),
        }
    }

    /// The verified relay list for this mesh (None: none).
    fn relay_list(&self) -> Option<Value> {
        let m = self.mesh()?;
        self.relay_store.list(&m.anchor, &crate::pairing::mesh_id(&m.anchor))
    }

    fn is_named_relay(&self) -> bool {
        self.relay_list().is_some_and(|l| l["relays"].as_array().is_some_and(|a| a.iter().any(|r| r["deviceId"] == self.id.device_id.as_str())))
    }

    /// A relay list from a hub: kept if newer; a device newly named (or no longer named) a relay
    /// restarts its servers.
    fn on_relays(&self, s: &Value) {
        let Some(m) = self.mesh() else { return };
        let was = self.is_named_relay();
        if self.relay_store.accept(s, &m.anchor, &crate::pairing::mesh_id(&m.anchor)).ok() != Some("updated") {
            return;
        }
        if let (Some(h), Some(cur)) = (self.running().and_then(|r| r.relay_hub.clone()), self.relay_store.current()) {
            h.push_relays(&cur);
        }
        self.mesh_event("relays", json!({}));
        if was != self.is_named_relay() && self.running().is_some() {
            let e = self.arc();
            tokio::spawn(async move {
                e.stop().await;
                let _ = e.start().await;
            });
        }
    }

    /// The relay hubs of this mesh, with their names.
    pub fn relays(&self) -> Vec<Value> {
        let members = self.mesh_members();
        self.relay_list()
            .and_then(|l| l["relays"].as_array().cloned())
            .unwrap_or_default()
            .iter()
            .map(|r| {
                let id = r["deviceId"].as_str().unwrap_or_default();
                let alias = members.iter().find(|m| m["deviceId"] == id).and_then(|m| m["alias"].as_str().map(str::to_string)).unwrap_or_else(|| id.chars().take(8).collect());
                json!({ "deviceId": id, "alias": alias, "urls": r["urls"] })
            })
            .collect()
    }

    /// Main hub only: names the members that run a relay hub, each with its public address(es).
    pub fn relays_set(&self, relays: &[(String, Vec<String>)]) -> Result<Vec<Value>> {
        let m = self.mesh();
        let root = self.root_pair();
        let (Some(m), Some(root)) = (m, root) else { bail!("Relay hubs are set on the main hub.") };
        if m.hub().0 != self.id.device_id {
            bail!("Relay hubs are set on the main hub.");
        }
        let members = self.mesh_members();
        for (id, urls) in relays {
            if *id == self.id.device_id {
                bail!("The main hub cannot also be a relay hub.");
            }
            if !members.iter().any(|x| x["deviceId"] == id.as_str()) {
                bail!("A relay hub must be a member of the mesh.");
            }
            if urls.is_empty() {
                bail!("Enter the relay hub's public wss:// address.");
            }
            self.check_hub_urls(urls)?;
        }
        let mesh_id = crate::pairing::mesh_id(&m.anchor);
        let version = self.relay_list().and_then(|l| l["version"].as_u64()).unwrap_or(0) + 1;
        let list: Vec<Value> = relays.iter().map(|(id, urls)| json!({ "deviceId": id, "urls": urls })).collect();
        let s = crate::relays::sign(&json!({ "v": 1, "mesh": mesh_id, "version": version, "issuedAt": now_ms(), "relays": list }), &root)?;
        self.relay_store.accept(&s, &m.anchor, &mesh_id)?;
        if let Some(h) = self.running().and_then(|r| r.hub.clone()) {
            h.push_relays(&s);
        }
        self.mesh_event("relays", json!({}));
        Ok(self.relays())
    }

    /// [{prefix, url}] from the CLI: each prefix must name exactly one member.
    pub fn resolve_relays(&self, raw: &[Value]) -> Result<Vec<(String, Vec<String>)>> {
        let members: Vec<String> = self.mesh_members().iter().filter_map(|m| m["deviceId"].as_str().map(str::to_string)).collect();
        let mut out: Vec<(String, Vec<String>)> = vec![];
        for r in raw {
            let (Some(prefix), Some(url)) = (r["prefix"].as_str(), r["url"].as_str()) else { bail!("bad relay") };
            let ids: Vec<&String> = members.iter().filter(|id| id.starts_with(prefix)).collect();
            if ids.len() != 1 {
                bail!("relay: \"{prefix}\" names {} members", ids.len());
            }
            match out.iter_mut().find(|(id, _)| id == ids[0]) {
                Some((_, urls)) => urls.push(url.into()),
                None => out.push((ids[0].clone(), vec![url.into()])),
            }
        }
        Ok(out)
    }

    pub fn hub_status(&self) -> Value {
        let Some(m) = self.mesh() else {
            let pending = self.home.join("mesh-pending.json").exists();
            return json!({ "role": if pending { "provisional" } else { "none" }, "online": false, "version": 0, "members": 0, "hubId": null, "urls": [] });
        };
        let (hub_id, urls) = m.hub();
        let is_hub = self.root_key.lock().unwrap().is_some() && hub_id == self.id.device_id;
        let r = self.running();
        let linked = if is_hub {
            json!("main")
        } else {
            match self.client().and_then(|c| c.linked_hub()) {
                None => Value::Null,
                Some(l) => json!(if l == hub_id { "main" } else { "relay" }),
            }
        };
        json!({
            "role": if is_hub { "hub" } else { "member" },
            "online": if is_hub { r.as_ref().is_some_and(|r| r.hub.is_some()) } else { self.hub_online() },
            "version": m.version() as u64,
            "members": self.mesh_members().len(),
            "hubId": hub_id,
            "urls": urls,
            "linkedTo": linked,
            "relayHub": r.as_ref().is_some_and(|r| r.relay_hub.is_some()),
        })
    }

    /// Hub only: the root key and current list, encrypted with `passphrase`.
    pub fn export_recovery(&self, passphrase: &str) -> Result<String> {
        let der = self.root_key.lock().unwrap().clone();
        let (Some(der), Some(m)) = (der, self.mesh()) else { bail!("recovery: this device is not a hub") };
        crate::recovery::export(&pem_encode("PRIVATE KEY", &der), &m.current(), passphrase, None)
    }

    /// Restores a mesh on a fresh home: this device becomes the hub, the old hub is revoked, and the
    /// list is re-signed with a higher version. Call before start().
    pub fn import_recovery(&self, text: &str, passphrase: &str) -> Result<Value> {
        if self.running().is_some() {
            bail!("recovery: stop the engine first");
        }
        if self.mesh().is_some() || crate::rootkey::has_root_key(&self.home) {
            bail!("recovery: this device is already in a mesh");
        }
        let (pem, signed) = crate::recovery::import(text, passphrase, false)?;
        let der = crate::identity::pem_decode("PRIVATE KEY", &pem)?;
        let root = crate::identity::key_from_pkcs8(&der)?;
        let old = sv(&signed)["list"].clone();
        let me = self.id.device_id.as_str();
        let now = now_ms();
        let old_hub = old["hub"]["deviceId"].as_str().unwrap_or_default().to_string();
        let mut revoked: Vec<Value> = old["revoked"].as_array().cloned().unwrap_or_default();
        if old_hub != me && !revoked.iter().any(|x| x["deviceId"] == old_hub.as_str()) {
            revoked.push(json!({ "deviceId": old_hub, "revokedAt": now }));
        } else {
            revoked.retain(|x| x["deviceId"] != me);
        }
        let mut members: Vec<Value> = old["members"].as_array().cloned().unwrap_or_default().into_iter().filter(|m| m["deviceId"] != old_hub.as_str() && m["deviceId"] != me).collect();
        members.push(json!({ "deviceId": me, "alias": self.alias, "publicKeyPem": self.own_key_pem(), "role": "hub", "addedAt": now }));
        let mut list = old.clone();
        list["version"] = json!(old["version"].as_u64().unwrap_or(0) + 1);
        list["issuedAt"] = json!(now);
        list["hub"] = json!({ "deviceId": me, "urls": old["hub"]["urls"] });
        list["members"] = Value::Array(members);
        list["revoked"] = Value::Array(revoked);
        let s = crate::mesh::sign_list(&jv(&list), &root)?;
        crate::rootkey::save_root_key(&self.home, &der)?;
        let anchor = canonical::public_point(&root).to_vec();
        let store = MembershipStore::init(&self.home, &anchor, &s)?;
        *self.mesh.write().unwrap() = Some(Arc::new(store));
        *self.root_key.lock().unwrap() = Some(der);
        Ok(sv(&s))
    }
}

/// The mesh HTTPS server until `stop`: open connections end too (closeAllConnections).
// ---- LAN guests (M5a), rooms (M11), watch parties (M12) and internet links (M5b, M9b) ------------

fn random_id() -> String {
    let mut b = [0u8; 9];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut b).expect("random");
    base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, b)
}

fn bracket(host: &str) -> String {
    if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_string()
    }
}

fn link_err(e: crate::links::LinkError) -> anyhow::Error {
    anyhow!("{}", e.code)
}

fn watch_err(e: crate::watch::WatchError) -> anyhow::Error {
    anyhow::Error::new(NamedError { name: "WatchError", message: e.code.clone(), data: json!({ "status": e.status, "code": e.code }) })
}

impl Engine {
    fn guest_server(&self) -> Arc<crate::guest::GuestServer> {
        let (g1, g2, g3) = (self.guest.clone(), self.guest.clone(), self.guest.clone());
        let alias = self.alias.clone();
        let me = self.me.clone();
        let me2 = self.me.clone();
        crate::guest::GuestServer::new(crate::guest::GuestServerOptions {
            book: self.guest.book.clone(),
            uploads: Box::new(move || g1.uploads.lock().unwrap().clone()),
            shared: Box::new(move || g2.shared.lock().unwrap().clone()),
            alias: Box::new(move || alias.clone()),
            page: crate::guest::GUEST_PAGE,
            room_page: crate::guest::ROOM_PAGE,
            on_claim: Some(Box::new(move || {
                let me = me.clone();
                Box::pin(async move {
                    if let Some(e) = me.upgrade() {
                        e.emit(json!({ "source": "guest", "type": "opened" }));
                        e.flush_events().await;
                    }
                })
            })),
            flush: Some(Box::new(move || {
                let me = me2.clone();
                Box::pin(async move {
                    if let Some(e) = me.upgrade() {
                        e.flush_events().await;
                    }
                })
            })),
            room: Some(Box::new(move || g3.room.lock().unwrap().clone().filter(|r| r.live()))),
            watch: Some(self.watch_route()),
        })
    }

    fn watch(&self) -> Arc<crate::watch::WatchRooms> {
        self.watch_rooms.get_or_init(|| crate::watch::WatchRooms::new(self.home.join("watch"))).clone()
    }

    fn watch_route(&self) -> crate::guest::Route {
        let h = self.watch_handler.get_or_init(|| crate::watch::WatchHandler::new(self.watch(), crate::pages::WATCH_PAGE)).clone();
        Arc::new(move |req| {
            let h = h.clone();
            Box::pin(async move { h.handle(req).await })
        })
    }

    fn links(&self) -> Arc<crate::links::LinkStore> {
        self.link_store.get_or_init(|| crate::links::LinkStore::new(self.home.join("hub").join("links"), self.opts.link_quota_bytes, None)).clone()
    }

    fn link_upload_store(&self, id: &str) -> Arc<crate::guest::GuestUploads> {
        let mut m = self.link_uploads.lock().unwrap();
        if let Some(u) = m.get(id) {
            return u.clone();
        }
        let (me, link) = (self.me.clone(), id.to_string());
        let u = crate::guest::GuestUploads::new(
            self.home.join("link-partial").join(id),
            self.inbox.clone(),
            Box::new(move |ev| {
                if let Some(e) = me.upgrade() {
                    e.on_guest(ev, Some(&link));
                }
            }),
        );
        m.insert(id.to_string(), u.clone());
        u
    }

    /// The hub's internet ingress: watch parties, then internet links.
    fn ingress_route(&self) -> crate::guest::Route {
        let watch = self.watch_route();
        let me = self.me.clone();
        let links = crate::links::LinkHandler::new(self.links(), Arc::new(move |id: &str| me.upgrade().map(|e| e.link_upload_store(id))), crate::pages::LINK_PAGE);
        Arc::new(move |req| {
            let (watch, links) = (watch.clone(), links.clone());
            Box::pin(async move {
                match watch(req).await {
                    Ok(r) => Ok(r),
                    Err(req) => links.handle(req).await,
                }
            })
        })
    }

    fn guest_host(&self) -> String {
        let r = self.running();
        self.lan_addrs(r.map(|r| r.port).unwrap_or(0)).first().map(|a| a.host.clone()).unwrap_or_else(|| "127.0.0.1".into())
    }

    fn on_guest(&self, ev: Value, link: Option<&str>) {
        let pass = |ty: &str, keys: &[&str]| {
            let mut v = json!({ "source": "guest", "type": ty });
            for k in keys {
                if let Some(x) = ev.get(*k).filter(|x| !x.is_null()) {
                    v[*k] = x.clone();
                }
            }
            v
        };
        match ev["type"].as_str().unwrap_or_default() {
            "guest-offer" => {
                let mut v = pass("offer", &["id", "files", "text"]);
                match link {
                    None => self.emit(v),
                    Some(l) => {
                        // a drop-box link was accepted beforehand: no question, the files just land
                        if self.links().auto_accepts(l) {
                            let (e, id) = (self.arc(), ev["id"].as_str().unwrap_or_default().to_string());
                            tokio::spawn(async move {
                                let _ = e.guest_accept(&id).await;
                            });
                        } else {
                            v["via"] = json!("link");
                            v["link"] = json!(l);
                            self.emit(v);
                        }
                    }
                }
            }
            "guest-received" => self.emit(pass("received", &["id", "files", "text"])),
            "guest-file" => self.emit(pass("file", &["id", "path"])),
            "guest-rejected" => self.emit(pass("rejected", &["id"])),
            "guest-failed" => self.emit(pass("failed", &["id", "error"])),
            _ => {}
        }
    }

    /// Opens a guest session (ending any earlier one): a one-time link for a browser on the LAN.
    /// `ttl_ms` overrides `minutes` (at least 100 ms). The app draws the QR code.
    pub async fn guest_start(&self, minutes: Option<f64>, ttl_ms: Option<f64>) -> Result<Value> {
        let r = self.require_running()?;
        if r.guest_port == 0 {
            bail!("guest sessions are not available: port {} is in use", self.opts.guest_port.unwrap_or(DEFAULT_GUEST_PORT));
        }
        self.end_guest(false).await;
        let m = minutes.unwrap_or(DEFAULT_GUEST_MINUTES).round().clamp(MIN_GUEST_MINUTES, MAX_GUEST_MINUTES);
        let ttl = match ttl_ms {
            Some(t) => t.max(100.0) as u64,
            None => (m * 60_000.0) as u64,
        };
        let (token, expires_at) = self.guest.book.open(Some(ttl));
        // at the end of its time the session ends for real: unfinished uploads are deleted now
        let me = self.me.clone();
        *self.guest.timer.lock().unwrap() = Some(tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(ttl)).await;
            if let Some(e) = me.upgrade() {
                e.end_guest_timed().await;
            }
        }));
        let me = self.me.clone();
        let uploads = crate::guest::GuestUploads::new(
            self.home.join("guest-partial"),
            self.inbox.clone(),
            Box::new(move |ev| {
                if let Some(e) = me.upgrade() {
                    e.on_guest(ev, None);
                }
            }),
        );
        *self.guest.uploads.lock().unwrap() = Some(uploads);
        let url = format!("http://{}:{}/g/{token}", bracket(&self.guest_host()), r.guest_port);
        *self.guest.url.lock().unwrap() = Some(url.clone());
        Ok(json!({ "url": url, "expiresAt": expires_at }))
    }

    /// The session's own timer ran out (the timer task must not abort itself).
    async fn end_guest_timed(&self) {
        self.guest.timer.lock().unwrap().take();
        self.end_guest(true).await;
    }

    pub async fn guest_end(&self) {
        self.end_guest(true).await;
    }

    async fn end_guest(&self, announce: bool) {
        if let Some(t) = self.guest.timer.lock().unwrap().take() {
            t.abort();
        }
        let had = self.guest.book.current().is_some() || self.guest.uploads.lock().unwrap().is_some();
        self.guest.book.end();
        let u = self.guest.uploads.lock().unwrap().take();
        self.guest.shared.lock().unwrap().clear();
        *self.guest.url.lock().unwrap() = None;
        if let Some(u) = u {
            u.cancel_all().await;
        }
        if announce && had {
            self.emit(json!({ "source": "guest", "type": "ended" }));
        }
    }

    /// Offers files (regular files only) to the guest; returns the new entries.
    /// Each is a path, or `{ref, name}` for a file the app opens.
    pub fn guest_share(&self, files: &[Value]) -> Result<Value> {
        if self.guest.book.current().is_none() {
            bail!("no guest session: start one first");
        }
        let mut added = vec![];
        for f in self.link_files(files)? {
            let size = match &f.opener {
                Some(o) => o.open(&f.path.to_string_lossy())?.0.metadata()?,
                None => std::fs::metadata(&f.path)?,
            };
            if !size.is_file() {
                bail!("not a file: {}", f.path.display());
            }
            added.push(crate::guest::SharedFile { id: random_id(), name: f.name, size: size.len(), path: f.path, opener: f.opener });
        }
        self.guest.shared.lock().unwrap().extend(added.iter().cloned());
        Ok(Value::Array(added.iter().map(|f| json!({ "id": f.id, "name": f.name, "size": f.size })).collect()))
    }

    /// Files named by the app: a path, or `{ref, name}`.
    fn link_files(&self, files: &[Value]) -> Result<Vec<crate::links::LinkFile>> {
        let opener = self.ref_opener();
        files
            .iter()
            .map(|f| match (f.as_str(), f["ref"].as_str()) {
                (Some(p), _) => Ok(PathBuf::from(p).into()),
                (_, Some(r)) => Ok(crate::links::LinkFile { path: r.into(), name: f["name"].as_str().unwrap_or("file").into(), opener: opener.clone() }),
                _ => bail!("not a file"),
            })
            .collect()
    }

    pub fn guest_unshare(&self, id: &str) {
        self.guest.shared.lock().unwrap().retain(|f| f.id != id);
    }

    /// The upload store an offer id belongs to: the LAN guest session or one of the links.
    fn uploads_of(&self, id: &str) -> Result<Arc<crate::guest::GuestUploads>> {
        if let Some(u) = self.guest.uploads.lock().unwrap().clone().filter(|u| u.has(id)) {
            return Ok(u);
        }
        let found = self.link_uploads.lock().unwrap().values().find(|u| u.has(id)).cloned();
        found.ok_or_else(|| anyhow!("no such guest offer"))
    }

    pub async fn guest_accept(&self, id: &str) -> Result<()> {
        if let Some(rx) = self.ls.rx.lock().unwrap().clone().filter(|r| r.has(id)) {
            rx.accept(id);
            return Ok(());
        }
        self.uploads_of(id)?.accept(id).await.map_err(|e| anyhow!("{}", e.code))
    }

    pub async fn guest_reject(&self, id: &str) -> Result<()> {
        if let Some(rx) = self.ls.rx.lock().unwrap().clone().filter(|r| r.has(id)) {
            rx.reject(id);
            return Ok(());
        }
        self.uploads_of(id)?.reject(id).await.map_err(|e| anyhow!("{}", e.code))
    }

    pub fn guest_state(&self) -> Value {
        let mut via: Vec<Value> = vec![];
        for u in self.link_uploads.lock().unwrap().values() {
            for mut o in u.pending() {
                o["via"] = json!("link");
                via.push(o);
            }
        }
        if let Some(rx) = self.ls.rx.lock().unwrap().clone() {
            for mut o in rx.pending() {
                o["via"] = json!("localsend");
                via.push(o);
            }
        }
        let cur = self.guest.book.current();
        let uploads = self.guest.uploads.lock().unwrap().clone();
        let (Some((_, expires_at, claimed)), Some(u)) = (cur, uploads) else {
            return json!({ "active": false, "available": self.running().is_some_and(|r| r.guest_port != 0), "shared": [], "offers": via });
        };
        let shared: Vec<Value> = self.guest.shared.lock().unwrap().iter().map(|f| json!({ "id": f.id, "name": f.name, "size": f.size })).collect();
        let mut offers = u.pending();
        offers.extend(via);
        json!({
            "active": true, "available": true, "url": self.guest.url.lock().unwrap().clone().unwrap_or_default(),
            "expiresAt": expires_at, "claimed": claimed, "shared": shared, "offers": offers,
        })
    }

    // ---- rooms ----

    /// Opens a room: one QR for everyone on this Wi-Fi to share photos and files on one board.
    pub async fn room_start(&self, minutes: Option<f64>, title: Option<&str>) -> Result<Value> {
        let r = self.require_running()?;
        if r.guest_port == 0 {
            bail!("rooms are not available: port {} is in use", self.opts.guest_port.unwrap_or(DEFAULT_GUEST_PORT));
        }
        self.room_end().await;
        let m = minutes.unwrap_or(180.0).round().clamp(5.0, 24.0 * 60.0);
        let clean: String = title.unwrap_or_default().chars().map(|c| if (c as u32) < 0x20 { ' ' } else { c }).collect();
        let clean: String = clean.trim().encode_utf16().take(80).collect::<Vec<u16>>().pipe_string();
        let title = if clean.is_empty() { format!("{}'s room", self.alias) } else { clean };
        let me = self.me.clone();
        let ttl = (m * 60_000.0) as u64;
        let room = crate::guest::Room::open(
            &self.home.join("room"),
            &title,
            ttl,
            Box::new(move || {
                if let Some(e) = me.upgrade() {
                    e.emit(json!({ "source": "guest", "type": "room" }));
                }
            }),
        )
        .await?;
        let me = self.me.clone();
        *self.guest.room_timer.lock().unwrap() = Some(tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(ttl)).await;
            if let Some(e) = me.upgrade() {
                e.guest.room_timer.lock().unwrap().take();
                e.room_end().await;
            }
        }));
        let url = format!("http://{}:{}/r/{}", bracket(&self.guest_host()), r.guest_port, room.token);
        let expires_at = room.expires_at;
        *self.guest.room.lock().unwrap() = Some(room);
        *self.guest.room_url.lock().unwrap() = Some(url.clone());
        Ok(json!({ "url": url, "expiresAt": expires_at }))
    }

    /// Ends the room: the link stops and everything posted in it is deleted (saved copies stay).
    pub async fn room_end(&self) {
        if let Some(t) = self.guest.room_timer.lock().unwrap().take() {
            t.abort();
        }
        let room = self.guest.room.lock().unwrap().take();
        *self.guest.room_url.lock().unwrap() = None;
        if let Some(r) = room {
            r.close().await;
        }
    }

    pub fn room_state(&self) -> Value {
        let Some(room) = self.guest.room.lock().unwrap().clone().filter(|r| r.live()) else { return json!({ "active": false, "posts": [] }) };
        json!({
            "active": true, "url": self.guest.room_url.lock().unwrap().clone().unwrap_or_default(), "title": room.title,
            "expiresAt": room.expires_at, "posts": room.posts().iter().map(|p| p.to_json()).collect::<Vec<_>>(),
        })
    }

    /// The host posts one of its own files to the room.
    pub async fn room_post(&self, path: &str) -> Result<()> {
        let Some(room) = self.guest.room.lock().unwrap().clone().filter(|r| r.live()) else { bail!("No room is open.") };
        let st = std::fs::symlink_metadata(path)?;
        if !st.is_file() {
            bail!("Only files can be posted.");
        }
        let p = PathBuf::from(path);
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let body = crate::guest::file_body(&p, 0, st.len()).await?;
        room.add(&name, &self.alias, body, Some(st.len())).await.map_err(|e| anyhow!("room {}", e.0))?;
        Ok(())
    }

    /// Copies a post into the inbox (free name, never over a file); returns where it went.
    pub fn room_save(&self, id: &str) -> Result<String> {
        let room = self.guest.room.lock().unwrap().clone();
        let src = room.as_ref().and_then(|r| r.path_of(id));
        let post = room.as_ref().and_then(|r| r.posts().into_iter().find(|p| p.id == id));
        let (Some(src), Some(post)) = (src, post) else { bail!("That post is gone.") };
        let tmp = crate::uploads::ensure_dir(&self.inbox_dir, &[])?.join(format!(".room-{id}.part"));
        std::fs::copy(&src, &tmp)?;
        Ok(self.inbox.land(&tmp, &[], &post.name, "")?.display().to_string())
    }

    // ---- watch parties ----

    /// Where people open a room: this PC on the LAN first, then the hub's internet address.
    fn watch_links(&self, code: &str) -> Vec<String> {
        let Some(r) = self.running() else { return vec![] };
        let mut out = vec![];
        if r.guest_port != 0 {
            out.push(format!("http://{}:{}/w/{code}", bracket(&self.guest_host()), r.guest_port));
        }
        if r.hub.is_some() || r.relay_hub.is_some() {
            let base = self.served_link_base();
            if !base.starts_with("http://127.0.0.1") {
                out.push(format!("{base}/w/{code}"));
            }
        }
        out
    }

    pub fn watch_create(&self, name: &str) -> Result<Value> {
        let r = self.require_running()?;
        if r.guest_port == 0 && r.hub.is_none() && r.relay_hub.is_none() {
            bail!("Watch parties need the MeshDrop PC (its guest port is in use).");
        }
        let w = self.watch();
        w.start();
        let room = w.create(name).map_err(watch_err)?;
        Ok(json!({ "code": room.code, "hostToken": room.host_token, "links": self.watch_links(&room.code) }))
    }

    pub fn watch_list(&self) -> Value {
        Value::Array(
            self.watch()
                .list()
                .iter()
                .map(|w| {
                    let v = w.view();
                    let mut o = json!({ "code": w.code, "name": w.name, "people": v["members"].as_array().map(|a| a.len()).unwrap_or(0) });
                    if let Some(t) = v.pointer("/state/source/title").filter(|t| !t.is_null()) {
                        o["playing"] = t.clone();
                    }
                    o["links"] = json!(self.watch_links(&w.code));
                    o
                })
                .collect(),
        )
    }

    pub async fn watch_end(&self, code: &str) {
        self.watch().end(code).await;
    }

    /// The host PC plays one of its own files in the room (no copy: it is read where it is).
    pub fn watch_play_local(&self, code: &str, path: &str) -> Result<()> {
        let room = self.watch().get(code).ok_or_else(|| watch_err(crate::watch::WatchError::new(404, "no-such-room")))?;
        let st = std::fs::symlink_metadata(path)?;
        if !st.is_file() {
            bail!("Pick a video file.");
        }
        let p = PathBuf::from(path);
        let id = random_id();
        room.add_media(&id, crate::watch::Media { name: p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), path: p, size: st.len(), owned: false });
        room.play_media(&id, "").map_err(watch_err)?;
        Ok(())
    }

    // ---- internet links ----

    /// The public base of the hub (its first URL as https://host), or its loopback ingress.
    fn link_base(&self) -> String {
        if let Some(u) = self.mesh().and_then(|m| m.hub().1.into_iter().next()) {
            if let Ok(p) = url::Url::parse(&u) {
                let host = p.host_str().map(|h| if p.port().is_some() { format!("{}:{}", h, p.port().unwrap()) } else { h.to_string() }).unwrap_or_default();
                return format!("{}//{host}", if p.scheme() == "wss" { "https:" } else { "http:" });
            }
        }
        let port = self.running().map(|r| r.ingress_port).filter(|p| *p != 0).unwrap_or(crate::hub_server::DEFAULT_INGRESS_PORT);
        format!("http://127.0.0.1:{port}")
    }

    /// The public base links on this hub are served at: the main hub's, or this relay hub's own address.
    fn served_link_base(&self) -> String {
        if self.running().is_some_and(|r| r.relay_hub.is_some()) {
            let mine = self.relay_list().and_then(|l| l["relays"].as_array().and_then(|a| a.iter().find(|x| x["deviceId"] == self.id.device_id.as_str()).and_then(|x| x["urls"][0].as_str().map(str::to_string))));
            if let Some(p) = mine.and_then(|u| url::Url::parse(&u).ok()) {
                let host = p.host_str().map(|h| if let Some(port) = p.port() { format!("{h}:{port}") } else { h.to_string() }).unwrap_or_default();
                return format!("{}//{host}", if p.scheme() == "wss" { "https:" } else { "http:" });
            }
        }
        self.link_base()
    }

    /// Seals files (and/or a message) into a new internet guest link: on the hub, or on a member that
    /// uploads only ciphertext to its hub. The app draws the QR code.
    pub async fn link_create(&self, c: &Value) -> Result<Value> {
        let hours = c.get("hours").and_then(Value::as_f64);
        let expires_in_ms = match hours {
            Some(h) => h * 3_600_000.0,
            None => c.get("days").and_then(Value::as_f64).unwrap_or(7.0) * 24.0 * 3_600_000.0,
        };
        let files = self.link_files(c["files"].as_array().map(Vec::as_slice).unwrap_or_default())?;
        let text = c.get("text").and_then(Value::as_str).filter(|t| !t.is_empty()).map(str::to_string);
        let password = c.get("password").and_then(Value::as_str).filter(|t| !t.is_empty()).map(str::to_string);
        let max_downloads = c.get("maxDownloads").and_then(Value::as_f64);
        if self.root_key.lock().unwrap().is_none() {
            return self.member_link_create(files, text, expires_in_ms, password, max_downloads).await;
        }
        let lc = crate::links::LinkCreate { files, text, expires_in_ms: Some(expires_in_ms), password, max_downloads, allow_uploads: c.get("allowUploads") == Some(&json!(true)), auto_accept: c.get("autoAccept") == Some(&json!(true)) };
        let (id, key, expires_at) = self.links().create(lc).await.map_err(link_err)?;
        let url = format!("{}/l/{id}#k={}", self.link_base(), base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, &key));
        crate::trust::write_file_atomic(&self.home.join("hub").join("links").join(&id).join("owner-url"), url.as_bytes(), false)?;
        Ok(json!({ "id": id, "url": url, "expiresAt": expires_at }))
    }

    /// A request to the hub this device is linked to (the main hub, or a relay hub while it is away).
    async fn hub_call(&self, method: &str, path: &str, body: bytes::Bytes, ctype: Option<&str>) -> Result<crate::tls::PinnedResponse> {
        let client = self.client();
        let hub = client.as_ref().and_then(|c| c.linked_hub());
        let (Some(c), Some(hub)) = (client, hub) else { bail!("Not connected to a hub: internet links need the hub PC or a relay hub.") };
        RelayTransport::new(self.id.clone(), c, &hub, None).request(method, path, body, ctype, Duration::from_secs(120)).await
    }

    fn member_link_urls(&self) -> serde_json::Map<String, Value> {
        std::fs::read(self.home.join("member-links.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).and_then(|v| v.as_object().cloned()).unwrap_or_default()
    }

    async fn member_link_create(&self, files: Vec<crate::links::LinkFile>, text: Option<String>, expires_in_ms: f64, password: Option<String>, max_downloads: Option<f64>) -> Result<Value> {
        if self.mesh().is_none() {
            bail!("Internet links need a mesh with a hub.");
        }
        let dir = self.home.join("link-outbox");
        let _ = std::fs::remove_dir_all(&dir);
        let local = crate::links::LinkStore::new(dir.clone(), Some(u64::MAX / 2), None);
        let r = async {
            let (id, key, _) = local.create(crate::links::LinkCreate { files, text, expires_in_ms: Some(expires_in_ms), password, max_downloads, allow_uploads: false, auto_accept: false }).await.map_err(link_err)?;
            let (m, manifest) = local.raw_meta(&id).map_err(link_err)?;
            let mut begin = json!({ "id": id, "keyHash": m["keyHash"], "label": m["label"], "expiresInMs": expires_in_ms, "files": m["files"], "manifest": base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &manifest) });
            if m.get("password").is_some_and(|p| p.is_object()) {
                begin["password"] = m["password"].clone();
            }
            if let Some(n) = m.get("maxDownloads").filter(|n| n.is_number()) {
                begin["maxDownloads"] = n.clone();
            }
            let err_of = |r: &crate::tls::PinnedResponse| r.json().ok().flatten().and_then(|j| j["error"].as_str().map(str::to_string)).unwrap_or_else(|| r.status.to_string());
            let b = self.hub_call("POST", "/mesh/v1/links", bytes::Bytes::from(begin.to_string()), Some("application/json")).await?;
            if b.status != 201 {
                bail!("The hub refused the link ({}).", err_of(&b));
            }
            let n = m["files"].as_array().map(|a| a.len()).unwrap_or(0);
            for i in 0..n {
                // slice by slice: a sealed video does not fit in a phone's memory
                let sealed = std::fs::File::open(local.sealed_path(&id, i).map_err(link_err)?)?;
                let size = sealed.metadata()?.len();
                let mut off = 0u64;
                while off < size {
                    let end = (off + MEMBER_LINK_SLICE as u64).min(size);
                    let mut part = vec![0u8; (end - off) as usize];
                    std::os::unix::fs::FileExt::read_exact_at(&sealed, &mut part, off)?;
                    let r = self.hub_call("PUT", &format!("/mesh/v1/links/{id}/{i}/{off}"), bytes::Bytes::from(part), Some("application/octet-stream")).await?;
                    if r.status != 200 {
                        bail!("Upload to the hub failed ({}).", err_of(&r));
                    }
                    off = end;
                }
            }
            let done = self.hub_call("POST", &format!("/mesh/v1/links/{id}/done"), bytes::Bytes::new(), None).await?;
            let base = done.json().ok().flatten().and_then(|j| j["base"].as_str().map(str::to_string));
            let Some(base) = base.filter(|_| done.status == 200) else { bail!("The hub did not finish the link.") };
            let url = format!("{base}/l/{id}#k={}", base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, &key));
            let mut urls = self.member_link_urls();
            urls.insert(id.clone(), json!(url));
            crate::trust::write_file_atomic(&self.home.join("member-links.json"), Value::Object(urls).to_string().as_bytes(), false)?;
            Ok(json!({ "id": id, "url": url, "expiresAt": now_ms() as f64 + expires_in_ms }))
        }
        .await;
        let _ = std::fs::remove_dir_all(&dir);
        r
    }

    pub async fn link_list(&self) -> Result<Value> {
        if self.root_key.lock().unwrap().is_none() {
            if self.client().and_then(|c| c.linked_hub()).is_none() {
                return Ok(json!([]));
            }
            let r = self.hub_call("GET", "/mesh/v1/links", bytes::Bytes::new(), None).await?;
            let urls = self.member_link_urls();
            let list = r.json().ok().flatten().filter(|j| r.status == 200 && j.is_array()).unwrap_or(json!([]));
            return Ok(Value::Array(
                list.as_array()
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|mut l| {
                        if let Some(u) = l["id"].as_str().and_then(|id| urls.get(id)) {
                            l["url"] = u.clone();
                        }
                        l
                    })
                    .collect(),
            ));
        }
        let store = self.links();
        store.prune();
        Ok(Value::Array(
            store
                .list()
                .into_iter()
                .map(|mut l| {
                    let id = l["id"].as_str().unwrap_or_default().to_string();
                    if let Ok(u) = std::fs::read_to_string(self.home.join("hub").join("links").join(&id).join("owner-url")) {
                        l["url"] = json!(u);
                    }
                    l
                })
                .collect(),
        ))
    }

    pub async fn link_revoke(&self, id: &str) -> Result<()> {
        if self.root_key.lock().unwrap().is_none() {
            if !(id.len() == 22 && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')) {
                bail!("No such link.");
            }
            let r = self.hub_call("POST", &format!("/mesh/v1/links/{id}/revoke"), bytes::Bytes::new(), None).await?;
            if r.status != 200 && r.status != 404 {
                bail!("The hub did not remove the link.");
            }
            let mut urls = self.member_link_urls();
            urls.remove(id);
            crate::trust::write_file_atomic(&self.home.join("member-links.json"), Value::Object(urls).to_string().as_bytes(), false)?;
            return Ok(());
        }
        self.links().revoke(id).map_err(link_err)?;
        let u = self.link_uploads.lock().unwrap().remove(id);
        if let Some(u) = u {
            u.cancel_all().await;
        }
        Ok(())
    }

    /// Links made on members (M9b), served by this hub (main or relay): the member uploads only ciphertext.
    async fn member_link_routes(&self, peer: &str, method: &str, seg: &[String], body: bytes::Bytes) -> (u16, Value) {
        let r = self.running();
        if !r.is_some_and(|r| r.hub.is_some() || r.relay_hub.is_some()) {
            return (404, json!({ "error": "not-a-hub" }));
        }
        if !self.mesh().is_some_and(|m| m.is_trusted(peer)) {
            return (403, json!({ "error": "not-a-member" }));
        }
        let store = self.links();
        let root = seg.is_empty() || (seg.len() == 1 && seg[0].is_empty());
        let le = |e: crate::links::LinkError| (e.status, json!({ "error": e.code }));
        let digits = |s: &str, max: usize| !s.is_empty() && s.len() <= max && s.bytes().all(|c| c.is_ascii_digit());
        if method == "GET" && root {
            return (200, Value::Array(store.list_owned(peer)));
        }
        if method == "POST" && root {
            let Ok(x) = serde_json::from_slice::<Value>(&body) else { return (400, json!({ "error": "bad-json" })) };
            let (Some(id), Some(kh), Some(label), Some(exp), Some(files), Some(man)) = (x["id"].as_str(), x["keyHash"].as_str(), x["label"].as_str(), x["expiresInMs"].as_f64(), x["files"].as_array(), x["manifest"].as_str()) else {
                return (400, json!({ "error": "bad-request" }));
            };
            let Ok(manifest) = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, man) else { return (400, json!({ "error": "bad-request" })) };
            let im = crate::links::LinkImport {
                id: id.into(),
                key_hash: kh.into(),
                label: label.into(),
                expires_in_ms: exp,
                files: files.iter().map(|f| f["size"].as_f64().unwrap_or(f64::NAN)).collect(),
                manifest,
                password: x.get("password").filter(|p| p.is_object()).map(|p| (p["salt"].as_str().unwrap_or_default().into(), p["hash"].as_str().unwrap_or_default().into())),
                max_downloads: x.get("maxDownloads").and_then(Value::as_f64),
            };
            return match store.import_begin(peer, &im) {
                Ok(()) => (201, json!({ "id": id })),
                Err(e) => le(e),
            };
        }
        let id = seg.first().cloned().unwrap_or_default();
        if method == "PUT" && seg.len() == 3 && digits(&seg[1], 4) && digits(&seg[2], 15) {
            return match store.import_put(peer, &id, seg[1].parse().unwrap_or(usize::MAX), seg[2].parse().unwrap_or(f64::NAN), &body) {
                Ok(have) => (200, json!({ "have": have })),
                Err(e) => le(e),
            };
        }
        if method == "POST" && seg.len() == 2 && seg[1] == "done" {
            return match store.import_done(peer, &id) {
                Ok(()) => (200, json!({ "base": self.served_link_base() })),
                Err(e) => le(e),
            };
        }
        if method == "POST" && seg.len() == 2 && seg[1] == "revoke" {
            return match store.revoke_owned(peer, &id) {
                Ok(()) => (200, json!({ "ok": true })),
                Err(e) => le(e),
            };
        }
        (404, json!({ "error": "not-found" }))
    }
}

trait PipeString {
    fn pipe_string(self) -> String;
}

impl PipeString for Vec<u16> {
    /// UTF-16 units back to a string (a cut surrogate pair becomes U+FFFD, as JS slice then shows).
    fn pipe_string(self) -> String {
        String::from_utf16_lossy(&self)
    }
}

// ---- LocalSend (M6), internet reach (M5c), Bluetooth links (M14), add-on files -----------------

impl Engine {
    /// Our LocalSend device info (LsInfo).
    pub fn ls_self(&self) -> Value {
        let dt = match self.device_type.as_str() {
            "mobile" => "mobile",
            "headless" => "headless",
            _ => "desktop",
        };
        let port = match self.ls.port.load(Ordering::SeqCst) {
            0 => crate::localsend::LS_PORT,
            p => p,
        };
        json!({ "alias": self.alias, "version": "2.0", "deviceModel": "MeshDrop", "deviceType": dt, "fingerprint": self.id.device_id, "port": port, "protocol": "https", "download": false })
    }

    pub fn ls_port(&self) -> u16 {
        self.ls.port.load(Ordering::SeqCst)
    }

    /// The LocalSend server and its discovery; optional (its port may belong to the LocalSend app on this PC).
    async fn start_localsend(&self, lo: &Value) -> Option<tokio::task::JoinHandle<()>> {
        use crate::localsend::*;
        let me = self.me.clone();
        let self_info: Arc<dyn Fn() -> Value + Send + Sync> = Arc::new(move || me.upgrade().map(|e| e.ls_self()).unwrap_or(Value::Null));
        let (me, me2, si) = (self.me.clone(), self.me.clone(), self_info.clone());
        let accepting = self.accepting.clone();
        let rx = LocalSendReceiver::new(ReceiverOptions {
            self_info: Box::new(move || si()),
            partial_dir: self.home.join("localsend-partial"),
            inbox_root: self.inbox_dir.clone(),
            on_event: Box::new(move |e| {
                if let Some(e2) = me.upgrade() {
                    e2.on_localsend(e);
                }
            }),
            answer_timeout: Duration::from_millis(lo["answerTimeoutMs"].as_u64().unwrap_or(120_000)),
            accepting: Some(Box::new(move || accepting.load(Ordering::SeqCst))),
        });
        let want = lo["port"].as_u64().map(|p| p as u16).unwrap_or(LS_PORT);
        let l = match tokio::net::TcpListener::bind(("::", want)).await {
            Ok(l) => l,
            Err(_) => tokio::net::TcpListener::bind(("0.0.0.0", want)).await.ok()?, // port in use: no interop this run
        };
        let _ = std::fs::remove_dir_all(self.home.join("localsend-partial"));
        self.ls.port.store(l.local_addr().map(|a| a.port()).unwrap_or(0), Ordering::SeqCst);
        let (rx2, id) = (rx.clone(), self.id.clone());
        let task = tokio::spawn(async move {
            let _ = rx2.serve(l, &id).await;
        });
        // the peer list always exists (peers also register over HTTPS); multicast only with discovery
        let mut o = DiscoveryOptions::new(
            self_info.clone(),
            Arc::new(move |e: Value| {
                if e["type"] == "peer" {
                    if let Some(x) = me2.upgrade() {
                        x.emit(json!({ "source": "localsend", "type": "peer", "fingerprint": e["peer"]["fingerprint"], "alias": e["peer"]["alias"] }));
                    }
                }
            }),
        );
        if let Some(p) = lo["multicastPort"].as_u64() {
            o.port = p as u16;
        }
        o.iface = lo["iface"].as_str().and_then(|a| a.parse().ok());
        let si = self_info.clone();
        o.register = Some(Arc::new(move |p: LsPeer| {
            let si = si.clone();
            Box::pin(async move { ls_register(&p, &si()).await })
        }));
        let disc = LocalSendDiscovery::new(o);
        if self.opts.discovery.is_some() || lo["iface"].is_string() {
            let _ = disc.start();
        }
        *self.ls.rx.lock().unwrap() = Some(rx);
        *self.ls.disc.lock().unwrap() = Some(disc);
        Some(task)
    }

    fn on_localsend(&self, e: Value) {
        let ev = |ty: &str| {
            let mut v = json!({ "source": "guest", "type": ty, "id": e["id"] });
            if ty != "rejected" {
                v["files"] = e["files"].clone();
                v["via"] = json!("localsend");
                v["alias"] = e["from"]["alias"].clone();
                if let Some(t) = e.get("text").filter(|t| !t.is_null()) {
                    v["text"] = t.clone();
                }
            }
            self.emit(v);
        };
        match e["type"].as_str().unwrap_or_default() {
            "register" => {
                let info = &e["info"];
                let host = e["address"].as_str().unwrap_or_default().trim_start_matches("::ffff:").to_string();
                let port = info["port"].as_u64().filter(|p| *p <= 65535).map(|p| p as u16).unwrap_or(crate::localsend::LS_PORT);
                let (Some(alias), Some(fp)) = (info["alias"].as_str(), info["fingerprint"].as_str()) else { return };
                let p = crate::localsend::LsPeer {
                    alias: alias.into(),
                    fingerprint: fp.into(),
                    device_model: info["deviceModel"].as_str().map(String::from),
                    device_type: info["deviceType"].as_str().map(String::from),
                    host,
                    port,
                    protocol: if info["protocol"] == "http" { "http".into() } else { "https".into() },
                    last_seen: now_ms(),
                };
                let d = self.ls.disc.lock().unwrap().clone();
                if let Some(d) = d {
                    d.seen(p);
                }
            }
            "offer" => ev("offer"),
            "received" => ev("received"),
            _ => ev("rejected"),
        }
    }

    /// LocalSend apps seen on the LAN.
    pub fn localsend_peers(&self) -> Value {
        Value::Array(self.ls.disc.lock().unwrap().as_ref().map(|d| d.peers().iter().map(|p| p.to_json()).collect()).unwrap_or_default())
    }

    /// Sends files and/or a message to a LocalSend app on the LAN (it asks its user first).
    pub async fn localsend_send(&self, fingerprint: &str, paths: &[String], text: Option<&str>, progress: Option<u64>) -> Result<()> {
        let p = self.ls.disc.lock().unwrap().as_ref().and_then(|d| d.peer(fingerprint));
        let Some(p) = p else { bail!("that LocalSend device is not on this network right now") };
        let me = self.me.clone();
        let on = move |sent: u64, total: u64| {
            if let (Some(e), Some(id)) = (me.upgrade(), progress) {
                e.emit(json!({ "source": "progress", "id": id, "sent": sent, "total": total }));
            }
        };
        let paths: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
        crate::localsend::ls_send(&p, &self.ls_self(), &paths, text, None, progress.is_some().then_some(&on as &(dyn Fn(u64, u64) + Send + Sync))).await.map_err(|e| anyhow!("{}", e.message))
    }

    /// An add-on's received file landing in the inbox (free name, never over a file).
    pub fn addon_land(&self, part: &str, name: &str) -> Result<String> {
        let base = name.rsplit(['/', '\\']).next().unwrap_or_default();
        let safe = crate::sanitize::safe_rel_path(&base.encode_utf16().collect::<Vec<u16>>()).ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "file".into());
        Ok(self.inbox.land(Path::new(part), &[], &safe, "")?.display().to_string())
    }

    // ---- internet reach ----

    fn start_reach(&self, hub: Arc<HubServer>, ingress_port: u16) {
        let cfg = &self.opts.reach;
        let runner: Arc<dyn crate::reach::Runner> = match (cfg["jsRunner"] == true, self.requester()) {
            (true, Some(ask)) => Arc::new(JsRunner { ask }),
            _ => Arc::new(crate::reach::ExecRunner::default()),
        };
        let (me, h) = (self.me.clone(), hub.clone());
        let env = crate::reach::ReachEnv {
            home: self.home.clone(),
            ingress_port: Arc::new(move || ingress_port),
            attach_public: hub.public_handler(),
            publish: Arc::new(move |url: Option<String>, previous: Option<String>| {
                let (me, h) = (me.clone(), h.clone());
                Box::pin(async move {
                    let cur = me.upgrade().and_then(|e| e.mesh()).map(|m| m.hub().1).unwrap_or_default();
                    let mut next: Vec<String> = cur.iter().filter(|u| Some(*u) != previous.as_ref()).cloned().collect();
                    if let Some(u) = url {
                        if !next.contains(&u) {
                            next.insert(0, u);
                        }
                    }
                    if next != cur {
                        h.set_urls(&next)?;
                    }
                    Ok(())
                })
            }),
            runner,
            acme_directory: cfg["acmeDirectory"].as_str().map(String::from),
            duckdns_url: cfg["duckdnsUrl"].as_str().map(String::from),
            detect: crate::detect_options(cfg.get("detect")),
            propagation_ms: cfg["propagationMs"].as_u64(),
        };
        let m = crate::reach::ReachManager::new(env);
        *self.reach_mgr.lock().unwrap() = Some(m.clone());
        tokio::spawn(async move {
            m.start().await;
        });
    }

    fn reach(&self) -> Result<Arc<crate::reach::ReachManager>> {
        self.reach_mgr.lock().unwrap().clone().ok_or_else(|| anyhow!("internet access is set up on the running hub"))
    }

    /// Hub only: how this hub is reached from the internet (null elsewhere).
    pub fn reach_status(&self) -> Value {
        let Some(m) = self.reach_mgr.lock().unwrap().clone() else { return Value::Null };
        let mut s = m.status();
        s["detection"] = m.last_detection();
        s
    }

    pub fn reach_config(&self) -> Value {
        self.reach_mgr.lock().unwrap().clone().map(|m| m.config()).unwrap_or(json!({ "mode": "off" }))
    }

    pub async fn reach_detect(&self) -> Result<Value> {
        Ok(self.reach()?.detect().await)
    }

    pub async fn reach_set(&self, cfg: &Value, duckdns_token: Option<&str>) -> Result<Value> {
        self.reach()?.set(cfg, duckdns_token).await
    }

    // ---- Bluetooth ----

    fn bt_links(&self) -> Option<Arc<BtLinks>> {
        self.bt.links.lock().unwrap().clone()
    }

    async fn start_bt(&self, b: &Value, port: u16) {
        let Some(ask) = self.requester() else { return };
        let stopping = self.bt.stopping.lock().unwrap().take();
        if let Some(j) = stopping {
            let _ = j.await;
        }
        let radio = Arc::new(JsRadio { ask, quiet: self.bt.quiet.clone(), on_conn: self.bt.on_conn.clone(), connected: self.bt.connected.clone(), stopping: self.bt.stopping.clone() });
        let ms = |k: &str| b[k].as_u64().map(Duration::from_millis);
        let (m1, m2, m3, m4) = (self.me.clone(), self.me.clone(), self.me.clone(), self.me.clone());
        let links = BtLinks::new(crate::bt::BtLinksOptions {
            platform: radio,
            self_id: self.id.device_id.clone(),
            mesh_port: Arc::new(move || port),
            is_trusted: Arc::new(move |id| m1.upgrade().is_some_and(|e| e.trust_source.is_trusted(id))),
            trusted_ids: Arc::new(move || m2.upgrade().map(|e| e.trusted_ids()).unwrap_or_default()),
            on_lan: Arc::new(move |id| m3.upgrade().is_some_and(|e| e.peer(id).is_some())),
            file: Some(self.home.join("bt-peers.json")),
            backoff: b["backoffMs"].as_array().filter(|a| a.len() == 2).map(|a| (Duration::from_millis(a[0].as_u64().unwrap_or(10_000)), Duration::from_millis(a[1].as_u64().unwrap_or(900_000)))).unwrap_or(crate::bt::DEFAULT_BACKOFF),
            connected_delay: Duration::from_secs(3),
            idle: ms("idleMs").unwrap_or(Duration::from_secs(60)),
            tick: match b["tickMs"].as_u64() {
                Some(0) => None,
                Some(t) => Some(Duration::from_millis(t)),
                None => Some(Duration::from_secs(30)),
            },
            ping: ms("pingMs").unwrap_or(Duration::from_secs(15)),
            fill: b["fill"] == true,
            on_event: Arc::new(move |ev: Value| {
                let Some(e) = m4.upgrade() else { return };
                let id = ev["deviceId"].as_str().unwrap_or_default().to_string();
                e.emit(json!({ "source": "bt", "type": ev["type"], "deviceId": id }));
                if ev["type"] == "up" {
                    crate::runtime().spawn(async move {
                        e.maybe_auto_resume(&id).await;
                    });
                }
            }),
        });
        links.set_policy(self.bt.policy.lock().unwrap().clone());
        match links.start().await {
            Ok(()) => *self.bt.links.lock().unwrap() = Some(links),
            Err(_) => links.stop(), // no adapter, or Bluetooth off: the LAN and hub paths still work
        }
    }

    /// Bluetooth turned on or off, or the app may now use it: drops the links and starts them again.
    pub async fn restart_bluetooth(&self) {
        let _g = self.life.lock().await;
        let port = self.running.lock().unwrap().as_ref().map(|r| r.port);
        let links = self.bt.links.lock().unwrap().take();
        if let Some(l) = links {
            l.stop();
        }
        if let (Some(port), Some(b)) = (port, self.opts.bt.clone()) {
            self.start_bt(&b, port).await;
        }
    }

    /// An incoming RFCOMM connection the app accepted: it joins its socket to the pipe returned.
    pub fn bt_incoming(&self, address: &str) -> Value {
        let (token, rx) = crate::jsbridge::expect();
        let (on_conn, address, t) = (self.bt.on_conn.clone(), address.to_string(), token.clone());
        crate::runtime().spawn(async move {
            if let Ok(s) = crate::jsbridge::connected(&t, rx, Duration::from_secs(10)).await {
                let _ = s.set_nodelay(true);
                crate::jsbridge::small_send_buffer(&s, RADIO_BUFFER);
                let f = on_conn.lock().unwrap().clone();
                if let Some(f) = f {
                    f(Box::new(s), address);
                }
            }
        });
        json!({ "token": token, "port": crate::jsbridge::port() })
    }

    /// A paired device connected to this one over Bluetooth (any profile).
    pub fn bt_connected(&self, address: &str) {
        let cb = self.bt.connected.lock().unwrap().clone();
        if let Some(cb) = cb {
            cb(address.to_string());
        }
    }

    pub fn set_bt_quiet(&self, on: bool) {
        self.bt.quiet.store(on, Ordering::SeqCst);
    }

    /// The link policy (No Wi-Fi settings): Bluetooth on/off, everything over Bluetooth, per-device mode.
    pub fn set_link_policy(&self, p: &Value) {
        let p = LinkPolicy::from_json(p);
        *self.bt.policy.lock().unwrap() = p.clone();
        if let Some(l) = self.bt_links() {
            l.set_policy(p);
        }
    }

    pub fn link_policy(&self) -> Value {
        policy_json(&self.bt.policy.lock().unwrap())
    }

    /// How `id` may be reached: Wi-Fi whenever this engine has no Bluetooth.
    fn link_mode_of(&self, id: &str) -> LinkMode {
        self.bt_links().map(|l| l.mode(id)).unwrap_or(LinkMode::Wifi)
    }

    pub fn link_mode(&self, id: &str) -> &'static str {
        self.link_mode_of(id).as_str()
    }

    /// Whether the device is reached over Bluetooth right now (live sound picks Opus then).
    pub async fn via_bluetooth(&self, query: &str) -> Result<bool> {
        let id = self.resolve_device_id(query)?;
        Ok(matches!(self.route(&id).await, Route::Bt(..)))
    }

    /// Bytes of a stream to the device over Bluetooth it has not taken yet, by the local port of its
    /// socket into the mesh server; None when that connection did not come over Bluetooth.
    pub fn bt_backlog(&self, query: &str, port: u16) -> Result<Option<u64>> {
        let id = self.resolve_device_id(query)?;
        Ok(self.bt_links().and_then(|l| l.link(&id)).and_then(|l| l.backlog(port)))
    }

    pub fn bt_device(&self, address: &str) -> Option<String> {
        self.bt_links().and_then(|l| l.device_of(address))
    }

    pub fn bt_address(&self, query: &str) -> Result<Option<String>> {
        let id = self.resolve_device_id(query)?;
        Ok(self.bt_links().and_then(|l| l.address_of(&id)))
    }

    pub fn bt_linked(&self) -> Vec<String> {
        self.bt_links().map(|l| l.linked()).unwrap_or_default()
    }

    pub fn bt_available(&self) -> bool {
        self.bt_links().is_some()
    }
}

// ---- app messages and live streams (M10, M10b) ------------------------------------------------

const MAX_STREAM_HEAD: usize = 64 * 1024;
const FS_PIECE_TIMEOUT: Duration = Duration::from_secs(60);
/// Pieces of a device file under way at once.
const FS_WINDOW: usize = 4;

impl Engine {
    /// Where requests to the app go (engine_api sets it).
    pub fn set_requester(&self, r: Option<crate::jsbridge::Emit>) {
        *self.requester.lock().unwrap() = r;
    }

    fn requester(&self) -> Option<crate::jsbridge::Emit> {
        self.requester.lock().unwrap().clone()
    }

    /// Opens the app's file references for one send (None without an app to ask).
    fn ref_opener(&self) -> Option<Arc<dyn sender::RefOpener>> {
        self.requester().map(|r| Arc::new(crate::appfiles::AppOpener::new(r)) as Arc<dyn sender::RefOpener>)
    }

    /// Resolves once the app has every event emitted before this call (they share one queue), so an
    /// answer that follows cannot overtake them.
    async fn flush_events(&self) {
        if let Some(ask) = self.requester() {
            let _ = crate::jsbridge::ask(&ask, json!({ "op": "flush" }), Duration::from_secs(2)).await;
        }
    }

    pub fn set_app_handler(&self, on: bool) {
        self.app_on.store(on, Ordering::SeqCst);
    }

    pub fn set_stream_handler(&self, on: bool) {
        self.stream_on.store(on, Ordering::SeqCst);
    }

    pub fn set_fs_share(&self, on: bool) {
        self.fs_on.store(on, Ordering::SeqCst);
    }

    async fn on_fs(&self, ask: &crate::jsbridge::Emit, peer: &str, msg: Value) -> (u16, Value) {
        // {on, roots: "home" | [{name, dir}] | null: not allowed to share yet}
        let Ok(v) = crate::jsbridge::ask(ask, json!({ "op": "fsRoots", "peer": peer }), Duration::from_secs(30)).await else { return (500, json!({ "error": "internal" })) };
        let answer = tokio::task::spawn_blocking(move || {
            let roots = match &v["roots"] {
                Value::String(s) if s == "home" => Some(crate::fsshare::home_roots()),
                Value::Array(a) => Some(a.iter().filter_map(|r| Some(crate::fsshare::Root { name: r["name"].as_str()?.into(), dir: r["dir"].as_str()?.into() })).collect()),
                _ => None,
            };
            crate::fsshare::reply(v["on"] == true, roots.as_deref(), &msg)
        });
        answer.await.unwrap_or_else(|_| (500, json!({ "error": "internal" })))
    }

    /// One device files request to a paired device; an `FsError` {status, code} when it says no.
    pub async fn fs_call(&self, id: &str, mut msg: Value, timeout: Duration) -> Result<Value> {
        msg["kind"] = json!("fs");
        let r = self.app_send(id, &msg, timeout).await?;
        if r["status"] == 200 {
            return Ok(r["body"].clone());
        }
        let code = r["body"]["error"].as_str().unwrap_or_default();
        Err(NamedError { name: "FsError", message: format!("the device answered {} {code}", r["status"]), data: json!({ "status": r["status"], "code": code }) }.into())
    }

    /// Copies a paired device's file to `dest` (through "<dest>.meshdrop-part"), some pieces at a time.
    pub async fn fs_download(&self, id: &str, vpath: &str, dest: &Path) -> Result<()> {
        use crate::fsshare::{B64, READ};
        use base64::Engine as _;
        use futures_util::StreamExt;
        use std::os::unix::fs::FileExt;
        if let Some(d) = dest.parent() {
            std::fs::create_dir_all(d)?;
        }
        let mut part = dest.as_os_str().to_os_string();
        part.push(".meshdrop-part");
        let part = PathBuf::from(part);
        let piece = |off: u64| async move {
            let r = self.fs_call(id, json!({ "op": "read", "path": vpath, "off": off, "len": READ }), FS_PIECE_TIMEOUT).await?;
            let data = B64.decode(r["data"].as_str().unwrap_or_default())?;
            Ok::<_, anyhow::Error>((off, data, r["eof"] == true, r["size"].as_u64().unwrap_or(0)))
        };
        let run = async {
            let f = std::fs::File::create(&part)?;
            let (_, data, mut eof, size) = piece(0).await?;
            f.write_all_at(&data, 0)?;
            let mut at = data.len() as u64;
            if !eof && at == READ {
                let mut rest = futures_util::stream::iter((1..size.div_ceil(READ)).map(|i| piece(i * READ))).buffered(FS_WINDOW);
                while let Some(r) = rest.next().await {
                    let (off, data, end, _) = r?;
                    if off != at {
                        break; // the file got shorter: the pieces after it are not its content
                    }
                    f.write_all_at(&data, off)?;
                    at += data.len() as u64;
                    eof = end;
                }
            }
            // it grew meanwhile, or that device gives smaller pieces
            while !eof {
                let (off, data, end, _) = piece(at).await?;
                f.write_all_at(&data, off)?;
                at += data.len() as u64;
                eof = end || data.is_empty();
            }
            std::fs::rename(&part, dest)?;
            Ok(())
        };
        let r = run.await;
        if r.is_err() {
            let _ = std::fs::remove_file(&part);
        }
        r
    }

    /// Copies a file into a folder of a paired device under a free name; the path it got there.
    pub async fn fs_upload(&self, id: &str, item: &SendItem, vdir: &str) -> Result<String> {
        use crate::fsshare::{B64, WRITE};
        use base64::Engine as _;
        use futures_util::TryStreamExt;
        use std::os::unix::fs::FileExt;
        let (source, name) = match item {
            SendItem::File(p) => (p.to_string_lossy().into_owned(), p.file_name().unwrap_or_default().to_string_lossy().into_owned()),
            SendItem::Ref(r) => (r.reference.clone(), r.name.clone()),
            _ => bail!("pick files, not folders"),
        };
        let listed = self.fs_call(id, json!({ "op": "list", "path": vdir }), Duration::from_secs(20)).await?;
        let taken = listed["entries"].as_array().map(|a| a.iter().filter_map(|e| Some(e["name"].as_str()?.to_string())).collect()).unwrap_or_default();
        let target = format!("{}/{}", vdir.trim_end_matches('/'), crate::fsshare::free_name(&name, &taken));
        let opener = self.ref_opener();
        let (f, size) = sender::open_source(&source, 0, opener.as_deref()).map_err(|_| anyhow!("cannot read {name}"))?;
        let write = |off: u64| {
            let (f, target) = (&f, &target);
            async move {
                let mut buf = vec![0u8; (size - off).min(WRITE as u64) as usize];
                f.0.read_exact_at(&mut buf, off).map_err(|_| anyhow!("the file changed while it was read"))?;
                let done = off + buf.len() as u64 >= size;
                self.fs_call(id, json!({ "op": "write", "path": target, "off": off, "data": B64.encode(&buf), "done": done }), FS_PIECE_TIMEOUT).await.map(|_| ())
            }
        };
        // the first piece clears what an earlier try left, and the last one puts the file in place
        let last = size.div_ceil(WRITE as u64).saturating_sub(1);
        write(0).await?;
        futures_util::stream::iter((1..last).map(|i| Ok(i * WRITE as u64))).try_for_each_concurrent(FS_WINDOW, write).await?;
        if last > 0 {
            write(last * WRITE as u64).await?;
        }
        Ok(target)
    }

    async fn on_app(&self, peer: &str, msg: Value) -> (u16, Value) {
        if msg["kind"] == "fs" && self.fs_on.load(Ordering::SeqCst) {
            if let Some(ask) = self.requester() {
                return self.on_fs(&ask, peer, msg).await;
            }
        }
        let Some(ask) = self.requester().filter(|_| self.app_on.load(Ordering::SeqCst)) else { return (404, json!({ "error": "not-found" })) };
        match crate::jsbridge::ask(&ask, json!({ "op": "app", "peer": peer, "msg": msg }), Duration::from_secs(120)).await {
            Ok(v) => (v["status"].as_u64().filter(|s| (100..=599).contains(s)).unwrap_or(500) as u16, v.get("body").cloned().unwrap_or(Value::Null)),
            Err(_) => (500, json!({ "error": "internal" })),
        }
    }

    /// `/mesh/v1/stream/<path>` from a trusted device: the app's stream handler gets the live request
    /// and answers over a loopback pipe (head line, then the body until it ends).
    async fn on_stream(&self, peer: Option<Arc<str>>, req: crate::tls::Request) -> crate::guest::Resp {
        use http_body_util::BodyExt;
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
        let fail = |status: u16, error: &str| crate::guest::json_resp(status, &json!({ "error": error }));
        let Some(peer) = peer.filter(|p| self.trust_source.is_trusted(p)) else { return fail(403, "untrusted") };
        let Some(ask) = self.requester().filter(|_| self.stream_on.load(Ordering::SeqCst)) else { return fail(404, "not-found") };
        let path = req.uri().path().trim_start_matches("/mesh/v1/stream/").to_string();
        let query = req.uri().query().unwrap_or_default().to_string();
        let headers: serde_json::Map<String, Value> = req.headers().iter().filter_map(|(k, v)| Some((k.as_str().to_string(), json!(v.to_str().ok()?)))).collect();
        let (token, conn) = crate::jsbridge::expect();
        let remote_port = req.extensions().get::<std::net::SocketAddr>().map(|a| a.port());
        let gone = req.extensions().get::<crate::peer_close::PeerClose>().cloned();
        let ask_req = json!({ "op": "stream", "peer": &*peer, "method": req.method().as_str(), "path": path, "query": query, "headers": headers, "token": token, "remotePort": remote_port });
        let handled = crate::jsbridge::ask(&ask, ask_req, Duration::from_secs(30)).await.map(|v| v == true).unwrap_or(false);
        if !handled {
            crate::jsbridge::forget(&token);
            return fail(404, "not-found");
        }
        let Ok(sock) = crate::jsbridge::connected(&token, conn, Duration::from_secs(10)).await else { return fail(500, "internal") };
        let (rd, mut wr) = sock.into_split();
        // The request body goes to the app as it comes, in frames (u32 length, then the bytes); an
        // empty frame ends it. The pipe stays open both ways until the answer is done, so the app
        // always sees the core close it (the caller hung up).
        let mut body = req.into_body();
        let (answered, answer_done) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let mut ok = true;
            while let Some(Ok(f)) = body.frame().await {
                if let Ok(d) = f.into_data() {
                    if d.is_empty() {
                        continue;
                    }
                    if wr.write_all(&(d.len() as u32).to_be_bytes()).await.is_err() || wr.write_all(&d).await.is_err() {
                        ok = false;
                        break;
                    }
                }
            }
            if ok {
                let _ = wr.write_all(&[0, 0, 0, 0]).await;
            }
            // dropping the write half would half-close the pipe: hold it until the answer ends
            let _ = answer_done.await;
        });
        // the answer: one JSON head line {status, headers}, then the body
        let mut rd = tokio::io::BufReader::new(rd);
        let mut head = Vec::new();
        let n = (&mut rd).take(MAX_STREAM_HEAD as u64).read_until(b'\n', &mut head).await.unwrap_or(0);
        let Some(h) = (n > 0).then(|| serde_json::from_slice::<Value>(&head).ok()).flatten() else { return fail(500, "internal") };
        let mut b = hyper::Response::builder().status(h["status"].as_u64().filter(|s| (100..=599).contains(s)).unwrap_or(200) as u16);
        for (k, v) in h["headers"].as_object().cloned().unwrap_or_default() {
            if let Some(v) = v.as_str() {
                b = b.header(k.as_str(), v);
            }
        }
        // the body ends when the app ends it, or when the caller hangs up (the pipe then resets)
        let stream = futures_util::stream::unfold((rd, gone, answered), |(mut rd, gone, answered)| async move {
            let mut buf = vec![0u8; 16 * 1024];
            let read = async {
                match &gone {
                    Some(g) => tokio::select! {
                        r = rd.read(&mut buf) => r.ok(),
                        _ = g.closed() => None,
                    },
                    None => rd.read(&mut buf).await.ok(),
                }
            };
            match read.await {
                None | Some(0) => None,
                Some(n) => {
                    buf.truncate(n);
                    Some((Ok::<_, std::io::Error>(hyper::body::Frame::data(bytes::Bytes::from(buf))), (rd, gone, answered)))
                }
            }
        });
        b.body(http_body_util::StreamBody::new(stream).boxed_unsync()).unwrap_or_else(|_| fail(500, "internal"))
    }

    /// The route an app message or live stream may take, with the target's key.
    async fn direct_route(&self, query: &str) -> Result<(String, Route, Target)> {
        let id = self.resolve_device_id(query)?;
        if self.trust_source.get(&id).is_none() {
            bail!("That device is not paired.");
        }
        let route = self.route(&id).await;
        let t = self.target_of(&id, &route).ok_or_else(|| anyhow!("That device is not paired."))?;
        Ok((id, route, t))
    }

    /// Sends an app message (M10) to a trusted device, over the LAN when it is there, else through the
    /// hub. Errors when the device cannot be reached now.
    pub async fn app_send(&self, query: &str, msg: &Value, timeout: Duration) -> Result<Value> {
        let (id, route, t) = self.direct_route(query).await?;
        if !matches!(route, Route::Lan(..) | Route::Bt(..) | Route::Relay) {
            bail!("That device is not reachable now.");
        }
        let tr: Arc<dyn Transport> = match &route {
            Route::Lan(h, p) => Arc::new(sender::Lan::new(&self.id, h, *p, &t.device_id, Duration::from_secs(5))?),
            Route::Bt(p, _) => Arc::new(sender::Lan::new(&self.id, "127.0.0.1", *p, &t.device_id, Duration::from_secs(5))?),
            _ => self.transport_for(&route, &id, 0).0.ok_or_else(|| anyhow!("That device is not reachable now."))?,
        };
        let r = tr.request("POST", "/mesh/v1/app", bytes::Bytes::from(msg.to_string()), Some("application/json"), timeout).await?;
        Ok(json!({ "status": r.status, "body": r.json().ok().flatten().unwrap_or(Value::Null) }))
    }

    /// KVM: the device's LAN address for the UDP input lane (None: not on the LAN, or only over Bluetooth).
    pub async fn lan_host(&self, query: &str) -> Result<Option<String>> {
        let id = self.resolve_device_id(query)?;
        Ok(match self.route(&id).await {
            Route::Lan(h, _) => Some(h),
            _ => None,
        })
    }

    /// Pushes a live body (raw sound) to a paired device's stream handler, on the LAN only: the app
    /// writes the body into the pipe `token`. Resolves with the answer's status (at once on a refusal).
    pub async fn stream_post(&self, query: &str, path: &str, content_type: &str, token: &str) -> Result<u16> {
        use http_body_util::BodyExt;
        let pipe = crate::jsbridge::take_pipe(token).ok_or_else(|| anyhow!("no such stream"))?;
        let (_, route, t) = self.direct_route(query).await?;
        let (host, port) = match route {
            Route::Lan(h, p) => (h, p),
            Route::Bt(_, priority) => ("127.0.0.1".to_string(), priority), // live sound takes the link's priority lane
            _ => bail!("Live sound works when both devices are on the same Wi-Fi or linked over Bluetooth."),
        };
        let sock = crate::jsbridge::connected(token, pipe, Duration::from_secs(10)).await?;
        let tls = crate::tls::connect_pinned(&host, port, crate::tls::client_config(&self.id)?, &t.device_id, Duration::from_secs(5)).await?;
        let (mut send, conn) = hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(tls)).await?;
        let driver = tokio::spawn(async move {
            let _ = conn.await;
        });
        let stream = futures_util::stream::unfold(sock, |mut rd| async move {
            use tokio::io::AsyncReadExt;
            let mut buf = vec![0u8; 16 * 1024];
            match rd.read(&mut buf).await {
                Ok(0) | Err(_) => None,
                Ok(n) => {
                    buf.truncate(n);
                    Some((Ok::<_, std::io::Error>(hyper::body::Frame::data(bytes::Bytes::from(buf))), rd))
                }
            }
        });
        let req = hyper::Request::builder()
            .method("POST")
            .uri(format!("/mesh/v1/stream/{path}"))
            .header("host", format!("{host}:{port}"))
            .header("content-type", content_type)
            .body(http_body_util::StreamBody::new(stream).boxed_unsync())?;
        let res = tokio::time::timeout(Duration::from_secs(30 * 60), send.send_request(req)).await;
        driver.abort();
        Ok(res.map_err(|_| anyhow!("request timed out"))??.status().as_u16())
    }
}

impl Engine {
    /// Opens a live stream to a paired device's stream handler, on the LAN or a Bluetooth link: a GET
    /// (its body comes out of the pipe) or, with `content_type`, a POST (what the app writes to the pipe
    /// goes as the body until the app closes it). `{status}` alone when a GET is refused, else also
    /// `{token, port}` of the pipe and `localPort`, which `bt_backlog` takes.
    pub async fn stream_open(&self, query: &str, path: &str, content_type: Option<&str>) -> Result<Value> {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
        if path.bytes().chain(content_type.unwrap_or_default().bytes()).any(|b| b.is_ascii_control()) || path.contains(' ') {
            bail!("bad stream path");
        }
        let (_, route, t) = self.direct_route(query).await?;
        let (host, port) = match route {
            Route::Lan(h, p) => (h, p),
            Route::Bt(..) if path.split(['/', '?']).next() == Some("camera") => bail!("Camera needs Wi-Fi or a hotspot - this device is connected over Bluetooth."),
            // the link's priority lane: a file transfer does not starve it
            Route::Bt(normal, priority) => ("127.0.0.1".to_string(), if priority > 0 { priority } else { normal }),
            _ => bail!("That device is not on this network or a Bluetooth link: live sound and camera need one."),
        };
        let tls = crate::tls::connect_pinned(&host, port, crate::tls::client_config(&self.id)?, &t.device_id, Duration::from_secs(5)).await?;
        let local_port = tls.get_ref().0.local_addr()?.port();
        let mut tls = tokio::io::BufReader::new(tls);
        let head = match content_type {
            // HTTP/1.0: the body is never chunked
            None => format!("GET /mesh/v1/stream/{path} HTTP/1.0\r\nHost: meshdrop\r\n\r\n"),
            Some(ct) => format!("POST /mesh/v1/stream/{path} HTTP/1.1\r\nHost: meshdrop\r\nContent-Type: {ct}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"),
        };
        tls.write_all(head.as_bytes()).await?;
        tls.flush().await?;
        if content_type.is_none() {
            let answer = async {
                let mut head = Vec::new();
                loop {
                    let from = head.len();
                    let n = (&mut tls).take((MAX_STREAM_HEAD - from) as u64).read_until(b'\n', &mut head).await?;
                    if n == 0 {
                        bail!("The device closed the stream.");
                    }
                    if matches!(&head[from..], b"\r\n" | b"\n") {
                        return Ok(std::str::from_utf8(&head).ok().and_then(|h| h.split_whitespace().nth(1)?.parse::<u16>().ok()).unwrap_or(0));
                    }
                }
            };
            let status = tokio::time::timeout(Duration::from_secs(30), answer).await.map_err(|_| anyhow!("request timed out"))??;
            if status != 200 {
                return Ok(json!({ "status": status }));
            }
        }
        let (token, conn) = crate::jsbridge::expect();
        let out = json!({ "status": 200, "token": token, "port": crate::jsbridge::port(), "localPort": local_port });
        let sending = content_type.is_some();
        tokio::spawn(async move {
            let Ok(mut pipe) = crate::jsbridge::connected(&token, conn, Duration::from_secs(10)).await else { return };
            crate::jsbridge::small_send_buffer(&pipe, 64 * 1024);
            let (mut up, mut down) = (vec![0u8; 16 * 1024], vec![0u8; 16 * 1024]);
            loop {
                tokio::select! {
                    r = pipe.read(&mut up) => match r {
                        Ok(n) if n > 0 => {
                            if !sending {
                                continue;
                            }
                            let mut chunk = format!("{n:x}\r\n").into_bytes();
                            chunk.extend_from_slice(&up[..n]);
                            chunk.extend_from_slice(b"\r\n");
                            if tls.write_all(&chunk).await.is_err() || tls.flush().await.is_err() {
                                return;
                            }
                        }
                        // the app ended it
                        _ => break,
                    },
                    r = tls.read(&mut down) => match r {
                        // the answer to a POST says nothing the app needs
                        Ok(n) if n > 0 => {
                            if !sending && pipe.write_all(&down[..n]).await.is_err() {
                                break;
                            }
                        }
                        _ => {
                            let _ = pipe.shutdown().await;
                            return;
                        }
                    },
                }
            }
            let end = async {
                if sending && tls.write_all(b"0\r\n\r\n").await.is_ok() && tls.flush().await.is_ok() {
                    // let the last of it arrive: closing at once could reset the connection under it
                    while matches!(tls.read(&mut down).await, Ok(n) if n > 0) {}
                }
                let _ = tls.shutdown().await;
            };
            let _ = tokio::time::timeout(Duration::from_secs(5), end).await;
        });
        Ok(out)
    }
}

/// A live stream request (`/mesh/v1/stream/...`) and the trusted peer that sent it.
type StreamHook = Arc<dyn Fn(Option<Arc<str>>, crate::tls::Request) -> sender::BoxFut<'static, crate::guest::Resp> + Send + Sync>;

fn boxed_resp(r: hyper::Response<http_body_util::Full<bytes::Bytes>>) -> crate::guest::Resp {
    use http_body_util::BodyExt;
    r.map(|b| b.map_err(|never| match never {}).boxed_unsync())
}

async fn serve_mesh(listener: tokio::net::TcpListener, rx: Arc<Receiver>, id: Arc<Identity>, mut stop: tokio::sync::watch::Receiver<bool>, hub: Option<Arc<HubServer>>, stream: StreamHook) {
    let Ok(cfg) = crate::tls::server_config(&id) else { return };
    let acceptor = tokio_rustls::TlsAcceptor::from(cfg);
    loop {
        let (tcp, addr) = tokio::select! {
            _ = stop.changed() => return,
            a = listener.accept() => match a { Ok(a) => a, Err(_) => continue },
        };
        let (acceptor, rx, mut stop, hub, stream) = (acceptor.clone(), rx.clone(), stop.clone(), hub.clone(), stream.clone());
        let ip: Arc<str> = Arc::from(addr.ip().to_canonical().to_string());
        tokio::spawn(async move {
            let _ = tcp.set_nodelay(true);
            let Ok(Ok(tls)) = tokio::time::timeout(crate::tls::DEFAULT_CONNECT_TIMEOUT, acceptor.accept(tcp)).await else { return };
            let peer: Option<Arc<str>> = crate::tls::peer_device_id(&tls).map(Arc::from);
            // a live stream learns when its caller hangs up, even while it sends nothing
            let (tls, gone) = crate::peer_close::WatchedIo::new(tls);
            let svc = hyper::service::service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
                let (rx, peer, hub, ip, stream, gone) = (rx.clone(), peer.clone(), hub.clone(), ip.clone(), stream.clone(), gone.clone());
                async move {
                    // the hub's WebSocket shares the device's HTTPS port
                    if let Some(h) = hub.filter(|_| req.uri().path() == crate::hub_client::HUB_PATH) {
                        return Ok::<_, std::convert::Infallible>(boxed_resp(h.upgrade(peer, &ip, req)));
                    }
                    // live streams bypass the request/answer receiver: they last as long as they play
                    if req.uri().path().starts_with("/mesh/v1/stream/") {
                        let mut req = req;
                        req.extensions_mut().insert(addr); // its port finds a Bluetooth stream's backlog
                        req.extensions_mut().insert(gone);
                        return Ok(stream(peer, req).await);
                    }
                    Ok::<_, std::convert::Infallible>(boxed_resp(rx.handle(peer, receiver::boxed_request(req)).await))
                }
            });
            let conn = hyper::server::conn::http1::Builder::new().keep_alive(true).serve_connection(hyper_util::rt::TokioIo::new(tls), svc).with_upgrades();
            tokio::select! {
                _ = conn => {}
                _ = stop.changed() => {}
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        assert_eq!(truncate_alias(&"é".repeat(70)).encode_utf16().count(), 64);
        assert_eq!(truncate_alias(&format!("{}😀", "a".repeat(63))), "a".repeat(63));
        assert_eq!(backup_folder_name(" .. "), "phone");
        assert_eq!(backup_folder_name("Pixel/7"), "Pixel_7");
        assert_eq!(expand_cidr("192.168.1.0/30"), vec!["192.168.1.1", "192.168.1.2"]);
        assert_eq!(expand_cidr("10.0.0.0/24").len(), 254);
        assert!(expand_cidr("10.0.0.0/16").is_empty());
        assert!(is_transient_error(Some("offline")) && is_transient_error(Some("http-503 x")) && !is_transient_error(Some("http-404")) && !is_transient_error(Some("pin-mismatch")) && !is_transient_error(None));
    }
}
