//! LAN guests (M5a) and room mode (M11), as `guest/*.ts`.
//!
//! The guest server is plain HTTP (browsers reject the devices' self-signed certificates), gated by
//! the one-time token in the QR and the cookie its first browser gets.
//!   GET  /g/<token>                    the page (claims the token)
//!   GET  /g/app.js, /g/app.css         page assets
//!   GET  /g/api/session                {expiresAt, owner}
//!   GET  /g/api/shared                 [{id, name, size}]   files the owner offers
//!   GET  /g/api/shared/<id>            one of them (single-range Range supported; ?t=<token> allowed)
//!   POST /g/api/offers                 {files:[{name,size,type?,thumb?}], text?} -> 201 {id, status}
//!   GET  /g/api/offers/<id>            {status, files:[{name,size,received}]}
//!   PUT  /g/api/offers/<id>/<i>?offset=N   one slice (at most 4 MiB) -> {received}
//! API calls carry the token in X-Guest-Token plus the cookie; a custom header also keeps other
//! sites' pages from calling the API (it needs a CORS preflight, which is never granted).
//!
//! A room (/r/) is a shared drop board: anyone with its link may post files and download what others
//! posted, until the room ends (then everything in it is deleted).

use crate::localsend::{query, random_b64url, same};
use crate::mesh::encode_uri_component;
use crate::sanitize::safe_rel_path;
use anyhow::Result;
use bytes::Bytes;
use http_body_util::{combinators::UnsyncBoxBody, BodyExt, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper_util::rt::TokioIo;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

pub type Body = UnsyncBoxBody<Bytes, std::io::Error>;
pub type Resp = hyper::Response<Body>;
pub type Req = hyper::Request<Incoming>;

pub use crate::pages::{Page, GUEST_PAGE, ROOM_PAGE};

pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64
}

const HEADERS: [(&str, &str); 4] = [
    ("cache-control", "no-store"),
    ("x-content-type-options", "nosniff"),
    ("referrer-policy", "no-referrer"),
    ("content-security-policy", "default-src 'self'; img-src 'self' data: blob:; style-src 'self'; script-src 'self'; frame-ancestors 'none'"),
];

pub fn full(b: impl Into<Bytes>) -> Body {
    Full::new(b.into()).map_err(|n| match n {}).boxed_unsync()
}

fn builder(status: u16) -> hyper::http::response::Builder {
    HEADERS.iter().fold(hyper::Response::builder().status(status), |b, (k, v)| b.header(*k, *v))
}

pub fn send(status: u16, body: impl Into<Bytes>, ctype: &str, extra: &[(&str, String)]) -> Resp {
    let b: Bytes = body.into();
    let r = builder(status).header("content-type", ctype).header("content-length", b.len());
    extra.iter().fold(r, |r, (k, v)| r.header(*k, v)).body(full(b)).unwrap()
}

pub fn json_resp(status: u16, v: &Value) -> Resp {
    send(status, v.to_string(), "application/json; charset=utf-8", &[])
}

/// `len` bytes of `path` from `start`, streamed.
pub async fn file_body(path: &Path, start: u64, len: u64) -> std::io::Result<Body> {
    let mut f = tokio::fs::File::open(path).await?;
    f.seek(std::io::SeekFrom::Start(start)).await?;
    let s = futures_util::stream::unfold((f, len), |(mut f, left)| async move {
        if left == 0 {
            return None;
        }
        let mut buf = vec![0u8; (256 * 1024).min(left as usize)];
        match f.read(&mut buf).await {
            Ok(0) => Some((Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "file shrank")), (f, 0))),
            Ok(n) => {
                buf.truncate(n);
                Some((Ok(Frame::data(Bytes::from(buf))), (f, left - n as u64)))
            }
            Err(e) => Some((Err(e), (f, 0))),
        }
    });
    Ok(StreamBody::new(s).boxed_unsync())
}

// ---- the guest book -------------------------------------------------------------------------------

const GUEST_TTL_MS: u64 = 3_600_000;
const KEEP_OLD: usize = 16;

struct Session {
    token: String,
    expires_at: u64,
    cookie: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Claim {
    Ok { cookie: String, fresh: bool },
    Err(&'static str),
}

/// One live session per engine: the first browser that opens the QR claims it (it gets a cookie);
/// any other browser with the same link is turned away. It ends after its TTL, when the owner ends
/// it, or when a new one opens.
pub struct GuestBook {
    now: Box<dyn Fn() -> u64 + Send + Sync>,
    st: Mutex<(Option<Session>, VecDeque<String>)>,
}

impl Default for GuestBook {
    fn default() -> Self {
        GuestBook::new(Box::new(now_ms))
    }
}

impl GuestBook {
    pub fn new(now: Box<dyn Fn() -> u64 + Send + Sync>) -> GuestBook {
        GuestBook { now, st: Mutex::new((None, VecDeque::new())) }
    }

    pub fn open(&self, ttl_ms: Option<u64>) -> (String, u64) {
        self.end();
        let s = Session { token: random_b64url(16), expires_at: (self.now)() + ttl_ms.unwrap_or(GUEST_TTL_MS), cookie: None };
        let out = (s.token.clone(), s.expires_at);
        self.st.lock().unwrap().0 = Some(s);
        out
    }

    fn end_in(st: &mut (Option<Session>, VecDeque<String>)) {
        if let Some(s) = st.0.take() {
            st.1.push_back(s.token);
            if st.1.len() > KEEP_OLD {
                st.1.pop_front();
            }
        }
    }

    pub fn end(&self) {
        Self::end_in(&mut self.st.lock().unwrap());
    }

    fn live<'a>(&self, st: &'a mut (Option<Session>, VecDeque<String>)) -> Option<&'a mut Session> {
        if st.0.as_ref().is_some_and(|s| (self.now)() > s.expires_at) {
            Self::end_in(st);
        }
        st.0.as_mut()
    }

    /// (token, expiresAt, claimed) of the live session.
    pub fn current(&self) -> Option<(String, u64, bool)> {
        let mut st = self.st.lock().unwrap();
        self.live(&mut st).map(|s| (s.token.clone(), s.expires_at, s.cookie.is_some()))
    }

