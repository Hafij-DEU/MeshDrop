//! LocalSend protocol v2 (M6), as `localsend/*.ts`.
//!
//! Receiving: LocalSend users on the LAN are untrusted, so every send waits for the owner
//! (prepare-upload is answered only after Accept, or 403). One session at a time.
//!   POST /api/localsend/v2/register        {device info} -> our info
//!   GET  /api/localsend/v2/info            our info
//!   POST /api/localsend/v2/prepare-upload  {info, files:{id:{id,fileName,size,fileType,preview?}}} -> {sessionId, files:{id:token}} | 204 | 403 | 409
//!   POST /api/localsend/v2/upload?sessionId&fileId&token   raw bytes
//!   POST /api/localsend/v2/cancel?sessionId
//! A message (text/* with a preview) is received from the preview; nothing is uploaded for it.
//!
//! Sending: prepare-upload with our info, then one upload per file. The peer's TLS certificate must
//! match the fingerprint it announced (SHA-256 of the certificate); it is checked right after the
//! handshake, before any byte of the request goes out. Plain-HTTP peers are refused.
//!
//! Discovery: UDP multicast JSON on 224.0.0.167:53317. An announce is answered through the peer's
//! /register endpoint, falling back to a multicast reply with announce:false.

use crate::identity::{sha256_hex, Identity};
use crate::sanitize::safe_rel_path;
use crate::uploads::{ensure_dir, land};
use anyhow::Result;
use base64::Engine as _;
use bytes::Bytes;
use http_body_util::{combinators::UnsyncBoxBody, BodyExt, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper_util::rt::TokioIo;
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio::sync::oneshot;

pub const LS_PORT: u16 = 53317;
pub const LS_GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 167);
const LS_PREFIX: &str = "/api/localsend/v2/";
const MAX_JSON: usize = 1024 * 1024;
const MAX_FILES: usize = 1000;
const MAX_TEXT: usize = 64 * 1024;
const MAX_SAFE: f64 = 9_007_199_254_740_991.0;

pub(crate) fn random_b64url(n: usize) -> String {
    let mut b = vec![0u8; n];
    SystemRandom::new().fill(&mut b).expect("randomness");
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

/// JavaScript string length (UTF-16 code units).
fn js_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// `v` if it is a string of at most `max` UTF-16 units.
fn str_max(v: &Value, max: usize) -> Option<String> {
    v.as_str().filter(|s| js_len(s) <= max).map(String::from)
}

pub(crate) fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// A JavaScript object's own keys in iteration order: array-index keys ascending, then the rest in
/// insertion order.
fn js_entries(o: &Map<String, Value>) -> Vec<(&String, &Value)> {
    let index = |k: &str| (k == "0" || (!k.starts_with('0') && !k.is_empty() && k.len() <= 10 && k.bytes().all(|c| c.is_ascii_digit()))).then(|| k.parse::<u64>().ok()).flatten().filter(|n| *n < 4_294_967_295);
    let mut ints: Vec<(u64, (&String, &Value))> = o.iter().filter_map(|(k, v)| index(k).map(|n| (n, (k, v)))).collect();
    ints.sort_by_key(|x| x.0);
    ints.into_iter().map(|x| x.1).chain(o.iter().filter(|(k, _)| index(k).is_none())).collect()
}

/// `?a=b&c=d` as URLSearchParams reads it.
pub(crate) fn query(q: Option<&str>) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for pair in q.unwrap_or_default().split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let dec = |s: &str| crate::mesh::decode_uri_component(&s.replace('+', " ")).unwrap_or_else(|_| s.to_string());
        out.entry(dec(k)).or_insert_with(|| dec(v));
    }
    out
}

fn enc(s: &str) -> String {
    // URLSearchParams form-encoding of an ASCII token
    s.bytes().map(|c| if c.is_ascii_alphanumeric() || b"*-._".contains(&c) { (c as char).to_string() } else if c == b' ' { "+".into() } else { format!("%{c:02X}") }).collect()
}

/// A LocalSend sender's identity, from its device info (400 if unusable).
fn peer_of(info: &Value) -> Result<Value, LsError> {
    let alias = str_max(&info["alias"], 128).filter(|s| !s.is_empty());
    let fingerprint = str_max(&info["fingerprint"], 256).filter(|s| !s.is_empty());
    let (Some(alias), Some(fingerprint)) = (alias, fingerprint) else { return Err(LsError(400, "invalid device info")) };
    let mut p = json!({ "alias": alias, "fingerprint": fingerprint });
    if let Some(m) = str_max(&info["deviceModel"], 128).filter(|s| !s.is_empty()) {
        p["deviceModel"] = json!(m);
    }
    if let Some(t) = str_max(&info["deviceType"], 32).filter(|s| !s.is_empty()) {
        p["deviceType"] = json!(t);
    }
    Ok(p)
}

