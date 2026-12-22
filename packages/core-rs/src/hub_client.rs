//! The device side of the hub link, as `hub/client.ts`: connect, authenticate, keep the link alive,
//! apply pushed membership lists, serve relayed requests through the local receiver, and send
//! requests through the hub (`RelayTransport`, as `transfer/transport.ts`). Also `join_via_hub`
//! (mesh/join.ts). A revoked device stops for good.
//!
//! Handshake (JSON text frames): hub `{t:'hello', v:1, hub, nonce, hv?}`; device `{t:'auth', deviceId,
//! cert, nonce, sig, lan, mv, membership?}`; hub `{t:'welcome', sig, membership?, directory?,
//! relays?}`. Close 4403: revoked or not a member.
//!
//! Relay hubs (M9): while the main hub is unreachable the link goes to the first relay hub that
//! answers, and tries the main hub again every `failback`; linked to the main hub, it opens a short
//! "drain" link to each relay every `drain` so the relay hands over what it held for this device.

use crate::books::{system_clock, ReplayGuard};
use crate::canonical::{self, JVal};
use crate::identity::Identity;
use crate::members::{Accept, MembershipStore};
use crate::mesh::{self, Addr};
use crate::sender::{BoxFut, RelayReplyError, Transport};
use crate::tls::{self, PinnedResponse};
use anyhow::{anyhow, bail, Result};
use base64::Engine as _;
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

pub const HUB_AUTH_DOMAIN: &str = "meshdrop-hub-auth-v1";
pub const HUB_CTL_DOMAIN: &str = "meshdrop-hub-ctl-v1";
pub const HUB_PATH: &str = "/mesh/v1/hub";
pub const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024 + 64 * 1024;
pub const CLOSE_REVOKED: u16 = 4403;
pub const DEFAULT_BACKOFF_MS: [u64; 6] = [1000, 2000, 5000, 10000, 30000, 60000];
const DEFAULT_PING: Duration = Duration::from_millis(240_000);
const STABLE_LINK: Duration = Duration::from_millis(60_000);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_millis(15_000);
const ANSWER_CACHE_MAX: usize = 1024;
const DEFAULT_FAILBACK: Duration = Duration::from_millis(300_000);
const DEFAULT_DRAIN: Duration = Duration::from_millis(600_000);
/// A drain link closes after this long without traffic, or after DRAIN_MAX.
const DRAIN_IDLE: Duration = Duration::from_millis(15_000);
const DRAIN_MAX: Duration = Duration::from_millis(120_000);

/// The link is not online.
#[derive(Debug)]
pub struct HubOfflineError;

impl std::fmt::Display for HubOfflineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("hub link is not online")
    }
}

impl std::error::Error for HubOfflineError {}

fn jv(v: &Value) -> JVal {
    canonical::parse(&v.to_string()).expect("serde JSON parses")
}

fn sv(v: &JVal) -> Value {
    let mut t = String::new();
    canonical::stringify(v, &mut t);
    serde_json::from_str(&t).unwrap_or(Value::Null)
}

fn random_b64(n: usize, url: bool) -> String {
    let mut b = vec![0u8; n];
    SystemRandom::new().fill(&mut b).expect("randomness");
    if url {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
    } else {
        base64::engine::general_purpose::STANDARD.encode(b)
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64
}

// ---- WebSocket connections -----------------------------------------------------------------------

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}
type Ws = WebSocketStream<Box<dyn Io>>;

struct Url {
    secure: bool,
    host: String,
    port: u16,
    path: String,
}

/// `wss://host[:port]/path`, or `ws://` to a loopback address (a local ingress, tests).
fn parse_url(u: &str) -> Option<Url> {
    let (secure, rest) = if let Some(r) = u.strip_prefix("wss://") { (true, r) } else { (false, u.strip_prefix("ws://")?) };
    let (auth, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = if let Some(r) = auth.strip_prefix('[') {
        let end = r.find(']')?;
        let port = r[end + 1..].strip_prefix(':').map(|p| p.parse().ok()).unwrap_or(Some(if secure { 443 } else { 80 }))?;
        (r[..end].to_string(), port)
    } else {
        match auth.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), p.parse().ok()?),
            None => (auth.to_string(), if secure { 443 } else { 80 }),
        }
    };
    if host.is_empty() || (!secure && !matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1")) {
        return None;
    }
    Some(Url { secure, host, port, path: path.into() })
}

fn ws_config() -> WebSocketConfig {
    let mut c = WebSocketConfig::default();
    c.max_message_size = Some(MAX_FRAME_BYTES);
    c.max_frame_size = Some(MAX_FRAME_BYTES);
    c
}

/// Opens a WebSocket with this device's certificate. `pinned`: the hub's self-signed certificate is
/// accepted and its device id returned (the caller checks it); otherwise CA validation.
async fn open_ws(id: &Identity, u: &Url, pinned: bool) -> Result<(Ws, Option<String>)> {
    let tcp = tokio::net::TcpStream::connect((u.host.as_str(), u.port)).await?;
    tcp.set_nodelay(true)?;
    let (io, seen): (Box<dyn Io>, Option<String>) = if u.secure {
        let cfg = if pinned { tls::client_config(id)? } else { tls::ca_client_config(id)? };
        let name = rustls::pki_types::ServerName::try_from(u.host.clone()).map_err(|_| anyhow!("bad hub host {}", u.host))?;
        let conn = tokio_rustls::TlsConnector::from(cfg).connect(name, tcp).await?;
        let seen = tls::server_device_id(&conn);
        (Box::new(conn), seen)
    } else {
        (Box::new(tcp), None)
    };
    let host = if u.host.contains(':') { format!("[{}]:{}", u.host, u.port) } else { format!("{}:{}", u.host, u.port) };
    let url = format!("{}://{host}{}", if u.secure { "wss" } else { "ws" }, u.path);
    let (ws, _) = tokio_tungstenite::client_async_with_config(url, io, Some(ws_config())).await?;
    Ok((ws, seen))
}