    fn state(&self, st: &mut (Option<Session>, VecDeque<String>), token: &str) -> &'static str {
        if self.live(st).is_some_and(|s| same(token, &s.token)) {
            "live"
        } else if st.1.iter().any(|t| same(token, t)) {
            "expired"
        } else {
            "unknown"
        }
    }

    pub fn claim(&self, token: &str, cookie: Option<&str>) -> Claim {
        let mut st = self.st.lock().unwrap();
        let s = self.state(&mut st, token);
        if s != "live" {
            return Claim::Err(s);
        }
        let live = st.0.as_mut().expect("live");
        match &live.cookie {
            None => {
                let c = random_b64url(32);
                live.cookie = Some(c.clone());
                Claim::Ok { cookie: c, fresh: true }
            }
            Some(c) if cookie.is_some_and(|x| same(x, c)) => Claim::Ok { cookie: c.clone(), fresh: false },
            Some(_) => Claim::Err("used"),
        }
    }

    /// ok, unknown, used or expired.
    pub fn check(&self, token: &str, cookie: Option<&str>) -> &'static str {
        let mut st = self.st.lock().unwrap();
        let s = self.state(&mut st, token);
        if s != "live" {
            return s;
        }
        let live = st.0.as_ref().expect("live");
        if live.cookie.as_deref().is_some_and(|c| cookie.is_some_and(|x| same(x, c))) {
            "ok"
        } else {
            "used"
        }
    }
}

// ---- guest uploads --------------------------------------------------------------------------------

const MAX_GUEST_FILES: usize = 1000;
const MAX_GUEST_TEXT: usize = 64 * 1024;
const MAX_GUEST_THUMB: usize = 48 * 1024;
const MAX_GUEST_SLICE: usize = 4 * 1024 * 1024;
const MAX_GUEST_PENDING: usize = 4;
/// All thumbnails of one offer together (they travel in every app state update while pending).
const MAX_GUEST_THUMBS_TOTAL: usize = 1024 * 1024;
const PARTIAL_DIR: &str = ".meshdrop-partial";
const MAX_OFFER_JSON: usize = 2 * 1024 * 1024; // 1000 names + 1 MiB of thumbnails + 64 KiB of text

/// An HTTP error with a code ({error: code, ...extra}).
#[derive(Debug)]
pub struct GuestError {
    pub status: u16,
    pub code: String,
    pub extra: Map<String, Value>,
}

impl GuestError {
    pub fn new(status: u16, code: &str) -> GuestError {
        GuestError { status, code: code.into(), extra: Map::new() }
    }
}

impl std::fmt::Display for GuestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.code)
    }
}

impl std::error::Error for GuestError {}

fn bad() -> GuestError {
    GuestError::new(400, "bad-offer")
}

#[derive(Clone)]
struct GuestFile {
    name: String,
    size: u64,
    ftype: Option<String>,
    thumb: Option<String>,
    rel: String,
    received: u64,
    path: Option<PathBuf>,
}

impl GuestFile {
    fn view(&self) -> Value {
        let mut o = json!({ "name": self.name, "size": self.size });
        if let Some(t) = self.ftype.as_ref().filter(|t| !t.is_empty()) {
            o["type"] = json!(t);
        }
        if let Some(t) = self.thumb.as_ref().filter(|t| !t.is_empty()) {
            o["thumb"] = json!(t);
        }
        o
    }
}

/// pending, accepted, rejected, done or failed.
struct Offer {
    status: &'static str,
    files: Vec<GuestFile>,
    text: Option<String>,
    /// Landing the files has begun: a reject arriving now is too late.
    landing: bool,
    /// Serializes everything that touches one offer: writes, accept, reject, landing the files.
    lock: Arc<tokio::sync::Mutex<()>>,
}

fn is_safe_int(v: &Value) -> Option<f64> {
    v.as_f64().filter(|n| n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0)
}

fn type_ok(t: &str) -> bool {
    let b = t.as_bytes();
    t.is_ascii() && !b.is_empty() && b.len() <= 128 && (0x21..=0x7e).contains(&b[0]) && b[1..].iter().all(|c| (0x20..=0x7e).contains(c))
}

fn thumb_ok(t: &str) -> bool {
    let Some(rest) = ["png", "jpeg", "webp"].iter().find_map(|k| t.strip_prefix(&format!("data:image/{k};base64,"))) else { return false };
    let body = rest.trim_end_matches('=');
    rest.len() - body.len() <= 2 && body.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'+' || c == b'/')
}

fn parse_offer(b: &Value) -> Result<(Vec<GuestFile>, Option<String>), GuestError> {
    let Some(o) = b.as_object() else { return Err(bad()) };
    let empty = vec![];
    let files = match o.get("files") {
        None | Some(Value::Null) => &empty,
        Some(Value::Array(a)) if a.len() <= MAX_GUEST_FILES => a,
        _ => return Err(bad()),
    };
    let mut text = None;
    if let Some(t) = o.get("text") {
        let Some(t) = t.as_str().filter(|t| t.len() <= MAX_GUEST_TEXT) else { return Err(bad()) };
        if !t.is_empty() {
            text = Some(t.to_string());
        }
    }
    let mut out = Vec::new();
    for f in files {
        let (Some(name), Some(size)) = (f["name"].as_str(), is_safe_int(&f["size"]).filter(|n| *n >= 0.0)) else { return Err(bad()) };
        let units: Vec<u16> = name.encode_utf16().collect();
        let rel = safe_rel_path(&units).map_err(|_| bad())?;
        if rel.is_empty() {
            return Err(bad());
        }
        let mut g = GuestFile { name: name.into(), size: size as u64, ftype: None, thumb: None, rel, received: 0, path: None };
        if let Some(t) = f.get("type") {
            let Some(t) = t.as_str().filter(|t| type_ok(t)) else { return Err(bad()) };
            g.ftype = Some(t.into());
        }
        if let Some(t) = f.get("thumb") {
            let Some(t) = t.as_str().filter(|t| t.len() <= MAX_GUEST_THUMB && thumb_ok(t)) else { return Err(bad()) };
            g.thumb = Some(t.into());
        }
        out.push(g);
    }
    if out.is_empty() && text.is_none() {
        return Err(bad());
    }
    // Never inside the mesh inbox's partial area; never one path both a file and a folder.
    let all: HashSet<String> = out.iter().map(|f| f.rel.to_lowercase()).collect();
    for f in &out {
        let lower = f.rel.to_lowercase();
        let parts: Vec<&str> = lower.split('/').collect();
        if parts[0] == PARTIAL_DIR || (1..parts.len()).any(|i| all.contains(&parts[..i].join("/"))) {
            return Err(bad());
        }
    }
    if out.iter().map(|f| f.thumb.as_ref().map_or(0, String::len)).sum::<usize>() > MAX_GUEST_THUMBS_TOTAL {
        return Err(bad());
    }
    Ok((out, text))
}

