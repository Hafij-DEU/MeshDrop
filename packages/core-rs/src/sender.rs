//! The sending side of `transfer/send.ts` over the LAN: manifest building, resumable sessions and
//! the outbox (same `<sessionId>.json` files, so either engine can resume the other's send).
//!
//! 1. The items are walked and hashed (whole file for the manifest, each 4 MiB chunk for resume).
//! 2. With an outbox, the entry is written (0600: it holds key material) before the first request.
//! 3. POST offer (always the byte-identical stored offer) -> 200 {have}: PUT only missing chunks
//!    (8 requests and 16 MiB of plaintext in flight), POST complete per file, POST finish.
//!    200 {done:true}: the receiver already has it.
//! 4. Done removes the entry; failed and cancelled keep it.
//!
//! Transient failures (network, timeouts, 5xx) are retried with 0.5 s / 1 s / 2 s backoff; 4xx, pin
//! mismatches, bad replies and changed sources fail at once. Before a chunk is sealed again its
//! plaintext hash is checked against the one recorded at manifest time (no AES-GCM nonce reuse).

use crate::canonical::{self, JVal};
use crate::chunk::{self, CHUNK_SIZE};
use crate::hpke::{self, Context};
use crate::identity::{hex, Identity};
use crate::sanitize::safe_rel_path;
use crate::tls::{self, PinnedResponse};
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::client::conn::http1::SendRequest;
use hyper_util::rt::TokioIo;
use ring::digest::{Context as Sha, SHA256};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::ErrorKind;
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const DEFAULT_RETRY_DELAYS: [u64; 3] = [500, 1000, 2000];
const DEFAULT_CONCURRENCY: usize = 8;
const MAX_INFLIGHT_BYTES: usize = 16 * 1024 * 1024;
const DEFAULT_TIMEOUT: Duration = Duration::from_millis(30_000);
const DEFAULT_FINALIZE_TIMEOUT: Duration = Duration::from_millis(600_000);
const CANCEL_TIMEOUT: Duration = Duration::from_millis(3000);
const HASH_BUF: usize = 1024 * 1024;
const PREFIX: &str = "/mesh/v1/";

// ---- errors --------------------------------------------------------------------------------------

#[derive(Debug)]
pub enum SendError {
    Http(u16, String),
    SourceChanged(String),
    PinMismatch,
    Protocol(String),
    LocalPath(String),
    NoRoute,
    Aborted,
    Other(String),
}

impl SendError {
    fn transient(&self) -> bool {
        match self {
            SendError::Http(s, c) => *s >= 500 && !(*s == 507 && (c == "hub-quota" || c == "hub-no-space")),
            SendError::Other(_) => true,
            _ => false,
        }
    }
    fn terminal(&self) -> bool {
        matches!(self, SendError::SourceChanged(_)) || matches!(self, SendError::Http(s, _) if (400..500).contains(s))
    }
    /// The short string of `errorString`.
    pub fn code(&self) -> String {
        match self {
            SendError::Http(s, c) => format!("http-{s}{}", if c.is_empty() { String::new() } else { format!(" {c}") }),
            SendError::SourceChanged(_) => "source-changed".into(),
            SendError::PinMismatch => "pin-mismatch".into(),
            SendError::Protocol(_) => "bad-response".into(),
            SendError::LocalPath(_) => "local-path".into(),
            SendError::NoRoute => "no-route".into(),
            SendError::Aborted => "aborted".into(),
            SendError::Other(m) => m.clone(),
        }
    }
}

impl From<anyhow::Error> for SendError {
    fn from(e: anyhow::Error) -> Self {
        if e.downcast_ref::<RelayReplyError>().is_some() {
            return SendError::Protocol(e.to_string());
        }
        if e.downcast_ref::<NoRouteError>().is_some() {
            return SendError::NoRoute;
        }
        let m = e.to_string();
        if m.starts_with("TLS pin mismatch") {
            SendError::PinMismatch
        } else if m.starts_with("invalid JSON in application/json response") || m.starts_with("response body exceeds ") {
            SendError::Protocol(m)
        } else {
            SendError::Other(m)
        }
    }
}

impl From<std::io::Error> for SendError {
    fn from(e: std::io::Error) -> Self {
        SendError::Other(e.to_string())
    }
}

type R<T> = std::result::Result<T, SendError>;

// ---- transports ----------------------------------------------------------------------------------

pub type BoxFut<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// How the sender reaches a receiver's API (transfer/transport.ts): the LAN, or the hub.
pub trait Transport: Send + Sync {
    /// "lan", "relay" or "held".
    fn kind(&self) -> &'static str;
    fn request<'a>(&'a self, method: &'a str, path: &'a str, body: Bytes, ctype: Option<&'a str>, timeout: Duration) -> BoxFut<'a, anyhow::Result<PinnedResponse>>;
}

/// The relay answered with something that is not a valid answer (never retried).
#[derive(Debug)]
pub struct RelayReplyError(pub String);

impl std::fmt::Display for RelayReplyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for RelayReplyError {}

/// No way to reach the target on this transport (never retried).
#[derive(Debug)]
pub struct NoRouteError;

impl std::fmt::Display for NoRouteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("no route to the device")
    }
}

impl std::error::Error for NoRouteError {}

impl Transport for Lan {
    fn kind(&self) -> &'static str {
        "lan"
    }
    fn request<'a>(&'a self, method: &'a str, path: &'a str, body: Bytes, ctype: Option<&'a str>, timeout: Duration) -> BoxFut<'a, anyhow::Result<PinnedResponse>> {
        Box::pin(Lan::request(self, method, path, body, ctype, timeout))
    }
}

// ---- the LAN transport: pinned mutual TLS, idle connections reused -------------------------------

pub struct Lan {
    host: String,
    port: u16,
    expected: String,
    cfg: Arc<rustls::ClientConfig>,
    connect_timeout: Duration,
    idle: Mutex<Vec<SendRequest<Full<Bytes>>>>,
}

