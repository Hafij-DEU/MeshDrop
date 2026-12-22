//! The hub side of the device link, as `hub/server.ts`: the authenticated WebSocket on
//! /mesh/v1/hub, the registry of online devices, the directory, relaying signed envelopes, held
//! files for offline devices, and the membership authority (the hub signs every list change with the
//! mesh root key and pushes it to online members). Without the root key it is a relay hub.
//!
//! Handshake (JSON text frames; any deviation, or no auth within the auth timeout, closes 4401):
//!   hub    -> {t:'hello', v:1, hub, nonce, hv}
//!   device -> {t:'auth', deviceId, cert, nonce, sig, lan, mv, membership?}  (or t:'join' with an invite)
//!   hub    -> {t:'welcome', sig, directory, membership?, anchorPem?, relays?}
//! Close codes: 4401 authentication failed, 4403 revoked or not a member, 4409 replaced by a newer
//! link, 4429 too many links waiting to authenticate.

use crate::books::InviteBook;
use crate::canonical::{self, JVal};
use crate::held::{held_session_of, HeldSession, HeldStore};
use crate::hub_client::{Handler, HUB_AUTH_DOMAIN, HUB_CTL_DOMAIN, HUB_PATH, MAX_FRAME_BYTES};
use crate::identity::{device_id_of, pem_encode, Identity};
use crate::members::{Accept, MembershipStore};
use crate::mesh::{self, Addr};
use crate::pairing::is_alias;
use crate::trust::TrustSource;
use crate::x509;
use anyhow::{anyhow, bail, Result};
use base64::Engine as _;
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use http_body_util::Full;
use hyper_util::rt::TokioIo;
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::EcdsaKeyPair;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{mpsc, oneshot, Notify};
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Role, WebSocketConfig};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

pub const DEFAULT_INGRESS_PORT: u16 = 53319;
const DEFAULT_HEARTBEAT: Duration = Duration::from_millis(510_000);
const DEFAULT_AUTH_TIMEOUT: Duration = Duration::from_millis(10_000);
const DEFAULT_RELAY_TIMEOUT: Duration = Duration::from_millis(600_000);
const CTL_MAX_SKEW_MS: f64 = 10.0 * 60_000.0;
const CLOSE_AUTH: u16 = 4401;
pub const CLOSE_REVOKED: u16 = 4403;
const CLOSE_REPLACED: u16 = 4409;
const CLOSE_BUSY: u16 = 4429;
const MAX_PENDING_AUTH: usize = 64;
const MAX_PENDING_AUTH_PER_IP: usize = 8;
const MAX_PREAUTH_BYTES: usize = 16384;
const MAX_LAN_ADDRS: usize = 8;
const HELD_PRUNE_INTERVAL: Duration = Duration::from_millis(3_600_000);
const REPLAY_RETRY: Duration = Duration::from_millis(30_000);

fn is_loopback(ip: &str) -> bool {
    ip == "::1" || ip.starts_with("127.") || ip.starts_with("::ffff:127.")
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_b64(s: &str) -> bool {
    let body = s.trim_end_matches('=');
    !body.is_empty() && s.len() - body.len() <= 2 && body.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'+' || c == b'/')
}

fn is_req_id(s: &str) -> bool {
    (1..=32).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64
}

fn jv(v: &Value) -> JVal {
    canonical::parse(&v.to_string()).expect("serde JSON parses")
}

fn sv(v: &JVal) -> Value {
    let mut t = String::new();
    canonical::stringify(v, &mut t);
    serde_json::from_str(&t).unwrap_or(Value::Null)
}

fn parse_lan(v: &Value) -> Option<Vec<Value>> {
    let a = v.as_array()?;
    if a.len() > MAX_LAN_ADDRS {
        return None;
    }
    let mut out = Vec::new();
    for x in a {
        let host = x["host"].as_str()?;
        let port = x["port"].as_f64()?;
        if host.is_empty() || host.len() > 255 || !host.bytes().all(|c| (0x21..=0x7e).contains(&c)) {
            return None;
        }
        if port.fract() != 0.0 || !(1.0..=65535.0).contains(&port) {
            return None;
        }
        out.push(json!({ "host": host, "port": port as u16 }));
    }
    Some(out)
}

/// The SPKI PEM of a certificate's key, and the key's point.
fn cert_key(der: &[u8]) -> Result<(String, Vec<u8>)> {
    let (_, spki, _) = x509::parse_cert(der)?;
    let point = x509::spki_point(spki)?;
    Ok((mesh::canonical_spki(&pem_encode("PUBLIC KEY", spki))?, point))
}

// ---- options -------------------------------------------------------------------------------------

pub struct HubServerOptions {
    pub id: Arc<Identity>,
    /// The mesh root key: this is the main hub. Without it, a relay hub.
    pub root_key: Option<Arc<EcdsaKeyPair>>,
    pub members: Arc<MembershipStore>,
    /// Invites this hub enforces; without it joins over the hub fail.
    pub invites: Option<Arc<Mutex<InviteBook>>>,
    /// Store for sessions sent to offline devices; without it they get 503 offline.
    pub held: Option<Arc<HeldStore>>,
    /// The hub's own LAN addresses, shown in the directory.
    pub hub_lan: Box<dyn Fn() -> Vec<Addr> + Send + Sync>,
    /// The current root-signed relay list, sent on welcome.
    pub relays: Option<Box<dyn Fn() -> Option<Value> + Send + Sync>>,
    /// Requests to this hub's own device while it has no link here (a relay hub).
    pub local: Option<Handler>,
    /// Other routes on the plain-HTTP ingress (watch parties, internet links): the request back when not taken.
    pub ingress_http: Option<crate::guest::Route>,
    pub heartbeat: Duration,
    pub auth_timeout: Duration,
    pub relay_timeout: Duration,
    /// online {deviceId}, offline {deviceId}, membership {s}, message {deviceId, m}.
    pub on_event: Box<dyn Fn(Value) + Send + Sync>,
}

impl HubServerOptions {
    pub fn new(id: Arc<Identity>, members: Arc<MembershipStore>) -> HubServerOptions {
        HubServerOptions {
            id,
            root_key: None,
            members,
            invites: None,
            held: None,
            hub_lan: Box::new(Vec::new),
            relays: None,
            local: None,
            ingress_http: None,
            heartbeat: DEFAULT_HEARTBEAT,
            auth_timeout: DEFAULT_AUTH_TIMEOUT,
            relay_timeout: DEFAULT_RELAY_TIMEOUT,
            on_event: Box::new(|_| {}),
        }
    }
}

// ---- state ---------------------------------------------------------------------------------------

enum Out {
    Text(String),
    Bin(Vec<u8>),
    /// Close with a code; the link is dropped if the peer does not finish the close in a second.
    Close(u16),
}

struct Conn {
    device: Option<String>,
    ip: String,
    tx: mpsc::UnboundedSender<Out>,
    last_seen: Arc<AtomicU64>,
    kill: Arc<Notify>,
}