/// What LAN guests send. A guest first offers (names, sizes, browser-made thumbnails, text);
/// nothing is stored until the owner accepts. Accepted files are uploaded in slices at exact offsets
/// (so a cut upload resumes where it stopped), kept in partialDir, and moved into the inbox under a
/// free name once complete. Reject or end: partial data is deleted and further writes get 410.
pub struct GuestUploads {
    pub partial_dir: PathBuf,
    pub inbox: Arc<crate::inbox::Inbox>,
    /// guest-offer, guest-file, guest-received, guest-rejected, guest-failed.
    on_event: Box<dyn Fn(Value) + Send + Sync>,
    offers: Mutex<HashMap<String, Offer>>,
}

impl GuestUploads {
    pub fn new(partial_dir: PathBuf, inbox: Arc<crate::inbox::Inbox>, on_event: Box<dyn Fn(Value) + Send + Sync>) -> Arc<GuestUploads> {
        Arc::new(GuestUploads { partial_dir, inbox, on_event, offers: Mutex::new(HashMap::new()) })
    }

    fn emit(&self, e: Value) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (self.on_event)(e)));
    }

    fn lock_of(&self, id: &str) -> Result<Arc<tokio::sync::Mutex<()>>, GuestError> {
        self.offers.lock().unwrap().get(id).map(|o| o.lock.clone()).ok_or_else(|| GuestError::new(404, "not-found"))
    }

    pub fn offer(&self, body: &Value) -> Result<Value, GuestError> {
        let (files, text) = parse_offer(body)?;
        let mut all = self.offers.lock().unwrap();
        if all.values().filter(|o| o.status == "pending").count() >= MAX_GUEST_PENDING {
            return Err(GuestError::new(429, "too-many"));
        }
        let id = random_b64url(12);
        let mut e = json!({ "type": "guest-offer", "id": id, "files": files.iter().map(GuestFile::view).collect::<Vec<_>>() });
        if let Some(t) = &text {
            e["text"] = json!(t);
        }
        all.insert(id.clone(), Offer { status: "pending", files, text, landing: false, lock: Arc::default() });
        drop(all);
        self.emit(e);
        Ok(json!({ "id": id, "status": "pending" }))
    }

    pub fn has(&self, id: &str) -> bool {
        self.offers.lock().unwrap().contains_key(id)
    }

    /// Offers waiting for the owner's answer (for the accept prompt).
    pub fn pending(&self) -> Vec<Value> {
        self.offers
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, o)| o.status == "pending")
            .map(|(id, o)| {
                let mut v = json!({ "id": id, "files": o.files.iter().map(GuestFile::view).collect::<Vec<_>>() });
                if let Some(t) = &o.text {
                    v["text"] = json!(t);
                }
                v
            })
            .collect()
    }

    pub fn status(&self, id: &str) -> Result<Value, GuestError> {
        let all = self.offers.lock().unwrap();
        let o = all.get(id).ok_or_else(|| GuestError::new(404, "not-found"))?;
        Ok(json!({ "status": o.status, "files": o.files.iter().map(|f| json!({ "name": f.name, "size": f.size, "received": f.received })).collect::<Vec<_>>() }))
    }

    fn with<R>(&self, id: &str, f: impl FnOnce(&mut Offer) -> R) -> Option<R> {
        self.offers.lock().unwrap().get_mut(id).map(f)
    }

    pub async fn accept(&self, id: &str) -> Result<(), GuestError> {
        let lock = self.lock_of(id)?;
        let st = self
            .with(id, |o| {
                let s = o.status;
                if s == "pending" {
                    o.status = "accepted";
                    o.files.iter_mut().for_each(|f| f.thumb = None); // answered: the preview is no longer needed
                }
                s
            })
            .unwrap_or("rejected");
        if st != "pending" {
            return Err(GuestError::new(409, st));
        }
        let _g = lock.lock().await;
        let Some(("accepted", empties)) = self.with(id, |o| (o.status, o.files.iter().enumerate().filter(|f| f.1.size == 0).map(|f| f.0).collect::<Vec<_>>())) else { return Ok(()) };
        let dir = self.partial_dir.join(id);
        tokio::fs::create_dir_all(&dir).await.map_err(|_| GuestError::new(500, "internal"))?;
        for i in empties {
            tokio::fs::write(dir.join(i.to_string()), b"").await.map_err(|_| GuestError::new(500, "internal"))?;
        }
        self.maybe_land(id).await;
        Ok(())
    }

    pub async fn reject(&self, id: &str) -> Result<(), GuestError> {
        let lock = self.lock_of(id)?;
        let go = self.with(id, |o| {
            if !(o.status == "pending" || o.status == "accepted") || o.landing {
                return false; // landing: every byte is in, the files land
            }
            o.status = "rejected"; // at once: a write in flight stops at its next check
            o.files.iter_mut().for_each(|f| f.thumb = None);
            true
        });
        if go != Some(true) {
            return Ok(());
        }
        let _g = lock.lock().await;
        let _ = tokio::fs::remove_dir_all(self.partial_dir.join(id)).await;
        drop(_g);
        self.emit(json!({ "type": "guest-rejected", "id": id }));
        Ok(())
    }

    /// The session ended: every unfinished offer is dropped with its partial data.
    pub async fn cancel_all(&self) {
        let ids: Vec<String> = self.offers.lock().unwrap().iter().filter(|(_, o)| o.status == "pending" || o.status == "accepted").map(|x| x.0.clone()).collect();
        for id in ids {
            let _ = self.reject(&id).await;
        }
    }

    /// Writes one slice at `offset` (which must equal what is stored so far); returns the new total.
    pub async fn write(&self, id: &str, idx: Option<usize>, offset: u64, body: Incoming) -> Result<u64, GuestError> {
        self.write_from(id, idx, offset, async move {
            let mut body = body;
            let mut data = Vec::new();
            while let Some(fr) = body.frame().await {
                let fr = fr.map_err(|_| GuestError::new(400, "bad-request"))?;
                if let Ok(c) = fr.into_data() {
                    if data.len() + c.len() > MAX_GUEST_SLICE {
                        return Err(GuestError::new(413, "too-large"));
                    }
                    data.extend_from_slice(&c);
                }
            }
            Ok(data)
        })
        .await
    }

    /// `write` with bytes already in hand (an internet link's slice, decrypted on the hub).
    pub async fn write_bytes(&self, id: &str, idx: Option<usize>, offset: u64, data: Vec<u8>) -> Result<u64, GuestError> {
        if data.len() > MAX_GUEST_SLICE {
            return Err(GuestError::new(413, "too-large"));
        }
        self.write_from(id, idx, offset, async move { Ok(data) }).await
    }

    async fn write_from(&self, id: &str, idx: Option<usize>, offset: u64, read: impl std::future::Future<Output = Result<Vec<u8>, GuestError>>) -> Result<u64, GuestError> {
        let lock = self.lock_of(id)?;
        let _g = lock.lock().await;
        let (status, f) = self.with(id, |o| (o.status, idx.and_then(|i| o.files.get(i)).map(|f| (f.received, f.size)))).ok_or_else(|| GuestError::new(404, "not-found"))?;
        if status == "rejected" {
            return Err(GuestError::new(410, "rejected"));
        }
        if status == "pending" {
            return Err(GuestError::new(409, "not-accepted"));
        }
        let (received, size) = f.ok_or_else(|| GuestError::new(404, "not-found"))?;
        if status != "accepted" || received == size {
            return Ok(received); // complete already (a repeated last slice)
        }
        if offset != received {
            let mut e = GuestError::new(409, "offset");
            e.extra.insert("received".into(), json!(received));
            return Err(e);
        }
        let data = read.await?;
        if received + data.len() as u64 > size {
            return Err(GuestError::new(400, "too-large"));
        }
        let accepted = || self.with(id, |o| o.status == "accepted") == Some(true);
        if !accepted() {
            return Err(GuestError::new(410, "rejected")); // rejected while reading
        }
        let i = idx.expect("checked");
        let part = self.partial_dir.join(id).join(i.to_string());
        let w = async {
            let mut fh = tokio::fs::OpenOptions::new().write(true).create(true).truncate(received == 0).open(&part).await?;
            fh.seek(std::io::SeekFrom::Start(received)).await?;
            fh.write_all(&data).await?;
            fh.flush().await
        };
        w.await.map_err(|_| GuestError::new(500, "internal"))?;
        if !accepted() {
            return Err(GuestError::new(410, "rejected"));
        }
        let total = self.with(id, |o| {
            o.files[i].received += data.len() as u64;
            o.files[i].received
        });
        self.maybe_land(id).await;
        Ok(total.unwrap_or(0))
    }

    /// Every byte is in: move the files into the inbox together (nothing lands before that).
    async fn maybe_land(&self, id: &str) {
        let files = self.with(id, |o| {
            if o.status != "accepted" || o.files.iter().any(|f| f.received != f.size) {
                return None;
            }
            o.landing = true;
            Some(o.files.clone())
        });
        let Some(Some(files)) = files else { return };
        let dir = self.partial_dir.join(id);
        let (inbox, dir2) = (self.inbox.clone(), dir.clone());
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<PathBuf>();
        let job = tokio::task::spawn_blocking(move || -> std::result::Result<Vec<PathBuf>, (Vec<PathBuf>, String)> {
            let mut tops: HashMap<String, String> = HashMap::new(); // a folder's top name -> its free name in the inbox
            let mut landed = vec![];
            for (i, f) in files.iter().enumerate() {
                let mut parts: Vec<String> = f.rel.split('/').map(String::from).collect();
                let base = parts.pop().unwrap_or_default();
                if !parts.is_empty() {
                    let top = tops.entry(parts[0].clone()).or_insert_with(|| inbox.free_top(&parts[0]).unwrap_or_else(|_| parts[0].clone())).clone();
                    parts[0] = top;
                }
                let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
                let r = inbox.land(&dir2.join(i.to_string()), &refs, &base, f.ftype.as_deref().unwrap_or_default());
                match r {
                    Ok(p) => {
                        let _ = tx.send(p.clone());
                        landed.push(p);
                    }
                    Err(e) => {
                        let code = e.downcast_ref::<std::io::Error>().and_then(|io| io.raw_os_error()).map(errno_name).unwrap_or_else(|| e.to_string());
                        return Err((landed, code));
                    }
                }
            }
            Ok(landed)
        });
        let mut paths = vec![];
        let r = loop {
            tokio::select! {
                p = rx.recv() => match p {
                    Some(p) => {
                        self.emit(json!({ "type": "guest-file", "id": id, "path": p.display().to_string() }));
                        paths.push(p);
                    }
                    None => break job.await,
                },
            }
        };
        match r {
            Ok(Ok(landed)) => {
                let text = self.with(id, |o| {
                    o.status = "done";
                    for (f, p) in o.files.iter_mut().zip(&landed) {
                        f.path = Some(p.clone());
                    }
                    o.text.clone()
                });
                let _ = tokio::fs::remove_dir_all(&dir).await;
                let mut e = json!({ "type": "guest-received", "id": id, "files": landed.iter().map(|p| p.display().to_string()).collect::<Vec<_>>() });
                if let Some(Some(t)) = text {
                    e["text"] = json!(t);
                }
                self.emit(e);
            }
            other => {
                // Do not leave half an offer behind: the guest is told it failed, the owner gets an event.
                let (landed, code) = match other {
                    Ok(Err(x)) => x,
                    _ => (paths, "error".into()),
                };
                for p in landed {
                    self.inbox.unland(&p);
                }
                self.with(id, |o| o.status = "failed");
                let _ = tokio::fs::remove_dir_all(&dir).await;
                self.emit(json!({ "type": "guest-failed", "id": id, "error": code }));
            }
        }
    }
}

