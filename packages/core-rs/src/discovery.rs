//! LAN discovery, as `discovery.ts`: UDP multicast announces plus a TLS probe of one address.
//!
//! Trust model: an announce is an unauthenticated hint. It can only add a bogus entry to the peer
//! list. Identity is set at connect time by pinning the TLS certificate. A peer's `host` is the UDP
//! source address, never a field of the packet. `probe` is the one place a device id comes from
//! evidence: the certificate the peer presents.

use crate::canonical::{self, JVal};
use crate::tls;
use anyhow::{anyhow, bail, Result};
use bytes::Bytes;
use http_body_util::{BodyExt, Empty};
use hyper_util::rt::TokioIo;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::task::JoinHandle;

pub const DEFAULT_GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 168);
pub const DEFAULT_DISCOVERY_PORT: u16 = 53318;
pub const DEFAULT_MESH_PORT: u16 = 53318;
const MAX_ANNOUNCE_BYTES: usize = 1024;
pub const MAX_PEERS: usize = 256;
pub const MAX_ALIAS_CHARS: usize = 64;
const MAX_INFO_BYTES: usize = 4096;

#[derive(Debug, Clone, PartialEq)]
pub struct Announce {
    pub device_id: String,
    /// UTF-16, as JavaScript holds it (at most 64 units).
    pub alias: Vec<u16>,
    pub device_type: String,
    pub port: u16,
}

impl Announce {
    /// The packet: `JSON.stringify({v, deviceId, alias, deviceType, port})`.
    pub fn to_json(&self) -> String {
        let mut alias = String::new();
        canonical::write_str(&self.alias, &mut alias);
        format!(r#"{{"v":1,"deviceId":"{}","alias":{alias},"deviceType":"{}","port":{}}}"#, self.device_id, self.device_type, self.port)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PeerInfo {
    pub announce: Announce,
    pub host: String,
    pub last_seen: u64,
    /// Added by `probe`: never expires; removed only by `forget` or `stop`.
    pub manual: bool,
}

impl PeerInfo {
    pub fn to_json(&self) -> Value {
        let mut v = json!({
            "v": 1, "deviceId": self.announce.device_id, "alias": String::from_utf16_lossy(&self.announce.alias),
            "deviceType": self.announce.device_type, "port": self.announce.port, "host": self.host, "lastSeen": self.last_seen,
        });
        if self.manual {
            v["manual"] = json!(true);
        }
        v
    }
}

#[derive(Debug, Clone)]
pub enum Event {
    Peer(PeerInfo),
    Lost(PeerInfo),
    Error(String),
}

fn is_device_id(s: &[u16]) -> bool {
    s.len() == 64 && s.iter().all(|c| matches!(c, 0x30..=0x39 | 0x61..=0x66))
}

fn is_device_type(s: &str) -> bool {
    matches!(s, "desktop" | "mobile" | "headless")
}

fn get<'a>(m: &'a [(Vec<u16>, JVal)], k: &str) -> Option<&'a JVal> {
    let kk: Vec<u16> = k.encode_utf16().collect();
    m.iter().find(|(mk, _)| *mk == kk).map(|(_, v)| v)
}

fn port_of(v: Option<&JVal>) -> Option<u16> {
    match v {
        Some(JVal::Num(n)) if n.fract() == 0.0 && (1.0..=65535.0).contains(n) => Some(*n as u16),
        _ => None,
    }
}

fn str_of(v: Option<&JVal>) -> Option<&Vec<u16>> {
    match v {
        Some(JVal::Str(s)) => Some(s),
        _ => None,
    }
}

/// Strict validation of an announce; None for anything not exactly well-formed.
pub fn parse_announce(buf: &[u8]) -> Option<Announce> {
    if buf.len() > MAX_ANNOUNCE_BYTES {
        return None;
    }
    let JVal::Obj(o) = canonical::parse(&String::from_utf8_lossy(buf)).ok()? else { return None };
    if !matches!(get(&o, "v"), Some(JVal::Num(n)) if *n == 1.0) {
        return None;
    }
    let id = str_of(get(&o, "deviceId")).filter(|s| is_device_id(s))?;
    let alias = str_of(get(&o, "alias")).filter(|s| s.len() <= MAX_ALIAS_CHARS)?;
    let dt = str_of(get(&o, "deviceType")).map(|s| String::from_utf16_lossy(s)).filter(|s| is_device_type(s))?;
    let port = port_of(get(&o, "port"))?;
    Some(Announce { device_id: String::from_utf16_lossy(id), alias: alias.clone(), device_type: dt, port })
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64
}