/// The next text frame as a JSON object (binary or anything else: an error).
async fn next_json(ws: &mut Ws) -> Result<serde_json::Map<String, Value>> {
    loop {
        match ws.next().await {
            Some(Ok(Message::Text(t))) => {
                return serde_json::from_str::<Value>(t.as_str())?.as_object().cloned().ok_or_else(|| anyhow!("not an object"));
            }
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
            Some(Ok(Message::Close(f))) => bail!("closed {}", f.map_or(1005, |f| u16::from(f.code))),
            Some(Ok(_)) => bail!("unexpected binary frame"),
            Some(Err(e)) => return Err(e.into()),
            None => bail!("closed"),
        }
    }
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

// ---- the client ----------------------------------------------------------------------------------

/// A relayed request's answer from the local receiver.
pub struct Answer {
    pub status: u16,
    pub content_type: Option<String>,
    pub body: Bytes,
    /// The handler took over the reply (live streams): nothing is sent.
    pub no_reply: bool,
}

/// Serves a relayed request: (peer, method, path, content type, body).
pub type Handler = Arc<dyn Fn(String, String, String, Option<String>, Bytes) -> BoxFut<'static, Answer> + Send + Sync>;

pub struct HubOptions {
    pub id: Arc<Identity>,
    pub members: Arc<MembershipStore>,
    pub handler: Handler,
    /// This device's LAN addresses, reported to the hub's directory.
    pub lan_addrs: Box<dyn Fn() -> Vec<Addr> + Send + Sync>,
    /// The hub's LAN address if known (tried first, pinned to the hub's device id).
    pub hub_lan: Option<Box<dyn Fn() -> Option<Addr> + Send + Sync>>,
    pub backoff_ms: Vec<u64>,
    pub ping: Duration,
    pub answer_cache: usize,
    /// Relay hubs from the verified relay list: (device id, URLs).
    pub relays: Option<Box<dyn Fn() -> Vec<(String, Vec<String>)> + Send + Sync>>,
    /// On a relay hub, how often to try the main hub again.
    pub failback: Duration,
    /// On the main hub, how often to fetch what relay hubs held for this device.
    pub drain: Duration,
    /// Link events as JSON: online, offline, membership, revoked, refused, directory, relays,
    /// invite-used, held-delivered, held-failed, control.
    pub on_event: Box<dyn Fn(Value) + Send + Sync>,
}

impl HubOptions {
    pub fn new(id: Arc<Identity>, members: Arc<MembershipStore>, handler: Handler, on_event: Box<dyn Fn(Value) + Send + Sync>) -> HubOptions {
        HubOptions { id, members, handler, lan_addrs: Box::new(Vec::new), hub_lan: None, backoff_ms: DEFAULT_BACKOFF_MS.to_vec(), ping: DEFAULT_PING, answer_cache: ANSWER_CACHE_MAX, relays: None, failback: DEFAULT_FAILBACK, drain: DEFAULT_DRAIN, on_event }
    }
}

type Frame = (JVal, Vec<u8>);

struct Inner {
    o: HubOptions,
    state: Mutex<&'static str>,
    tx: Mutex<Option<mpsc::UnboundedSender<Message>>>,
    linked_to: Mutex<Option<String>>,
    pending: Mutex<HashMap<String, oneshot::Sender<Frame>>>,
    joins: Mutex<HashMap<String, oneshot::Sender<Value>>>,
    replay: Mutex<ReplayGuard>,
    answers: Mutex<(HashMap<String, Vec<u8>>, VecDeque<String>)>,
    inflight: Mutex<HashSet<String>>,
    directory: Mutex<Value>,
    stopped: AtomicBool,
    run: AtomicU64,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

#[derive(Clone)]
pub struct HubClient(Arc<Inner>);

enum LinkEnd {
    Closed(Option<u16>),
    /// The link moved to another hub (failback to the main hub): run that one now.
    Switch(Ws, String),
}

/// Where to link: `relay` names a relay hub (its hello must name it).
#[derive(Clone)]
struct Target {
    url: String,
    pinned: bool,
    relay: Option<String>,
}

impl HubClient {
    pub fn new(o: HubOptions) -> HubClient {
        HubClient(Arc::new(Inner {
            o,
            state: Mutex::new("idle"),
            tx: Mutex::new(None),
            linked_to: Mutex::new(None),
            pending: Mutex::new(HashMap::new()),
            joins: Mutex::new(HashMap::new()),
            replay: Mutex::new(ReplayGuard::new(10_000, 600_000, system_clock())),
            answers: Mutex::new((HashMap::new(), VecDeque::new())),
            inflight: Mutex::new(HashSet::new()),
            directory: Mutex::new(json!([])),
            stopped: AtomicBool::new(true),
            run: AtomicU64::new(0),
            task: Mutex::new(None),
        }))
    }

    pub fn state(&self) -> &'static str {
        *self.0.state.lock().unwrap()
    }

    fn set_state(&self, s: &'static str) {
        *self.0.state.lock().unwrap() = s;
    }

    fn emit(&self, e: Value) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (self.0.o.on_event)(e)));
    }

    /// The hub's device id per the current list.
    pub fn hub_device_id(&self) -> String {
        self.0.o.members.hub().0
    }

    /// The hub this link is on while online.
    pub fn linked_hub(&self) -> Option<String> {
        if self.state() == "online" {
            self.0.linked_to.lock().unwrap().clone()
        } else {
            None
        }
    }

    pub fn directory(&self) -> Value {
        self.0.directory.lock().unwrap().clone()
    }

    /// Starts the link (inside a tokio runtime).
    pub fn start(&self) {
        let s = self.state();
        if s == "revoked" || !self.0.stopped.load(Ordering::SeqCst) {
            return;
        }
        self.0.stopped.store(false, Ordering::SeqCst);
        let run = self.0.run.fetch_add(1, Ordering::SeqCst) + 1;
        let me = self.clone();
        *self.0.task.lock().unwrap() = Some(tokio::spawn(async move { me.connect_loop(run).await }));
    }

    pub fn stop(&self) {
        self.0.stopped.store(true, Ordering::SeqCst);
        self.0.run.fetch_add(1, Ordering::SeqCst);
        if let Some(t) = self.0.task.lock().unwrap().take() {
            t.abort();
        }
        *self.0.tx.lock().unwrap() = None;
        self.fail_pending();
        if self.state() != "revoked" && self.state() != "refused" {
            self.set_state("idle");
        }
    }

    /// The network changed: the link may be half-open and announced old LAN addresses. Drops it and
    /// connects again at once, with the backoff reset.
    pub fn relink(&self) {
        let was = self.state();
        if self.0.stopped.load(Ordering::SeqCst) || matches!(was, "revoked" | "refused") {
            return;
        }
        self.stop();
        if was == "online" {
            self.emit(json!({ "type": "offline" }));
        }
        self.start();
    }

    fn live(&self, run: u64) -> bool {
        !self.0.stopped.load(Ordering::SeqCst) && self.0.run.load(Ordering::SeqCst) == run
    }

    fn targets(&self) -> Vec<Target> {
        let mut out = Vec::new();
        if let Some(lan) = self.0.o.hub_lan.as_ref().and_then(|f| f()) {
            let host = if lan.host.contains(':') { format!("[{}]", lan.host) } else { lan.host.clone() };
            out.push(Target { url: format!("wss://{host}:{}{HUB_PATH}", lan.port), pinned: true, relay: None });
        }
        for u in self.0.o.members.hub().1 {
            if parse_url(&u).is_some() {
                out.push(Target { url: u, pinned: false, relay: None });
            }
        }
        out
    }

    fn relay_targets(&self) -> Vec<Target> {
        let me = &self.0.o.id.device_id;
        let mut out = Vec::new();
        for (id, urls) in self.0.o.relays.as_ref().map(|f| f()).unwrap_or_default() {
            if id == *me || !crate::trust::TrustSource::is_trusted(self.0.o.members.as_ref(), &id) {
                continue;
            }
            for u in urls {
                if parse_url(&u).is_some() {
                    out.push(Target { url: u, pinned: false, relay: Some(id.clone()) });
                }
            }
        }
        out
    }

    async fn connect_loop(self, run: u64) {
        let mut attempt = 0usize;
        loop {
            if !self.live(run) || matches!(self.state(), "revoked" | "refused") {
                return;
            }
            self.set_state("connecting");
            // the main hub first; only when none of its addresses answers, a relay hub
            let all: Vec<Target> = self.targets().into_iter().chain(self.relay_targets()).collect();
            for t in all {
                if !self.live(run) {
                    return;
                }
                let Ok(Ok((ws, hub))) = tokio::time::timeout(HANDSHAKE_TIMEOUT, self.handshake(&t, false)).await else { continue };
                if !self.live(run) {
                    return;
                }
                let since = Instant::now();
                let mut link = Some((ws, hub));
                let mut code = None;
                while let Some((ws, hub)) = link.take() {
                    match self.run_link(ws, hub, run).await {
                        LinkEnd::Closed(c) => code = c,
                        LinkEnd::Switch(ws, hub) => link = Some((ws, hub)),
                    }
                }
                if since.elapsed() >= STABLE_LINK {
                    attempt = 0;
                }
                if code == Some(CLOSE_REVOKED) && self.state() != "revoked" {
                    self.refused();
                }
                break;
            }
            if !self.live(run) || matches!(self.state(), "revoked" | "refused") {
                return;
            }
            self.set_state("connecting");
            let delay = self.0.o.backoff_ms.get(attempt.min(self.0.o.backoff_ms.len().saturating_sub(1))).copied().unwrap_or(60_000);
            attempt += 1;
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
    }

    /// Connects and authenticates; returns the link and the hub's device id.
    /// `drain`: a short link to a relay that only takes held deliveries.
    async fn handshake(&self, t: &Target, drain: bool) -> Result<(Ws, String)> {
        let (id, members) = (&self.0.o.id, &self.0.o.members);
        let (url, pinned) = (t.url.as_str(), t.pinned);
        let hub_id = members.hub().0;
        let u = parse_url(url).ok_or_else(|| anyhow!("bad hub url"))?;
        let (mut ws, seen) = open_ws(id, &u, pinned).await?;
        let my_nonce = random_b64(32, false);
        let hello = next_json(&mut ws).await?;
        if hello.get("t").and_then(Value::as_str) == Some("revoked") {
            self.on_revoked_notice(hello.get("s").cloned().unwrap_or(Value::Null));
            bail!("revoked");
        }
        let (Some(hub), Some(nonce)) = (hello.get("hub").and_then(Value::as_str).filter(|h| is_hex64(h)), hello.get("nonce").and_then(Value::as_str)) else { bail!("bad hello") };
        if hello.get("t").and_then(Value::as_str) != Some("hello") || (pinned && seen.as_deref() != Some(hub)) {
            bail!("bad hello");
        }
        if t.relay.as_deref().is_some_and(|r| r != hub) {
            bail!("bad hello");
        }
        let hello_hub = hub.to_string();
        let sig = canonical::sign_domain(HUB_AUTH_DOMAIN, format!("{hello_hub}\0{}\0{nonce}", id.device_id).as_bytes(), &id.key)?;
        let lan: Vec<Value> = (self.0.o.lan_addrs)().iter().map(|a| json!({ "host": a.host, "port": a.port })).collect();
        let mut auth = json!({ "t": "auth", "deviceId": id.device_id, "cert": base64::engine::general_purpose::STANDARD.encode(&id.cert_der), "nonce": my_nonce, "sig": sig, "lan": lan, "mv": members.version() });
        // our list is at least as new as the hub's: hand it over (a recovered hub adopts it)
        if hello.get("hv").and_then(Value::as_f64).is_some_and(|hv| members.version() >= hv) {
            auth["membership"] = members.current_json();
        }
        ws.send(Message::text(auth.to_string())).await?;
        let m = next_json(&mut ws).await?;
        match m.get("t").and_then(Value::as_str) {
            Some("revoked") => {
                self.on_revoked_notice(m.get("s").cloned().unwrap_or(Value::Null));
                bail!("revoked");
            }
            Some("welcome") => {}
            _ => bail!("no welcome"),
        }
        if hello_hub != hub_id && t.relay.is_none() {
            // only after a recovery: a newer root-signed list must name the new hub
            let s = m.get("membership").ok_or_else(|| anyhow!("no list from a new hub"))?;
            members.accept(&jv(s))?;
            if members.hub().0 != hello_hub {
                bail!("unexpected hub");
            }
            self.emit(json!({ "type": "membership", "s": members.current_json() }));
        }
        let point = members.point_of(&hello_hub).ok_or_else(|| anyhow!("unknown hub key"))?;
        let ok = m.get("sig").and_then(Value::as_str).is_some_and(|sig| canonical::verify_domain(HUB_AUTH_DOMAIN, format!("hub\0{}\0{my_nonce}", id.device_id).as_bytes(), sig, &point));
        if !ok {
            bail!("hub signature does not verify");
        }
        if let Some(s) = m.get("membership") {
            self.apply_membership(s);
        }
        if let Some(r) = m.get("relays") {
            self.emit(json!({ "type": "relays", "s": r }));
        }
        if let Some(d) = m.get("directory").filter(|d| d.is_array() && !drain) {
            *self.0.directory.lock().unwrap() = d.clone();
        }
        Ok((ws, hello_hub))
    }

    async fn run_link(&self, ws: Ws, hub: String, run: u64) -> LinkEnd {
        let (mut sink, mut stream) = ws.split();
        let (tx, mut rx) = mpsc::unbounded_channel::<Message>();
        *self.0.tx.lock().unwrap() = Some(tx.clone());
        *self.0.linked_to.lock().unwrap() = Some(hub);
        self.set_state("online");
        self.emit(json!({ "type": "online" }));
        let writer = tokio::spawn(async move {
            while let Some(m) = rx.recv().await {
                if sink.send(m).await.is_err() {
                    break;
                }
            }
            let _ = sink.close().await;
        });
        // on a relay: try the main hub again now and then; on the main hub: drain the relays
        let main = self.hub_device_id();
        let (sw_tx, mut sw_rx) = mpsc::channel::<(Ws, String)>(1);
        let side = {
            let me = self.clone();
            let on_main = *self.0.linked_to.lock().unwrap() == Some(main.clone());
            let has_relays = !self.relay_targets().is_empty();
            tokio::spawn(async move {
                if !on_main {
                    loop {
                        tokio::time::sleep(me.0.o.failback).await;
                        if !me.live(run) {
                            return;
                        }
                        for t in me.targets() {
                            if let Ok(Ok(l)) = tokio::time::timeout(HANDSHAKE_TIMEOUT, me.handshake(&t, false)).await {
                                let _ = sw_tx.send(l).await;
                                return;
                            }
                        }
                    }
                } else if has_relays {
                    tokio::time::sleep(Duration::from_millis(2000)).await;
                    loop {
                        if !me.live(run) {
                            return;
                        }
                        me.drain_relays().await;
                        tokio::time::sleep(me.0.o.drain).await;
                    }
                }
            })
        };
        let ping = self.0.o.ping;
        let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + ping, ping);
        let mut last_rx = Instant::now();
        let code = loop {
            tokio::select! {
                m = stream.next() => {
                    last_rx = Instant::now();
                    match m {
                        Some(Ok(Message::Text(t))) => self.on_text(t.as_str()),
                        Some(Ok(Message::Binary(b))) => {
                            let me = self.clone();
                            tokio::spawn(async move { me.on_frame(b.to_vec(), None).await });
                        }
                        Some(Ok(Message::Close(f))) => break Err(f.map(|f| u16::from(f.code))),
                        Some(Ok(_)) => {}
                        Some(Err(_)) | None => break Err(None),
                    }
                    if matches!(self.state(), "revoked" | "refused") || !self.live(run) {
                        break Err(None);
                    }
                }
                Some(l) = sw_rx.recv() => break Ok(l),
                _ = tick.tick() => {
                    // nothing (not even a pong) for two periods: half-open, drop it and relink
                    if last_rx.elapsed() > 2 * ping {
                        break Err(None);
                    }
                    let _ = tx.send(Message::text(r#"{"t":"ping"}"#));
                }
            }
        };
        side.abort();
        writer.abort();
        let code = match code {
            Ok((ws, hub)) => {
                // moving to the main hub: the old link goes quietly; what was in flight on it fails
                // now and is retried by its senders
                *self.0.tx.lock().unwrap() = None;
                self.fail_pending();
                return LinkEnd::Switch(ws, hub);
            }
            Err(c) => c,
        };
        if !self.live(run) {
            // stopped or relinked meanwhile: the state and the sender may already be the next link's
            return LinkEnd::Closed(code);
        }
        *self.0.tx.lock().unwrap() = None;
        self.fail_pending();
        if !matches!(self.state(), "revoked" | "refused") {
            self.set_state(if self.0.stopped.load(Ordering::SeqCst) { "idle" } else { "connecting" });
            self.emit(json!({ "type": "offline" }));
        }
        LinkEnd::Closed(code)
    }

    /// Linked to the main hub: a short link to each relay so it hands over what it held for us.
    async fn drain_relays(&self) {
        let mut done = HashSet::new();
        for t in self.relay_targets() {
            let relay = t.relay.clone().unwrap_or_default();
            if done.contains(&relay) {
                continue;
            }
            if let Ok(Ok((ws, _))) = tokio::time::timeout(HANDSHAKE_TIMEOUT, self.handshake(&t, true)).await {
                done.insert(relay);
                let me = self.clone();
                tokio::spawn(async move { me.drain_link(ws).await });
            }
        }
    }

    /// Answers what a relay replays on a drain link, then closes once quiet (or after DRAIN_MAX).
    async fn drain_link(&self, ws: Ws) {
        let (mut sink, mut stream) = ws.split();
        let (tx, mut rx) = mpsc::unbounded_channel::<Message>();
        let writer = tokio::spawn(async move {
            while let Some(m) = rx.recv().await {
                if sink.send(m).await.is_err() {
                    break;
                }
            }
            let _ = sink.close().await;
        });
        let end = tokio::time::Instant::now() + DRAIN_MAX;
        loop {
            let idle = (tokio::time::Instant::now() + DRAIN_IDLE).min(end);
            match tokio::time::timeout_at(idle, stream.next()).await {
                Ok(Some(Ok(Message::Binary(b)))) => {
                    let (me, tx) = (self.clone(), tx.clone());
                    tokio::spawn(async move { me.on_frame(b.to_vec(), Some(tx)).await });
                }
                Ok(Some(Ok(Message::Text(t)))) => self.on_text(t.as_str()),
                Ok(Some(Ok(Message::Close(_)) | Err(_))) | Ok(None) | Err(_) => break,
                Ok(Some(Ok(_))) => {}
            }
            if self.0.stopped.load(Ordering::SeqCst) {
                break;
            }
        }
        let _ = tx.send(Message::Close(None));
        drop(tx);
        let _ = tokio::time::timeout(Duration::from_secs(1), writer).await;
    }

    fn fail_pending(&self) {
        self.0.pending.lock().unwrap().clear(); // dropping the senders fails the waiters
    }

    fn send(&self, m: Message) -> bool {
        match self.0.tx.lock().unwrap().as_ref() {
            Some(tx) if self.state() == "online" => tx.send(m).is_ok(),
            _ => false,
        }
    }

    /// Sends a JSON control message to the hub; false if not online.
    pub fn send_control(&self, m: &Value) -> bool {
        self.send(Message::text(m.to_string()))
    }

    /// A control message that changes the mesh, signed with this device's key.
    fn signed(&self, mut m: Value) -> Result<Value> {
        m["ts"] = json!(now_ms());
        let sig = canonical::sign_domain(HUB_CTL_DOMAIN, canonical::canonical(&jv(&m))?.as_bytes(), &self.0.o.id.key)?;
        m["sig"] = json!(sig);
        Ok(m)
    }

    /// Lets the hub enforce an invite this device created.
    pub fn register_invite(&self, i: &mesh::Invite, uses: u32) -> bool {
        let ttl = i.expires_at.saturating_sub(now_ms());
        let mut m = json!({ "t": "invite", "secret": base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&i.secret), "ttlMs": ttl });
        if uses > 1 {
            m["uses"] = json!(uses);
        }
        self.signed(m).is_ok_and(|m| self.send_control(&m))
    }

    /// Asks the hub to sign a new member in; resolves with the new signed list.
    pub async fn request_join(&self, new_member: Value, timeout: Duration) -> Result<Value> {
        let req_id = random_b64(9, true);
        let (tx, rx) = oneshot::channel();
        self.0.joins.lock().unwrap().insert(req_id.clone(), tx);
        let m = self.signed(json!({ "t": "join", "reqId": req_id, "newMember": new_member }))?;
        if !self.send_control(&m) {
            self.0.joins.lock().unwrap().remove(&req_id);
            return Err(HubOfflineError.into());
        }
        let r = tokio::time::timeout(timeout, rx).await;
        self.0.joins.lock().unwrap().remove(&req_id);
        let m = match r {
            Ok(Ok(m)) => m,
            _ => return Err(HubOfflineError.into()),
        };
        if m["ok"] == true {
            self.apply_membership(&m["membership"]);
            Ok(m["membership"].clone())
        } else {
            bail!("{}", m["error"].as_str().unwrap_or("join refused"))
        }
    }

    /// Sends a sealed request envelope through the hub and waits for its answer.
    pub async fn request(&self, header: &JVal, body: &[u8], timeout: Duration) -> Result<Frame> {
        let id = sv(header)["id"].as_str().unwrap_or_default().to_string();
        let (tx, rx) = oneshot::channel();
        self.0.pending.lock().unwrap().insert(id.clone(), tx);
        if !self.send(Message::binary(mesh::encode_frame(header, body)?)) {
            self.0.pending.lock().unwrap().remove(&id);
            return Err(HubOfflineError.into());
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(f)) => Ok(f),
            Ok(Err(_)) => Err(HubOfflineError.into()),
            Err(_) => {
                self.0.pending.lock().unwrap().remove(&id);
                bail!("relay request timed out")
            }
        }
    }

    fn on_text(&self, t: &str) {
        let Ok(Value::Object(m)) = serde_json::from_str::<Value>(t) else { return };
        let kind = m.get("t").and_then(Value::as_str).unwrap_or_default();
        match kind {
            "membership" => self.apply_membership(m.get("s").unwrap_or(&Value::Null)),
            "directory" => {
                if let Some(d) = m.get("devices").filter(|d| d.is_array()) {
                    *self.0.directory.lock().unwrap() = d.clone();
                    self.emit(json!({ "type": "directory", "devices": d }));
                }
            }
            "revoked" => self.on_revoked_notice(m.get("s").cloned().unwrap_or(Value::Null)),
            "invite-used" => self.emit(json!({ "type": "invite-used" })),
            "held-delivered" | "held-failed" => self.emit(json!({ "type": kind, "m": m })),
            "relays" => self.emit(json!({ "type": "relays", "s": m.get("s") })),
            _ => {
                if kind == "join-result" {
                    if let Some(tx) = m.get("reqId").and_then(Value::as_str).and_then(|r| self.0.joins.lock().unwrap().remove(r)) {
                        let _ = tx.send(Value::Object(m.clone()));
                    }
                }
                self.emit(json!({ "type": "control", "m": m }));
            }
        }
    }

    fn apply_membership(&self, s: &Value) {
        let Ok(parsed) = canonical::parse(&s.to_string()) else { return };
        if let Ok(Accept::Updated) = self.0.o.members.accept(&parsed) {
            self.emit(json!({ "type": "membership", "s": s }));
            if self.0.o.members.is_revoked(&self.0.o.id.device_id) {
                self.revoked();
            }
        }
    }

    /// A revocation counts only with proof: a root-signed list, at least as new as ours, without us.
    fn on_revoked_notice(&self, s: Value) {
        let members = &self.0.o.members;
        if let Ok(parsed) = canonical::parse(&s.to_string()) {
            if let Ok(list) = mesh::verify_signed(&parsed, &members.anchor) {
                let l = sv(&list);
                let listed = l["members"].as_array().is_some_and(|a| a.iter().any(|x| x["deviceId"] == self.0.o.id.device_id.as_str()));
                if l["version"].as_f64().unwrap_or(0.0) >= members.version() && !listed {
                    let _ = members.accept(&parsed);
                    self.revoked();
                    return;
                }
            }
        }
        self.refused();
    }

    fn end(&self, state: &'static str) {
        let cur = self.state();
        if cur == "revoked" || cur == state {
            return;
        }
        self.set_state(state);
        self.0.stopped.store(true, Ordering::SeqCst);
        *self.0.tx.lock().unwrap() = None;
        self.fail_pending();
        self.emit(json!({ "type": state }));
    }

    fn revoked(&self) {
        self.end("revoked");
    }

    fn refused(&self) {
        if self.state() != "revoked" {
            self.end("refused");
        }
    }

    /// A relayed frame; answers go back on `reply` (a drain link) or on the main link.
    async fn on_frame(&self, buf: Vec<u8>, reply: Option<mpsc::UnboundedSender<Message>>) {
        let out = |m: Message| match &reply {
            Some(tx) => tx.send(m).is_ok(),
            None => self.send(m),
        };
        let Ok((header, body)) = mesh::decode_frame(&buf) else { return };
        let h = sv(&header);
        let body = body.to_vec();
        let id = h["id"].as_str().unwrap_or_default().to_string();
        if h["kind"] == "res" {
            if let Some(tx) = self.0.pending.lock().unwrap().remove(&id) {
                let _ = tx.send((header, body));
            }
            return;
        }
        let (me, members) = (&self.0.o.id.device_id, &self.0.o.members);
        let from = h["from"].as_str().unwrap_or_default().to_string();
        if mesh::open_envelope(&header, &body, |d| members.point_of(d)).is_err() {
            // forged or tampered: no answer. A sender we do not know gets a signed refusal, so a hub
            // replaying for it does not wait forever.
            if h["to"] == me.as_str() && members.point_of(&from).is_none() {
                let res = json!({ "v": 1, "kind": "res", "id": id, "from": me, "to": from, "status": 403, "contentType": "application/json" });
                let body = br#"{"error":"untrusted"}"#;
                if let Ok(sealed) = mesh::seal_envelope(&jv(&res), body, &self.0.o.id.key) {
                    if let Ok(f) = mesh::encode_frame(&sealed, body) {
                        out(Message::binary(f));
                    }
                }
            }
            return;
        }
        if h["to"] != me.as_str() {
            return;
        }
        let key = format!("{from}:{id}");
        if self.0.replay.lock().unwrap().seen(&key) {
            // a repeat: one in flight is answered when it ends; a finished one from the cache;
            // an evicted answer runs again (every receiver route is idempotent)
            if self.0.inflight.lock().unwrap().contains(&key) {
                return;
            }
            let cached = self.0.answers.lock().unwrap().0.get(&key).cloned();
            if let Some(f) = cached {
                out(Message::binary(f));
                return;
            }
        }
        self.0.inflight.lock().unwrap().insert(key.clone());
        let fut = (self.0.o.handler)(from.clone(), h["method"].as_str().unwrap_or_default().into(), h["path"].as_str().unwrap_or_default().into(), h["contentType"].as_str().map(String::from), Bytes::from(body));
        let a = fut.await;
        self.0.inflight.lock().unwrap().remove(&key);
        if a.no_reply {
            return;
        }
        let mut res = json!({ "v": 1, "kind": "res", "id": id, "from": me, "to": from, "status": a.status });
        if let Some(ct) = &a.content_type {
            res["contentType"] = json!(ct);
        }
        let Ok(sealed) = mesh::seal_envelope(&jv(&res), &a.body, &self.0.o.id.key) else { return };
        let Ok(frame) = mesh::encode_frame(&sealed, &a.body) else { return };
        {
            let mut cache = self.0.answers.lock().unwrap();
            cache.0.insert(key.clone(), frame.clone());
            cache.1.push_back(key);
            while cache.0.len() > self.0.o.answer_cache {
                let Some(old) = cache.1.pop_front() else { break };
                cache.0.remove(&old);
            }
        }
        out(Message::binary(frame));
    }
}