/// The Node error code for an errno (the ones a landing can hit), as `guest-failed` reports it.
fn errno_name(n: i32) -> String {
    match n {
        1 => "EPERM",
        2 => "ENOENT",
        13 => "EACCES",
        17 => "EEXIST",
        20 => "ENOTDIR",
        21 => "EISDIR",
        28 => "ENOSPC",
        30 => "EROFS",
        36 => "ENAMETOOLONG",
        122 => "EDQUOT",
        _ => return format!("E{n}"),
    }
    .into()
}

// ---- room mode ------------------------------------------------------------------------------------

const MAX_ROOM_FILE: u64 = 200 * 1024 * 1024;
const MAX_ROOM_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_ROOM_POSTS: usize = 1000;

fn token_ok(t: &str) -> bool {
    t.len() == 22 && t.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}

fn id_ok(t: &str) -> bool {
    t.len() == 12 && t.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}

fn is_image(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    [".jpg", ".jpeg", ".png", ".gif", ".webp", ".avif", ".bmp"].iter().any(|e| l.ends_with(e))
}

/// JavaScript `String.prototype.trim` (whitespace and line terminators, BOM included).
pub(crate) fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

/// The first `n` UTF-16 units of `s` (a pair is not split).
pub(crate) fn js_slice(s: &str, n: usize) -> String {
    let mut used = 0;
    s.chars().take_while(|c| {
        used += c.len_utf16();
        used <= n
    }).collect()
}