#[derive(Debug)]
struct LsError(u16, &'static str);

// ---- receiving -----------------------------------------------------------------------------------

pub struct ReceiverOptions {
    /// Our device info (LsInfo).
    pub self_info: Box<dyn Fn() -> Value + Send + Sync>,
    pub partial_dir: PathBuf,
    pub inbox_root: PathBuf,
    /// offer, received, rejected, cancelled, register.
    pub on_event: Box<dyn Fn(Value) + Send + Sync>,
    /// How long a sender waits for the owner's answer (default 120 s).
    pub answer_timeout: Duration,
    /// False while receiving is paused: offers get 403.
    pub accepting: Option<Box<dyn Fn() -> bool + Send + Sync>>,
}

struct LsFile {
    id: String,
    rel: String,
    name: String,
    size: u64,
    ftype: Option<String>,
    token: String,
    path: Option<PathBuf>,
    text: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum State {
    Pending,
    Accepted,
}

struct Session {
    id: String,
    from: Value,
    files: Vec<LsFile>,
    text: Option<String>,
    state: State,
    answer: Option<oneshot::Sender<bool>>,
}

pub struct LocalSendReceiver {
    o: ReceiverOptions,
    session: Mutex<Option<Session>>,
}

type Resp = hyper::Response<Full<Bytes>>;

fn json_resp(status: u16, v: Option<Value>) -> Resp {
    let b = hyper::Response::builder().status(status);
    match v {
        Some(v) => b.header("content-type", "application/json").body(Full::new(Bytes::from(v.to_string()))).unwrap(),
        None => b.body(Full::new(Bytes::new())).unwrap(),
    }
}

fn files_json(files: &[LsFile]) -> Value {
    Value::Array(
        files
            .iter()
            .filter(|f| f.text.is_none())
            .map(|f| {
                let mut o = json!({ "name": f.name, "size": f.size });
                if let Some(t) = &f.ftype {
                    o["type"] = json!(t);
                }
                o
            })
            .collect(),
    )
}

/// Ends a pending prepare-upload whose sender went away (hyper drops the request future).
struct PendingGuard {
    rx: Arc<LocalSendReceiver>,
    id: String,
    armed: bool,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        if self.armed {
            let (rx, id) = (self.rx.clone(), self.id.clone());
            tokio::spawn(async move {
                if rx.is_pending(&id) {
                    rx.drop_session(&id, "rejected").await;
                }
            });
        }
    }
}

impl LocalSendReceiver {
    pub fn new(o: ReceiverOptions) -> Arc<LocalSendReceiver> {
        Arc::new(LocalSendReceiver { o, session: Mutex::new(None) })
    }

    fn emit(&self, e: Value) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (self.o.on_event)(e)));
    }

    pub fn has(&self, id: &str) -> bool {
        self.session.lock().unwrap().as_ref().is_some_and(|s| s.id == id)
    }

    fn is_pending(&self, id: &str) -> bool {
        self.session.lock().unwrap().as_ref().is_some_and(|s| s.id == id && s.state == State::Pending)
    }

    /// The offer waiting for the owner, if any.
    pub fn pending(&self) -> Vec<Value> {
        let g = self.session.lock().unwrap();
        let Some(s) = g.as_ref().filter(|s| s.state == State::Pending) else { return vec![] };
        let mut o = json!({ "id": s.id, "alias": s.from["alias"], "files": files_json(&s.files) });
        if let Some(t) = &s.text {
            o["text"] = json!(t);
        }
        vec![o]
    }

    fn answer(&self, id: &str, ok: bool) {
        if let Some(s) = self.session.lock().unwrap().as_mut().filter(|s| s.id == id && s.state == State::Pending) {
            if let Some(tx) = s.answer.take() {
                let _ = tx.send(ok);
            }
        }
    }

    pub fn accept(&self, id: &str) {
        self.answer(id, true)
    }

    pub fn reject(&self, id: &str) {
        self.answer(id, false)
    }

    async fn drop_session(&self, id: &str, state: &str) {
        let from = {
            let mut g = self.session.lock().unwrap();
            match g.as_ref() {
                Some(s) if s.id == id => g.take().map(|s| s.from),
                _ => None,
            }
        };
        let _ = tokio::fs::remove_dir_all(self.o.partial_dir.join(id)).await;
        if let Some(from) = from {
            self.emit(json!({ "type": state, "id": id, "from": from }));
        }
    }

    /// Handles /api/localsend/v2/*; None for any other path.
    pub async fn handle(self: &Arc<Self>, req: hyper::Request<Incoming>, ip: &str) -> Option<Resp> {
        let path = req.uri().path().to_string();
        let route = path.strip_prefix(LS_PREFIX)?.to_string();
        let q = query(req.uri().query());
        let method = req.method().as_str().to_string();
        let r = match (route.as_str(), method.as_str()) {
            ("info", "GET") => Ok(json_resp(200, Some((self.o.self_info)()))),
            ("register", "POST") => match read_json(req).await {
                Ok(info) => match peer_of(&info) {
                    Ok(_) => {
                        self.emit(json!({ "type": "register", "info": info, "address": ip }));
                        Ok(json_resp(200, Some((self.o.self_info)())))
                    }
                    Err(e) => Err(e),
                },
                Err(e) => Err(e),
            },
            ("prepare-upload", "POST") => self.prepare(req).await,
            ("upload", "POST") => self.upload(req, &q).await,
            ("cancel", "POST") => {
                let sid = q.get("sessionId").cloned().unwrap_or_default();
                if self.has(&sid) {
                    self.answer(&sid, false);
                    self.drop_session(&sid, "cancelled").await;
                }
                Ok(json_resp(200, None))
            }
            _ => Ok(json_resp(404, Some(json!({ "message": "not found" })))),
        };
        Some(r.unwrap_or_else(|LsError(st, m)| json_resp(st, Some(json!({ "message": m })))))
    }

    async fn prepare(self: &Arc<Self>, req: hyper::Request<Incoming>) -> Result<Resp, LsError> {
        if self.o.accepting.as_ref().is_some_and(|f| !f()) {
            return Err(LsError(403, "not receiving"));
        }
        let body = read_json(req).await?;
        let from = peer_of(&body["info"])?;
        let Some(fo) = body["files"].as_object() else { return Err(LsError(400, "invalid files")) };
        let entries = js_entries(fo);
        if entries.is_empty() || entries.len() > MAX_FILES {
            return Err(LsError(400, "invalid files"));
        }
        let mut files = Vec::new();
        let mut texts = Vec::new();
        for (key, v) in entries {
            let name = str_max(&v["fileName"], 1024).filter(|s| !s.is_empty());
            let size = v["size"].as_f64().filter(|n| n.fract() == 0.0 && *n >= 0.0 && *n <= MAX_SAFE);
            let (Some(name), Some(size)) = (name, size) else { return Err(LsError(400, "invalid file")) };
            if js_len(key) > 128 {
                return Err(LsError(400, "invalid file"));
            }
            let units: Vec<u16> = name.encode_utf16().collect();
            let rel = safe_rel_path(&units).map_err(|_| LsError(400, "invalid file name"))?;
            if rel.is_empty() || rel.split('/').next().unwrap_or_default().to_lowercase() == ".meshdrop-partial" {
                return Err(LsError(400, "invalid file name"));
            }
            let ftype = str_max(&v["fileType"], 128).filter(|s| !s.is_empty());
            let preview = str_max(&v["preview"], MAX_TEXT);
            let text = preview.filter(|_| ftype.as_deref().unwrap_or_default().starts_with("text/"));
            if let Some(t) = &text {
                texts.push(t.clone());
            }
            files.push(LsFile { id: key.clone(), rel, name, size: size as u64, ftype, token: random_b64url(16), path: None, text });
        }
        let (tx, rx) = oneshot::channel();
        let id = random_b64url(12);
        let text = (!texts.is_empty()).then(|| texts.join("\n\n"));
        let mut offer = json!({ "type": "offer", "id": id, "from": from, "files": files_json(&files) });
        if let Some(t) = &text {
            offer["text"] = json!(t);
        }
        {
            let mut g = self.session.lock().unwrap();
            if g.is_some() {
                return Err(LsError(409, "blocked by another session"));
            }
            *g = Some(Session { id: id.clone(), from, files, text, state: State::Pending, answer: Some(tx) });
        }
        self.emit(offer);
        let mut guard = PendingGuard { rx: self.clone(), id: id.clone(), armed: true };
        let ok = matches!(tokio::time::timeout(self.o.answer_timeout, rx).await, Ok(Ok(true)));
        guard.armed = false;
        let still = self.is_pending(&id);
        if !ok || !still {
            if still {
                self.drop_session(&id, "rejected").await;
            }
            return Err(LsError(403, "rejected"));
        }
        let empties: Vec<(String, String)> = {
            let mut g = self.session.lock().unwrap();
            let s = g.as_mut().expect("session");
            s.state = State::Accepted;
            s.files.iter().filter(|f| f.text.is_none() && f.size == 0).map(|f| (f.id.clone(), f.rel.clone())).collect()
        };
        let uploads = self.session.lock().unwrap().as_ref().map_or(0, |s| s.files.iter().filter(|f| f.text.is_none()).count());
        if uploads == 0 {
            self.finish(&id).await;
            return Ok(json_resp(204, None));
        }
        let sdir = self.o.partial_dir.join(&id);
        tokio::fs::create_dir_all(&sdir).await.map_err(|_| LsError(500, "internal error"))?;
        for (fid, rel) in empties {
            let part = sdir.join("_empty");
            tokio::fs::write(&part, b"").await.map_err(|_| LsError(500, "internal error"))?;
            let dest = self.land_file(part, rel).await.map_err(|_| LsError(500, "internal error"))?;
            self.set_path(&id, &fid, dest);
        }
        let tokens: Option<(bool, Map<String, Value>)> = self.session.lock().unwrap().as_ref().map(|s| {
            let ups: Vec<&LsFile> = s.files.iter().filter(|f| f.text.is_none()).collect();
            (ups.iter().all(|f| f.path.is_some()), ups.iter().filter(|f| f.path.is_none()).map(|f| (f.id.clone(), json!(f.token))).collect())
        });
        match tokens {
            Some((true, _)) => {
                self.finish(&id).await;
                Ok(json_resp(204, None))
            }
            Some((false, t)) => Ok(json_resp(200, Some(json!({ "sessionId": id, "files": t })))),
            None => Err(LsError(403, "rejected")),
        }
    }

    fn set_path(&self, sid: &str, fid: &str, p: PathBuf) {
        if let Some(s) = self.session.lock().unwrap().as_mut().filter(|s| s.id == sid) {
            if let Some(f) = s.files.iter_mut().find(|f| f.id == fid) {
                f.path = Some(p);
            }
        }
    }

    async fn land_file(&self, part: PathBuf, rel: String) -> Result<PathBuf> {
        let root = self.o.inbox_root.clone();
        tokio::task::spawn_blocking(move || {
            let mut parts: Vec<&str> = rel.split('/').collect();
            let base = parts.pop().unwrap_or_default();
            let dir = ensure_dir(&root, &parts)?;
            land(&part, &dir, base)
        })
        .await?
    }

    async fn upload(self: &Arc<Self>, req: hyper::Request<Incoming>, q: &HashMap<String, String>) -> Result<Resp, LsError> {
        let sid = q.get("sessionId").cloned().unwrap_or_default();
        let (fid, size, rel) = {
            let g = self.session.lock().unwrap();
            let Some(s) = g.as_ref().filter(|s| s.state == State::Accepted && same(&s.id, &sid)) else { return Err(LsError(403, "invalid session")) };
            let f = s.files.iter().find(|f| Some(&f.id) == q.get("fileId") && f.text.is_none());
            let Some(f) = f.filter(|f| same(&f.token, q.get("token").map(String::as_str).unwrap_or_default())) else { return Err(LsError(403, "invalid token")) };
            if f.path.is_some() {
                return Err(LsError(409, "already received"));
            }
            (f.id.clone(), f.size, f.rel.clone())
        };
        let safe: String = fid.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect();
        let part = self.o.partial_dir.join(&sid).join(safe);
        let mut fh = tokio::fs::File::create(&part).await.map_err(|_| LsError(500, "internal error"))?;
        let mut body = req.into_body();
        let mut n: u64 = 0;
        let res: Result<(), LsError> = async {
            while let Some(fr) = body.frame().await {
                let Ok(fr) = fr else { return Err(LsError(400, "incomplete file")) };
                let Ok(c) = fr.into_data() else { continue };
                n += c.len() as u64;
                if n > size {
                    return Err(LsError(400, "more data than announced"));
                }
                if !self.session.lock().unwrap().as_ref().is_some_and(|s| s.id == sid && s.state == State::Accepted) {
                    return Err(LsError(403, "cancelled"));
                }
                fh.write_all(&c).await.map_err(|_| LsError(500, "internal error"))?;
            }
            Ok(())
        }
        .await;
        let _ = fh.flush().await;
        drop(fh);
        res?;
        if n != size {
            let _ = tokio::fs::remove_file(&part).await;
            return Err(LsError(400, "incomplete file"));
        }
        let dest = self.land_file(part, rel).await.map_err(|_| LsError(500, "internal error"))?;
        self.set_path(&sid, &fid, dest);
        let all = self.session.lock().unwrap().as_ref().is_some_and(|s| s.id == sid && s.files.iter().all(|f| f.text.is_some() || f.path.is_some()));
        if all {
            self.finish(&sid).await;
        }
        Ok(json_resp(200, None))
    }

    async fn finish(&self, id: &str) {
        let s = {
            let mut g = self.session.lock().unwrap();
            match g.as_ref() {
                Some(s) if s.id == id => g.take(),
                _ => None,
            }
        };
        let _ = tokio::fs::remove_dir_all(self.o.partial_dir.join(id)).await;
        if let Some(s) = s {
            let files: Vec<String> = s.files.iter().filter_map(|f| f.path.as_ref().map(|p| p.display().to_string())).collect();
            let mut e = json!({ "type": "received", "id": s.id, "from": s.from, "files": files });
            if let Some(t) = &s.text {
                e["text"] = json!(t);
            }
            self.emit(e);
        }
    }

    /// Serves LocalSend on `listener` (TLS 1.2/1.3 with this device's certificate; other paths 404).
    pub async fn serve(self: Arc<Self>, listener: tokio::net::TcpListener, id: &Identity) -> Result<()> {
        let cfg = crate::tls::localsend_server_config(id)?;
        let acceptor = tokio_rustls::TlsAcceptor::from(cfg);
        loop {
            let (tcp, addr) = crate::os::accept(&listener).await;
            let (acceptor, rx) = (acceptor.clone(), self.clone());
            tokio::spawn(async move {
                let Ok(Ok(tls)) = tokio::time::timeout(crate::tls::DEFAULT_CONNECT_TIMEOUT, acceptor.accept(tcp)).await else { return };
                let ip = addr.ip().to_string();
                let svc = hyper::service::service_fn(move |req| {
                    let (rx, ip) = (rx.clone(), ip.clone());
                    async move { Ok::<_, std::convert::Infallible>(rx.handle(req, &ip).await.unwrap_or_else(|| json_resp(404, None))) }
                });
                let _ = hyper::server::conn::http1::Builder::new().serve_connection(TokioIo::new(tls), svc).await;
            });
        }
    }
}

