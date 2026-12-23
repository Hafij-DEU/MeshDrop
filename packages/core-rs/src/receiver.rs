//! The receiver API of `api/handler.ts` (protocol v1, `/mesh/v1/…`): info, offer, chunk, complete,
//! finish, cancel and membership. Statuses and `{"error": …}` bodies are the TypeScript ones.
//!
//! Trust: every route except `GET info` needs the TLS peer in the trust source (else 403
//! `untrusted`). A session belongs to the peer named in its manifest (`from`); nobody else may
//! touch it. Join, pair, app messages, sync, links and live streams arrive in later phases (404).

use crate::chunk;
use crate::hpke::Context;
use crate::identity::Identity;
use crate::inbox::{Inbox, InboxError, ManifestInfo};
use crate::tls::{self, Response};

/// A request body: from the TLS server or from a relayed envelope.
pub type Body = http_body_util::combinators::UnsyncBoxBody<Bytes, BodyError>;

/// A request body's read error.
#[derive(Debug)]
pub struct BodyError(pub String);

impl std::fmt::Display for BodyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for BodyError {}
pub type Request = hyper::Request<Body>;

/// A buffered body (a relayed request).
pub fn body_of(b: Bytes) -> Body {
    Full::new(b).map_err(|never| match never {}).boxed_unsync()
}
use crate::trust::TrustSource;
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub const MAX_CHUNK_BODY: usize = chunk::CHUNK_SIZE + 16;
pub const MAX_OFFER_BODY: usize = 64 * 1024 * 1024;

pub struct Options {
    pub id: Arc<Identity>,
    pub trust: Arc<dyn TrustSource>,
    pub inbox: Arc<Inbox>,
    /// Receiver events, as JSON objects shaped like `ReceiverEvent` (absolute paths).
    pub on_event: Box<dyn Fn(Value) + Send + Sync>,
    pub alias: Option<String>,
    pub device_type: Option<String>,
    /// The signed membership list served by `GET membership` (None: 404).
    pub membership: Option<Box<dyn Fn() -> Option<Value> + Send + Sync>>,
    /// False while receiving is paused: offers get 503 `paused`.
    pub accepting: Option<Box<dyn Fn() -> bool + Send + Sync>>,
    /// `POST join` (a QR invite redeemed over the LAN), open to any TLS-identified peer. None: 404.
    pub on_join: Option<Hook>,
    /// `POST pair` (a phone redeems this device's pair link). None: 404.
    pub on_pair: Option<Hook>,
    /// Folder sync routes (`sync/...`, trusted peers; LAN only, never the relay). None: 404.
    pub on_sync: Option<crate::sync::SyncHook>,
    /// `POST app` (M10): an app message from a trusted device, answered by the app. None: 404.
    pub on_app: Option<Hook>,
    /// `links/...` (M9b): internet links a member makes through this hub. None: 404.
    pub on_links: Option<LinksHook>,
}

/// The links routes: (peer, method, path segments after `links`, body) -> (status, JSON reply).
pub type LinksHook = Box<dyn Fn(String, String, Vec<String>, Bytes) -> crate::sender::BoxFut<'static, (u16, Value)> + Send + Sync>;

/// Largest app message body.
pub const MAX_APP_BODY: usize = 256 * 1024;
/// Largest links request body (one sealed slice plus slack, or the link's JSON).
pub const MAX_LINKS_BODY: usize = 2 * 1024 * 1024;

/// A join or pair handler: (peer, JSON body) to (status, JSON reply).
/// The join and pair routes: (peer, body) -> (status, reply body).
pub type Hook = Box<dyn Fn(String, Value) -> crate::sender::BoxFut<'static, (u16, Value)> + Send + Sync>;

struct Live {
    manifest: ManifestInfo,
    ctx: Context,
}