/// A clean display name: no path, no control characters, at most 120 characters.
fn room_name(s: &str, fallback: &str) -> String {
    let r: String = s.chars().map(|c| if (c as u32) < 0x20 || c == '\u{7f}' || c == '/' || c == '\\' { '_' } else { c }).collect();
    let dots = r.len() - r.trim_start_matches('.').len();
    let r = if dots > 0 { format!("_{}", &r[dots..]) } else { r };
    let n = js_slice(js_trim(&r), 120);
    if n.is_empty() {
        fallback.into()
    } else {
        n
    }
}

#[derive(Clone, Debug)]
pub struct RoomPost {
    pub id: String,
    pub name: String,
    pub size: u64,
    pub by: String,
    pub at: u64,
    pub image: bool,
}

impl RoomPost {
    pub fn to_json(&self) -> Value {
        json!({ "id": self.id, "name": self.name, "size": self.size, "by": self.by, "at": self.at, "image": self.image })
    }
}

/// An error with an HTTP status (413 too large, 507 full, 500 failed).
#[derive(Debug)]
pub struct RoomError(pub u16);

/// One room at a time: its files live in <dir>/<token>/ and go when it ends.
pub struct Room {
    pub token: String,
    pub expires_at: u64,
    pub title: String,
    dir: PathBuf,
    st: Mutex<(Vec<RoomPost>, u64)>,
    on_change: Box<dyn Fn() + Send + Sync>,
}