type Frame = (JVal, Vec<u8>);

struct Relay {
    from: String,
    to: String,
    gen: u64,
    on_res: Option<oneshot::Sender<Option<Frame>>>,
}

#[derive(Default)]
struct St {
    all: HashMap<u64, Conn>,
    online: HashMap<String, u64>,
    seen: HashMap<String, (u64, Vec<Value>)>,
    relays: HashMap<String, Relay>,
    replaying: HashSet<String>,
    replay_again: HashSet<String>,
    closed: bool,
    tasks: Vec<tokio::task::AbortHandle>,
}

pub struct HubServer {
    o: HubServerOptions,
    st: Mutex<St>,
    next: AtomicU64,
}

/// Counts raw bytes until the link is authenticated: the frame size limit is for members, and a
/// stranger must not make us buffer a large frame before we see it.
struct Counted<S> {
    inner: S,
    raw: usize,
    authed: Arc<AtomicBool>,
}

impl<S: AsyncRead + Unpin> AsyncRead for Counted<S> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let r = Pin::new(&mut self.inner).poll_read(cx, buf);
        if !self.authed.load(Ordering::Relaxed) {
            self.raw += buf.filled().len() - before;
            if self.raw > MAX_PREAUTH_BYTES * 2 {
                return Poll::Ready(Err(std::io::Error::other("too much before authentication")));
            }
        }
        r
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Counted<S> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

type Resp = hyper::Response<Full<Bytes>>;

fn status(code: u16) -> Resp {
    hyper::Response::builder().status(code).body(Full::new(Bytes::new())).unwrap()
}

impl HubServer {
    /// A hub; call inside a tokio runtime (it starts its sweep and held-prune timers).
    pub fn new(o: HubServerOptions) -> Arc<HubServer> {
        let hub = Arc::new(HubServer { o, st: Mutex::new(St::default()), next: AtomicU64::new(1) });
        let hb = hub.o.heartbeat;
        let every = Duration::from_millis((hb.as_millis() as u64 / 4).clamp(20, 60_000));
        let weak = Arc::downgrade(&hub);
        let sweep = tokio::spawn(async move {
            let mut t = tokio::time::interval(every);
            loop {
                t.tick().await;
                let Some(h) = weak.upgrade() else { return };
                h.drop_silent();
            }
        });
        let mut tasks = vec![sweep.abort_handle()];
        if hub.o.held.is_some() {
            let weak = Arc::downgrade(&hub);
            let prune = tokio::spawn(async move {
                let mut t = tokio::time::interval(HELD_PRUNE_INTERVAL);
                loop {
                    t.tick().await;
                    let Some(h) = weak.upgrade() else { return };
                    h.prune_held().await;
                }
            });
            tasks.push(prune.abort_handle());
        }
        hub.st.lock().unwrap().tasks = tasks;
        hub
    }