pub struct Receiver {
    o: Options,
    live: Mutex<HashMap<String, Arc<Live>>>,
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

/// An HTTP answer, or one of the failures `handle` maps to a status.
enum Fail {
    Http(u16, &'static str),
    TooLarge,
    Gone,
    Inbox(InboxError),
}

impl From<InboxError> for Fail {
    fn from(e: InboxError) -> Self {
        Fail::Inbox(e)
    }
}

type R<T> = std::result::Result<T, Fail>;

fn reply(status: u16, body: Option<Value>) -> Response {
    match body {
        Some(v) => tls::json_response(status, &v),
        None => hyper::Response::builder().status(status).body(Full::new(Bytes::new())).unwrap(),
    }
}

fn session_id_ok(s: &str) -> bool {
    s.len() == 22 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn parse_uint(s: Option<&str>) -> R<u64> {
    let s = s.ok_or(Fail::Http(400, "bad-request"))?;
    let ok = s == "0" || (!s.is_empty() && s.len() <= 16 && !s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit()));
    if !ok {
        return Err(Fail::Http(400, "bad-request"));
    }
    Ok(s.parse().unwrap())
}

fn session_param(s: Option<&str>) -> R<String> {
    s.filter(|s| session_id_ok(s)).map(String::from).ok_or(Fail::Http(404, "unknown-session"))
}

/// The errno name of an I/O error (the code TypeScript reports in its `error` event).
fn errno_name(e: &std::io::Error) -> Option<&'static str> {
    Some(match crate::os::errno(e)? {
        1 => "EPERM",
        2 => "ENOENT",
        5 => "EIO",
        13 => "EACCES",
        17 => "EEXIST",
        20 => "ENOTDIR",
        21 => "EISDIR",
        24 => "EMFILE",
        28 => "ENOSPC",
        30 => "EROFS",
        36 => "ENAMETOOLONG",
        122 => "EDQUOT",
        _ => return None,
    })
}

/// Runs blocking file work without stalling the runtime's other tasks.
fn blocking<T>(f: impl FnOnce() -> T) -> T {
    tokio::task::block_in_place(f)
}

async fn read_body(req: Request, cap: usize) -> R<Bytes> {
    let declared = req.headers().get("content-length").and_then(|v| v.to_str().ok()).and_then(|v| v.parse::<u64>().ok());
    if declared.is_some_and(|d| d > cap as u64) {
        return Err(Fail::TooLarge);
    }
    match Limited::new(req.into_body(), cap).collect().await {
        Ok(c) => Ok(c.to_bytes()),
        Err(e) if e.is::<http_body_util::LengthLimitError>() => Err(Fail::TooLarge),
        Err(_) => Err(Fail::Gone),
    }
}

fn host_name() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname").map(|h| h.trim().to_string()).unwrap_or_else(|_| "meshdrop".into())
}

impl Receiver {
    pub fn new(o: Options) -> Arc<Receiver> {
        Arc::new(Receiver { o, live: Mutex::new(HashMap::new()), locks: Mutex::new(HashMap::new()) })
    }