pub struct Options {
    pub self_: Announce,
    pub group: Ipv4Addr,
    pub port: u16,
    pub interval: Duration,
    pub ttl: Duration,
    /// The one interface (its IPv4 address) to use; default every non-internal IPv4 interface.
    pub iface: Option<Ipv4Addr>,
    pub is_trusted: Option<Box<dyn Fn(&str) -> bool + Send + Sync>>,
    /// False: only listen.
    pub announce: bool,
    pub on_event: Box<dyn Fn(Event) + Send + Sync>,
}

impl Options {
    pub fn new(self_: Announce, on_event: Box<dyn Fn(Event) + Send + Sync>) -> Options {
        Options { self_, group: DEFAULT_GROUP, port: DEFAULT_DISCOVERY_PORT, interval: Duration::from_millis(5000), ttl: Duration::from_millis(15_000), iface: None, is_trusted: None, announce: true, on_event }
    }
}

struct Inner {
    o: Options,
    table: Mutex<HashMap<String, PeerInfo>>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

#[derive(Clone)]
pub struct Discovery(Arc<Inner>);

impl Discovery {
    pub fn new(o: Options) -> Result<Discovery> {
        let s = &o.self_;
        let id: Vec<u16> = s.device_id.encode_utf16().collect();
        if !is_device_id(&id) || s.alias.len() > MAX_ALIAS_CHARS || !is_device_type(&s.device_type) || s.port == 0 {
            bail!("invalid self announce");
        }
        Ok(Discovery(Arc::new(Inner { o, table: Mutex::new(HashMap::new()), tasks: Mutex::new(Vec::new()) })))
    }