// ---- sending through the hub ---------------------------------------------------------------------

const HUB_ERRORS: [u16; 5] = [400, 500, 503, 504, 507];

/// Requests as signed envelopes through the hub link. Held mode: the offer carries `holdBytes`, so
/// an offline target's session is stored on the hub, whose own 2xx replies are then accepted too.
pub struct RelayTransport {
    pub id: Arc<Identity>,
    pub hub: HubClient,
    pub to: String,
    pub held: bool,
    pub hold_bytes: u64,
    latched: AtomicBool,
}

impl RelayTransport {
    pub fn new(id: Arc<Identity>, hub: HubClient, to: &str, held: Option<u64>) -> RelayTransport {
        RelayTransport { id, hub, to: to.into(), held: held.is_some(), hold_bytes: held.unwrap_or(0), latched: AtomicBool::new(false) }
    }

    fn is_held(&self) -> bool {
        self.held || self.latched.load(Ordering::SeqCst)
    }

    async fn go(&self, method: &str, path: &str, body: Bytes, ctype: Option<&str>, timeout: Duration) -> Result<PinnedResponse> {
        let id = random_b64(16, true);
        let mut h = json!({ "v": 1, "kind": "req", "id": id, "from": self.id.device_id, "to": self.to, "method": method, "path": path });
        if let Some(ct) = ctype {
            h["contentType"] = json!(ct);
        }
        let is_offer = method == "POST" && path == "/mesh/v1/offer";
        if self.is_held() && is_offer {
            h["holdBytes"] = json!(self.hold_bytes);
        }
        let sealed = mesh::seal_envelope(&jv(&h), &body, &self.id.key)?;
        let (rh, rb) = self.hub.request(&sealed, &body, timeout).await?;
        let members = &self.hub.0.o.members;
        if mesh::open_envelope(&rh, &rb, |d| members.point_of(d)).is_err() {
            return Err(RelayReplyError("relay reply does not verify".into()).into());
        }
        let r = sv(&rh);
        if r["kind"] != "res" || r["id"] != id.as_str() || r["to"] != self.id.device_id.as_str() {
            return Err(RelayReplyError("relay reply for another request".into()).into());
        }
        let status = r["status"].as_u64().unwrap_or(0) as u16;
        let from = r["from"].as_str().unwrap_or_default();
        if from != self.to {
            let hub_id = self.hub.linked_hub().unwrap_or_else(|| self.hub.hub_device_id());
            let mut allowed = from == hub_id && (HUB_ERRORS.contains(&status) || (self.is_held() && ((200..300).contains(&status) || status == 403 || status == 409)));
            let held_body = serde_json::from_slice::<Value>(&rb).ok().is_some_and(|j| j["held"] == true);
            if !allowed && from == hub_id && !self.held && is_offer && status == 200 && held_body {
                // resuming an upload the hub already holds for an offline target: continue as held
                self.latched.store(true, Ordering::SeqCst);
                allowed = true;
            }
            if !allowed {
                return Err(RelayReplyError("relay reply from an unexpected device".into()).into());
            }
        }
        let ct = r["contentType"].as_str().map(String::from);
        let json_ct = ct.as_deref().is_some_and(|c| {
            let l = c.to_ascii_lowercase();
            l.strip_prefix("application/json").is_some_and(|rest| rest.trim_start().is_empty() || rest.trim_start().starts_with(';'))
        });
        if json_ct && !rb.is_empty() && serde_json::from_slice::<Value>(&rb).is_err() {
            return Err(RelayReplyError("invalid JSON in application/json response".into()).into());
        }
        Ok(PinnedResponse { status, content_type: ct, body: Bytes::from(rb) })
    }
}