impl Room {
    pub async fn open(root: &Path, title: &str, ttl_ms: u64, on_change: Box<dyn Fn() + Send + Sync>) -> Result<Arc<Room>> {
        let _ = tokio::fs::remove_dir_all(root).await; // a room never outlives its process
        let token = random_b64url(16);
        let dir = root.join(&token);
        tokio::fs::create_dir_all(&dir).await?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            tokio::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).await?;
        }
        Ok(Arc::new(Room { token, expires_at: now_ms() + ttl_ms, title: title.into(), dir, st: Mutex::new((vec![], 0)), on_change }))
    }

    pub fn live(&self) -> bool {
        now_ms() < self.expires_at
    }

    pub fn posts(&self) -> Vec<RoomPost> {
        self.st.lock().unwrap().0.clone()
    }

    pub fn path_of(&self, id: &str) -> Option<PathBuf> {
        (id_ok(id) && self.st.lock().unwrap().0.iter().any(|p| p.id == id)).then(|| self.dir.join(id))
    }

    /// Adds a post from a body (a browser's upload, or the host's own file).
    pub async fn add<B>(&self, name: &str, by: &str, mut body: B, size_hint: Option<u64>) -> Result<RoomPost, RoomError>
    where
        B: hyper::body::Body<Data = Bytes> + Unpin,
    {
        {
            let st = self.st.lock().unwrap();
            if st.0.len() >= MAX_ROOM_POSTS {
                return Err(RoomError(507));
            }
            if size_hint.is_some_and(|h| h > MAX_ROOM_FILE || st.1 + h > MAX_ROOM_BYTES) {
                return Err(RoomError(413));
            }
        }
        let id = random_b64url(9);
        let p = self.dir.join(&id);
        let r: Result<u64, RoomError> = async {
            let mut opts = tokio::fs::OpenOptions::new();
            opts.write(true).create(true).truncate(true);
            #[cfg(unix)]
            opts.mode(0o600);
            let mut fh = opts.open(&p).await.map_err(|_| RoomError(500))?;
            let mut size = 0u64;
            while let Some(fr) = body.frame().await {
                let fr = fr.map_err(|_| RoomError(500))?;
                if let Ok(c) = fr.into_data() {
                    size += c.len() as u64;
                    if size > MAX_ROOM_FILE {
                        return Err(RoomError(413));
                    }
                    fh.write_all(&c).await.map_err(|_| RoomError(500))?;
                }
            }
            fh.flush().await.map_err(|_| RoomError(500))?;
            Ok(size)
        }
        .await;
        let size = match r {
            Ok(s) => s,
            Err(e) => {
                let _ = tokio::fs::remove_file(&p).await;
                return Err(e);
            }
        };
        let post = {
            let mut st = self.st.lock().unwrap();
            if st.1 + size > MAX_ROOM_BYTES {
                None
            } else {
                st.1 += size;
                let post = RoomPost { id, name: room_name(name, "file"), size, by: js_slice(&room_name(by, "Someone"), 40), at: now_ms(), image: is_image(name) };
                st.0.insert(0, post.clone());
                Some(post)
            }
        };
        let Some(post) = post else {
            let _ = tokio::fs::remove_file(&p).await;
            return Err(RoomError(507));
        };
        (self.on_change)();
        Ok(post)
    }

    pub async fn close(&self) {
        self.st.lock().unwrap().0.clear();
        let _ = tokio::fs::remove_dir_all(&self.dir).await;
    }

    /// The /r/ routes.
    pub async fn handle(&self, req: Req, seg: &[&str], q: &HashMap<String, String>, page: &Page) -> Resp {
        let method = req.method().as_str().to_string();
        if method == "GET" && seg.len() == 2 && seg[1] == "app.js" {
            return send(200, page.js, "text/javascript; charset=utf-8", &[]);
        }
        if method == "GET" && seg.len() == 2 && seg[1] == "app.css" {
            return send(200, page.css, "text/css; charset=utf-8", &[]);
        }
        let token = if seg.get(1) == Some(&"api") { seg.get(2) } else { seg.get(1) };
        let Some(token) = token.filter(|t| token_ok(t) && **t == self.token) else { return json_resp(404, &json!({ "error": "not-found" })) };
        if !self.live() {
            return json_resp(410, &json!({ "error": "expired" }));
        }
        if method == "GET" && seg.len() == 2 {
            return send(200, page.html.replace("{{TOKEN}}", token), "text/html; charset=utf-8", &[]);
        }
        let api = seg.get(3..).unwrap_or_default();
        if seg[1] != "api" || api.first() != Some(&"posts") {
            return json_resp(404, &json!({ "error": "not-found" }));
        }
        if method == "GET" && api.len() == 1 {
            return json_resp(200, &json!({ "title": self.title, "expiresAt": self.expires_at, "posts": self.posts().iter().map(RoomPost::to_json).collect::<Vec<_>>() }));
        }
        if method == "POST" && api.len() == 1 {
            if req.headers().get("x-room").and_then(|v| v.to_str().ok()) != Some("1") {
                return json_resp(403, &json!({ "error": "forbidden" }));
            }
            let len = req.headers().get("content-length").and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse::<u64>().ok());
            let name = q.get("name").map_or("file", String::as_str).to_string();
            let by = q.get("by").map_or("Someone", String::as_str).to_string();
            return match self.add(&name, &by, req.into_body(), len).await {
                Ok(p) => json_resp(201, &json!({ "id": p.id })),
                Err(RoomError(st)) => {
                    let mut r = json_resp(st, &json!({ "error": match st { 413 => "too-large", 507 => "full", _ => "failed" } }));
                    r.headers_mut().insert("connection", "close".parse().unwrap());
                    r
                }
            };
        }
        if method == "GET" && api.len() == 2 {
            let post = self.posts().into_iter().find(|p| p.id == api[1]);
            let Some((post, path)) = post.and_then(|p| self.path_of(&p.id).map(|x| (p, x))) else { return json_resp(404, &json!({ "error": "not-found" })) };
            let inline = q.get("inline").map(String::as_str) == Some("1") && post.image;
            let l = post.name.to_ascii_lowercase();
            let ctype = if inline { format!("image/{}", if l.ends_with(".png") { "png" } else if l.ends_with(".gif") { "gif" } else if l.ends_with(".webp") { "webp" } else { "jpeg" }) } else { "application/octet-stream".into() };
            let Ok(body) = file_body(&path, 0, post.size).await else { return json_resp(404, &json!({ "error": "not-found" })) };
            return builder(200)
                .header("content-type", ctype)
                .header("content-length", post.size)
                .header("content-disposition", format!("{}; filename*=UTF-8''{}", if inline { "inline" } else { "attachment" }, encode_uri_component(&post.name)))
                .body(body)
                .unwrap();
        }
        json_resp(404, &json!({ "error": "not-found" }))
    }
}

// ---- the server ---------------------------------------------------------------------------------

#[derive(Clone)]
pub struct SharedFile {
    pub id: String,
    pub name: String,
    pub size: u64,
    pub path: PathBuf,
    /// Opens `path` when it is the app's reference and not a path.
    pub opener: Option<Arc<dyn crate::sender::RefOpener>>,
}

impl SharedFile {
    async fn body(&self, start: u64, len: u64) -> std::io::Result<Body> {
        let Some(o) = self.opener.clone() else { return file_body(&self.path, start, len).await };
        let reference = self.path.to_string_lossy().into_owned();
        let opened = tokio::task::spawn_blocking(move || o.open(&reference)).await.map_err(std::io::Error::other)??;
        // read by position: the open file is shared with other requests
        let s = futures_util::stream::unfold((opened, start, len), |(f, at, left)| async move {
            if left == 0 {
                return None;
            }
            let n = left.min(256 * 1024);
            let f2 = f.clone();
            let read = tokio::task::spawn_blocking(move || {
                let mut buf = vec![0u8; n as usize];
                std::os::unix::fs::FileExt::read_exact_at(&f2.0, &mut buf, at).map(|_| buf)
            });
            match read.await.map_err(std::io::Error::other).and_then(|r| r) {
                Ok(buf) => Some((Ok(Frame::data(Bytes::from(buf))), (f, at + n, left - n))),
                Err(e) => Some((Err(e), (f, at, 0))),
            }
        });
        Ok(StreamBody::new(s).boxed_unsync())
    }
}

/// Another set of routes on the guest server (watch parties, /w/): the request back when not taken.
pub type Route = Arc<dyn Fn(Req) -> crate::sender::BoxFut<'static, std::result::Result<Resp, Req>> + Send + Sync>;

pub struct GuestServerOptions {
    pub book: Arc<GuestBook>,
    /// The live session's uploads (None: no session).
    pub uploads: Box<dyn Fn() -> Option<Arc<GuestUploads>> + Send + Sync>,
    pub shared: Box<dyn Fn() -> Vec<SharedFile> + Send + Sync>,
    pub alias: Box<dyn Fn() -> String + Send + Sync>,
    pub page: Page,
    pub room_page: Page,
    /// The link was opened by its (first and only) browser.
    /// Awaited before the page is answered, so the app hears of it first.
    pub on_claim: Option<Box<dyn Fn() -> crate::sender::BoxFut<'static, ()> + Send + Sync>>,
    /// Awaited before an offer or an upload is answered, so the app has its events first.
    pub flush: Option<Box<dyn Fn() -> crate::sender::BoxFut<'static, ()> + Send + Sync>>,
    /// Room mode: the room now (None: none); its board is under /r/.
    pub room: Option<Box<dyn Fn() -> Option<Arc<Room>> + Send + Sync>>,
    /// Watch party routes (/w/).
    pub watch: Option<Route>,
}