impl Lan {
    pub fn new(id: &Identity, host: &str, port: u16, device_id: &str, connect_timeout: Duration) -> anyhow::Result<Lan> {
        Ok(Lan { host: host.into(), port, expected: device_id.into(), cfg: tls::client_config(id)?, connect_timeout, idle: Mutex::new(Vec::new()) })
    }

    async fn fresh(&self) -> anyhow::Result<SendRequest<Full<Bytes>>> {
        let conn = tls::connect_pinned(&self.host, self.port, self.cfg.clone(), &self.expected, self.connect_timeout).await?;
        let (send, driver) = hyper::client::conn::http1::handshake(TokioIo::new(conn)).await?;
        tokio::spawn(async move {
            let _ = driver.await;
        });
        Ok(send)
    }

    async fn once(&self, mut send: SendRequest<Full<Bytes>>, method: &str, path: &str, body: Bytes, ctype: Option<&str>, timeout: Duration) -> anyhow::Result<PinnedResponse> {
        let go = async {
            send.ready().await?;
            let mut req = hyper::Request::builder().method(method).uri(path).header("host", format!("{}:{}", self.host, self.port));
            if let Some(c) = ctype {
                req = req.header("content-type", c);
            }
            let res = send.send_request(req.body(Full::new(body))?).await?;
            let status = res.status().as_u16();
            let content_type = res.headers().get("content-type").and_then(|v| v.to_str().ok()).map(String::from);
            let body = Limited::new(res.into_body(), tls::MAX_RESPONSE_BYTES)
                .collect()
                .await
                .map_err(|e| if e.is::<http_body_util::LengthLimitError>() { anyhow::anyhow!("response body exceeds {} bytes", tls::MAX_RESPONSE_BYTES) } else { anyhow::anyhow!("{e}") })?
                .to_bytes();
            Ok::<_, anyhow::Error>(PinnedResponse { status, content_type, body })
        };
        let r = tokio::time::timeout(timeout, go).await.map_err(|_| anyhow::anyhow!("request timed out after {} ms of inactivity", timeout.as_millis()))??;
        if !send.is_closed() {
            self.idle.lock().unwrap().push(send);
        }
        Ok(r)
    }

    /// One request; a kept connection the peer had just closed is retried once on a new one.
    pub async fn request(&self, method: &str, path: &str, body: Bytes, ctype: Option<&str>, timeout: Duration) -> anyhow::Result<PinnedResponse> {
        let kept = loop {
            let s = self.idle.lock().unwrap().pop();
            match s {
                Some(s) if s.is_closed() => continue,
                other => break other,
            }
        };
        if let Some(s) = kept {
            match self.once(s, method, path, body.clone(), ctype, timeout).await {
                Ok(r) => return Ok(r),
                Err(e) if e.to_string().contains("timed out") => return Err(e),
                Err(_) => {} // stale keep-alive connection: once more on a fresh one
            }
        }
        let s = self.fresh().await?;
        self.once(s, method, path, body, ctype, timeout).await
    }
}

// ---- items and manifests -------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub enum SendItem {
    File(PathBuf),
    Dir(PathBuf),
    /// A file the app opens itself (Android: a content URI); see `RefOpener`.
    Ref(RefFile),
    /// A folder of such files, walked by the app: paths below the folder, and its empty folders.
    Tree { reference: String, name: String, files: Vec<RefFile>, empty_dirs: Vec<String> },
    Text { text: String, clipboard: bool },
}

/// `name`: the file's name, or its path below the folder of a `Tree`.
#[derive(Clone, Debug)]
pub struct RefFile {
    pub reference: String,
    pub name: String,
    pub mime: String,
}

/// Opens the app's references for reading by position: the file and its modification time (ms).
pub trait RefOpener: Send + Sync {
    fn open(&self, reference: &str) -> std::io::Result<Arc<(File, f64)>>;
}

/// A source that is a reference ("content://…") and not a path.
pub(crate) fn is_ref(path: &str) -> bool {
    !path.starts_with('/') && path.contains("://")
}

pub(crate) fn open_source(path: &str, flags: i32, opener: Option<&dyn RefOpener>) -> R<(Arc<(File, f64)>, u64)> {
    let f = if is_ref(path) {
        opener.ok_or_else(|| SendError::Other(format!("cannot open {path} here")))?.open(path)?
    } else {
        let f = fs::OpenOptions::new().read(true).custom_flags(flags).open(path)?;
        let mtime = mtime_ms(&f.metadata()?);
        Arc::new((f, mtime))
    };
    let st = f.0.metadata()?;
    if !st.is_file() {
        return Err(SendError::Other(format!("not a regular file: {path}")));
    }
    Ok((f, st.len()))
}

/// The Java engine records whole milliseconds.
fn same_mtime(recorded: f64, now: f64) -> bool {
    recorded == now || (recorded.fract() == 0.0 && now.floor() == recorded)
}

#[derive(Clone, Debug)]
struct Source {
    file_id: u32,
    path: String,
    size: u64,
    mtime_ms: f64,
    chunks: Vec<String>,
}

/// Items walked and hashed once (`prepareItems`); `send_prepared` sends them to one target.
pub struct Prepared {
    items_key: String,
    files: Vec<(String, u64, String, String)>, // rel path, size, mime, sha256
    dirs: Vec<String>,
    text: Option<String>,
    clipboard: bool,
    sources: Vec<Source>,
}

impl Prepared {
    /// What a held upload stores on the hub: ciphertext bytes (16 more per chunk) and frames.
    pub fn hold_shape(&self) -> (u64, u64) {
        let (mut bytes, mut frames) = (self.text.as_ref().map_or(0, |t| t.len() as u64), 4u64);
        for f in &self.files {
            let n = chunk::chunk_count(f.1);
            bytes += f.1 + 16 * n;
            frames += n + 1;
        }
        (bytes, frames)
    }
}