    fn emit(&self, e: Value) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (self.o.on_event)(e)));
    }

    fn session_lock(&self, id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.locks.lock().unwrap().entry(id.into()).or_default().clone()
    }

    pub fn info(&self) -> Value {
        let mv = self.o.membership.as_ref().and_then(|m| m()).and_then(|s| s.pointer("/list/version").and_then(Value::as_i64)).unwrap_or(0);
        json!({ "v": 1, "deviceId": self.o.id.device_id, "alias": self.o.alias.clone().unwrap_or_else(host_name), "deviceType": self.o.device_type.as_deref().unwrap_or("desktop"), "mv": mv })
    }

    fn get_live(&self, id: &str) -> R<Option<Arc<Live>>> {
        if let Some(l) = self.live.lock().unwrap().get(id) {
            return Ok(Some(l.clone()));
        }
        let Some((manifest, ctx)) = blocking(|| self.o.inbox.load(id))? else { return Ok(None) };
        let ctx = chunk::import_ctx(&ctx).map_err(|_| Fail::Http(500, "internal"))?;
        let l = self.live.lock().unwrap().entry(id.into()).or_insert_with(|| Arc::new(Live { manifest, ctx })).clone();
        Ok(Some(l))
    }

    fn require_owned(&self, id: &str, peer: &str) -> R<Arc<Live>> {
        let s = self.get_live(id)?.ok_or(Fail::Http(404, "unknown-session"))?;
        if s.manifest.from() != peer {
            return Err(Fail::Http(403, "forbidden"));
        }
        Ok(s)
    }

    fn have_json(&self, id: &str) -> R<Value> {
        let have = blocking(|| self.o.inbox.have(id))?;
        let mut m = serde_json::Map::new();
        for (k, v) in have {
            m.insert(k.to_string(), json!(v));
        }
        Ok(json!({ "have": m }))
    }

    async fn offer(&self, req: Request, peer: &str) -> R<Response> {
        let body = read_body(req, MAX_OFFER_BODY).await?;
        let o: Value = serde_json::from_slice(&body).map_err(|_| Fail::Http(400, "bad-json"))?;
        if !o.is_object() {
            return Err(Fail::Http(422, "bad-offer"));
        }
        if o.get("from").and_then(Value::as_str) != Some(peer) {
            return Err(Fail::Http(403, "forbidden"));
        }
        let sid = o.get("sessionId").and_then(Value::as_str).filter(|s| session_id_ok(s)).ok_or(Fail::Http(422, "bad-offer"))?.to_string();
        let device = self.o.trust.get(peer).ok_or(Fail::Http(403, "untrusted"))?;
        let sender = device.point().ok().and_then(|p| crate::hpke::public_from_point(&p).ok()).ok_or(Fail::Http(403, "untrusted"))?;
        let lock = self.session_lock(&sid);
        let _g = lock.lock().await;
        let sk = crate::hpke::secret_from_pkcs8(&self.o.id.pkcs8).map_err(|_| Fail::Http(500, "internal"))?;
        let (m, ctx) = chunk::accept_offer(&self.o.id.device_id, &sk, &sender, &o).map_err(|_| Fail::Http(422, "bad-offer"))?;
        if let Some((from, files)) = blocking(|| self.o.inbox.finished(&sid))? {
            // already delivered: never re-create the session (that would duplicate every file)
            if from != peer {
                return Err(Fail::Http(403, "forbidden"));
            }
            return Ok(reply(200, Some(json!({ "done": true, "files": files }))));
        }
        let ctx_export = chunk::export_ctx(&ctx);
        if let Some(existing) = self.get_live(&sid)? {
            if existing.manifest.from() != peer {
                return Err(Fail::Http(403, "forbidden"));
            }
            let stored = blocking(|| self.o.inbox.load(&sid))?;
            if stored.is_none_or(|(_, c)| c != ctx_export) {
                return Err(Fail::Http(409, "session-conflict"));
            }
            return Ok(reply(200, Some(self.have_json(&sid)?)));
        }
        let info = ManifestInfo::new(&m).map_err(|_| Fail::Http(422, "bad-offer"))?;
        blocking(|| self.o.inbox.begin(&sid, &info, &ctx_export))?;
        self.live.lock().unwrap().insert(sid.clone(), Arc::new(Live { manifest: info.clone(), ctx }));
        let manifest: Value = serde_json::from_str(&info.json).unwrap_or(Value::Null);
        self.emit(json!({ "type": "offer", "sessionId": sid, "from": peer, "manifest": manifest }));
        Ok(reply(200, Some(self.have_json(&sid)?)))
    }

    async fn chunk(&self, req: Request, peer: &str, seg: &[&str]) -> R<Response> {
        let sid = session_param(seg.get(1).copied())?;
        let fid = parse_uint(seg.get(2).copied())?;
        let index = parse_uint(seg.get(3).copied())?;
        let s = self.require_owned(&sid, peer)?;
        let file = s.manifest.file(fid.min(u32::MAX as u64) as u32).filter(|_| fid <= u32::MAX as u64).cloned();
        let Some(file) = file.filter(|f| index < chunk::chunk_count(f.size) && index <= u32::MAX as u64) else { return Err(Fail::Http(409, "range")) };
        let ct = read_body(req, MAX_CHUNK_BODY).await?;
        let pt = chunk::open_chunk(&s.ctx, &sid, fid as u32, index as u32, &ct).map_err(|_| Fail::Http(422, "decrypt"))?;
        blocking(|| self.o.inbox.write_chunk(&sid, fid as u32, index as u32, &pt))?;
        let chunks = blocking(|| self.o.inbox.have_count(&sid, fid as u32))?;
        self.emit(json!({ "type": "progress", "sessionId": sid, "from": peer, "fileId": fid, "chunks": chunks, "total": chunk::chunk_count(file.size) }));
        Ok(reply(204, None))
    }

    fn complete(&self, peer: &str, seg: &[&str]) -> R<Response> {
        let sid = session_param(seg.get(1).copied())?;
        let fid = parse_uint(seg.get(2).copied())?;
        self.require_owned(&sid, peer)?;
        let fid = u32::try_from(fid).map_err(|_| Fail::Inbox(InboxError::ChunkRange(format!("unknown fileId {fid}"))))?;
        let was_done = blocking(|| self.o.inbox.is_done(&sid, fid))?;
        let rel = match blocking(|| self.o.inbox.finalize(&sid, fid)) {
            Err(InboxError::Incomplete(_)) => return Err(Fail::Http(409, "incomplete")),
            r => r?,
        };
        if !was_done {
            self.emit(json!({ "type": "file", "sessionId": sid, "from": peer, "fileId": fid, "path": blocking(|| self.o.inbox.locate(&rel)).display().to_string() }));
        }
        Ok(reply(200, Some(json!({ "path": rel }))))
    }

    async fn finish(&self, peer: &str, seg: &[&str]) -> R<Response> {
        let sid = session_param(seg.get(1).copied())?;
        let lock = self.session_lock(&sid);
        let _g = lock.lock().await;
        if let Some((from, files)) = blocking(|| self.o.inbox.finished(&sid))? {
            if from != peer {
                return Err(Fail::Http(403, "forbidden"));
            }
            let had = self.live.lock().unwrap().remove(&sid).is_some();
            if had || blocking(|| self.o.inbox.load(&sid)).ok().flatten().is_some() {
                let _ = blocking(|| self.o.inbox.drop_session(&sid));
            }
            return Ok(reply(200, Some(json!({ "files": files }))));
        }
        let s = self.require_owned(&sid, peer)?;
        let done = blocking(|| self.o.inbox.completed(&sid))?;
        let mut files: Vec<String> = Vec::new();
        for f in &s.manifest.files {
            if !done.contains(&f.file_id) {
                return Err(Fail::Http(409, "incomplete"));
            }
            files.push(blocking(|| self.o.inbox.finalize(&sid, f.file_id))?);
        }
        let abs: Vec<std::path::PathBuf> = blocking(|| files.iter().map(|r| self.o.inbox.locate(r)).collect());
        blocking(|| self.o.inbox.finalize_dirs(&sid))?;
        blocking(|| self.o.inbox.mark_finished(&sid, peer, &files))?;
        let mut ev = json!({ "type": "received", "sessionId": sid, "from": peer, "files": abs.iter().map(|p| p.display().to_string()).collect::<Vec<_>>() });
        if let Some(t) = s.manifest.text() {
            ev["text"] = json!(t);
        }
        for k in ["clipboard", "clipboardFiles", "burn", "print"] {
            if s.manifest.flag(k) {
                ev[k] = json!(true);
            }
        }
        self.emit(ev);
        self.live.lock().unwrap().remove(&sid);
        let _ = blocking(|| self.o.inbox.drop_session(&sid));
        Ok(reply(200, Some(json!({ "files": files }))))
    }

    async fn cancel(&self, peer: &str, seg: &[&str]) -> R<Response> {
        let sid = session_param(seg.get(1).copied())?;
        let lock = self.session_lock(&sid);
        let _g = lock.lock().await;
        let Some(s) = self.get_live(&sid)? else { return Ok(reply(204, None)) };
        if s.manifest.from() != peer {
            return Err(Fail::Http(403, "forbidden"));
        }
        self.live.lock().unwrap().remove(&sid);
        blocking(|| self.o.inbox.drop_session(&sid))?;
        self.emit(json!({ "type": "cancelled", "sessionId": sid, "from": peer }));
        Ok(reply(204, None))
    }

    async fn route(&self, peer: Option<&str>, req: Request, who: &mut (Option<String>, Option<String>)) -> R<Response> {
        let method = req.method().as_str().to_string();
        let path = req.uri().path().to_string();
        let Some(rest) = path.strip_prefix("/mesh/v1/") else { return Err(Fail::Http(404, "not-found")) };
        let seg: Vec<&str> = rest.split('/').collect();
        let one = |name: &str| seg.len() == 1 && seg[0] == name;
        if method == "GET" && one("info") {
            return Ok(reply(200, Some(self.info())));
        }
        if method == "POST" && (one("join") || one("pair")) {
            // not trusted yet: the TLS certificate names the peer, the proof admits it
            let hook = if one("join") { self.o.on_join.as_ref() } else { self.o.on_pair.as_ref() };
            let hook = hook.ok_or(Fail::Http(404, "not-found"))?;
            let peer = peer.ok_or(Fail::Http(403, "untrusted"))?;
            let raw = read_body(req, crate::pairing::MAX_JOIN_BODY).await?;
            let body: Value = serde_json::from_slice(&raw).map_err(|_| Fail::Http(400, "bad-json"))?;
            let (status, reply_body) = hook(peer.to_string(), body).await;
            return Ok(reply(status, Some(reply_body)));
        }
        let peer = peer.filter(|p| self.o.trust.is_trusted(p)).ok_or(Fail::Http(403, "untrusted"))?;
        who.0 = Some(peer.into());
        if seg.len() > 1 && session_id_ok(seg[1]) {
            who.1 = Some(seg[1].into());
        }
        if seg[0] == "sync" {
            let hook = self.o.on_sync.as_ref().ok_or(Fail::Http(404, "not-found"))?;
            let rest: Vec<String> = seg[1..].iter().map(|s| s.to_string()).collect();
            let (status, ctype, body) = hook(peer.to_string(), method.clone(), rest, req.uri().query().map(str::to_string)).await;
            let mut b = hyper::Response::builder().status(status);
            if let Some(t) = ctype {
                b = b.header("content-type", t);
            }
            return Ok(b.body(Full::new(body)).unwrap());
        }
        if method == "POST" && one("app") {
            let hook = self.o.on_app.as_ref().ok_or(Fail::Http(404, "not-found"))?;
            let raw = read_body(req, MAX_APP_BODY).await?;
            let msg: Value = serde_json::from_slice(&raw).map_err(|_| Fail::Http(400, "bad-json"))?;
            let (status, body) = hook(peer.to_string(), msg).await;
            return Ok(reply(status, Some(body)));
        }
        if seg[0] == "links" {
            let hook = self.o.on_links.as_ref().ok_or(Fail::Http(404, "not-found"))?;
            let rest: Vec<String> = seg[1..].iter().map(|s| s.to_string()).collect();
            let body = if method == "GET" { Bytes::new() } else { read_body(req, MAX_LINKS_BODY).await? };
            let (status, v) = hook(peer.to_string(), method.clone(), rest, body).await;
            return Ok(reply(status, Some(v)));
        }
        match (method.as_str(), seg.len(), seg[0]) {
            ("GET", 1, "membership") => match self.o.membership.as_ref().and_then(|m| m()) {
                Some(s) => Ok(reply(200, Some(s))),
                None => Err(Fail::Http(404, "not-found")),
            },
            ("POST", 1, "offer") => {
                if self.o.accepting.as_ref().is_some_and(|a| !a()) {
                    return Err(Fail::Http(503, "paused"));
                }
                self.offer(req, peer).await
            }
            ("PUT", 4, "chunk") => self.chunk(req, peer, &seg).await,
            ("POST", 3, "complete") => self.complete(peer, &seg),
            ("POST", 2, "finish") => self.finish(peer, &seg).await,
            ("POST", 2, "cancel") => self.cancel(peer, &seg).await,
            _ => Err(Fail::Http(404, "not-found")),
        }
    }

    /// One request from the TLS server: `peer` is the client certificate's device id.
    pub async fn handle(self: Arc<Self>, peer: Option<Arc<str>>, req: Request) -> Response {
        let mut who = (None, None);
        match self.route(peer.as_deref(), req, &mut who).await {
            Ok(r) => r,
            Err(Fail::Http(status, error)) => reply(status, Some(json!({ "error": error }))),
            Err(Fail::TooLarge) => {
                let mut r = reply(413, Some(json!({ "error": "too-large" })));
                r.headers_mut().insert("connection", "close".parse().unwrap());
                r
            }
            Err(Fail::Gone) => reply(499, None),
            Err(Fail::Inbox(e)) => match e {
                InboxError::ChunkRange(_) => reply(409, Some(json!({ "error": "range" }))),
                InboxError::UnknownSession => reply(404, Some(json!({ "error": "unknown-session" }))),
                InboxError::Integrity(_) => reply(422, Some(json!({ "error": "integrity" }))),
                InboxError::UnsafePath(_) => reply(422, Some(json!({ "error": "bad-offer" }))),
                InboxError::Incomplete(_) => reply(500, Some(json!({ "error": "internal" }))),
                InboxError::Io(io) => {
                    if let Some(code) = errno_name(&io) {
                        self.emit(json!({ "type": "error", "sessionId": who.1.unwrap_or_default(), "from": who.0.unwrap_or_default(), "code": code }));
                        if code == "ENOSPC" {
                            return reply(507, Some(json!({ "error": "no-space" })));
                        }
                    }
                    reply(500, Some(json!({ "error": "internal" })))
                }
            },
        }
    }
}

/// Serves the receiver API on `listener` (mutual TLS with this device's identity).
pub async fn serve(listener: tokio::net::TcpListener, rx: Arc<Receiver>) -> anyhow::Result<()> {
    let cfg = tls::server_config(&rx.o.id)?;
    tls::serve(listener, cfg, move |peer, req: tls::Request| rx.clone().handle(peer, boxed(req))).await
}

fn box_err(e: hyper::Error) -> BodyError {
    BodyError(e.to_string())
}

/// A hyper request as the receiver takes it.
pub fn boxed_request(req: tls::Request) -> Request {
    boxed(req)
}

fn boxed(req: tls::Request) -> Request {
    req.map(|b| b.map_err(box_err).boxed_unsync())
}