    fn emit(&self, e: Event) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (self.0.o.on_event)(e)));
    }

    fn fail(&self, e: impl std::fmt::Display) {
        self.emit(Event::Error(e.to_string()));
    }

    fn interface_addrs(&self) -> Vec<Ipv4Addr> {
        if let Some(a) = self.0.o.iface {
            return vec![a];
        }
        let mut out = Vec::new();
        for i in if_addrs::get_if_addrs().unwrap_or_default() {
            if let std::net::IpAddr::V4(a) = i.ip() {
                if !i.is_loopback() && !out.contains(&a) {
                    out.push(a);
                }
            }
        }
        out
    }

    pub fn is_running(&self) -> bool {
        !self.0.tasks.lock().unwrap().is_empty()
    }

    /// Starts listening and announcing (inside a tokio runtime). No-op if already started.
    pub fn start(&self) {
        let mut tasks = self.0.tasks.lock().unwrap();
        if !tasks.is_empty() {
            return;
        }
        let addrs = self.interface_addrs();
        let o = &self.0.o;
        match recv_socket(o.port, o.group, &addrs, |e| self.fail(e)) {
            Ok(sock) => {
                let me = self.clone();
                tasks.push(tokio::spawn(async move {
                    let mut buf = vec![0u8; 65536];
                    loop {
                        match sock.recv_from(&mut buf).await {
                            Ok((n, from)) => {
                                if let Some(a) = parse_announce(&buf[..n]) {
                                    me.observe(a, from.ip().to_string(), false);
                                }
                            }
                            Err(e) => {
                                me.fail(e);
                                tokio::time::sleep(Duration::from_millis(100)).await;
                            }
                        }
                    }
                }));
            }
            Err(e) => self.fail(e),
        }
        if o.announce {
            // one send socket per interface, bound to its address: every interface gets its own copy
            let mut senders = Vec::new();
            for a in &addrs {
                match send_socket(*a) {
                    Ok(s) => senders.push(s),
                    Err(e) => self.fail(e),
                }
            }
            let me = self.clone();
            let (packet, dest, every) = (o.self_.to_json(), SocketAddrV4::new(o.group, o.port), o.interval);
            tasks.push(tokio::spawn(async move {
                loop {
                    for s in &senders {
                        if let Err(e) = s.send_to(packet.as_bytes(), dest).await {
                            me.fail(e);
                        }
                    }
                    tokio::time::sleep(every).await;
                }
            }));
        }
        let me = self.clone();
        let every = Duration::from_millis((o.ttl.as_millis() as u64 / 4).clamp(25, 1000));
        tasks.push(tokio::spawn(async move {
            loop {
                tokio::time::sleep(every).await;
                me.sweep();
            }
        }));
    }

    /// Stops and forgets every peer (without `Lost` events). Idempotent.
    pub fn stop(&self) {
        for t in self.0.tasks.lock().unwrap().drain(..) {
            t.abort();
        }
        self.0.table.lock().unwrap().clear();
    }

    /// After a network change: re-binds on the current interfaces; manual peers stay (they never expire).
    pub fn restart(&self) {
        for t in self.0.tasks.lock().unwrap().drain(..) {
            t.abort();
        }
        self.0.table.lock().unwrap().retain(|_, p| p.manual);
        self.start();
    }

    pub fn peers(&self) -> Vec<PeerInfo> {
        self.0.table.lock().unwrap().values().cloned().collect()
    }

    /// Records a sighting; false only when the peer was dropped because the table is full.
    fn observe(&self, a: Announce, host: String, manual: bool) -> bool {
        if a.device_id == self.0.o.self_.device_id {
            return true;
        }
        let trusted = |id: &str| self.0.o.is_trusted.as_ref().is_some_and(|f| f(id));
        let now = now_ms();
        let mut events = Vec::new();
        let ok = {
            let mut t = self.0.table.lock().unwrap();
            let cur = t.get(&a.device_id).cloned();
            let mut room = true;
            if cur.is_none() && t.len() >= MAX_PEERS {
                // a full table takes only a trusted newcomer, in place of the oldest untrusted entry
                room = false;
                if trusted(&a.device_id) {
                    let victim = t.values().filter(|p| !p.manual && !trusted(&p.announce.device_id)).min_by_key(|p| p.last_seen).map(|p| p.announce.device_id.clone());
                    if let Some(v) = victim {
                        events.push(Event::Lost(t.remove(&v).unwrap()));
                        room = true;
                    }
                }
            }
            if room {
                // a probed address was proven by its certificate: an announce refreshes it, never moves it
                let keep = cur.as_ref().filter(|c| c.manual && !manual);
                let next = PeerInfo {
                    announce: Announce { port: keep.map_or(a.port, |c| c.announce.port), ..a.clone() },
                    host: keep.map_or(host, |c| c.host.clone()),
                    last_seen: now,
                    manual: manual || cur.as_ref().is_some_and(|c| c.manual),
                };
                let changed = cur.as_ref().is_none_or(|c| {
                    c.host != next.host || c.announce.port != next.announce.port || c.announce.alias != a.alias || c.announce.device_type != a.device_type || now.saturating_sub(c.last_seen) > self.0.o.ttl.as_millis() as u64
                });
                t.insert(a.device_id.clone(), next.clone());
                if changed {
                    events.push(Event::Peer(next));
                }
            }
            room
        };
        for e in events {
            self.emit(e);
        }
        ok
    }

    /// Removes a peer and emits `Lost` for it.
    pub fn forget(&self, device_id: &str) {
        let p = self.0.table.lock().unwrap().remove(device_id);
        if let Some(p) = p {
            self.emit(Event::Lost(p));
        }
    }

    fn sweep(&self) {
        let cutoff = now_ms().saturating_sub(self.0.o.ttl.as_millis() as u64);
        let gone: Vec<PeerInfo> = {
            let mut t = self.0.table.lock().unwrap();
            let ids: Vec<String> = t.values().filter(|p| !p.manual && p.last_seen < cutoff).map(|p| p.announce.device_id.clone()).collect();
            ids.iter().filter_map(|id| t.remove(id)).collect()
        };
        for p in gone {
            self.emit(Event::Lost(p));
        }
    }

    /// Asks `host:port` for `GET /mesh/v1/info` over TLS 1.3, unpinned and without a client
    /// certificate. The device id is the certificate's hash, never what the JSON says. On success
    /// the peer enters the table as manual. A probe of this device itself succeeds silently.
    pub async fn probe(&self, host: &str, port: u16, timeout: Duration) -> Result<()> {
        if port == 0 {
            bail!("probe: invalid port {port}");
        }
        let (device_id, body) = match tokio::time::timeout(timeout, fetch_info(host, port)).await {
            Ok(r) => r?,
            Err(_) => bail!("probe of {host}:{port} timed out after {} ms", timeout.as_millis()),
        };
        let JVal::Obj(o) = canonical::parse(&String::from_utf8_lossy(&body)).map_err(|_| anyhow!("probe: info is not valid JSON"))? else { bail!("probe: info is not an object") };
        if !matches!(get(&o, "v"), Some(JVal::Num(n)) if *n == 1.0) {
            bail!("probe: unsupported info version");
        }
        if str_of(get(&o, "deviceId")).map(|s| String::from_utf16_lossy(s)) != Some(device_id.clone()) {
            bail!("probe: info deviceId does not match the peer certificate");
        }
        let alias = str_of(get(&o, "alias")).filter(|s| s.len() <= MAX_ALIAS_CHARS).ok_or_else(|| anyhow!("probe: invalid alias"))?.clone();
        let dt = str_of(get(&o, "deviceType")).map(|s| String::from_utf16_lossy(s)).filter(|s| is_device_type(s)).ok_or_else(|| anyhow!("probe: invalid deviceType"))?;
        if !self.observe(Announce { device_id, alias, device_type: dt, port }, host.into(), true) {
            bail!("probe: peer table is full");
        }
        Ok(())
    }
}