const COOKIE: &str = "mdg";

fn cookie_of(req: &Req) -> Option<String> {
    let h = req.headers().get_all("cookie").iter().filter_map(|v| v.to_str().ok()).collect::<Vec<_>>().join("; ");
    h.split(';').find_map(|part| {
        let mut it = part.trim().splitn(2, '=');
        (it.next() == Some(COOKIE)).then(|| it.next().unwrap_or_default().to_string())
    })
}

fn gone(e: &str) -> &'static str {
    match e {
        "used" => "This link was already opened in another browser. Ask for a new QR code.",
        "expired" => "This link has expired. Ask for a new QR code.",
        _ => "This link is not valid. Ask for a new QR code.",
    }
}

fn err_resp(e: GuestError) -> Resp {
    let mut v = json!({ "error": e.code });
    for (k, x) in e.extra {
        v[k] = x;
    }
    let mut r = json_resp(e.status, &v);
    if e.status == 413 {
        r.headers_mut().insert("connection", "close".parse().unwrap());
    }
    r
}

async fn serve_file(req: &Req, f: &SharedFile) -> Resp {
    let disp = format!("attachment; filename*=UTF-8''{}", encode_uri_component(&f.name));
    let (mut start, mut end, mut status) = (0u64, f.size.wrapping_sub(1), 200);
    if let Some(range) = req.headers().get("range").map(|v| v.to_str().unwrap_or("x").to_string()) {
        let digits = |s: &str| s.bytes().all(|c| c.is_ascii_digit());
        let m = range.strip_prefix("bytes=").and_then(|r| r.split_once('-')).filter(|(a, b)| digits(a) && digits(b));
        let num = |s: &str| (!s.is_empty()).then(|| s.parse::<f64>().unwrap_or(f64::INFINITY));
        match m.map(|(a, b)| (num(a), num(b))) {
            Some((Some(a), b)) => {
                start = if a > u64::MAX as f64 { u64::MAX } else { a as u64 };
                end = match b {
                    None => f.size.wrapping_sub(1),
                    Some(b) => (if b > u64::MAX as f64 { u64::MAX } else { b as u64 }).min(f.size.wrapping_sub(1)),
                };
            }
            Some((None, Some(b))) => start = f.size.saturating_sub(if b > u64::MAX as f64 { u64::MAX } else { b as u64 }),
            _ => start = f.size, // malformed: not satisfiable
        }
        if start >= f.size || start > end {
            return builder(416).header("content-range", format!("bytes */{}", f.size)).body(full(Bytes::new())).unwrap();
        }
        status = 206;
    }
    let len = if f.size == 0 { 0 } else { end - start + 1 };
    let mut b = builder(status).header("content-type", "application/octet-stream").header("content-length", len).header("content-disposition", disp).header("accept-ranges", "bytes");
    if status == 206 {
        b = b.header("content-range", format!("bytes {start}-{end}/{}", f.size));
    }
    if len == 0 {
        return b.body(full(Bytes::new())).unwrap();
    }
    match f.body(start, len).await {
        Ok(body) => b.body(body).unwrap(),
        Err(_) => json_resp(404, &json!({ "error": "not-found" })),
    }
}

async fn read_json(body: Incoming) -> Result<Value, GuestError> {
    let mut body = body;
    let mut buf = Vec::new();
    while let Some(fr) = body.frame().await {
        let fr = fr.map_err(|_| bad())?;
        if let Ok(c) = fr.into_data() {
            if buf.len() + c.len() > MAX_OFFER_JSON {
                return Err(GuestError::new(413, "too-large"));
            }
            buf.extend_from_slice(&c);
        }
    }
    serde_json::from_slice(&buf).map_err(|_| bad())
}

/// JavaScript `Number(s)` for the decimal and hex forms a query carries; NaN otherwise.
pub(crate) fn js_number(s: Option<&String>) -> f64 {
    let Some(s) = s else { return 0.0 };
    let t = js_trim(s);
    if t.is_empty() {
        return 0.0;
    }
    if let Some(h) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        return u64::from_str_radix(h, 16).map_or(f64::NAN, |n| n as f64);
    }
    let ok = t.bytes().all(|c| c.is_ascii_digit() || b"+-.eE".contains(&c)) || t == "Infinity" || t == "-Infinity" || t == "+Infinity";
    if !ok {
        return f64::NAN;
    }
    t.replace("Infinity", "inf").parse::<f64>().unwrap_or(f64::NAN)
}

pub struct GuestServer {
    o: GuestServerOptions,
}

impl GuestServer {
    pub fn new(o: GuestServerOptions) -> Arc<GuestServer> {
        Arc::new(GuestServer { o })
    }