async fn read_json(req: hyper::Request<Incoming>) -> Result<Value, LsError> {
    let mut body = req.into_body();
    let mut buf = Vec::new();
    while let Some(fr) = body.frame().await {
        let Ok(fr) = fr else { return Err(LsError(400, "invalid json")) };
        if let Ok(c) = fr.into_data() {
            if buf.len() + c.len() > MAX_JSON {
                return Err(LsError(413, "too large"));
            }
            buf.extend_from_slice(&c);
        }
    }
    serde_json::from_slice(&buf).map_err(|_| LsError(400, "invalid json"))
}

// ---- sending -------------------------------------------------------------------------------------

/// A LocalSend peer as discovery or the user supplied it.
#[derive(Debug, Clone, PartialEq)]
pub struct LsPeer {
    pub alias: String,
    pub fingerprint: String,
    pub device_model: Option<String>,
    pub device_type: Option<String>,
    pub host: String,
    pub port: u16,
    /// "http" or "https".
    pub protocol: String,
    pub last_seen: u64,
}

impl LsPeer {
    pub fn to_json(&self) -> Value {
        let mut o = json!({ "alias": self.alias, "fingerprint": self.fingerprint, "host": self.host, "port": self.port, "protocol": self.protocol, "lastSeen": self.last_seen });
        if let Some(m) = &self.device_model {
            o["deviceModel"] = json!(m);
        }
        if let Some(t) = &self.device_type {
            o["deviceType"] = json!(t);
        }
        o
    }