    fn emit(&self, e: Value) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (self.o.on_event)(e)));
    }

    pub fn device_id(&self) -> &str {
        &self.o.id.device_id
    }

    /// Serves the hub alone on a TLS listener (other paths: 404).
    pub async fn serve_tls(self: Arc<Self>, listener: tokio::net::TcpListener) -> Result<()> {
        let cfg = crate::tls::server_config(&self.o.id)?;
        crate::tls::serve_ip(listener, cfg, move |peer, ip, req| {
            let hub = self.clone();
            async move { hub.upgrade(peer, &ip, req) }
        })
        .await
    }

    /// Plain-HTTP ingress for tunnels, bound to 127.0.0.1 only; authentication is application-level.
    pub async fn listen_ingress(self: &Arc<Self>, port: u16) -> Result<u16> {
        let l = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
        let port = l.local_addr()?.port();
        let hub = self.clone();
        let t = tokio::spawn(async move {
            loop {
                let Ok((tcp, addr)) = l.accept().await else { return };
                let hub = hub.clone();
                tokio::spawn(async move {
                    let ip = addr.ip().to_string();
                    let svc = hyper::service::service_fn(move |mut req: hyper::Request<hyper::body::Incoming>| {
                        let (hub, ip) = (hub.clone(), ip.clone());
                        async move {
                            use http_body_util::BodyExt;
                            let boxed = |r: Resp| r.map(|b| b.map_err(|never| match never {}).boxed_unsync());
                            if req.uri().path() != HUB_PATH {
                                if let Some(route) = hub.o.ingress_http.clone() {
                                    req.extensions_mut().insert(addr);
                                    return Ok::<_, std::convert::Infallible>(match route(req).await {
                                        Ok(r) => r,
                                        Err(_) => boxed(status(404)),
                                    });
                                }
                            }
                            Ok(boxed(hub.upgrade(None, &ip, req)))
                        }
                    });
                    let _ = hyper::server::conn::http1::Builder::new().serve_connection(TokioIo::new(tcp), svc).with_upgrades().await;
                });
            }
        });
        self.st.lock().unwrap().tasks.push(t.abort_handle());
        Ok(port)
    }

    /// The public HTTPS listener's handler (internet reach): the hub link, then the ingress routes.
    pub fn public_handler(self: &Arc<Self>) -> crate::reach::PublicHandler {
        let hub = self.clone();
        Arc::new(move |req: crate::guest::Req| {
            let hub = hub.clone();
            Box::pin(async move {
                use http_body_util::BodyExt;
                let boxed = |r: Resp| r.map(|b| b.map_err(|never| match never {}).boxed_unsync());
                let ip = crate::reach::peer_of(&req).map(|a| a.ip().to_canonical().to_string()).unwrap_or_default();
                if req.uri().path() != HUB_PATH {
                    if let Some(route) = hub.o.ingress_http.clone() {
                        return match route(req).await {
                            Ok(r) => r,
                            Err(_) => boxed(status(404)),
                        };
                    }
                }
                boxed(hub.upgrade(None, &ip, req))
            })
        })
    }

    /// A WebSocket upgrade to /mesh/v1/hub; `tls_peer`: the TLS client certificate's device id, which
    /// must then match the device that authenticates.
    pub fn upgrade<B: Send + 'static>(self: &Arc<Self>, tls_peer: Option<Arc<str>>, ip: &str, mut req: hyper::Request<B>) -> Resp {
        let h = req.headers();
        let has = |k: &str, v: &str| h.get(k).and_then(|x| x.to_str().ok()).is_some_and(|x| x.split(',').any(|p| p.trim().eq_ignore_ascii_case(v)));
        if req.uri().path() != HUB_PATH || self.st.lock().unwrap().closed {
            return status(404);
        }
        let key = h.get("sec-websocket-key").map(|k| k.as_bytes().to_vec());
        let (Some(key), true, true, true) = (key, req.method() == hyper::Method::GET, has("upgrade", "websocket"), has("sec-websocket-version", "13")) else { return status(400) };
        let accept = tokio_tungstenite::tungstenite::handshake::derive_accept_key(&key);
        let on = hyper::upgrade::on(&mut req);
        let hub = self.clone();
        let ip = ip.to_string();
        tokio::spawn(async move {
            let Ok(up) = on.await else { return };
            let authed = Arc::new(AtomicBool::new(false));
            let io = Counted { inner: TokioIo::new(up), raw: 0, authed: authed.clone() };
            let mut cfg = WebSocketConfig::default();
            cfg.max_message_size = Some(MAX_FRAME_BYTES);
            cfg.max_frame_size = Some(MAX_FRAME_BYTES);
            let ws = WebSocketStream::from_raw_socket(io, Role::Server, Some(cfg)).await;
            hub.run_conn(ws, tls_peer.map(|p| p.to_string()), ip, authed).await;
        });
        hyper::Response::builder().status(101).header("upgrade", "websocket").header("connection", "Upgrade").header("sec-websocket-accept", accept).body(Full::new(Bytes::new())).unwrap()
    }

    pub async fn close(&self) {
        let (conns, keys) = {
            let mut st = self.st.lock().unwrap();
            if st.closed {
                return;
            }
            st.closed = true;
            for t in st.tasks.drain(..) {
                t.abort();
            }
            let conns: Vec<Arc<Notify>> = st.all.values().map(|c| c.kill.clone()).collect();
            (conns, st.relays.keys().cloned().collect::<Vec<_>>())
        };
        for k in keys {
            self.fail_relay(&k, 503, "offline");
        }
        for k in conns {
            k.notify_one();
        }
        let mut st = self.st.lock().unwrap();
        st.all.clear();
        st.online.clear();
    }

    /// Drops held sessions past their TTL and tells each sender (held-failed, 410 expired).
    pub async fn prune_held(&self) {
        let Some(held) = self.o.held.clone() else { return };
        let Ok(gone) = tokio::task::spawn_blocking(move || held.prune_expired()).await else { return };
        for (from, to, sid) in gone {
            self.notify(&from, json!({ "t": "held-failed", "to": to, "sessionId": sid, "status": 410, "error": "expired" }));
        }
    }

    pub fn online(&self) -> Vec<String> {
        self.st.lock().unwrap().online.keys().cloned().collect()
    }

    fn list(&self) -> Value {
        self.o.members.current_json()["list"].clone()
    }

    pub fn directory(&self) -> Value {
        let list = self.list();
        let st = self.st.lock().unwrap();
        let me = &self.o.id.device_id;
        let out: Vec<Value> = list["members"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|m| {
                let id = m["deviceId"].as_str().unwrap_or_default();
                if id == me {
                    let lan: Vec<Value> = (self.o.hub_lan)().iter().map(|a| json!({ "host": a.host, "port": a.port })).collect();
                    return json!({ "deviceId": id, "online": true, "lastSeen": now_ms(), "lanAddrs": lan });
                }
                let s = st.seen.get(id);
                json!({ "deviceId": id, "online": st.online.contains_key(id), "lastSeen": s.map_or(0, |s| s.0), "lanAddrs": s.map_or(vec![], |s| s.1.clone()) })
            })
            .collect();
        Value::Array(out)
    }

    fn send_conn(&self, conn: u64, m: Out) -> bool {
        self.st.lock().unwrap().all.get(&conn).is_some_and(|c| c.tx.send(m).is_ok())
    }

    /// Sends a text frame to an online device; false if it is not connected.
    pub fn send_text(&self, device: &str, text: String) -> bool {
        self.send_device(device, Out::Text(text))
    }

    fn send_device(&self, device: &str, m: Out) -> bool {
        let st = self.st.lock().unwrap();
        st.online.get(device).and_then(|id| st.all.get(id)).is_some_and(|c| c.tx.send(m).is_ok())
    }

    fn is_online(&self, device: &str) -> bool {
        self.st.lock().unwrap().online.contains_key(device)
    }

    fn broadcast(&self, text: &str, except: Option<&str>) {
        let st = self.st.lock().unwrap();
        for (id, c) in &st.online {
            if Some(id.as_str()) != except {
                if let Some(c) = st.all.get(c) {
                    let _ = c.tx.send(Out::Text(text.to_string()));
                }
            }
        }
    }

    fn push_directory(&self, except: Option<&str>) {
        self.broadcast(&json!({ "t": "directory", "devices": self.directory() }).to_string(), except);
    }

    fn drop_silent(&self) {
        let now = now_ms();
        let st = self.st.lock().unwrap();
        for c in st.all.values() {
            if c.device.is_some() && now.saturating_sub(c.last_seen.load(Ordering::Relaxed)) > self.o.heartbeat.as_millis() as u64 {
                c.kill.notify_one();
            }
        }
    }

    // ---- links -----------------------------------------------------------------------------------

    async fn run_conn<S: AsyncRead + AsyncWrite + Unpin + Send + 'static>(self: Arc<Self>, ws: WebSocketStream<S>, tls_peer: Option<String>, ip: String, authed: Arc<AtomicBool>) {
        let (mut sink, mut stream) = ws.split();
        // unauthenticated links are cheap to open and cost us memory: cap them, overall and per address
        let busy = {
            let st = self.st.lock().unwrap();
            let pending: Vec<&Conn> = st.all.values().filter(|c| c.device.is_none()).collect();
            pending.len() >= MAX_PENDING_AUTH || (pending.iter().filter(|c| c.ip == ip).count() >= MAX_PENDING_AUTH_PER_IP && !is_loopback(&ip))
        };
        if busy {
            let _ = sink.send(Message::Close(Some(CloseFrame { code: CloseCode::from(CLOSE_BUSY), reason: "".into() }))).await;
            let _ = tokio::time::timeout(Duration::from_secs(1), stream.next()).await;
            return;
        }
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (tx, mut rx) = mpsc::unbounded_channel::<Out>();
        let kill = Arc::new(Notify::new());
        let last_seen = Arc::new(AtomicU64::new(now_ms()));
        self.st.lock().unwrap().all.insert(id, Conn { device: None, ip: ip.clone(), tx: tx.clone(), last_seen: last_seen.clone(), kill: kill.clone() });
        let k2 = kill.clone();
        let writer = tokio::spawn(async move {
            while let Some(m) = rx.recv().await {
                let r = match m {
                    Out::Text(t) => sink.send(Message::text(t)).await,
                    Out::Bin(b) => sink.send(Message::binary(b)).await,
                    Out::Close(code) => {
                        let _ = sink.send(Message::Close(Some(CloseFrame { code: CloseCode::from(code), reason: "".into() }))).await;
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        k2.notify_one();
                        return;
                    }
                };
                if r.is_err() {
                    k2.notify_one();
                    return;
                }
            }
        });
        let mut nonce = [0u8; 32];
        SystemRandom::new().fill(&mut nonce).expect("randomness");
        let nonce = base64::engine::general_purpose::STANDARD.encode(nonce);
        let _ = tx.send(Out::Text(json!({ "t": "hello", "v": 1, "hub": self.o.id.device_id, "nonce": nonce, "hv": self.o.members.version() }).to_string()));
        let auth_deadline = tokio::time::sleep(self.o.auth_timeout);
        tokio::pin!(auth_deadline);
        let mut auth_pending = true;
        loop {
            tokio::select! {
                _ = kill.notified() => break,
                _ = &mut auth_deadline, if auth_pending => {
                    auth_pending = false;
                    let _ = tx.send(Out::Close(CLOSE_AUTH));
                }
                m = stream.next() => {
                    last_seen.store(now_ms(), Ordering::Relaxed);
                    let (data, binary) = match m {
                        Some(Ok(Message::Text(t))) => (t.as_bytes().to_vec(), false),
                        Some(Ok(Message::Binary(b))) => (b.to_vec(), true),
                        Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_))) => continue,
                        Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                    };
                    let device = self.st.lock().unwrap().all.get(&id).and_then(|c| c.device.clone());
                    match device {
                        None => {
                            if !auth_pending {
                                continue; // already failed: closing
                            }
                            auth_pending = false;
                            // an auth or join message is small; never parse a large blob from an unknown peer
                            if data.len() > MAX_PREAUTH_BYTES {
                                let _ = tx.send(Out::Close(CLOSE_AUTH));
                                continue;
                            }
                            if self.handshake(id, &data, binary, &nonce, tls_peer.as_deref()) {
                                authed.store(true, Ordering::Relaxed);
                            }
                        }
                        Some(dev) => self.on_authed(id, &dev, data, binary),
                    }
                }
            }
        }
        writer.abort();
        let gone = {
            let mut st = self.st.lock().unwrap();
            let c = st.all.remove(&id);
            match c.and_then(|c| c.device) {
                Some(dev) if st.online.get(&dev) == Some(&id) => {
                    st.online.remove(&dev);
                    if let Some(s) = st.seen.get_mut(&dev) {
                        s.0 = last_seen.load(Ordering::Relaxed);
                    }
                    Some(dev)
                }
                _ => None,
            }
        };
        if let Some(dev) = gone {
            // requests still waiting on this device will never be answered over this link
            self.fail_relays_to(&dev);
            self.emit(json!({ "type": "offline", "deviceId": dev }));
            self.push_directory(None);
        }
    }

    fn fail_relays_to(&self, dev: &str) {
        let keys: Vec<String> = self.st.lock().unwrap().relays.iter().filter(|(_, r)| r.to == dev).map(|(k, _)| k.clone()).collect();
        for k in keys {
            self.fail_relay(&k, 503, "offline");
        }
    }

    /// Validates the first message; true when the link is now authenticated.
    fn handshake(self: &Arc<Self>, conn: u64, data: &[u8], binary: bool, hub_nonce: &str, tls_peer: Option<&str>) -> bool {
        let fail = || {
            self.send_conn(conn, Out::Close(CLOSE_AUTH));
            false
        };
        if binary {
            return fail();
        }
        let Ok(Value::Object(m)) = serde_json::from_slice::<Value>(data) else { return fail() };
        let t = m.get("t").and_then(Value::as_str).unwrap_or_default();
        if t != "auth" && t != "join" {
            return fail();
        }
        let joining = t == "join";
        let (Some(device_id), Some(cert), Some(nonce), Some(sig)) = (m.get("deviceId").and_then(Value::as_str), m.get("cert").and_then(Value::as_str), m.get("nonce").and_then(Value::as_str), m.get("sig").and_then(Value::as_str)) else { return fail() };
        if !is_hex64(device_id) || !is_b64(cert) || cert.len() > 8192 {
            return fail();
        }
        if base64::engine::general_purpose::STANDARD.decode(nonce).map_or(true, |n| n.len() != 32) {
            return fail();
        }
        let mv = if joining { 0.0 } else { m.get("mv").and_then(Value::as_f64).unwrap_or(-1.0) };
        if mv.fract() != 0.0 || !(0.0..=9_007_199_254_740_991.0).contains(&mv) {
            return fail();
        }
        let Some(lan) = parse_lan(m.get("lan").unwrap_or(&json!([]))) else { return fail() };
        let alias = m.get("alias").and_then(Value::as_str).unwrap_or_default();
        let inviter = m.get("inviter").and_then(Value::as_str).unwrap_or_default();
        let proof = m.get("proof").and_then(Value::as_str);
        if joining && (!is_alias(alias) || proof.is_none_or(|p| p.len() > 128) || !is_hex64(inviter)) {
            return fail();
        }
        let Ok(der) = base64::engine::general_purpose::STANDARD.decode(cert) else { return fail() };
        if device_id_of(&der) != device_id || tls_peer.is_some_and(|p| p != device_id) {
            return fail();
        }
        let Ok((pem, point)) = cert_key(&der) else { return fail() };
        let hub = &self.o.id.device_id;
        if !canonical::verify_domain(HUB_AUTH_DOMAIN, format!("{hub}\0{device_id}\0{hub_nonce}").as_bytes(), sig, &point) {
            return fail();
        }
        let members = &self.o.members;
        if let Some(s) = m.get("membership") {
            self.adopt_newer(s);
        }
        let refuse = |error: &str| {
            self.send_conn(conn, Out::Text(json!({ "t": "join-failed", "error": error }).to_string()));
            self.send_conn(conn, Out::Close(CLOSE_REVOKED));
            false
        };
        if joining && !members.is_trusted(device_id) {
            if self.o.root_key.is_none() {
                return refuse("relay-hub");
            }
            // a QR invite redeemed over the internet: the invite must be one this hub enforces
            let res = match &self.o.invites {
                Some(b) if members.is_trusted(inviter) => b.lock().unwrap().consume(device_id, inviter, proof.unwrap_or_default()).as_str(),
                _ => "unknown",
            };
            if res != "ok" || members.is_revoked(device_id) {
                return refuse(if res == "ok" { "revoked" } else { res });
            }
            if self.add_member(device_id, alias, &pem).is_err() {
                return refuse("refused");
            }
            // redeemed here: tell the inviter to burn its own copy (single use across LAN and hub)
            self.send_text(inviter, json!({ "t": "invite-used" }).to_string());
        }
        let known = members.get(device_id);
        let Some(known) = known.filter(|_| members.is_trusted(device_id)) else {
            self.reject(conn, CLOSE_REVOKED);
            return false;
        };
        // the member entry pins the key: a cert for another key never authenticates as this device
        if mesh::canonical_spki(&known.public_key_pem).ok().as_deref() != Some(pem.as_str()) {
            return fail();
        }
        let prev = {
            let mut st = self.st.lock().unwrap();
            if let Some(c) = st.all.get_mut(&conn) {
                c.device = Some(device_id.to_string());
            }
            st.seen.insert(device_id.to_string(), (now_ms(), lan));
            st.online.insert(device_id.to_string(), conn).filter(|p| *p != conn)
        };
        if let Some(prev) = prev {
            // whatever was sent on the old link is lost with it: fail it now (a replay then restarts
            // on the new link) instead of waiting for the relay timeout
            self.fail_relays_to(device_id);
            self.send_conn(prev, Out::Close(CLOSE_REPLACED));
        }
        let Ok(wsig) = canonical::sign_domain(HUB_AUTH_DOMAIN, format!("hub\0{device_id}\0{nonce}").as_bytes(), &self.o.id.key) else { return fail() };
        let mut welcome = json!({ "t": "welcome", "sig": wsig, "directory": self.directory() });
        if mv < members.version() {
            welcome["membership"] = members.current_json();
        }
        if joining {
            welcome["anchorPem"] = json!(self.anchor_pem());
        }
        if let Some(r) = self.o.relays.as_ref().and_then(|f| f()) {
            welcome["relays"] = r;
        }
        self.send_conn(conn, Out::Text(welcome.to_string()));
        self.emit(json!({ "type": "online", "deviceId": device_id }));
        self.push_directory(Some(device_id));
        if let Some(held) = self.o.held.clone() {
            let hub = self.clone();
            let dev = device_id.to_string();
            tokio::spawn(async move {
                let d2 = dev.clone();
                if let Ok(ns) = tokio::task::spawn_blocking(move || held.take_notices(&d2)).await {
                    for n in ns {
                        hub.send_text(&dev, n.to_string());
                    }
                }
                hub.replay(dev).await;
            });
        }
        true
    }

    fn on_authed(self: &Arc<Self>, conn: u64, device: &str, data: Vec<u8>, binary: bool) {
        if binary {
            return self.route(device, data);
        }
        let Ok(Value::Object(m)) = serde_json::from_slice::<Value>(&data) else { return };
        match m.get("t").and_then(Value::as_str) {
            Some("ping") => {
                self.send_conn(conn, Out::Text(r#"{"t":"pong"}"#.into()));
            }
            Some("invite") => {
                if self.verify_control(device, &m) {
                    self.on_invite(device, &m);
                }
            }
            Some("join") => {
                if !self.verify_control(device, &m) {
                    if let Some(r) = m.get("reqId").and_then(Value::as_str).filter(|r| is_req_id(r)) {
                        self.send_conn(conn, Out::Text(json!({ "t": "join-result", "reqId": r, "ok": false, "error": "unsigned" }).to_string()));
                    }
                    return;
                }
                self.on_member_join(conn, device, &m);
            }
            _ => self.emit(json!({ "type": "message", "deviceId": device, "m": m })),
        }
    }

    /// A control message that changes the mesh carries the member's signature over its canonical JSON
    /// (without `sig`) and a timestamp near our clock.
    fn verify_control(&self, device: &str, m: &serde_json::Map<String, Value>) -> bool {
        let Some(sig) = m.get("sig").and_then(Value::as_str) else { return false };
        let mut body = m.clone();
        body.remove("sig");
        let Some(ts) = body.get("ts").and_then(Value::as_f64) else { return false };
        if (now_ms() as f64 - ts).abs() > CTL_MAX_SKEW_MS {
            return false;
        }
        let Some(point) = self.o.members.point_of(device) else { return false };
        canonical::canonical(&jv(&Value::Object(body))).is_ok_and(|c| canonical::verify_domain(HUB_CTL_DOMAIN, c.as_bytes(), sig, &point))
    }

    /// A member registers an invite it created, so the invited device can redeem it over the hub.
    fn on_invite(&self, inviter: &str, m: &serde_json::Map<String, Value>) {
        let Some(invites) = &self.o.invites else { return };
        let Some(secret) = m.get("secret").and_then(Value::as_str).and_then(|s| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(s.trim_end_matches('=')).ok()) else { return };
        if secret.len() != 16 {
            return;
        }
        let mesh = self.list()["mesh"].as_str().unwrap_or_default().to_string();
        let ttl = m.get("ttlMs").and_then(Value::as_f64).filter(|t| t.is_finite()).unwrap_or(0.0);
        let uses = m.get("uses").and_then(Value::as_f64).unwrap_or(1.0);
        let i = mesh::Invite { secret, inviter: inviter.into(), mesh, lan: vec![], hub_urls: vec![], expires_at: 0 };
        let _ = invites.lock().unwrap().register(&i, ttl, uses);
    }

    /// A member adds a device it has already admitted with a QR invite over the LAN.
    fn on_member_join(&self, conn: u64, inviter: &str, m: &serde_json::Map<String, Value>) {
        let Some(req_id) = m.get("reqId").and_then(Value::as_str).filter(|r| is_req_id(r)) else { return };
        let answer = |o: Value| {
            let mut r = json!({ "t": "join-result", "reqId": req_id });
            if let (Some(r), Value::Object(o)) = (r.as_object_mut(), o) {
                r.extend(o);
            }
            self.send_conn(conn, Out::Text(r.to_string()));
        };
        let bad = || answer(json!({ "ok": false, "error": "bad-request" }));
        let nm = m.get("newMember").cloned().unwrap_or(Value::Null);
        let (Some(id), Some(alias), Some(pem), Some(cert)) = (nm["deviceId"].as_str(), nm["alias"].as_str(), nm["publicKeyPem"].as_str(), nm["cert"].as_str()) else { return bad() };
        if !is_hex64(id) || !is_alias(alias) || !is_b64(cert) || cert.len() > 8192 {
            return bad();
        }
        // the certificate must bind the id to the key: no member can sign another device's id in with its own key
        let Ok(der) = base64::engine::general_purpose::STANDARD.decode(cert) else { return bad() };
        let Ok((cert_pem, _)) = cert_key(&der) else { return bad() };
        if device_id_of(&der) != id || mesh::canonical_spki(pem).ok().as_deref() != Some(cert_pem.as_str()) || id == inviter {
            return bad();
        }
        match self.add_member(id, alias, pem) {
            Ok(s) => {
                // the inviter redeemed its live invite on the LAN: burn the copy registered here too
                if let Some(b) = &self.o.invites {
                    b.lock().unwrap().mark_used(inviter);
                }
                answer(json!({ "ok": true, "membership": s }));
            }
            Err(e) => answer(json!({ "ok": false, "error": if e.to_string().contains("revoked") { "revoked" } else { "refused" } })),
        }
    }

    fn reject(&self, conn: u64, code: u16) {
        // the current root-signed list is the device's proof that it is out (it ignores a bare notice)
        self.send_conn(conn, Out::Text(json!({ "t": "revoked", "s": self.o.members.current_json() }).to_string()));
        self.send_conn(conn, Out::Close(code));
    }

    // ---- relay -----------------------------------------------------------------------------------

    /// A res signed by the hub itself, for failures the target never saw.
    fn hub_reply(&self, to: &str, id: &str, status: u16, error: &str) {
        let h = json!({ "v": 1, "kind": "res", "id": id, "from": self.o.id.device_id, "to": to, "status": status, "contentType": "application/json" });
        let body = json!({ "error": error }).to_string();
        if let Ok(sealed) = mesh::seal_envelope(&jv(&h), body.as_bytes(), &self.o.id.key) {
            if let Ok(f) = mesh::encode_frame(&sealed, body.as_bytes()) {
                self.send_device(to, Out::Bin(f));
            }
        }
    }

    fn route(self: &Arc<Self>, sender: &str, buf: Vec<u8>) {
        let Ok((header, body)) = mesh::decode_frame(&buf) else { return }; // not even a frame: no id to answer to
        let h = sv(&header);
        let body = body.to_vec();
        let id = h["id"].as_str().unwrap_or_default().to_string();
        if h["kind"] == "res" {
            return self.route_res(sender, header, body, buf);
        }
        let members = &self.o.members;
        if mesh::open_envelope(&header, &body, |d| members.point_of(d)).is_err() {
            return self.hub_reply(sender, &id, 400, "bad-envelope");
        }
        let to = h["to"].as_str().unwrap_or_default().to_string();
        if h["from"] != sender || to == sender || !members.is_trusted(&to) {
            return self.hub_reply(sender, &id, 400, "bad-envelope");
        }
        if to == self.o.id.device_id && self.o.local.is_some() && !self.is_online(&to) {
            let hub = self.clone();
            let sender = sender.to_string();
            tokio::spawn(async move { hub.serve_local(&h, &sender, body).await });
            return;
        }
        if let Some(held) = self.o.held.clone() {
            // a held session in progress keeps being stored even if the target came online meanwhile
            let hub = self.clone();
            let sender = sender.to_string();
            tokio::spawn(async move {
                let sid = held_session_of(&header, &body);
                let (t2, h2) = (to.clone(), held.clone());
                let open = match sid {
                    Some(s) => tokio::task::spawn_blocking(move || h2.is_open(&t2, &s)).await.unwrap_or(false),
                    None => false,
                };
                if open || !hub.is_online(&to) {
                    if hub.hold(header, body).await.is_err() {
                        hub.hub_reply(&sender, &id, 500, "internal");
                    }
                    return;
                }
                hub.forward(&sender, &to, &id, buf);
            });
            return;
        }
        if !self.is_online(&to) {
            return self.hub_reply(sender, &id, 503, "offline");
        }
        self.forward(sender, &to, &id, buf);
    }

    async fn serve_local(&self, h: &Value, from: &str, body: Vec<u8>) {
        let local = self.o.local.clone().expect("local handler");
        let a = local(from.into(), h["method"].as_str().unwrap_or_default().into(), h["path"].as_str().unwrap_or_default().into(), h["contentType"].as_str().map(String::from), Bytes::from(body)).await;
        if a.no_reply {
            return;
        }
        let mut res = json!({ "v": 1, "kind": "res", "id": h["id"], "from": self.o.id.device_id, "to": from, "status": a.status });
        if let Some(ct) = &a.content_type {
            res["contentType"] = json!(ct);
        }
        match mesh::seal_envelope(&jv(&res), &a.body, &self.o.id.key).and_then(|s| mesh::encode_frame(&s, &a.body)) {
            Ok(f) => {
                self.send_device(from, Out::Bin(f));
            }
            Err(_) => self.hub_reply(from, h["id"].as_str().unwrap_or_default(), 500, "internal"),
        }
    }

    fn start_relay(self: &Arc<Self>, key: &str, from: &str, to: &str, on_res: Option<oneshot::Sender<Option<Frame>>>) {
        let gen = self.next.fetch_add(1, Ordering::SeqCst);
        self.st.lock().unwrap().relays.insert(key.to_string(), Relay { from: from.into(), to: to.into(), gen, on_res });
        let weak = Arc::downgrade(self);
        let key = key.to_string();
        let wait = self.o.relay_timeout;
        tokio::spawn(async move {
            tokio::time::sleep(wait).await;
            if let Some(h) = weak.upgrade() {
                if h.st.lock().unwrap().relays.get(&key).is_some_and(|r| r.gen == gen) {
                    h.fail_relay(&key, 504, "relay-timeout");
                }
            }
        });
    }

    /// Relays a req to its (online) target; the target's res goes back to the sender.
    fn forward(self: &Arc<Self>, sender: &str, to: &str, id: &str, buf: Vec<u8>) {
        let key = format!("{sender}:{id}");
        if self.st.lock().unwrap().relays.contains_key(&key) {
            return; // duplicate in flight: the first answer serves it
        }
        self.start_relay(&key, sender, to, None);
        if !self.send_device(to, Out::Bin(buf)) {
            self.fail_relay(&key, 503, "offline");
        }
    }

    fn route_res(&self, sender: &str, header: JVal, body: Vec<u8>, buf: Vec<u8>) {
        let h = sv(&header);
        let key = format!("{}:{}", h["to"].as_str().unwrap_or_default(), h["id"].as_str().unwrap_or_default());
        {
            // only the device the request went to may answer it, and only with a res it signed itself
            let st = self.st.lock().unwrap();
            if !st.relays.get(&key).is_some_and(|r| r.to == sender) || h["from"] != sender {
                return;
            }
        }
        if mesh::open_envelope(&header, &body, |d| self.o.members.point_of(d)).is_err() {
            return;
        }
        let Some(r) = self.st.lock().unwrap().relays.remove(&key) else { return };
        match r.on_res {
            Some(tx) => {
                let _ = tx.send(Some((header, body)));
            }
            None => {
                self.send_device(&r.from, Out::Bin(buf));
            }
        }
    }

    /// Ends a relay without the target's answer (hub replay: None; a sender: a hub-signed error).
    fn fail_relay(&self, key: &str, status: u16, error: &str) {
        let Some(r) = self.st.lock().unwrap().relays.remove(key) else { return };
        match r.on_res {
            Some(tx) => {
                let _ = tx.send(None);
            }
            None => self.hub_reply(&r.from, &key[key.find(':').map_or(0, |i| i + 1)..], status, error),
        }
    }

    // ---- held delivery ---------------------------------------------------------------------------

    async fn hold(self: &Arc<Self>, header: JVal, body: Vec<u8>) -> Result<()> {
        let held = self.o.held.clone().ok_or_else(|| anyhow!("no held store"))?;
        let h = sv(&header);
        let (hd, bd) = (header.clone(), body.clone());
        let r = tokio::task::spawn_blocking(move || held.put(&hd, &bd)).await??;
        let from = h["from"].as_str().unwrap_or_default();
        let to = h["to"].as_str().unwrap_or_default();
        let mut res = json!({ "v": 1, "kind": "res", "id": h["id"], "from": self.o.id.device_id, "to": from, "status": r.status });
        if r.body.is_some() {
            res["contentType"] = json!("application/json");
        }
        let rb = r.body.as_ref().map(|b| b.to_string().into_bytes()).unwrap_or_default();
        let sealed = mesh::seal_envelope(&jv(&res), &rb, &self.o.id.key)?;
        self.send_device(from, Out::Bin(mesh::encode_frame(&sealed, &rb)?));
        // a session finished while its target is already online is delivered right away
        let finish = h["path"].as_str().is_some_and(|p| p.starts_with("/mesh/v1/finish/"));
        if r.status == 200 && finish && held_session_of(&header, &body).is_some() && self.is_online(to) {
            let hub = self.clone();
            let to = to.to_string();
            tokio::spawn(async move { hub.replay(to).await });
        }
        Ok(())
    }

    /// Sends a stored req to its target as the hub, resolving with the target's res (None if none).
    async fn replay_one(self: &Arc<Self>, header: &JVal, body: &[u8]) -> Option<Frame> {
        let h = sv(header);
        let (from, to) = (h["from"].as_str().unwrap_or_default(), h["to"].as_str().unwrap_or_default());
        let key = format!("{from}:{}", h["id"].as_str().unwrap_or_default());
        if self.st.lock().unwrap().relays.contains_key(&key) {
            self.fail_relay(&key, 503, "offline");
        }
        let (tx, rx) = oneshot::channel();
        self.start_relay(&key, from, to, Some(tx));
        let sent = mesh::encode_frame(header, body).is_ok_and(|f| self.send_device(to, Out::Bin(f)));
        if !sent {
            self.fail_relay(&key, 503, "offline");
        }
        rx.await.ok().flatten()
    }

    fn notify(&self, to: &str, notice: Value) {
        if !self.send_text(to, notice.to_string()) {
            if let Some(held) = self.o.held.clone() {
                let (to, sid) = (to.to_string(), notice["sessionId"].as_str().unwrap_or_default().to_string());
                tokio::task::spawn_blocking(move || held.queue_notice(&to, &sid, &notice));
            }
        }
    }

    /// Replays every finished held session for `to`; a link drop leaves the rest for the next connect.
    fn replay(self: Arc<Self>, to: String) -> Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        Box::pin(async move {
            let Some(held) = self.o.held.clone() else { return };
            {
                let mut st = self.st.lock().unwrap();
                if st.replaying.contains(&to) {
                    st.replay_again.insert(to); // run again once the current pass ends
                    return;
                }
                st.replaying.insert(to.clone());
            }
            let mut retry = false;
            let t2 = to.clone();
            let h2 = held.clone();
            let sessions = tokio::task::spawn_blocking(move || h2.pending(&t2)).await.unwrap_or_default();
            for s in sessions {
                if !self.is_online(&to) {
                    break;
                }
                if !self.o.members.is_trusted(&s.from) {
                    let h2 = held.clone();
                    let _ = tokio::task::spawn_blocking(move || h2.remove(&s.to, &s.session_id)).await; // its sender was revoked
                    continue;
                }
                match self.replay_session(&held, s).await {
                    Ok(true) => {}
                    Ok(false) => {
                        retry = true;
                        break;
                    }
                    Err(_) => break, // a broken held session stays until the TTL prunes it
                }
            }
            let again = {
                let mut st = self.st.lock().unwrap();
                st.replaying.remove(&to);
                st.replay_again.remove(&to)
            };
            if again && self.is_online(&to) {
                tokio::spawn(self.clone().replay(to));
            } else if retry && self.is_online(&to) {
                // the target answered 5xx: try again later even if it stays connected
                let hub = self.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(REPLAY_RETRY).await;
                    hub.replay(to).await;
                });
            }
        })
    }

    /// Ok(true): done or failed for good; Ok(false): retry later.
    async fn replay_session(self: &Arc<Self>, held: &Arc<HeldStore>, s: HeldSession) -> Result<bool> {
        let s2 = s.clone();
        let envs = tokio::task::spawn_blocking(move || s2.envelopes()).await??;
        let remove = |s: &HeldSession| {
            let (h, to, sid) = (held.clone(), s.to.clone(), s.session_id.clone());
            tokio::task::spawn_blocking(move || h.remove(&to, &sid))
        };
        let mut skip: HashMap<String, Vec<u64>> = HashMap::new();
        for (header, body) in envs {
            let h = sv(&header);
            let path = h["path"].as_str().unwrap_or_default().to_string();
            if let Some(rest) = path.strip_prefix("/mesh/v1/chunk/") {
                let seg: Vec<&str> = rest.split('/').collect();
                if seg.len() == 3 && skip.get(seg[1]).is_some_and(|v| seg[2].parse::<u64>().is_ok_and(|i| v.contains(&i))) {
                    continue;
                }
            }
            let Some((rh, rb)) = self.replay_one(&header, &body).await else { return Ok(false) };
            let st = sv(&rh)["status"].as_u64().unwrap_or(0);
            let rj: Value = if rb.is_empty() { json!({}) } else { serde_json::from_slice(&rb).unwrap_or(json!({})) };
            if st >= 500 {
                return Ok(false);
            }
            if st >= 400 {
                let _ = remove(&s).await;
                let error = rj["error"].as_str().unwrap_or("rejected");
                self.notify(&s.from, json!({ "t": "held-failed", "to": s.to, "sessionId": s.session_id, "status": st, "error": error }));
                return Ok(true);
            }
            let delivered = |files: &Value| json!({ "t": "held-delivered", "to": s.to, "sessionId": s.session_id, "files": if files.is_null() { json!([]) } else { files.clone() } });
            if path == "/mesh/v1/offer" {
                if rj["done"] == true {
                    let _ = remove(&s).await;
                    self.notify(&s.from, delivered(&rj["files"]));
                    return Ok(true);
                }
                if let Some(o) = rj["have"].as_object() {
                    skip = o.iter().map(|(k, v)| (k.clone(), v.as_array().map(|a| a.iter().filter_map(Value::as_u64).collect()).unwrap_or_default())).collect();
                }
            }
            if path.starts_with("/mesh/v1/finish/") {
                let _ = remove(&s).await;
                self.notify(&s.from, delivered(&rj["files"]));
                return Ok(true);
            }
        }
        Ok(false)
    }

    // ---- membership authority --------------------------------------------------------------------

    /// The mesh root public key as SPKI PEM (what a joining device pins).
    pub fn anchor_pem(&self) -> String {
        pem_encode("PUBLIC KEY", &x509::spki_der(&self.o.members.anchor))
    }

    fn require_root(&self) -> Result<Arc<EcdsaKeyPair>> {
        self.o.root_key.clone().ok_or_else(|| anyhow!("This is a relay hub: do that on the main hub."))
    }

    /// Signs `list` (version and issuedAt set here), stores it and pushes it to every link.
    fn publish(&self, mut list: Value) -> Result<Value> {
        let root = self.require_root()?;
        list["version"] = json!(self.o.members.version() as u64 + 1);
        list["issuedAt"] = json!(now_ms());
        let s = mesh::sign_list(&jv(&list), &root)?;
        if !matches!(self.o.members.accept(&s)?, Accept::Updated) {
            bail!("membership update was not accepted");
        }
        let s = sv(&s);
        self.broadcast(&json!({ "t": "membership", "s": s }).to_string(), None);
        self.emit(json!({ "type": "membership", "s": s }));
        Ok(s)
    }

    /// Signs a device in (an existing member with the same key: the current list).
    pub fn add_member(&self, device_id: &str, alias: &str, public_key_pem: &str) -> Result<Value> {
        self.require_root()?;
        let mut list = self.list();
        if list["revoked"].as_array().is_some_and(|a| a.iter().any(|r| r["deviceId"] == device_id)) {
            bail!("device was revoked and cannot rejoin");
        }
        let pem = mesh::canonical_spki(public_key_pem)?;
        if let Some(x) = list["members"].as_array().and_then(|a| a.iter().find(|m| m["deviceId"] == device_id)) {
            if mesh::canonical_spki(x["publicKeyPem"].as_str().unwrap_or_default()).ok().as_deref() != Some(pem.as_str()) {
                bail!("device id is already a member with a different key");
            }
            return Ok(self.o.members.current_json());
        }
        list["members"].as_array_mut().ok_or_else(|| anyhow!("bad list"))?.push(json!({ "deviceId": device_id, "alias": alias, "publicKeyPem": pem, "role": "member", "addedAt": now_ms() }));
        self.publish(list)
    }

    pub async fn revoke(&self, device_id: &str) -> Result<Value> {
        self.require_root()?;
        let mut list = self.list();
        if list["hub"]["deviceId"] == device_id {
            bail!("the hub cannot revoke itself");
        }
        if list["revoked"].as_array().is_some_and(|a| a.iter().any(|r| r["deviceId"] == device_id)) {
            return Ok(self.o.members.current_json());
        }
        let ms = list["members"].as_array().cloned().unwrap_or_default();
        if !ms.iter().any(|m| m["deviceId"] == device_id) {
            bail!("not a member");
        }
        list["members"] = Value::Array(ms.into_iter().filter(|m| m["deviceId"] != device_id).collect());
        list["revoked"].as_array_mut().ok_or_else(|| anyhow!("bad list"))?.push(json!({ "deviceId": device_id, "revokedAt": now_ms() }));
        let s = self.publish(list)?;
        let conn = {
            let mut st = self.st.lock().unwrap();
            st.seen.remove(device_id);
            st.online.get(device_id).copied()
        };
        if let Some(c) = conn {
            self.reject(c, CLOSE_REVOKED);
        }
        // its held sessions could never be delivered (targets refuse it) and would block the rest
        if let Some(held) = self.o.held.clone() {
            let d = device_id.to_string();
            let _ = tokio::task::spawn_blocking(move || held.purge_device(&d)).await;
        }
        Ok(s)
    }

    pub fn set_urls(&self, urls: &[String]) -> Result<Value> {
        let mut list = self.list();
        list["hub"]["urls"] = json!(urls);
        self.publish(list)
    }

    /// Relay hub: a newer root-signed list arrived; hand it to every link.
    pub fn set_membership(&self, s: &Value) {
        self.broadcast(&json!({ "t": "membership", "s": s }).to_string(), None);
        self.emit(json!({ "type": "membership", "s": s }));
    }

    /// A new root-signed relay list: every link gets it.
    pub fn push_relays(&self, s: &Value) {
        self.broadcast(&json!({ "t": "relays", "s": s }).to_string(), None);
    }

    /// A device presented a root-signed list at least as new as ours: merge it (members of either,
    /// revocations of either, this device as the hub, any other hub id revoked) and sign it with a
    /// version above both.
    fn adopt_newer(&self, raw: &Value) {
        let members = &self.o.members;
        let Some(root) = self.o.root_key.clone() else {
            // a relay hub cannot sign: it takes a newer root-signed list and passes it on
            if canonical::parse(&raw.to_string()).ok().and_then(|p| members.accept(&p).ok()).is_some_and(|a| matches!(a, Accept::Updated)) {
                self.set_membership(&members.current_json());
            }
            return;
        };
        let Ok(parsed) = canonical::parse(&raw.to_string()) else { return };
        let Ok(theirs) = mesh::verify_signed(&parsed, &members.anchor) else { return };
        let theirs = sv(&theirs);
        let cur = members.current_json();
        let mine = cur["list"].clone();
        let (tv, mv) = (theirs["version"].as_f64().unwrap_or(0.0), mine["version"].as_f64().unwrap_or(0.0));
        if tv < mv || (tv == mv && raw["sig"] == cur["sig"]) {
            return;
        }
        let me = self.o.id.device_id.as_str();
        let now = now_ms();
        let mut revoked: Vec<(String, Value)> = Vec::new();
        let rv = |l: &Value| l["revoked"].as_array().cloned().unwrap_or_default();
        for r in rv(&mine).into_iter().chain(rv(&theirs)) {
            let id = r["deviceId"].as_str().unwrap_or_default().to_string();
            if id != me && !revoked.iter().any(|x| x.0 == id) {
                revoked.push((id, r["revokedAt"].clone()));
            }
        }
        for hub_id in [mine["hub"]["deviceId"].as_str().unwrap_or_default(), theirs["hub"]["deviceId"].as_str().unwrap_or_default()] {
            if hub_id != me && !revoked.iter().any(|x| x.0 == hub_id) {
                revoked.push((hub_id.to_string(), json!(now)));
            }
        }
        let ms = |l: &Value| l["members"].as_array().cloned().unwrap_or_default();
        let mut by_id: Vec<(String, Value)> = Vec::new();
        for m in ms(&theirs).into_iter().chain(ms(&mine)) {
            let id = m["deviceId"].as_str().unwrap_or_default().to_string();
            if revoked.iter().any(|x| x.0 == id) || id == me {
                continue;
            }
            let mut m = m.clone();
            m["role"] = json!("member");
            match by_id.iter_mut().find(|x| x.0 == id) {
                Some(x) => x.1 = m,
                None => by_id.push((id, m)),
            }
        }
        let Some(mut me_entry) = ms(&mine).into_iter().find(|m| m["deviceId"] == me) else { return };
        me_entry["role"] = json!("hub");
        let mut list = mine.clone();
        list["version"] = json!(tv.max(mv) as u64 + 1);
        list["issuedAt"] = json!(now);
        list["members"] = Value::Array(by_id.into_iter().map(|x| x.1).chain(std::iter::once(me_entry)).collect());
        list["revoked"] = Value::Array(revoked.into_iter().map(|(d, at)| json!({ "deviceId": d, "revokedAt": at })).collect());
        let Ok(s) = mesh::sign_list(&jv(&list), &root) else { return };
        if !matches!(members.accept(&s), Ok(Accept::Updated)) {
            return;
        }
        let s = sv(&s);
        self.broadcast(&json!({ "t": "membership", "s": s }).to_string(), None);
        self.emit(json!({ "type": "membership", "s": s }));
    }
}