    pub async fn handle(self: &Arc<Self>, req: Req) -> Resp {
        let req = match &self.o.watch {
            Some(w) => match w(req).await {
                Ok(r) => return r,
                Err(req) => req,
            },
            None => req,
        };
        let path = req.uri().path().to_string();
        let seg: Vec<&str> = path.split('/').skip(1).collect();
        let q = query(req.uri().query());
        let method = req.method().as_str().to_string();
        if seg.first() == Some(&"r") {
            let room = self.o.room.as_ref().and_then(|r| r());
            return match room {
                Some(room) => room.handle(req, &seg, &q, &self.o.room_page).await,
                None => json_resp(404, &json!({ "error": "not-found" })),
            };
        }
        if seg.first() != Some(&"g") {
            return json_resp(404, &json!({ "error": "not-found" }));
        }
        let page = &self.o.page;
        if method == "GET" && seg.len() == 2 && seg[1] == "app.js" {
            return send(200, page.js, "text/javascript; charset=utf-8", &[]);
        }
        if method == "GET" && seg.len() == 2 && seg[1] == "app.css" {
            return send(200, page.css, "text/css; charset=utf-8", &[]);
        }
        if method == "GET" && seg.len() == 2 && token_ok(seg[1]) {
            return match self.o.book.claim(seg[1], cookie_of(&req).as_deref()) {
                Claim::Err(e) => send(if e == "unknown" { 404 } else { 410 }, gone(e), "text/plain; charset=utf-8", &[]),
                Claim::Ok { cookie, fresh } => {
                    if fresh {
                        if let Some(f) = &self.o.on_claim {
                            f().await;
                        }
                    }
                    send(200, page.html.replace("{{TOKEN}}", seg[1]), "text/html; charset=utf-8", &[("set-cookie", format!("{COOKIE}={cookie}; Path=/g; HttpOnly; SameSite=Strict"))])
                }
            };
        }
        if seg.get(1) != Some(&"api") {
            return json_resp(404, &json!({ "error": "not-found" }));
        }
        // A plain download link cannot send a header: downloads also take the token as ?t= (cookie still required).
        let is_download = method == "GET" && seg.len() == 4 && seg[2] == "shared";
        let token = req.headers().get("x-guest-token").and_then(|v| v.to_str().ok()).map(String::from).or_else(|| is_download.then(|| q.get("t").cloned()).flatten());
        let st = token.as_deref().map_or("unknown", |t| self.o.book.check(t, cookie_of(&req).as_deref()));
        if st != "ok" {
            return json_resp(if st == "unknown" { 404 } else { 410 }, &json!({ "error": if st == "unknown" { "not-found" } else { st } }));
        }
        let api = &seg[2..];
        if method == "GET" && api == ["session"] {
            return json_resp(200, &json!({ "expiresAt": self.o.book.current().map_or(0, |c| c.1), "owner": (self.o.alias)() }));
        }
        if method == "GET" && api == ["shared"] {
            return json_resp(200, &Value::Array((self.o.shared)().iter().map(|f| json!({ "id": f.id, "name": f.name, "size": f.size })).collect()));
        }
        if method == "GET" && api.len() == 2 && api[0] == "shared" {
            return match (self.o.shared)().into_iter().find(|f| f.id == api[1]) {
                Some(f) => serve_file(&req, &f).await,
                None => json_resp(404, &json!({ "error": "not-found" })),
            };
        }
        let Some(uploads) = (self.o.uploads)() else { return json_resp(410, &json!({ "error": "expired" })) };
        let r: Result<Resp, GuestError> = async {
            if method == "POST" && api == ["offers"] {
                let made = uploads.offer(&read_json(req.into_body()).await?)?;
                if let Some(f) = &self.o.flush {
                    f().await;
                }
                return Ok(json_resp(201, &made));
            }
            if method == "GET" && api.len() == 2 && api[0] == "offers" {
                return Ok(json_resp(200, &uploads.status(api[1])?));
            }
            if method == "PUT" && api.len() == 3 && api[0] == "offers" {
                let offset = js_number(q.get("offset"));
                if api[2].is_empty() || !api[2].bytes().all(|c| c.is_ascii_digit()) || offset.fract() != 0.0 || offset.abs() > 9_007_199_254_740_991.0 {
                    return Ok(json_resp(400, &json!({ "error": "bad-request" })));
                }
                // a negative offset never matches what is stored: 409 with the count, as in TypeScript
                let offset = if offset < 0.0 { u64::MAX } else { offset as u64 };
                let id = api[1].to_string();
                let idx = api[2].parse::<usize>().ok();
                let n = uploads.write(&id, idx, offset, req.into_body()).await?;
                if let Some(f) = &self.o.flush {
                    f().await;
                }
                return Ok(json_resp(200, &json!({ "received": n })));
            }
            Ok(json_resp(404, &json!({ "error": "not-found" })))
        }
        .await;
        r.unwrap_or_else(err_resp)
    }

    /// Serves on `listener`: plain HTTP/1.1, at most 64 connections, 10 s for the headers and 120 s
    /// for a request (a stalled slice also holds its offer's lock).
    pub async fn serve(self: Arc<Self>, listener: tokio::net::TcpListener) -> Result<()> {
        let slots = Arc::new(tokio::sync::Semaphore::new(64));
        loop {
            let (tcp, peer) = listener.accept().await?;
            let Ok(permit) = slots.clone().try_acquire_owned() else {
                drop(tcp);
                continue;
            };
            let me = self.clone();
            tokio::spawn(async move {
                let _permit = permit;
                let svc = hyper::service::service_fn(move |mut req: Req| {
                    req.extensions_mut().insert(peer); // the watch routes count wrong codes per address
                    let me = me.clone();
                    async move {
                        let r = tokio::time::timeout(Duration::from_secs(120), me.handle(req)).await;
                        Ok::<_, std::convert::Infallible>(r.unwrap_or_else(|_| {
                            let mut r = send(408, "", "text/plain", &[]);
                            r.headers_mut().insert("connection", "close".parse().unwrap());
                            r
                        }))
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .timer(hyper_util::rt::TokioTimer::new())
                    .header_read_timeout(Duration::from_secs(10))
                    .serve_connection(TokioIo::new(tcp), svc)
                    .await;
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_offers() {
        assert_eq!(room_name("../a\u{1}b", "file"), "_/a_b".replace('/', "_"));
        assert_eq!(room_name("   ", "Someone"), "Someone");
        assert_eq!(room_name(" .x", "f"), ".x");
        assert!(thumb_ok("data:image/png;base64,AAA="));
        assert!(!thumb_ok("data:image/gif;base64,AAA="));
        assert!(!thumb_ok("data:image/png;base64,A=A"));
        assert!(type_ok("image/png") && !type_ok(" x") && !type_ok(""));
        assert!(parse_offer(&json!({ "files": [{ "name": "a", "size": 1 }, { "name": "a/b", "size": 1 }] })).is_err());
        assert!(parse_offer(&json!({ "files": [{ "name": ".meshdrop-partial/x", "size": 1 }] })).is_err());
        assert!(parse_offer(&json!({ "text": "" })).is_err());
        assert_eq!(parse_offer(&json!({ "text": "hi" })).unwrap().1.as_deref(), Some("hi"));
        assert_eq!((js_number(None), js_number(Some(&" 0x10 ".into())), js_number(Some(&"1e3".into()))), (0.0, 16.0, 1000.0));
        assert!(js_number(Some(&"abc".into())).is_nan());
    }
}