    pub fn from_json(v: &Value) -> Option<LsPeer> {
        Some(LsPeer {
            alias: v["alias"].as_str()?.into(),
            fingerprint: v["fingerprint"].as_str()?.into(),
            device_model: v["deviceModel"].as_str().map(String::from),
            device_type: v["deviceType"].as_str().map(String::from),
            host: v["host"].as_str()?.into(),
            port: v["port"].as_u64()? as u16,
            protocol: v["protocol"].as_str().unwrap_or("https").into(),
            last_seen: v["lastSeen"].as_u64().unwrap_or(0),
        })
    }
}

/// declined, busy, fingerprint, insecure or failed.
#[derive(Debug)]
pub struct LsSendError {
    pub code: &'static str,
    pub message: String,
}

impl std::fmt::Display for LsSendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for LsSendError {}

fn failed(m: impl Into<String>) -> LsSendError {
    LsSendError { code: "failed", message: m.into() }
}

enum Body {
    Empty,
    Json(String),
    File(PathBuf),
}

type ReqBody = UnsyncBoxBody<Bytes, std::io::Error>;

async fn file_body(p: &Path) -> std::io::Result<ReqBody> {
    use tokio::io::AsyncReadExt;
    let f = tokio::fs::File::open(p).await?;
    let s = futures_util::stream::unfold(f, |mut f| async move {
        let mut buf = vec![0u8; 256 * 1024];
        match f.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok(Frame::data(Bytes::from(buf))), f))
            }
            Err(e) => Some((Err(e), f)),
        }
    });
    Ok(BodyExt::boxed_unsync(StreamBody::new(s)))
}