fn mime_of(name: &str) -> &'static str {
    let ext = name.rfind('.').map(|i| name[i..].to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        ".txt" => "text/plain",
        ".md" => "text/markdown",
        ".html" | ".htm" => "text/html",
        ".css" => "text/css",
        ".csv" => "text/csv",
        ".json" => "application/json",
        ".js" => "text/javascript",
        ".xml" => "application/xml",
        ".pdf" => "application/pdf",
        ".zip" => "application/zip",
        ".gz" => "application/gzip",
        ".tar" => "application/x-tar",
        ".png" => "image/png",
        ".jpg" | ".jpeg" => "image/jpeg",
        ".gif" => "image/gif",
        ".webp" => "image/webp",
        ".svg" => "image/svg+xml",
        ".heic" => "image/heic",
        ".mp3" => "audio/mpeg",
        ".ogg" => "audio/ogg",
        ".wav" => "audio/wav",
        ".flac" => "audio/flac",
        ".mp4" => "video/mp4",
        ".mkv" => "video/x-matroska",
        ".webm" => "video/webm",
        ".mov" => "video/quicktime",
        ".apk" => "application/vnd.android.package-archive",
        ".deb" => "application/vnd.debian.binary-package",
        _ => "application/octet-stream",
    }
}

/// `stat.mtimeMs` as Node computes it.
fn mtime_ms(m: &fs::Metadata) -> f64 {
    m.mtime() as f64 * 1e3 + m.mtime_nsec() as f64 / 1e6
}

/// Whole-file SHA-256 plus one per chunk, failing if the file changes while read.
fn hash_source(path: &str, follow: bool, cancel: Option<&AtomicBool>, opener: Option<&dyn RefOpener>) -> R<(String, Vec<String>, u64, f64)> {
    // O_NOFOLLOW from libc: its value differs on arm64
    let (opened, size) = open_source(path, if follow { 0 } else { libc::O_NOFOLLOW }, opener)?;
    let (f, mtime) = (&opened.0, opened.1);
    let mut whole = Sha::new(&SHA256);
    let mut part = Sha::new(&SHA256);
    let mut chunks = Vec::new();
    let mut buf = vec![0u8; HASH_BUF];
    let mut pos = 0u64;
    while pos < size {
        // a stop() while a big file is still being hashed ends the send at once
        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            return Err(SendError::Aborted);
        }
        let want = (HASH_BUF as u64).min(size - pos).min(CHUNK_SIZE as u64 - pos % CHUNK_SIZE as u64) as usize;
        let n = f.read_at(&mut buf[..want], pos)?;
        if n == 0 {
            return Err(SendError::SourceChanged(path.to_string()));
        }
        whole.update(&buf[..n]);
        part.update(&buf[..n]);
        pos += n as u64;
        if pos % CHUNK_SIZE as u64 == 0 || pos == size {
            chunks.push(hex(std::mem::replace(&mut part, Sha::new(&SHA256)).finish().as_ref()));
        }
    }
    let st2 = f.metadata()?;
    if st2.len() != size || (!is_ref(path) && mtime_ms(&st2) != mtime) {
        return Err(SendError::SourceChanged(path.to_string()));
    }
    Ok((hex(whole.finish().as_ref()), chunks, size, mtime))
}