impl Transport for RelayTransport {
    fn kind(&self) -> &'static str {
        if self.is_held() {
            "held"
        } else {
            "relay"
        }
    }
    fn request<'a>(&'a self, method: &'a str, path: &'a str, body: Bytes, ctype: Option<&'a str>, timeout: Duration) -> BoxFut<'a, Result<PinnedResponse>> {
        Box::pin(self.go(method, path, body, ctype, timeout))
    }
}

// ---- joining through the hub ---------------------------------------------------------------------

/// Redeems an invite through the hub's public URL (mesh/join.ts `joinViaHub`).
pub async fn join_via_hub(id: &Identity, uri: &str, alias: &str, home: &std::path::Path) -> Result<()> {
    let invite = mesh::parse_invite_uri(uri)?;
    if invite.hub_urls.is_empty() {
        bail!("the invite has no hub URL");
    }
    let mut last = anyhow!("no hub URL answered");
    for url in &invite.hub_urls {
        match tokio::time::timeout(Duration::from_millis(15_000), join_once(id, &invite, alias, home, url)).await {
            Ok(Ok(())) => return Ok(()),
            Ok(Err(e)) => {
                if e.to_string().starts_with("join refused") {
                    return Err(e);
                }
                last = e;
            }
            Err(_) => last = anyhow!("hub did not answer"),
        }
    }
    Err(last)
}