/// One request to a peer; nothing is written until its certificate is the announced one.
async fn call(peer: &LsPeer, method: &str, path: &str, body: Body, ctype: &str, timeout: Duration) -> Result<(u16, String), LsSendError> {
    if peer.protocol != "https" {
        return Err(LsSendError { code: "insecure", message: format!("{} has LocalSend encryption turned off; turn it on there to send", peer.alias) });
    }
    let go = async {
        let cfg = crate::tls::localsend_client_config().map_err(|e| failed(e.to_string()))?;
        let tcp = tokio::net::TcpStream::connect((peer.host.as_str(), peer.port)).await.map_err(|e| failed(e.to_string()))?;
        let name = rustls::pki_types::ServerName::try_from(peer.host.clone()).unwrap_or_else(|_| rustls::pki_types::ServerName::try_from("localsend").unwrap());
        let tls = tokio_rustls::TlsConnector::from(cfg).connect(name, tcp).await.map_err(|e| failed(e.to_string()))?;
        let fp = tls.get_ref().1.peer_certificates().and_then(|c| c.first()).map(|c| sha256_hex(c.as_ref())).unwrap_or_default();
        if fp.is_empty() || fp != peer.fingerprint.to_lowercase() {
            return Err(LsSendError { code: "fingerprint", message: "the device presented another certificate than it announced".into() });
        }
        let (mut send, conn) = hyper::client::conn::http1::handshake::<_, ReqBody>(TokioIo::new(tls)).await.map_err(|e| failed(e.to_string()))?;
        tokio::spawn(conn);
        let host = if peer.host.contains(':') { format!("[{}]:{}", peer.host, peer.port) } else { format!("{}:{}", peer.host, peer.port) };
        let b: ReqBody = match body {
            Body::Empty => BodyExt::boxed_unsync(Full::new(Bytes::new()).map_err(|n| match n {})),
            Body::Json(s) => BodyExt::boxed_unsync(Full::new(Bytes::from(s)).map_err(|n| match n {})),
            Body::File(p) => file_body(&p).await.map_err(|e| failed(e.to_string()))?,
        };
        let rb = hyper::Request::builder().method(method).uri(path).header("host", host).header("content-type", ctype);
        let res = send.send_request(rb.body(b).map_err(|e| failed(e.to_string()))?).await.map_err(|e| failed(e.to_string()))?;
        let status = res.status().as_u16();
        let bytes = http_body_util::Limited::new(res.into_body(), 1_000_000).collect().await.map(|c| c.to_bytes()).unwrap_or_default();
        Ok((status, String::from_utf8_lossy(&bytes).into_owned()))
    };
    tokio::time::timeout(timeout, go).await.unwrap_or_else(|_| Err(failed("timed out")))
}