async fn fetch_info(host: &str, port: u16) -> Result<(String, Vec<u8>)> {
    let tcp = tokio::net::TcpStream::connect((host, port)).await?;
    let name = rustls::pki_types::ServerName::try_from(host.to_string()).unwrap_or_else(|_| rustls::pki_types::ServerName::try_from("meshdrop").unwrap());
    let conn = tokio_rustls::TlsConnector::from(tls::anonymous_client_config()?).connect(name, tcp).await?;
    let device_id = tls::server_device_id(&conn).ok_or_else(|| anyhow!("probe: peer presented no certificate"))?;
    let (mut send, driver) = hyper::client::conn::http1::handshake(TokioIo::new(conn)).await?;
    tokio::spawn(async move {
        let _ = driver.await;
    });
    let req = hyper::Request::builder().method("GET").uri("/mesh/v1/info").header("host", format!("{host}:{port}")).header("accept", "application/json").header("connection", "close").body(Empty::<Bytes>::new())?;
    let res = send.send_request(req).await?;
    if res.status().as_u16() != 200 {
        bail!("probe: HTTP {} from {host}:{port}", res.status().as_u16());
    }
    let mut body = res.into_body();
    let mut out = Vec::new();
    while let Some(frame) = body.frame().await {
        if let Ok(d) = frame?.into_data() {
            out.extend_from_slice(&d);
            if out.len() > MAX_INFO_BYTES {
                bail!("probe: info response too large");
            }
        }
    }
    Ok((device_id, out))
}

pub(crate) fn recv_socket(port: u16, group: Ipv4Addr, addrs: &[Ipv4Addr], fail: impl Fn(String)) -> Result<UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    s.set_reuse_address(true)?; // as Node's reuseAddr
    s.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port).into())?;
    for a in addrs {
        if let Err(e) = s.join_multicast_v4(&group, a) {
            fail(format!("addMembership {a}: {e}")); // other interfaces still work
        }
    }
    s.set_nonblocking(true)?;
    Ok(UdpSocket::from_std(s.into())?)
}

pub(crate) fn send_socket(addr: Ipv4Addr) -> Result<UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    s.set_reuse_address(true)?;
    s.bind(&SocketAddrV4::new(addr, 0).into())?;
    s.set_multicast_if_v4(&addr)?;
    s.set_multicast_ttl_v4(1)?; // link-local only
    s.set_multicast_loop_v4(true)?; // same-host peers hear us
    s.set_nonblocking(true)?;
    Ok(UdpSocket::from_std(s.into())?)
}