async fn join_once(id: &Identity, invite: &mesh::Invite, alias: &str, home: &std::path::Path, url: &str) -> Result<()> {
    let u = parse_url(url).ok_or_else(|| anyhow!("bad hub url"))?;
    let (mut ws, _) = open_ws(id, &u, false).await?;
    let my_nonce = random_b64(32, false);
    let hello = next_json(&mut ws).await?;
    let (Some(hub), Some(nonce)) = (hello.get("hub").and_then(Value::as_str).filter(|h| is_hex64(h)), hello.get("nonce").and_then(Value::as_str)) else { bail!("bad hello") };
    if hello.get("t").and_then(Value::as_str) != Some("hello") {
        bail!("bad hello");
    }
    let hub_id = hub.to_string();
    let sig = canonical::sign_domain(HUB_AUTH_DOMAIN, format!("{hub_id}\0{}\0{nonce}", id.device_id).as_bytes(), &id.key)?;
    let join = json!({
        "t": "join", "deviceId": id.device_id, "cert": base64::engine::general_purpose::STANDARD.encode(&id.cert_der), "alias": alias,
        "inviter": invite.inviter, "nonce": my_nonce, "lan": [], "proof": mesh::join_proof(&invite.secret, &id.device_id, &invite.inviter), "sig": sig,
    });
    ws.send(Message::text(join.to_string())).await?;
    let m = loop {
        let m = next_json(&mut ws).await?;
        match m.get("t").and_then(Value::as_str) {
            Some("join-failed") => bail!("join refused: {}", m.get("error").and_then(Value::as_str).unwrap_or("refused")),
            Some("welcome") => break m,
            _ => continue,
        }
    };
    let _ = ws.close(None).await;
    // verify everything before storing: anchor = invite mesh, list signed and listing us, and the
    // hub that answered is the hub that list names
    let anchor_pem = m.get("anchorPem").and_then(Value::as_str).filter(|p| crate::members::parse_anchor(p).is_ok());
    let anchor = anchor_pem.map(crate::members::parse_anchor).and_then(|a| a.ok());
    if anchor.as_ref().is_none_or(|a| crate::pairing::mesh_id(a) != invite.mesh) {
        bail!("anchor does not match the invite mesh id");
    }
    let signed = m.get("membership").cloned().unwrap_or(Value::Null);
    let list = sv(&mesh::verify_signed(&jv(&signed), anchor.as_ref().unwrap())?);
    let hub_member = list["members"].as_array().and_then(|a| a.iter().find(|x| x["deviceId"] == list["hub"]["deviceId"])).cloned();
    let Some(hub_member) = hub_member.filter(|_| list["hub"]["deviceId"] == hub_id.as_str()) else { bail!("unexpected hub") };
    let point = crate::members::parse_anchor(hub_member["publicKeyPem"].as_str().unwrap_or_default()).ok();
    let ok = m.get("sig").and_then(Value::as_str).zip(point).is_some_and(|(s, p)| canonical::verify_domain(HUB_AUTH_DOMAIN, format!("hub\0{}\0{my_nonce}", id.device_id).as_bytes(), s, &p));
    if !ok {
        bail!("hub signature does not verify");
    }
    crate::pairing::adopt(id, home, &invite.mesh, anchor_pem, &signed)?;
    Ok(())
}