/// Registers with a peer that announced itself (so it sees us); true on success.
pub async fn ls_register(peer: &LsPeer, self_info: &Value) -> bool {
    matches!(call(peer, "POST", "/api/localsend/v2/register", Body::Json(self_info.to_string()), "application/json", Duration::from_secs(5)).await, Ok((200, _)))
}

/// Sends files and/or a message; resolves when everything is delivered.
pub async fn ls_send(peer: &LsPeer, self_info: &Value, paths: &[PathBuf], text: Option<&str>, answer_timeout: Option<Duration>, on_progress: Option<&(dyn Fn(u64, u64) + Send + Sync)>) -> Result<(), LsSendError> {
    let mut files = Map::new();
    let mut by_id: Vec<(String, PathBuf, u64)> = Vec::new();
    for (i, p) in paths.iter().enumerate() {
        let id = format!("f{i}");
        let size = std::fs::metadata(p).map_err(|e| failed(e.to_string()))?.len();
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        files.insert(id.clone(), json!({ "id": id, "fileName": name, "size": size, "fileType": "application/octet-stream" }));
        by_id.push((id, p.clone(), size));
    }
    if let Some(t) = text {
        files.insert("text".into(), json!({ "id": "text", "fileName": "message.txt", "size": t.len(), "fileType": "text/plain", "preview": t }));
    }
    let body = json!({ "info": self_info, "files": files }).to_string();
    let (status, rb) = call(peer, "POST", "/api/localsend/v2/prepare-upload", Body::Json(body), "application/json", answer_timeout.unwrap_or(Duration::from_secs(180))).await?;
    match status {
        204 => return Ok(()),
        403 => return Err(LsSendError { code: "declined", message: "the device declined".into() }),
        409 => return Err(LsSendError { code: "busy", message: "the device is busy with another transfer".into() }),
        200 => {}
        s => return Err(failed(format!("prepare-upload: HTTP {s}"))),
    }
    let j: Value = serde_json::from_str(&rb).map_err(|_| failed("prepare-upload: bad answer"))?;
    let sid = j["sessionId"].as_str().unwrap_or_default().to_string();
    let tokens = j["files"].as_object().cloned().unwrap_or_default();
    let total: u64 = by_id.iter().filter(|(id, ..)| tokens.contains_key(id)).map(|x| x.2).sum();
    let mut sent = 0;
    let run = async {
        for (id, token) in js_entries(&tokens) {
            let Some((_, p, size)) = by_id.iter().find(|x| &x.0 == id) else { continue };
            let q = format!("sessionId={}&fileId={}&token={}", enc(&sid), enc(id), enc(token.as_str().unwrap_or_default()));
            let (st, _) = call(peer, "POST", &format!("/api/localsend/v2/upload?{q}"), Body::File(p.clone()), "application/octet-stream", Duration::from_secs(600)).await?;
            if st != 200 {
                return Err(failed(format!("upload {}: HTTP {st}", p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())));
            }
            sent += size;
            if let Some(f) = on_progress {
                f(sent, total);
            }
        }
        Ok(())
    };
    if let Err(e) = run.await {
        let _ = call(peer, "POST", &format!("/api/localsend/v2/cancel?sessionId={}", enc(&sid)), Body::Empty, "application/json", Duration::from_secs(5)).await;
        return Err(e);
    }
    Ok(())
}