fn abs_path(p: &Path) -> PathBuf {
    let a = if p.is_absolute() { p.to_path_buf() } else { std::env::current_dir().unwrap_or_default().join(p) };
    // path.resolve: normalise . and .. lexically
    let mut out = PathBuf::new();
    for c in a.components() {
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

fn name_str(p: &Path) -> R<String> {
    p.to_str().map(String::from).ok_or_else(|| SendError::LocalPath(format!("cannot send {}: name is not UTF-8", p.display())))
}

/// Walks and hashes `items` (blocking file IO). Hashing stops with `Aborted` once `cancel` is set.
pub fn prepare_items(items: &[SendItem], cancel: Option<&AtomicBool>, opener: Option<&dyn RefOpener>) -> std::result::Result<Prepared, SendError> {
    prepare(items, cancel, opener)
}

fn prepare(items: &[SendItem], cancel: Option<&AtomicBool>, opener: Option<&dyn RefOpener>) -> R<Prepared> {
    if items.is_empty() {
        return Err(SendError::Other("nothing to send".into()));
    }
    let mut p = Prepared { items_key: String::new(), files: Vec::new(), dirs: Vec::new(), text: None, clipboard: false, sources: Vec::new() };
    fn add(p: &mut Prepared, abs: &Path, rel: String, follow: bool, cancel: Option<&AtomicBool>) -> R<()> {
        let (sha, chunks, size, mtime) = hash_source(&name_str(abs)?, follow, cancel, None)?;
        let id = p.files.len() as u32;
        p.files.push((rel.clone(), size, mime_of(&rel).into(), sha));
        p.sources.push(Source { file_id: id, path: name_str(abs)?, size, mtime_ms: mtime, chunks });
        Ok(())
    }
    let add_ref = |p: &mut Prepared, f: &RefFile, rel: String| -> R<()> {
        if !is_ref(&f.reference) {
            return Err(SendError::Other(format!("not a reference: {}", f.reference)));
        }
        let (sha, chunks, size, mtime) = hash_source(&f.reference, true, cancel, opener)?;
        let id = p.files.len() as u32;
        let mime = if f.mime.is_empty() { mime_of(&rel).to_string() } else { f.mime.clone() };
        p.files.push((rel, size, mime, sha));
        p.sources.push(Source { file_id: id, path: f.reference.clone(), size, mtime_ms: mtime, chunks });
        Ok(())
    };
    fn walk(p: &mut Prepared, abs: &Path, rel: &str, cancel: Option<&AtomicBool>) -> R<()> {
        let mut ents: Vec<(String, fs::FileType)> = Vec::new();
        for e in fs::read_dir(abs)? {
            let e = e?;
            ents.push((name_str(Path::new(&e.file_name()))?, e.file_type()?));
        }
        // JS string order (UTF-16 code units)
        ents.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
        let mut emitted = 0;
        for (name, ft) in ents {
            if ft.is_symlink() {
                continue;
            }
            let (ca, cr) = (abs.join(&name), format!("{rel}/{name}"));
            if ft.is_dir() {
                walk(p, &ca, &cr, cancel)?;
                emitted += 1;
            } else if ft.is_file() {
                add(p, &ca, cr, false, cancel)?;
                emitted += 1;
            }
        }
        if emitted == 0 {
            p.dirs.push(rel.into());
        }
        Ok(())
    }
    let mut key_items = Vec::new();
    for it in items {
        match it {
            SendItem::Text { text, clipboard } => {
                if p.text.is_some() {
                    return Err(SendError::Other("only one text item per send".into()));
                }
                p.text = Some(text.clone());
                p.clipboard |= *clipboard;
                key_items.push(json!(["text", null, text, clipboard]));
            }
            SendItem::Ref(f) => {
                key_items.push(json!(["file", f.reference, null, false]));
                add_ref(&mut p, f, f.name.clone())?;
            }
            SendItem::Tree { reference, name, files, empty_dirs } => {
                key_items.push(json!(["dir", reference, null, false]));
                for f in files {
                    add_ref(&mut p, f, format!("{name}/{}", f.name))?;
                }
                p.dirs.extend(empty_dirs.iter().map(|d| if d.is_empty() { name.clone() } else { format!("{name}/{d}") }));
            }
            SendItem::File(path) | SendItem::Dir(path) => {
                let abs = abs_path(path);
                let name = abs.file_name().map(|n| name_str(Path::new(n))).transpose()?.ok_or_else(|| SendError::Other(format!("cannot send {}", abs.display())))?;
                let st = fs::metadata(&abs)?;
                let is_file = matches!(it, SendItem::File(_));
                key_items.push(json!([if is_file { "file" } else { "dir" }, name_str(&abs)?, null, false]));
                if is_file {
                    if !st.is_file() {
                        return Err(SendError::Other(format!("not a regular file: {}", abs.display())));
                    }
                    add(&mut p, &abs, name, true, cancel)?;
                } else {
                    if !st.is_dir() {
                        return Err(SendError::Other(format!("not a directory: {}", abs.display())));
                    }
                    walk(&mut p, &abs, &name, cancel)?;
                }
            }
        }
    }
    for path in p.files.iter().map(|f| &f.0).chain(p.dirs.iter()) {
        let safe = safe_rel_path(&path.encode_utf16().collect::<Vec<_>>()).map_err(|e| SendError::LocalPath(format!("cannot send {path:?}: {e}")))?;
        if safe != *path {
            return Err(SendError::LocalPath(format!("cannot send {path:?}: the receiver would rename it")));
        }
    }
    if p.clipboard && (!p.files.is_empty() || !p.dirs.is_empty()) {
        return Err(SendError::Other("clipboard text cannot be sent with files".into()));
    }
    p.items_key = crate::identity::sha256_hex(serde_json::to_string(&key_items).unwrap().as_bytes());
    Ok(p)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64
}

fn new_session_id() -> String {
    use base64::Engine as _;
    let mut b = [0u8; 16];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut b).unwrap();
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

fn manifest_json(p: &Prepared, from: &str, to: &str, sid: &str, o: &SendOptions) -> Value {
    let files: Vec<Value> = p.files.iter().enumerate().map(|(i, f)| json!({ "fileId": i, "path": f.0, "size": f.1, "mime": f.2, "sha256": f.3 })).collect();
    let dirs: Vec<Value> = p.dirs.iter().map(|d| json!({ "path": d })).collect();
    let mut m = json!({ "v": 1, "sessionId": sid, "from": from, "to": to, "createdAt": now_ms(), "files": files, "dirs": dirs });
    if let Some(t) = &p.text {
        m["text"] = json!(t);
    }
    let has_files = !p.files.is_empty();
    for (k, on) in [("clipboard", p.clipboard), ("backup", o.backup), ("clipboardFiles", o.clipboard_files && has_files), ("burn", o.burn), ("print", o.print && has_files)] {
        if on {
            m[k] = json!(true);
        }
    }
    m
}

// ---- outbox --------------------------------------------------------------------------------------

/// Unfinished sends, one `<sessionId>.json` (0600) each; the format of `Outbox` in send.ts.
pub struct Outbox {
    pub dir: PathBuf,
}

fn session_id_ok(s: &str) -> bool {
    s.len() == 22 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

impl Outbox {
    pub fn new(dir: impl Into<PathBuf>) -> Outbox {
        Outbox { dir: dir.into() }
    }

    fn file(&self, sid: &str) -> R<PathBuf> {
        if !session_id_ok(sid) {
            return Err(SendError::Other("invalid sessionId".into()));
        }
        Ok(self.dir.join(format!("{sid}.json")))
    }

    pub fn save(&self, e: &Value) -> R<()> {
        let sid = e["sessionId"].as_str().unwrap_or_default();
        let path = self.file(sid)?;
        crate::trust::write_file_atomic(&path, e.to_string().as_bytes(), false).map_err(|x| SendError::Other(x.to_string()))
    }

    pub fn load(&self, sid: &str) -> R<Option<Value>> {
        let raw = match fs::read_to_string(self.file(sid)?) {
            Ok(r) => r,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        Ok(serde_json::from_str::<Value>(&raw).ok().filter(|v| valid_entry(v, sid)))
    }

    pub fn remove(&self, sid: &str) -> R<()> {
        match fs::remove_file(self.file(sid)?) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    /// Valid entries, oldest first.
    pub fn list(&self) -> Vec<Value> {
        let mut names: Vec<String> = fs::read_dir(&self.dir).map(|r| r.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
        names.sort();
        let mut out: Vec<Value> = names.iter().filter_map(|n| n.strip_suffix(".json")).filter(|s| session_id_ok(s)).filter_map(|s| self.load(s).ok().flatten()).collect();
        out.sort_by(|a, b| a["createdAt"].as_f64().unwrap_or(0.0).total_cmp(&b["createdAt"].as_f64().unwrap_or(0.0)));
        out
    }

    pub fn find_match(&self, device_id: &str, items_key: &str) -> Option<Value> {
        self.list().into_iter().filter(|e| e["target"]["deviceId"] == device_id && e["itemsKey"] == items_key).last()
    }
}

fn valid_entry(x: &Value, sid: &str) -> bool {
    let hex64 = |s: &str| s.len() == 64 && s.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'));
    x["v"] == 1
        && x["sessionId"] == sid
        && x["ctxExport"].is_string()
        && x["itemsKey"].is_string()
        && x["target"]["deviceId"].as_str().is_some_and(hex64)
        && x["offer"]["sessionId"] == sid
        && x["manifest"]["sessionId"] == sid
        && x["manifest"]["files"].is_array()
        && x["sources"].as_array().is_some_and(|a| {
            a.iter().all(|s| {
                let size = s["size"].as_u64();
                s["fileId"].is_number() && source_path(s).is_some() && s["mtimeMs"].is_number() && size.is_some() && s["chunks"].as_array().is_some_and(|c| c.len() as u64 == chunk::chunk_count(size.unwrap()) && c.iter().all(|h| h.as_str().is_some_and(hex64)))
            })
        })
}

/// The Java engine writes a source's path or URI as `ref`.
fn source_path(s: &Value) -> Option<&str> {
    s["path"].as_str().or_else(|| s["ref"].as_str())
}

fn sources_of(e: &Value) -> Vec<Source> {
    e["sources"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|s| Source {
                    file_id: s["fileId"].as_u64().unwrap_or(0) as u32,
                    path: source_path(s).unwrap_or_default().into(),
                    size: s["size"].as_u64().unwrap_or(0),
                    mtime_ms: s["mtimeMs"].as_f64().unwrap_or(0.0),
                    chunks: s["chunks"].as_array().map(|c| c.iter().filter_map(|h| h.as_str().map(String::from)).collect()).unwrap_or_default(),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn same_content(e: &Value, p: &Prepared) -> bool {
    let m = &e["manifest"];
    let files_a: Vec<Value> = m["files"].as_array().cloned().unwrap_or_default().iter().map(|f| json!([f["fileId"], f["path"], f["size"], f["sha256"]])).collect();
    let files_b: Vec<Value> = p.files.iter().enumerate().map(|(i, f)| json!([i, f.0, f.1, f.3])).collect();
    let dirs_a: Vec<Value> = m["dirs"].as_array().cloned().unwrap_or_default().iter().map(|d| d["path"].clone()).collect();
    let dirs_b: Vec<Value> = p.dirs.iter().map(|d| json!(d)).collect();
    let mut src_a = sources_of(e);
    src_a.sort_by_key(|s| s.file_id);
    let sa: Vec<Value> = src_a.iter().map(|s| json!([s.file_id, s.path, s.size, s.mtime_ms])).collect();
    let sb: Vec<Value> = p.sources.iter().map(|s| json!([s.file_id, s.path, s.size, s.mtime_ms])).collect();
    files_a == files_b && dirs_a == dirs_b && m.get("text").cloned().unwrap_or(Value::Null) == p.text.clone().map_or(Value::Null, Value::from) && sa == sb
}

// ---- sessions ------------------------------------------------------------------------------------

#[derive(Default)]
pub struct SendOptions {
    pub outbox: Option<Arc<Outbox>>,
    pub concurrency: Option<usize>,
    pub retry_delays_ms: Option<Vec<u64>>,
    pub timeout: Option<Duration>,
    pub finalize_timeout: Option<Duration>,
    pub connect_timeout: Option<Duration>,
    /// Set to pause: the session ends 'cancelled' and its outbox entry stays.
    pub cancel: Option<Arc<AtomicBool>>,
    pub on_progress: Option<Arc<dyn Fn(&str, u32, u64, u64) + Send + Sync>>,
    /// How to reach the target (default: the LAN, pinned to target.host:port).
    pub transport: Option<Arc<dyn Transport>>,
    pub backup: bool,
    pub clipboard_files: bool,
    pub burn: bool,
    pub print: bool,
    /// Fail the session at once with this error after its outbox entry exists (the target is
    /// away: the entry waits to be resumed).
    pub fail_with: Option<String>,
    /// Opens sources that are references and not paths.
    pub opener: Option<Arc<dyn RefOpener>>,
}

#[derive(Debug, Clone)]
pub struct SendResult {
    pub device_id: String,
    pub status: &'static str,
    pub session_id: String,
    pub error: Option<String>,
}

impl SendResult {
    /// The JSON shape of TypeScript's `SendResult`.
    pub fn to_json(&self) -> Value {
        let mut v = json!({ "deviceId": self.device_id, "status": self.status, "sessionId": self.session_id });
        if let Some(e) = &self.error {
            v["error"] = json!(e);
        }
        v
    }
}

pub struct Target {
    pub device_id: String,
    pub host: String,
    pub port: u16,
    /// Uncompressed P-256 point of the target's key.
    pub point: Vec<u8>,
}

fn active() -> &'static Mutex<HashSet<String>> {
    static A: std::sync::OnceLock<Mutex<HashSet<String>>> = std::sync::OnceLock::new();
    A.get_or_init(Default::default)
}

/// Sends `items` to one device; never fails (the result says how it ended). With an outbox, the
/// same items sent again after 'cancelled' or 'failed' resume the same session.
pub async fn send_to(id: Arc<Identity>, t: &Target, items: &[SendItem], o: &SendOptions) -> SendResult {
    let p = match tokio::task::block_in_place(|| prepare(items, o.cancel.as_deref(), o.opener.as_deref())) {
        Ok(p) => p,
        Err(SendError::Aborted) => return SendResult { device_id: t.device_id.clone(), status: "cancelled", session_id: String::new(), error: None },
        Err(e) => return SendResult { device_id: t.device_id.clone(), status: "failed", session_id: String::new(), error: Some(e.code()) },
    };
    send_prepared(id, t, &p, o).await
}

/// `sendPrepared`: sends prepared items to one target, resuming a matching outbox entry.
pub async fn send_prepared(id: Arc<Identity>, t: &Target, p: &Prepared, o: &SendOptions) -> SendResult {
    let fail = |sid: &str, e: SendError| SendResult { device_id: t.device_id.clone(), status: "failed", session_id: sid.into(), error: Some(e.code()) };
    let lan: Arc<dyn Transport> = match &o.transport {
        Some(tr) => tr.clone(),
        None => match Lan::new(&id, &t.host, t.port, &t.device_id, o.connect_timeout.unwrap_or(tls::DEFAULT_CONNECT_TIMEOUT)) {
            Ok(l) => Arc::new(l),
            Err(e) => return fail("", e.into()),
        },
    };
    let mut entry = None;
    if let Some(ob) = &o.outbox {
        if let Some(m) = ob.find_match(&t.device_id, &p.items_key) {
            let sid = m["sessionId"].as_str().unwrap_or_default().to_string();
            if !active().lock().unwrap().contains(&sid) {
                if same_content(&m, p) {
                    entry = Some(m);
                } else {
                    let _ = ob.remove(&sid);
                    post_cancel(&lan, &sid).await;
                }
            }
        }
    }
    let entry = match entry {
        Some(e) => e,
        None => {
            let sid = new_session_id();
            let manifest = manifest_json(p, &id.device_id, &t.device_id, &sid, o);
            let made = (|| -> R<Value> {
                let sk = hpke::secret_from_pkcs8(&id.pkcs8)?;
                let peer = hpke::public_from_point(&t.point)?;
                let mj = canonical::parse(&manifest.to_string()).map_err(SendError::from)?;
                let (offer, ctx) = chunk::create_offer(&id.device_id, &sk, &peer, &mj, None)?;
                let pem = crate::identity::pem_encode("PUBLIC KEY", &crate::x509::spki_der(&t.point));
                let sources: Vec<Value> = p.sources.iter().map(|s| json!({ "fileId": s.file_id, "path": s.path, "size": s.size, "mtimeMs": s.mtime_ms, "chunks": s.chunks })).collect();
                // the manifest as normalizeManifest orders it
                let norm: Value = serde_json::from_str(&chunk::serialize_manifest(&mj)?).unwrap();
                Ok(json!({
                    "v": 1, "sessionId": sid, "createdAt": manifest["createdAt"],
                    "target": { "deviceId": t.device_id, "host": t.host, "port": t.port, "publicKeyPem": pem },
                    "itemsKey": p.items_key, "offer": offer, "manifest": norm, "sources": sources, "ctxExport": chunk::export_ctx(&ctx),
                }))
            })();
            let e = match made {
                Ok(e) => e,
                Err(e) => return fail(&sid, e),
            };
            if let Some(ob) = &o.outbox {
                if let Err(err) = ob.save(&e) {
                    return fail(&sid, err);
                }
            }
            e
        }
    };
    run_session(t, &lan, entry, o).await
}

/// Whether a session is being sent by this process right now.
pub fn is_session_active(sid: &str) -> bool {
    active().lock().unwrap().contains(sid)
}

/// `postCancel` through a transport: true if the receiver acknowledged (2xx). Never fails.
pub async fn post_cancel_via(lan: &Arc<dyn Transport>, sid: &str) -> bool {
    session_id_ok(sid) && post_cancel(lan, sid).await
}

/// `Outbox.resumeEntry`: resumes one entry ('failed: unknown-entry' if it is gone).
pub async fn resume_entry(id: Arc<Identity>, outbox: &Arc<Outbox>, sid: &str, t: &Target, o: &SendOptions) -> SendResult {
    let entry = match outbox.load(sid) {
        Ok(Some(e)) => e,
        _ => return SendResult { device_id: t.device_id.clone(), status: "failed", session_id: sid.into(), error: Some("unknown-entry".into()) },
    };
    let lan: Arc<dyn Transport> = match &o.transport {
        Some(tr) => tr.clone(),
        None => match Lan::new(&id, &t.host, t.port, &t.device_id, o.connect_timeout.unwrap_or(tls::DEFAULT_CONNECT_TIMEOUT)) {
            Ok(l) => Arc::new(l),
            Err(e) => return SendResult { device_id: t.device_id.clone(), status: "failed", session_id: sid.into(), error: Some(SendError::from(e).code()) },
        },
    };
    let mut o2 = SendOptions { outbox: Some(outbox.clone()), ..o.shallow() };
    o2.transport = Some(lan.clone());
    run_session(t, &lan, entry, &o2).await
}

impl SendOptions {
    /// A copy sharing the same callbacks, cancel flag and transport.
    pub fn shallow(&self) -> SendOptions {
        SendOptions {
            outbox: self.outbox.clone(),
            concurrency: self.concurrency,
            retry_delays_ms: self.retry_delays_ms.clone(),
            timeout: self.timeout,
            finalize_timeout: self.finalize_timeout,
            connect_timeout: self.connect_timeout,
            cancel: self.cancel.clone(),
            on_progress: self.on_progress.clone(),
            transport: self.transport.clone(),
            backup: self.backup,
            clipboard_files: self.clipboard_files,
            burn: self.burn,
            print: self.print,
            fail_with: self.fail_with.clone(),
            opener: self.opener.clone(),
        }
    }
}

async fn post_cancel(lan: &Arc<dyn Transport>, sid: &str) -> bool {
    matches!(lan.request("POST", &format!("{PREFIX}cancel/{sid}"), Bytes::new(), None, CANCEL_TIMEOUT).await, Ok(r) if (200..300).contains(&r.status))
}

async fn run_session(t: &Target, lan: &Arc<dyn Transport>, mut entry: Value, o: &SendOptions) -> SendResult {
    let sid = entry["sessionId"].as_str().unwrap_or_default().to_string();
    let base = |status: &'static str, error: Option<String>| SendResult { device_id: t.device_id.clone(), status, session_id: sid.clone(), error };
    if !active().lock().unwrap().insert(sid.clone()) {
        return base("failed", Some("already-running".into()));
    }
    let paused = || o.cancel.as_ref().is_some_and(|c| c.load(Ordering::SeqCst));
    let res = async {
        if entry["target"]["deviceId"] != t.device_id.as_str() {
            return Err(SendError::Other("target-mismatch".into()));
        }
        let ctx = chunk::import_ctx(entry["ctxExport"].as_str().unwrap_or_default())?;
        if let Some(e) = &o.fail_with {
            return Err(SendError::Other(e.clone()));
        }
        let sources = sources_of(&entry);
        tokio::task::block_in_place(|| check_sources(&sources, o.opener.as_deref()))?;
        transfer(lan.clone(), &entry, ctx, sources, o).await
    }
    .await;
    active().lock().unwrap().remove(&sid);
    match res {
        Ok(held) => {
            if let Some(ob) = &o.outbox {
                let _ = ob.remove(&sid);
            }
            base(if held { "held" } else { "done" }, None)
        }
        Err(e) => {
            let error = if paused() { "cancelled".to_string() } else { e.code() };
            if let Some(ob) = &o.outbox {
                entry["lastError"] = json!(error);
                let _ = ob.save(&entry);
            }
            if paused() {
                return base("cancelled", None);
            }
            if e.terminal() {
                post_cancel(lan, &sid).await;
            }
            base("failed", Some(error))
        }
    }
}

fn check_sources(sources: &[Source], opener: Option<&dyn RefOpener>) -> R<()> {
    for s in sources {
        unchanged(s, opener)?;
    }
    Ok(())
}

/// Opens a source, failing with `SourceChanged` when it is gone or not what was hashed.
fn unchanged(s: &Source, opener: Option<&dyn RefOpener>) -> R<Arc<(File, f64)>> {
    let changed = || SendError::SourceChanged(s.path.clone());
    let (f, len) = open_source(&s.path, 0, opener).map_err(|_| changed())?;
    if len != s.size || !same_mtime(s.mtime_ms, f.1) {
        return Err(changed());
    }
    Ok(f)
}

fn read_chunk(src: &Source, index: u32, opener: Option<&dyn RefOpener>) -> R<Vec<u8>> {
    let opened = unchanged(src, opener)?;
    let f = &opened.0;
    let start = index as u64 * CHUNK_SIZE as u64;
    let len = (CHUNK_SIZE as u64).min(src.size - start) as usize;
    let mut buf = vec![0u8; len];
    f.read_exact_at(&mut buf, start).map_err(|_| SendError::SourceChanged(src.path.clone()))?;
    if src.chunks.get(index as usize).map(String::as_str) != Some(&crate::identity::sha256_hex(&buf)) {
        return Err(SendError::SourceChanged(src.path.clone()));
    }
    Ok(buf)
}

struct Shared {
    lan: Arc<dyn Transport>,
    delays: Vec<u64>,
    cancel: Option<Arc<AtomicBool>>,
    stop: AtomicBool,
    opener: Option<Arc<dyn RefOpener>>,
}

impl Shared {
    fn aborted(&self) -> bool {
        self.stop.load(Ordering::SeqCst) || self.cancel.as_ref().is_some_and(|c| c.load(Ordering::SeqCst))
    }

    /// One request with the retry policy; non-2xx becomes `Http`.
    async fn call(&self, method: &str, path: &str, body: Bytes, ctype: Option<&str>, timeout: Duration) -> R<PinnedResponse> {
        let mut attempt = 0;
        loop {
            if self.aborted() {
                return Err(SendError::Aborted);
            }
            let r = match self.lan.request(method, &format!("{PREFIX}{path}"), body.clone(), ctype, timeout).await {
                Ok(res) if (200..300).contains(&res.status) => return Ok(res),
                Ok(res) => {
                    let code = res.json().ok().flatten().and_then(|j| j["error"].as_str().map(String::from)).filter(|c| c.len() <= 64 && c.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')).unwrap_or_default();
                    SendError::Http(res.status, code)
                }
                Err(e) => SendError::from(e),
            };
            if self.aborted() {
                return Err(SendError::Aborted);
            }
            if !r.transient() || attempt >= self.delays.len() {
                return Err(r);
            }
            tokio::time::sleep(Duration::from_millis(self.delays[attempt])).await;
            attempt += 1;
        }
    }
}

/// Ok(true): the hub holds it for an offline target.
async fn transfer(lan: Arc<dyn Transport>, entry: &Value, ctx: Context, sources: Vec<Source>, o: &SendOptions) -> R<bool> {
    let sid = entry["sessionId"].as_str().unwrap_or_default().to_string();
    let timeout = o.timeout.unwrap_or(DEFAULT_TIMEOUT);
    let fin_timeout = o.finalize_timeout.unwrap_or(DEFAULT_FINALIZE_TIMEOUT);
    let sh = Arc::new(Shared { lan, delays: o.retry_delays_ms.clone().unwrap_or(DEFAULT_RETRY_DELAYS.to_vec()), cancel: o.cancel.clone(), stop: AtomicBool::new(false), opener: o.opener.clone() });

    // 1. offer: the stored offer, byte for byte
    let res = sh.call("POST", "offer", Bytes::from(entry["offer"].to_string()), Some("application/json"), timeout).await?;
    let oj = res.json()?.ok_or_else(|| SendError::Protocol("bad offer reply".into()))?;
    if oj["done"] == true {
        return Ok(false);
    }
    let have_obj = oj["have"].as_object().ok_or_else(|| SendError::Protocol("bad have map".into()))?;
    let mut have: BTreeMap<u32, HashSet<u64>> = BTreeMap::new();
    for (k, v) in have_obj {
        let id: u32 = k.parse().ok().filter(|_| k == "0" || !k.starts_with('0')).ok_or_else(|| SendError::Protocol("bad have map".into()))?;
        let set = v.as_array().and_then(|a| a.iter().map(Value::as_u64).collect::<Option<HashSet<u64>>>()).ok_or_else(|| SendError::Protocol("bad have map".into()))?;
        have.insert(id, set);
    }

    // 2. chunks and per-file complete
    let files: Vec<(u32, u64)> = entry["manifest"]["files"].as_array().cloned().unwrap_or_default().iter().map(|f| (f["fileId"].as_u64().unwrap_or(0) as u32, f["size"].as_u64().unwrap_or(0))).collect();
    let mut tasks: Vec<(u32, u64, i64)> = Vec::new(); // fileId, size, index (-1: complete only)
    let remaining: Arc<Mutex<BTreeMap<u32, usize>>> = Arc::default();
    let sent: Arc<Mutex<BTreeMap<u32, u64>>> = Arc::default();
    for &(fid, size) in &files {
        let got = have.get(&fid).cloned().unwrap_or_default();
        let (mut missing, mut bytes) = (0, 0);
        for i in 0..chunk::chunk_count(size) {
            let len = (CHUNK_SIZE as u64).min(size - i * CHUNK_SIZE as u64);
            if got.contains(&i) {
                bytes += len;
            } else {
                tasks.push((fid, size, i as i64));
                missing += 1;
            }
        }
        remaining.lock().unwrap().insert(fid, missing);
        sent.lock().unwrap().insert(fid, bytes);
        if missing == 0 {
            tasks.push((fid, size, -1));
        }
    }
    let tasks = Arc::new(tasks);
    let next = Arc::new(AtomicUsize::new(0));
    let budget = Arc::new(tokio::sync::Semaphore::new(MAX_INFLIGHT_BYTES));
    let first_err: Arc<Mutex<Option<SendError>>> = Arc::default();
    let sources = Arc::new(sources);
    let ctx = Arc::new(ctx);
    let progress = o.on_progress.clone();
    let complete = {
        let sh = sh.clone();
        let sid = sid.clone();
        let sources = sources.clone();
        move |fid: u32| {
            let sh = sh.clone();
            let sid = sid.clone();
            let sources = sources.clone();
            async move {
                match sh.call("POST", &format!("complete/{sid}/{fid}"), Bytes::new(), None, fin_timeout).await {
                    Err(SendError::Http(422, c)) if c == "integrity" => Err(SendError::SourceChanged(sources.iter().find(|s| s.file_id == fid).map_or(format!("file {fid}"), |s| s.path.clone()))),
                    r => r.map(|_| ()),
                }
            }
        }
    };
    let concurrency = o.concurrency.unwrap_or(DEFAULT_CONCURRENCY).max(1).min(tasks.len().max(1));
    let mut set = tokio::task::JoinSet::new();
    for _ in 0..concurrency {
        let (sh, tasks, next, budget, first_err, sources, ctx, sid, remaining, sent, progress, complete) =
            (sh.clone(), tasks.clone(), next.clone(), budget.clone(), first_err.clone(), sources.clone(), ctx.clone(), sid.clone(), remaining.clone(), sent.clone(), progress.clone(), complete.clone());
        set.spawn(async move {
            loop {
                if sh.aborted() || first_err.lock().unwrap().is_some() {
                    return;
                }
                let i = next.fetch_add(1, Ordering::SeqCst);
                let Some(&(fid, size, index)) = tasks.get(i) else { return };
                let step = async {
                    if index < 0 {
                        complete(fid).await?;
                        if let Some(p) = &progress {
                            p(&sid, fid, size, size);
                        }
                        return Ok(());
                    }
                    let src = sources.iter().find(|s| s.file_id == fid).cloned().ok_or_else(|| SendError::Protocol(format!("no source for file {fid}")))?;
                    let len = (CHUNK_SIZE as u64).min(size - index as u64 * CHUNK_SIZE as u64) as u32;
                    let _permit = budget.acquire_many(len.max(1)).await.map_err(|_| SendError::Aborted)?;
                    if sh.aborted() {
                        return Err(SendError::Aborted);
                    }
                    let pt = tokio::task::block_in_place(|| read_chunk(&src, index as u32, sh.opener.as_deref()))?;
                    let ct = chunk::seal_chunk(&ctx, &sid, fid, index as u32, &pt)?;
                    drop(pt);
                    sh.call("PUT", &format!("chunk/{sid}/{fid}/{index}"), Bytes::from(ct), Some("application/octet-stream"), timeout).await?;
                    drop(_permit);
                    let s = {
                        let mut m = sent.lock().unwrap();
                        let v = m.entry(fid).or_default();
                        *v += len as u64;
                        *v
                    };
                    if let Some(p) = &progress {
                        p(&sid, fid, s, size);
                    }
                    let left = {
                        let mut m = remaining.lock().unwrap();
                        let v = m.entry(fid).or_default();
                        *v -= 1;
                        *v
                    };
                    if left == 0 {
                        complete(fid).await?;
                    }
                    Ok::<(), SendError>(())
                };
                if let Err(e) = step.await {
                    let mut fe = first_err.lock().unwrap();
                    if fe.is_none() && !matches!(e, SendError::Aborted) {
                        *fe = Some(e);
                    }
                    sh.stop.store(true, Ordering::SeqCst);
                    return;
                }
            }
        });
    }
    while set.join_next().await.is_some() {}
    if let Some(e) = first_err.lock().unwrap().take() {
        return Err(e);
    }
    if sh.aborted() {
        return Err(SendError::Aborted);
    }

    // 3. finish
    let fin = sh.call("POST", &format!("finish/{sid}"), Bytes::new(), None, fin_timeout).await?;
    Ok(sh.lan.kind() == "held" && fin.json().ok().flatten().is_some_and(|j| j["held"] == true))
}

/// The canonical JSON of a parsed manifest (for callers holding a [`JVal`]).
pub fn manifest_text(m: &JVal) -> anyhow::Result<String> {
    chunk::serialize_manifest(m)
}