// ---- discovery -----------------------------------------------------------------------------------

/// A peer's announce: the peer and whether it asked for an answer. None for junk.
pub fn parse_announce(msg: &[u8], host: &str, now: u64) -> Option<(LsPeer, bool)> {
    let j: Value = serde_json::from_slice(msg).ok()?;
    let s = |v: &Value, max: usize| v.as_str().filter(|x| !x.is_empty() && js_len(x) <= max).map(String::from);
    let alias = s(&j["alias"], 128)?;
    let fingerprint = s(&j["fingerprint"], 256)?;
    if !j["version"].as_str().is_some_and(|v| v.starts_with('2')) {
        return None;
    }
    let port = j["port"].as_f64().filter(|p| p.fract() == 0.0 && *p > 0.0 && *p < 65536.0).map_or(LS_PORT, |p| p as u16);
    let peer = LsPeer {
        alias,
        fingerprint,
        device_model: s(&j["deviceModel"], 128),
        device_type: s(&j["deviceType"], 32),
        host: host.into(),
        port,
        protocol: if j["protocol"] == "http" { "http".into() } else { "https".into() },
        last_seen: now,
    };
    Some((peer, j["announce"] == true || j["announcement"] == true))
}

pub type Register = Arc<dyn Fn(LsPeer) -> crate::sender::BoxFut<'static, bool> + Send + Sync>;

pub struct DiscoveryOptions {
    pub self_info: Arc<dyn Fn() -> Value + Send + Sync>,
    pub group: Ipv4Addr,
    pub port: u16,
    /// One interface address (tests: 127.0.0.1); default all non-internal IPv4.
    pub iface: Option<Ipv4Addr>,
    pub ttl: Duration,
    pub interval: Duration,
    /// Answers a peer's announce over HTTPS; false when that failed (then we reply by multicast).
    pub register: Option<Register>,
    /// peer {peer}, error {error}.
    pub on_event: Arc<dyn Fn(Value) + Send + Sync>,
}

impl DiscoveryOptions {
    pub fn new(self_info: Arc<dyn Fn() -> Value + Send + Sync>, on_event: Arc<dyn Fn(Value) + Send + Sync>) -> DiscoveryOptions {
        DiscoveryOptions { self_info, group: LS_GROUP, port: LS_PORT, iface: None, ttl: Duration::from_secs(60), interval: Duration::from_secs(30), register: None, on_event }
    }
}

struct DiscState {
    peers: HashMap<String, (LsPeer, Instant)>,
    tasks: Vec<tokio::task::AbortHandle>,
    senders: Vec<Arc<tokio::net::UdpSocket>>,
}

pub struct LocalSendDiscovery {
    o: DiscoveryOptions,
    st: Mutex<DiscState>,
}

impl LocalSendDiscovery {
    pub fn new(o: DiscoveryOptions) -> Arc<LocalSendDiscovery> {
        Arc::new(LocalSendDiscovery { o, st: Mutex::new(DiscState { peers: HashMap::new(), tasks: vec![], senders: vec![] }) })
    }

    fn addrs(&self) -> Vec<Ipv4Addr> {
        if let Some(a) = self.o.iface {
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

    pub fn peers(&self) -> Vec<LsPeer> {
        let mut st = self.st.lock().unwrap();
        st.peers.retain(|_, (_, at)| at.elapsed() <= self.o.ttl);
        st.peers.values().map(|p| p.0.clone()).collect()
    }

    pub fn peer(&self, fingerprint: &str) -> Option<LsPeer> {
        self.peers().into_iter().find(|p| p.fingerprint == fingerprint)
    }

    /// A peer that registered with us over HTTPS (or announced itself).
    pub fn seen(&self, p: LsPeer) {
        if p.fingerprint == (self.o.self_info)()["fingerprint"].as_str().unwrap_or_default() {
            return;
        }
        let fresh = {
            let mut st = self.st.lock().unwrap();
            st.peers.insert(p.fingerprint.clone(), (p.clone(), Instant::now())).is_none_or(|(_, at)| at.elapsed() > self.o.ttl)
        };
        if fresh {
            (self.o.on_event)(json!({ "type": "peer", "peer": p.to_json() }));
        }
    }

    fn announce_bytes(&self, announce: bool) -> Vec<u8> {
        let mut v = (self.o.self_info)();
        v["announce"] = json!(announce);
        v["announcement"] = json!(announce);
        v.to_string().into_bytes()
    }

    async fn send(&self, announce: bool) {
        let msg = self.announce_bytes(announce);
        let senders = self.st.lock().unwrap().senders.clone();
        for s in senders {
            let _ = s.send_to(&msg, SocketAddrV4::new(self.o.group, self.o.port)).await;
        }
    }

    fn message(self: &Arc<Self>, msg: &[u8], host: String) {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
        let Some((peer, announce)) = parse_announce(msg, &host, now) else { return };
        if peer.fingerprint == (self.o.self_info)()["fingerprint"].as_str().unwrap_or_default() {
            return;
        }
        self.seen(peer.clone());
        if !announce {
            return;
        }
        let me = self.clone();
        tokio::spawn(async move {
            let ok = match &me.o.register {
                Some(r) => r(peer).await,
                None => false,
            };
            if !ok {
                me.send(false).await;
            }
        });
    }

    /// Starts listening and announcing (inside a tokio runtime).
    pub fn start(self: &Arc<Self>) -> Result<()> {
        if !self.st.lock().unwrap().tasks.is_empty() {
            return Ok(());
        }
        let addrs = self.addrs();
        let ev = self.o.on_event.clone();
        let recv = crate::discovery::recv_socket(self.o.port, self.o.group, &addrs, move |e| ev(json!({ "type": "error", "error": e })))?;
        let senders: Vec<Arc<tokio::net::UdpSocket>> = addrs.iter().filter_map(|a| crate::discovery::send_socket(*a).ok().map(Arc::new)).collect();
        self.st.lock().unwrap().senders = senders;
        let me = self.clone();
        let rt = tokio::spawn(async move {
            let mut buf = vec![0u8; 65536];
            loop {
                let Ok((n, from)) = recv.recv_from(&mut buf).await else { continue };
                me.message(&buf[..n], from.ip().to_string());
            }
        });
        let me = self.clone();
        let every = self.o.interval;
        let at = tokio::spawn(async move {
            me.send(true).await;
            let mut t = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
            loop {
                t.tick().await;
                me.send(true).await;
            }
        });
        self.st.lock().unwrap().tasks = vec![rt.abort_handle(), at.abort_handle()];
        Ok(())
    }

    pub fn stop(&self) {
        let mut st = self.st.lock().unwrap();
        for t in st.tasks.drain(..) {
            t.abort();
        }
        st.senders.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn announces_and_keys() {
        let (p, a) = parse_announce(br#"{"alias":"Phone","version":"2.1","fingerprint":"x","port":53317,"protocol":"https","announce":true,"deviceModel":"Pixel"}"#, "192.168.1.9", 5).unwrap();
        assert_eq!((p.alias.as_str(), p.host.as_str(), p.port, a, p.device_model.as_deref()), ("Phone", "192.168.1.9", 53317, true, Some("Pixel")));
        assert!(parse_announce(br#"{"alias":"x","version":"1.0","fingerprint":"y"}"#, "h", 0).is_none());
        assert!(parse_announce(b"not json", "h", 0).is_none());
        let o: Map<String, Value> = serde_json::from_str(r#"{"b":1,"10":2,"a":3,"2":4}"#).unwrap();
        let keys: Vec<&str> = js_entries(&o).iter().map(|x| x.0.as_str()).collect();
        assert_eq!(keys, ["2", "10", "b", "a"]);
        assert_eq!(query(Some("sessionId=a%2Bb&x=1+2")).get("sessionId").map(String::as_str), Some("a+b"));
    }
}
