//! Internet guest links (M5b), a port of `packages/core/src/links/{store,server}.ts`.
//!
//! The hub keeps every link as `<dir>/<id>/{link.json, manifest, f<i>}`, each file sealed under the
//! link key (`lanes::link_seal_chunk`). The key itself is never stored: `link.json` keeps its SHA-256 to
//! recognise it on uploads. Password (scrypt), expiry, download cap and revoke are enforced here.
//! Links made on members (M9b) arrive sealed in `.up-<id>` and go live once complete.
//!
//! Routes, served on the hub's loopback ingress (what a tunnel points at):
//!   GET  /l/<id>                         the page (the key stays in the URL fragment, never sent here)
//!   GET  /l/app.js, /l/app.css
//!   GET  /l/<id>/api/info                {needsPassword, allowUploads}
//!   POST /l/<id>/api/open                {password?} (+ X-Link-Key to send files back) -> {session, allowUploads}
//!   POST /l/<id>/api/key                 X-Link-Key: only to send files back (uploads)
//!   GET  /l/<id>/api/manifest            sealed manifest          (X-Link-Session)
//!   GET  /l/<id>/api/chunk/<f>/<n>       sealed chunk             (X-Link-Session)
//!   POST /l/<id>/api/offers              sealed offer JSON        (X-Link-Session; uploads only)
//!   GET  /l/<id>/api/offers/<oid>        {status, files}
//!   PUT  /l/<id>/api/offers/<oid>/<i>?offset=N   one sealed 4 MiB slice (offset a multiple of 4 MiB)

use crate::guest::{full, js_slice, GuestError, GuestUploads, Page, Req, Resp};
use crate::lanes::{link_chunk_count, link_open_chunk, link_seal_chunk, upload_key, LINK_CHUNK};
use base64::engine::general_purpose::{STANDARD as B64, URL_SAFE_NO_PAD as B64URL};
use base64::Engine as _;
use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::body::Incoming;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const DEFAULT_LINK_QUOTA_BYTES: u64 = 10 * 1024 * 1024 * 1024;
const MIN_LINK_TTL_MS: f64 = 3_600_000.0;
const MAX_LINK_TTL_MS: f64 = 30.0 * 24.0 * 3_600_000.0;
const DEFAULT_LINK_TTL_MS: f64 = 7.0 * 24.0 * 3_600_000.0;
pub const LINK_SESSION_MS: u64 = 3_600_000;
/// Open visitor sessions kept at most (the oldest go first); expired ones are dropped on each open.
const MAX_LINK_SESSIONS: usize = 5000;
const MAX_TRIES: usize = 5;
const TRY_WINDOW_MS: u64 = 600_000;
const MANIFEST_FILE: u32 = 0xffff_ffff;
const OFFER_FILE: u32 = 0xffff_fffe;
const UPLOAD_BASE: u32 = 0x8000_0000;
const UPLOAD_SALT_BYTES: usize = 16;
const MAX_OPEN_JSON: usize = 4096;
const MAX_SEALED_OFFER: usize = 2 * 1024 * 1024 + 16;
/// Upload offer keys kept (oldest dropped first); far above what pending offers can be.
const MAX_OFFER_KEYS: usize = 1000;
/// Sessions that presented the link key (for sending back), at most; the oldest go first.
const MAX_SESSION_KEYS: usize = 1000;
const SCRYPT_LOG_N: u8 = 15;

/// An HTTP error with a code ({error: code}).
#[derive(Debug, Clone)]
pub struct LinkError {
    pub status: u16,
    pub code: String,
}

impl LinkError {
    pub fn new(status: u16, code: &str) -> LinkError {
        LinkError { status, code: code.into() }
    }
}

impl std::fmt::Display for LinkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.code)
    }
}

impl std::error::Error for LinkError {}

fn not_found() -> LinkError {
    LinkError::new(404, "not-found")
}

fn internal<E>(_: E) -> LinkError {
    LinkError::new(500, "internal")
}

/// `[A-Za-z0-9_-]{22}`: a link id (16 random bytes, base64url).
pub fn id_ok(id: &str) -> bool {
    id.len() == 22 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn random(n: usize) -> Vec<u8> {
    let mut b = vec![0u8; n];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut b).expect("system random");
    b
}

pub fn new_link_id() -> String {
    B64URL.encode(random(16))
}

/// What the hub keeps to recognise the key (to check uploads), never the key itself.
pub fn key_hash(key: &[u8]) -> String {
    crate::identity::hex(ring::digest::digest(&ring::digest::SHA256, key).as_ref())
}

fn sealed_size(size: u64) -> u64 {
    size + 16 * link_chunk_count(size)
}

fn scrypt32(password: &str, salt: &[u8]) -> Vec<u8> {
    let params = scrypt::Params::new(SCRYPT_LOG_N, 8, 1, 32).expect("scrypt params");
    let mut out = vec![0u8; 32];
    scrypt::scrypt(password.as_bytes(), salt, &params, &mut out).expect("scrypt");
    out
}

/// A finite number that is a whole number (JavaScript's Number.isInteger).
fn is_int(n: f64) -> bool {
    n.is_finite() && n.fract() == 0.0
}

fn is_safe_int(n: f64) -> bool {
    is_int(n) && n.abs() <= 9_007_199_254_740_991.0
}

fn js_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn basename(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// A file for a link: a path, or a reference the app opens.
#[derive(Clone)]
pub struct LinkFile {
    pub path: PathBuf,
    pub name: String,
    pub opener: Option<Arc<dyn crate::sender::RefOpener>>,
}

impl From<PathBuf> for LinkFile {
    fn from(path: PathBuf) -> LinkFile {
        LinkFile { name: basename(&path), path, opener: None }
    }
}

impl LinkFile {
    fn open(&self) -> std::io::Result<Arc<(std::fs::File, f64)>> {
        match &self.opener {
            Some(o) => o.open(&self.path.to_string_lossy()),
            None => Ok(Arc::new((std::fs::File::open(&self.path)?, 0.0))),
        }
    }

    fn metadata(&self) -> std::io::Result<std::fs::Metadata> {
        match &self.opener {
            Some(_) => self.open()?.0.metadata(),
            None => std::fs::metadata(&self.path),
        }
    }
}

/// What the owner asks for: files sealed into a new link.
#[derive(Default)]
pub struct LinkCreate {
    pub files: Vec<LinkFile>,
    pub text: Option<String>,
    pub expires_in_ms: Option<f64>,
    pub password: Option<String>,
    pub max_downloads: Option<f64>,
    pub allow_uploads: bool,
    /// With allow_uploads: accept every send without asking.
    pub auto_accept: bool,
}

/// What a member sends to start uploading a link it sealed itself (M9b).
pub struct LinkImport {
    pub id: String,
    pub key_hash: String,
    pub label: String,
    pub expires_in_ms: f64,
    pub files: Vec<f64>,
    /// The sealed manifest.
    pub manifest: Vec<u8>,
    /// scrypt record made on the member: the password itself never leaves it.
    pub password: Option<(String, String)>,
    pub max_downloads: Option<f64>,
}

/// The visitor's opened link.
pub struct Opened {
    pub session: String,
    pub allow_uploads: bool,
    pub key_hash: String,
}

struct Sessions {
    by_token: HashMap<String, (String, u64, u64)>,
    seq: u64,
}

pub struct LinkStore {
    dir: PathBuf,
    quota: u64,
    now: Box<dyn Fn() -> u64 + Send + Sync>,
    sessions: Mutex<Sessions>,
    tries: Mutex<HashMap<String, Vec<u64>>>,
    /// One open() at a time per link: the download cap is check-then-write.
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

fn meta_u64(m: &Value, k: &str) -> u64 {
    m.get(k).and_then(Value::as_f64).unwrap_or(0.0) as u64
}

fn meta_f64(m: &Value, k: &str) -> f64 {
    m.get(k).and_then(Value::as_f64).unwrap_or(0.0)
}

/// The file sizes in a link.json.
fn meta_sizes(m: &Value) -> Vec<u64> {
    m.get("files").and_then(Value::as_array).map(|a| a.iter().map(|f| f.get("size").and_then(Value::as_f64).unwrap_or(0.0) as u64).collect()).unwrap_or_default()
}

fn read_meta(p: &Path) -> Option<Value> {
    let m: Value = serde_json::from_slice(&std::fs::read(p).ok()?).ok()?;
    m.is_object().then_some(m)
}

/// The list entry for a link.json.
fn info_of(m: &Value) -> Value {
    let mut o = Map::new();
    for k in ["id", "label", "createdAt", "expiresAt"] {
        o.insert(k.into(), m.get(k).cloned().unwrap_or(Value::Null));
    }
    o.insert("files".into(), json!(meta_sizes(m).len()));
    for k in ["bytes", "downloads"] {
        o.insert(k.into(), m.get(k).cloned().unwrap_or(Value::Null));
    }
    o.insert("hasPassword".into(), json!(m.get("password").is_some_and(|p| !p.is_null())));
    o.insert("allowUploads".into(), m.get("allowUploads").cloned().unwrap_or(Value::Null));
    if m.get("autoAccept").and_then(Value::as_bool) == Some(true) {
        o.insert("autoAccept".into(), json!(true));
    }
    for k in ["maxDownloads", "owner"] {
        if let Some(v) = m.get(k) {
            o.insert(k.into(), v.clone());
        }
    }
    Value::Object(o)
}

fn write_meta(dir: &Path, m: &Value) -> std::io::Result<()> {
    let tmp = dir.join(format!("link.json.{}", crate::identity::hex(&random(4))));
    let mut f = open_600(&tmp)?;
    f.write_all(m.to_string().as_bytes())?;
    drop(f);
    std::fs::rename(&tmp, dir.join("link.json"))
}

fn open_600(p: &Path) -> std::io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(p)
}

fn mkdir_700(p: &Path) -> std::io::Result<()> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(p)
}

/// Seals `src` (`size` bytes) as file `i` of the link into `dest`; a file that changed meanwhile is refused.
fn seal_file(key: &[u8], id: &str, i: u32, src: &LinkFile, size: u64, dest: &Path) -> Result<(), LinkError> {
    let mut out = std::io::BufWriter::new(open_600(dest).map_err(internal)?);
    let opened = src.open().map_err(internal)?;
    let inp = &opened.0;
    // by position: a reference's descriptor is shared and may not start at 0
    let read = |buf: &mut [u8], at: u64| std::os::unix::fs::FileExt::read_exact_at(inp, buf, at).map_err(|_| LinkError::new(409, "file-changed"));
    let n = link_chunk_count(size);
    let mut buf = vec![0u8; LINK_CHUNK as usize];
    for idx in 0..n - 1 {
        read(&mut buf, idx * LINK_CHUNK)?;
        out.write_all(&link_seal_chunk(key, id, i, idx, false, &buf).map_err(internal)?).map_err(internal)?;
    }
    let want = size - (n - 1) * LINK_CHUNK;
    let mut rest = vec![0u8; want as usize];
    read(&mut rest, size - want)?;
    if inp.metadata().map_err(internal)?.len() != size {
        return Err(LinkError::new(409, "file-changed"));
    }
    out.write_all(&link_seal_chunk(key, id, i, n - 1, true, &rest).map_err(internal)?).map_err(internal)?;
    out.flush().map_err(internal)
}

fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, LinkError> + Send + 'static) -> impl std::future::Future<Output = Result<T, LinkError>> {
    async move { tokio::task::spawn_blocking(f).await.map_err(internal)? }
}

impl LinkStore {
    pub fn new(dir: PathBuf, quota: Option<u64>, now: Option<Box<dyn Fn() -> u64 + Send + Sync>>) -> Arc<LinkStore> {
        Arc::new(LinkStore {
            dir,
            quota: quota.unwrap_or(DEFAULT_LINK_QUOTA_BYTES),
            now: now.unwrap_or_else(|| Box::new(crate::guest::now_ms)),
            sessions: Mutex::new(Sessions { by_token: HashMap::new(), seq: 0 }),
            tries: Mutex::new(HashMap::new()),
            locks: Mutex::new(HashMap::new()),
        })
    }

    fn now(&self) -> u64 {
        (self.now)()
    }

    fn path(&self, id: &str) -> Result<PathBuf, LinkError> {
        if !id_ok(id) {
            return Err(not_found());
        }
        Ok(self.dir.join(id))
    }

    fn up_dir(&self, id: &str) -> Result<PathBuf, LinkError> {
        if !id_ok(id) {
            return Err(not_found());
        }
        Ok(self.dir.join(format!(".up-{id}")))
    }

    /// A live link's link.json: 404 if there is none, 410 once expired.
    fn meta(&self, id: &str) -> Result<Value, LinkError> {
        let m = read_meta(&self.path(id)?.join("link.json")).ok_or_else(not_found)?;
        if self.now() as f64 >= meta_f64(&m, "expiresAt") {
            return Err(LinkError::new(410, "expired"));
        }
        Ok(m)
    }

    fn names(&self) -> Vec<String> {
        std::fs::read_dir(&self.dir).map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default()
    }

    fn used(&self) -> u64 {
        let mut n: u64 = self.list_sync().iter().map(|l| meta_u64(l, "bytes")).sum();
        // uploads from members still in progress hold their space too
        for d in self.names() {
            if d.starts_with(".up-") {
                if let Some(m) = read_meta(&self.dir.join(&d).join("link.json")) {
                    n += meta_u64(&m, "bytes");
                }
            }
        }
        n
    }

    /// Seals the files into a new link; returns its id, key (not kept) and expiry.
    pub async fn create(self: &Arc<Self>, c: LinkCreate) -> Result<(String, Vec<u8>, u64), LinkError> {
        let me = self.clone();
        blocking(move || me.create_sync(c)).await
    }

    fn create_sync(&self, c: LinkCreate) -> Result<(String, Vec<u8>, u64), LinkError> {
        let ttl = c.expires_in_ms.unwrap_or(DEFAULT_LINK_TTL_MS);
        if !ttl.is_finite() || !(MIN_LINK_TTL_MS..=MAX_LINK_TTL_MS).contains(&ttl) {
            return Err(LinkError::new(400, "bad-expiry"));
        }
        if let Some(m) = c.max_downloads {
            if !is_int(m) || !(1.0..=1000.0).contains(&m) {
                return Err(LinkError::new(400, "bad-max-downloads"));
            }
        }
        let text = c.text.filter(|t| !t.is_empty());
        if c.files.is_empty() && text.is_none() {
            return Err(LinkError::new(400, "empty"));
        }
        let mut sizes = Vec::new();
        for p in &c.files {
            let st = p.metadata().map_err(|e| LinkError::new(500, &format!("{e}")))?;
            sizes.push((st.is_file(), st.len()));
        }
        if sizes.iter().any(|(f, _)| !f) {
            return Err(LinkError::new(400, "not-a-file"));
        }
        let sizes: Vec<u64> = sizes.into_iter().map(|(_, n)| n).collect();
        let bytes: u64 = sizes.iter().map(|&s| sealed_size(s)).sum();
        if bytes > self.quota.saturating_sub(self.used()) {
            return Err(LinkError::new(507, "quota"));
        }
        let id = new_link_id();
        let key = random(32);
        let now = self.now();
        let tmp = self.dir.join(format!(".new-{id}"));
        mkdir_700(&tmp).map_err(internal)?;
        let made = (|| -> Result<(), LinkError> {
            let mut manifest = Map::new();
            manifest.insert("v".into(), json!(1));
            manifest.insert("files".into(), Value::Array(c.files.iter().zip(&sizes).map(|(p, s)| json!({ "name": p.name, "size": s })).collect()));
            if let Some(t) = &text {
                manifest.insert("text".into(), json!(t));
            }
            let sealed = link_seal_chunk(&key, &id, MANIFEST_FILE, 0, true, Value::Object(manifest).to_string().as_bytes()).map_err(internal)?;
            std::fs::write(tmp.join("manifest"), sealed).map_err(internal)?;
            for (i, p) in c.files.iter().enumerate() {
                seal_file(&key, &id, i as u32, p, sizes[i], &tmp.join(format!("f{i}")))?;
            }
            let label = match c.files.first() {
                Some(f) => format!("{}{}", f.name, if c.files.len() > 1 { format!(" +{}", c.files.len() - 1) } else { String::new() }),
                None => "message".into(),
            };
            let mut m = Map::new();
            m.insert("v".into(), json!(1));
            m.insert("id".into(), json!(id));
            m.insert("label".into(), json!(label));
            m.insert("createdAt".into(), json!(now));
            m.insert("expiresAt".into(), json!(now + ttl as u64));
            m.insert("keyHash".into(), json!(key_hash(&key)));
            m.insert("files".into(), Value::Array(sizes.iter().map(|s| json!({ "size": s })).collect()));
            m.insert("bytes".into(), json!(bytes));
            m.insert("downloads".into(), json!(0));
            m.insert("allowUploads".into(), json!(c.allow_uploads));
            if c.allow_uploads && c.auto_accept {
                m.insert("autoAccept".into(), json!(true));
            }
            if let Some(n) = c.max_downloads {
                m.insert("maxDownloads".into(), json!(n as u64));
            }
            if let Some(pw) = c.password.as_deref().filter(|p| !p.is_empty()) {
                let salt = random(16);
                m.insert("password".into(), json!({ "salt": B64.encode(&salt), "hash": B64.encode(scrypt32(pw, &salt)) }));
            }
            write_meta(&tmp, &Value::Object(m)).map_err(internal)?;
            std::fs::rename(&tmp, self.dir.join(&id)).map_err(internal)
        })();
        if let Err(e) = made {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(e);
        }
        Ok((id, key, now + ttl as u64))
    }

    fn list_sync(&self) -> Vec<Value> {
        self.names().into_iter().filter(|n| id_ok(n)).filter_map(|n| read_meta(&self.dir.join(n).join("link.json"))).collect()
    }

    /// Every stored link, newest first (expired ones too, until prune()).
    pub fn list(&self) -> Vec<Value> {
        let mut out: Vec<Value> = self.list_sync().iter().map(info_of).collect();
        out.sort_by(|a, b| meta_f64(b, "createdAt").partial_cmp(&meta_f64(a, "createdAt")).unwrap_or(std::cmp::Ordering::Equal));
        out
    }

    /// The link's meta as stored, with its sealed manifest (a member's own sealed link reads it to upload it).
    pub fn raw_meta(&self, id: &str) -> Result<(Value, Vec<u8>), LinkError> {
        let m = self.meta(id)?;
        let manifest = std::fs::read(self.path(id)?.join("manifest")).map_err(internal)?;
        Ok((m, manifest))
    }

    /// A sealed file of a link as stored: `f<i>`.
    pub fn sealed_path(&self, id: &str, i: usize) -> Result<PathBuf, LinkError> {
        Ok(self.path(id)?.join(format!("f{i}")))
    }

    // ---- links made on members (M9b): uploaded sealed, stored here under the member as owner ----

    fn up_meta(&self, owner: &str, id: &str) -> Result<Value, LinkError> {
        let m = read_meta(&self.up_dir(id)?.join("link.json")).ok_or_else(not_found)?;
        if m.get("owner").and_then(Value::as_str) != Some(owner) {
            return Err(not_found());
        }
        Ok(m)
    }

    /// Starts a member's upload of a link it sealed: checks the quota and keeps the meta and manifest.
    pub fn import_begin(&self, owner: &str, x: &LinkImport) -> Result<(), LinkError> {
        let bad = || LinkError::new(400, "bad-request");
        if !id_ok(&x.id) || x.key_hash.len() != 64 || !x.key_hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
            return Err(bad());
        }
        if !x.expires_in_ms.is_finite() || !(MIN_LINK_TTL_MS..=MAX_LINK_TTL_MS).contains(&x.expires_in_ms) {
            return Err(LinkError::new(400, "bad-expiry"));
        }
        if let Some(m) = x.max_downloads {
            if !is_int(m) || !(1.0..=1000.0).contains(&m) {
                return Err(LinkError::new(400, "bad-max-downloads"));
            }
        }
        if x.files.len() > 1000 || x.files.iter().any(|&f| !is_safe_int(f) || f < 0.0) || x.manifest.len() > 1024 * 1024 {
            return Err(bad());
        }
        if let Some((salt, hash)) = &x.password {
            if js_len(salt) > 64 || js_len(hash) > 128 {
                return Err(bad());
            }
        }
        let bytes: u64 = x.files.iter().map(|&f| sealed_size(f as u64)).sum();
        if bytes > self.quota.saturating_sub(self.used()) {
            return Err(LinkError::new(507, "quota"));
        }
        if std::fs::metadata(self.dir.join(&x.id)).is_ok() {
            return Err(LinkError::new(409, "exists"));
        }
        let dir = self.up_dir(&x.id)?;
        let _ = std::fs::remove_dir_all(&dir);
        mkdir_700(&dir).map_err(internal)?;
        let now = self.now();
        let mut m = Map::new();
        m.insert("v".into(), json!(1));
        m.insert("id".into(), json!(x.id));
        m.insert("label".into(), json!(js_slice(&x.label, 200)));
        m.insert("createdAt".into(), json!(now));
        m.insert("expiresAt".into(), json!(now + x.expires_in_ms as u64));
        m.insert("keyHash".into(), json!(x.key_hash));
        m.insert("files".into(), Value::Array(x.files.iter().map(|&f| json!({ "size": f as u64 })).collect()));
        m.insert("bytes".into(), json!(bytes));
        m.insert("downloads".into(), json!(0));
        m.insert("allowUploads".into(), json!(false));
        m.insert("owner".into(), json!(owner));
        if let Some((salt, hash)) = &x.password {
            m.insert("password".into(), json!({ "salt": salt, "hash": hash }));
        }
        if let Some(n) = x.max_downloads {
            m.insert("maxDownloads".into(), json!(n as u64));
        }
        open_600(&dir.join("manifest")).and_then(|mut f| f.write_all(&x.manifest)).map_err(internal)?;
        for i in 0..x.files.len() {
            open_600(&dir.join(format!("f{i}"))).map_err(internal)?;
        }
        write_meta(&dir, &Value::Object(m)).map_err(internal)
    }

    /// Appends sealed bytes of file `i` at `offset` (which must be what is there); returns the new length.
    pub fn import_put(&self, owner: &str, id: &str, i: usize, offset: f64, data: &[u8]) -> Result<u64, LinkError> {
        let m = self.up_meta(owner, id)?;
        let Some(&size) = meta_sizes(&m).get(i) else { return Err(LinkError::new(400, "bad-request")) };
        if !is_safe_int(offset) {
            return Err(LinkError::new(400, "bad-request"));
        }
        let p = self.up_dir(id)?.join(format!("f{i}"));
        let have = std::fs::metadata(&p).map_err(internal)?.len();
        if offset != have as f64 {
            return Err(LinkError::new(409, &format!("have-{have}")));
        }
        if have + data.len() as u64 > sealed_size(size) {
            return Err(LinkError::new(400, "too-long"));
        }
        std::fs::OpenOptions::new().append(true).open(&p).and_then(|mut f| f.write_all(data)).map_err(internal)?;
        Ok(have + data.len() as u64)
    }

    /// Every file is complete: the link goes live.
    pub fn import_done(&self, owner: &str, id: &str) -> Result<(), LinkError> {
        let m = self.up_meta(owner, id)?;
        let dir = self.up_dir(id)?;
        for (i, size) in meta_sizes(&m).into_iter().enumerate() {
            if std::fs::metadata(dir.join(format!("f{i}"))).map_err(internal)?.len() != sealed_size(size) {
                return Err(LinkError::new(409, "incomplete"));
            }
        }
        std::fs::rename(&dir, self.dir.join(id)).map_err(internal)
    }

    /// A member's links on this hub.
    pub fn list_owned(&self, owner: &str) -> Vec<Value> {
        self.list().into_iter().filter(|l| l.get("owner").and_then(Value::as_str) == Some(owner)).collect()
    }

    /// A member removes one of its links (an upload in progress too).
    pub fn revoke_owned(&self, owner: &str, id: &str) -> Result<(), LinkError> {
        if self.up_meta(owner, id).is_ok() {
            let _ = std::fs::remove_dir_all(self.up_dir(id)?);
            return Ok(());
        }
        if !self.list_owned(owner).iter().any(|l| l.get("id").and_then(Value::as_str) == Some(id)) {
            return Err(not_found());
        }
        self.revoke(id)
    }

    pub fn revoke(&self, id: &str) -> Result<(), LinkError> {
        let _ = std::fs::remove_dir_all(self.path(id)?);
        self.sessions.lock().unwrap().by_token.retain(|_, s| s.0 != id);
        Ok(())
    }

    /// Deletes expired links and leftovers of interrupted creates.
    pub fn prune(&self) {
        let now = self.now();
        for n in self.names() {
            let p = self.dir.join(&n);
            match read_meta(&p.join("link.json")) {
                Some(m) => {
                    // an upload from a member not finished within a day is dropped
                    let stale = n.starts_with(".up-") && now as f64 - meta_f64(&m, "createdAt") > 86_400_000.0;
                    if stale || now as f64 >= meta_f64(&m, "expiresAt") {
                        let _ = std::fs::remove_dir_all(&p);
                    }
                }
                None => {
                    let _ = std::fs::remove_dir_all(&p).or_else(|_| std::fs::remove_file(&p));
                }
            }
        }
    }

    /// The visitor opens the link (password checked, one download counted); returns a session token.
    pub async fn open(self: &Arc<Self>, id: &str, password: Option<String>) -> Result<Opened, LinkError> {
        let lock = self.locks.lock().unwrap().entry(id.to_string()).or_default().clone();
        let _g = lock.lock().await;
        let me = self.clone();
        let id = id.to_string();
        blocking(move || me.open_sync(&id, password)).await
    }

    fn open_sync(&self, id: &str, password: Option<String>) -> Result<Opened, LinkError> {
        let mut m = self.meta(id)?;
        if let Some(pw) = m.get("password").filter(|p| p.is_object()).cloned() {
            let now = self.now();
            {
                let mut tries = self.tries.lock().unwrap();
                let t = tries.entry(id.to_string()).or_default();
                t.retain(|&x| now - x < TRY_WINDOW_MS);
                if t.len() >= MAX_TRIES {
                    return Err(LinkError::new(429, "throttled"));
                }
            }
            let Some(given) = password.filter(|p| !p.is_empty()) else { return Err(LinkError::new(401, "password")) };
            let field = |k: &str| B64.decode(pw.get(k).and_then(Value::as_str).unwrap_or("")).unwrap_or_default();
            let (want, salt) = (field("hash"), field("salt"));
            let got = scrypt32(&given, &salt);
            if want.len() != got.len() || want.iter().zip(&got).fold(0u8, |d, (a, b)| d | (a ^ b)) != 0 {
                if want.len() != got.len() {
                    return Err(LinkError::new(500, "internal")); // timingSafeEqual throws on a length mismatch
                }
                self.tries.lock().unwrap().entry(id.to_string()).or_default().push(now);
                return Err(LinkError::new(401, "bad-password"));
            }
        }
        let downloads = meta_f64(&m, "downloads");
        if let Some(max) = m.get("maxDownloads").and_then(Value::as_f64) {
            if downloads >= max {
                return Err(LinkError::new(410, "used-up"));
            }
        }
        m["downloads"] = json!(downloads as u64 + 1);
        write_meta(&self.path(id)?, &m).map_err(internal)?;
        let session = B64URL.encode(random(32));
        let now = self.now();
        let mut s = self.sessions.lock().unwrap();
        s.by_token.retain(|_, v| now <= v.1);
        while s.by_token.len() >= MAX_LINK_SESSIONS {
            let oldest = s.by_token.iter().min_by_key(|(_, v)| v.2).map(|(k, _)| k.clone()).expect("not empty");
            s.by_token.remove(&oldest);
        }
        s.seq += 1;
        let seq = s.seq;
        s.by_token.insert(session.clone(), (id.to_string(), now + LINK_SESSION_MS, seq));
        Ok(Opened { session, allow_uploads: m.get("allowUploads").and_then(Value::as_bool) == Some(true), key_hash: m.get("keyHash").and_then(Value::as_str).unwrap_or("").into() })
    }

    /// What the page needs before opening: a password prompt, a "send back" section.
    pub fn info(&self, id: &str) -> Result<Value, LinkError> {
        let m = self.meta(id)?;
        Ok(json!({ "needsPassword": m.get("password").is_some_and(|p| !p.is_null()), "allowUploads": m.get("allowUploads").cloned().unwrap_or(Value::Null) }))
    }

    /// Whether sends back skip the owner's question (false for a link that is gone).
    pub fn auto_accepts(&self, id: &str) -> bool {
        self.meta(id).ok().and_then(|m| m.get("autoAccept").and_then(Value::as_bool)) == Some(true)
    }

    pub fn needs_password(&self, id: &str) -> Result<bool, LinkError> {
        Ok(self.meta(id)?.get("password").is_some_and(|p| !p.is_null()))
    }

    /// Open sessions (tests).
    pub fn session_count(&self) -> usize {
        self.sessions.lock().unwrap().by_token.len()
    }

    fn check(&self, id: &str, session: &str) -> Result<Value, LinkError> {
        let ok = self.sessions.lock().unwrap().by_token.get(session).is_some_and(|s| s.0 == id && self.now() <= s.1);
        if !ok {
            return Err(LinkError::new(401, "session"));
        }
        self.meta(id)
    }

    pub fn manifest(&self, id: &str, session: &str) -> Result<Vec<u8>, LinkError> {
        self.check(id, session)?;
        std::fs::read(self.path(id)?.join("manifest")).map_err(|_| not_found())
    }

    pub fn chunk(&self, id: &str, session: &str, file: f64, chunk: f64) -> Result<Vec<u8>, LinkError> {
        let m = self.check(id, session)?;
        let sizes = meta_sizes(&m);
        let f = if is_int(file) && file >= 0.0 { sizes.get(file as usize).copied() } else { None };
        let n = f.map(link_chunk_count).unwrap_or(0);
        let Some(size) = f.filter(|_| is_int(chunk) && chunk >= 0.0 && (chunk as u64) < n) else { return Err(not_found()) };
        let c = chunk as u64;
        let start = c * (LINK_CHUNK + 16);
        let len = if c < n - 1 { LINK_CHUNK + 16 } else { size - c * LINK_CHUNK + 16 };
        let mut fh = std::fs::File::open(self.path(id)?.join(format!("f{}", file as u64))).map_err(|_| not_found())?;
        std::io::Seek::seek(&mut fh, std::io::SeekFrom::Start(start)).map_err(|_| not_found())?;
        let mut buf = vec![0u8; len as usize];
        fh.read_exact(&mut buf).map_err(|_| not_found())?;
        Ok(buf)
    }

    /// The upload check for a session (the link must allow uploads); returns the key hash to verify the presented key.
    pub fn upload_key_hash(&self, id: &str, session: &str) -> Result<String, LinkError> {
        let m = self.check(id, session)?;
        if m.get("allowUploads").and_then(Value::as_bool) != Some(true) {
            return Err(LinkError::new(403, "no-uploads"));
        }
        Ok(m.get("keyHash").and_then(Value::as_str).unwrap_or("").into())
    }
}

// ---- routes ---------------------------------------------------------------------------------------

/// Insertion-ordered map with a cap: the oldest entries go first.
struct Capped {
    map: HashMap<String, (Vec<u8>, u64)>,
    seq: u64,
    cap: usize,
}

impl Capped {
    fn new(cap: usize) -> Capped {
        Capped { map: HashMap::new(), seq: 0, cap }
    }

    fn set(&mut self, k: String, v: Vec<u8>) {
        self.seq += 1;
        self.map.insert(k, (v, self.seq));
        while self.map.len() > self.cap {
            let oldest = self.map.iter().min_by_key(|(_, v)| v.1).map(|(k, _)| k.clone()).expect("not empty");
            self.map.remove(&oldest);
        }
    }

    fn get(&self, k: &str) -> Option<Vec<u8>> {
        self.map.get(k).map(|v| v.0.clone())
    }
}

pub type UploadsFor = Arc<dyn Fn(&str) -> Option<Arc<GuestUploads>> + Send + Sync>;

pub struct LinkHandler {
    store: Arc<LinkStore>,
    uploads: UploadsFor,
    page: Page,
    /// Upload keys presented by open sessions (memory only: never on disk).
    keys: Mutex<Capped>,
    /// Each upload offer's own key (derived from the link key and the offer's salt), by offer id.
    offer_keys: Mutex<Capped>,
}

enum Fail {
    Link(LinkError),
    Guest(GuestError),
    Crypto,
}

impl From<LinkError> for Fail {
    fn from(e: LinkError) -> Fail {
        Fail::Link(e)
    }
}

impl From<GuestError> for Fail {
    fn from(e: GuestError) -> Fail {
        Fail::Guest(e)
    }
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn header<'a>(req: &'a Req, k: &str) -> Option<&'a str> {
    req.headers().get(k).and_then(|v| v.to_str().ok())
}

async fn read_body(body: Incoming, max: usize) -> Result<Vec<u8>, LinkError> {
    let mut body = body;
    let mut out = Vec::new();
    while let Some(fr) = body.frame().await {
        let fr = fr.map_err(|_| LinkError::new(400, "bad-request"))?;
        if let Ok(c) = fr.into_data() {
            if out.len() + c.len() > max {
                return Err(LinkError::new(413, "too-large"));
            }
            out.extend_from_slice(&c);
        }
    }
    Ok(out)
}

fn reply(hsts: bool, status: u16, body: impl Into<Bytes>, ctype: &str, close: bool) -> Resp {
    let b: Bytes = body.into();
    let mut r = hyper::Response::builder()
        .status(status)
        .header("cache-control", "no-store")
        .header("x-content-type-options", "nosniff")
        .header("referrer-policy", "no-referrer")
        .header("content-security-policy", "default-src 'self'; img-src 'self' data: blob:; style-src 'self'; script-src 'self'; frame-ancestors 'none'");
    if hsts {
        r = r.header("strict-transport-security", "max-age=31536000");
    }
    r = r.header("content-type", ctype).header("content-length", b.len());
    if close {
        r = r.header("connection", "close");
    }
    r.body(full(b)).unwrap()
}

fn js_number(s: Option<&String>) -> f64 {
    let Some(s) = s else { return 0.0 }; // Number(null)
    let t = s.trim();
    if t.is_empty() {
        return 0.0;
    }
    t.parse::<f64>().ok().filter(|_| t.bytes().all(|b| b.is_ascii_digit() || b"+-.eE".contains(&b))).unwrap_or(f64::NAN)
}

impl LinkHandler {
    pub fn new(store: Arc<LinkStore>, uploads: UploadsFor, page: Page) -> Arc<LinkHandler> {
        Arc::new(LinkHandler { store, uploads, page, keys: Mutex::new(Capped::new(MAX_SESSION_KEYS)), offer_keys: Mutex::new(Capped::new(MAX_OFFER_KEYS)) })
    }

    /// Serves /l/…; anything else comes back to the caller (which 404s it).
    pub async fn handle(self: &Arc<Self>, req: Req) -> Result<Resp, Req> {
        if !req.uri().path().starts_with("/l/") {
            return Err(req);
        }
        let hsts = header(&req, "x-forwarded-proto") == Some("https");
        Ok(match self.route(req, hsts).await {
            Ok(r) => r,
            Err(f) => {
                let (status, body) = match f {
                    Fail::Link(e) => (e.status, json!({ "error": e.code })),
                    Fail::Guest(e) => {
                        let mut o = Map::new();
                        o.insert("error".into(), json!(e.code));
                        o.extend(e.extra);
                        (e.status, Value::Object(o))
                    }
                    Fail::Crypto => (400, json!({ "error": "bad-chunk" })),
                };
                reply(hsts, status, body.to_string(), "application/json; charset=utf-8", status == 413)
            }
        })
    }

    async fn route(&self, req: Req, hsts: bool) -> Result<Resp, Fail> {
        let send = |status: u16, body: Bytes, ctype: &str| reply(hsts, status, body, ctype, false);
        let json = |status: u16, v: Value| reply(hsts, status, v.to_string(), "application/json; charset=utf-8", false);
        let path = req.uri().path().to_string();
        let seg: Vec<&str> = path.split('/').skip(2).collect(); // after "/l"
        let q = crate::localsend::query(req.uri().query());
        let method = req.method().as_str().to_string();
        let page = &self.page;
        if method == "GET" && seg.len() == 1 && seg[0] == "app.js" {
            return Ok(send(200, page.js.into(), "text/javascript; charset=utf-8"));
        }
        if method == "GET" && seg.len() == 1 && seg[0] == "app.css" {
            return Ok(send(200, page.css.into(), "text/css; charset=utf-8"));
        }
        let id = seg.first().copied().unwrap_or("").to_string();
        if !id_ok(&id) {
            return Ok(json(404, json!({ "error": "not-found" })));
        }
        if method == "GET" && seg.len() == 1 {
            return Ok(send(200, page.html.into(), "text/html; charset=utf-8"));
        }
        if seg.get(1) != Some(&"api") {
            return Ok(json(404, json!({ "error": "not-found" })));
        }
        let api: Vec<String> = seg[2..].iter().map(|s| s.to_string()).collect();
        let api: Vec<&str> = api.iter().map(String::as_str).collect();
        if method == "GET" && api == ["info"] {
            return Ok(json(200, self.store.info(&id)?));
        }
        let link_key = header(&req, "x-link-key").map(str::to_string);
        if method == "POST" && api == ["open"] {
            let raw = read_body(req.into_body(), MAX_OPEN_JSON).await?;
            let mut password = None;
            if !raw.is_empty() {
                match serde_json::from_slice::<Value>(&raw) {
                    Ok(b) => password = b.get("password").and_then(Value::as_str).map(str::to_string),
                    Err(_) => return Ok(json(400, json!({ "error": "bad-request" }))),
                }
            }
            let r = self.store.open(&id, password).await?;
            if let (Some(k), true) = (link_key, r.allow_uploads) {
                let key = B64URL.decode(k.trim_end_matches('=')).unwrap_or_default();
                if key.len() == 32 && key_hash(&key) == r.key_hash {
                    self.keys.lock().unwrap().set(r.session.clone(), key);
                }
            }
            let has = self.keys.lock().unwrap().get(&r.session).is_some();
            return Ok(json(200, json!({ "session": r.session, "allowUploads": r.allow_uploads && has })));
        }
        let Some(session) = header(&req, "x-link-session").map(str::to_string) else { return Ok(json(401, json!({ "error": "session" }))) };
        if method == "POST" && api == ["key"] {
            // Only to send files back: downloads never hand the key to the hub.
            let kh = self.store.upload_key_hash(&id, &session)?;
            let key = link_key.map(|k| B64URL.decode(k.trim_end_matches('=')).unwrap_or_default()).unwrap_or_default();
            if key.len() != 32 || key_hash(&key) != kh {
                return Ok(json(403, json!({ "error": "bad-key" })));
            }
            self.keys.lock().unwrap().set(session, key);
            return Ok(json(200, json!({ "ok": true })));
        }
        if method == "GET" && api == ["manifest"] {
            return Ok(send(200, self.store.manifest(&id, &session)?.into(), "application/octet-stream"));
        }
        if method == "GET" && api.len() == 3 && api[0] == "chunk" && digits(api[1]) && digits(api[2]) {
            let (f, c) = (api[1].parse::<f64>().unwrap_or(f64::INFINITY), api[2].parse::<f64>().unwrap_or(f64::INFINITY));
            return Ok(send(200, self.store.chunk(&id, &session, f, c)?.into(), "application/octet-stream"));
        }
        if api.first() != Some(&"offers") {
            return Ok(json(404, json!({ "error": "not-found" })));
        }
        // Uploads: the session must have presented the right key, and the link must still allow them.
        self.store.upload_key_hash(&id, &session)?;
        let key = self.keys.lock().unwrap().get(&session);
        let uploads = (self.uploads)(&id);
        let Some(key) = key else { return Ok(json(403, json!({ "error": "no-key" }))) };
        let Some(uploads) = uploads else { return Ok(json(503, json!({ "error": "unavailable" }))) };
        if method == "POST" && api.len() == 1 {
            // Each offer brings its own salt: its offer and slices are sealed with a key of their own.
            let salt = header(&req, "x-upload-salt").map(|s| B64URL.decode(s.trim_end_matches('=')).unwrap_or_default()).unwrap_or_default();
            if salt.len() != UPLOAD_SALT_BYTES {
                return Ok(json(400, json!({ "error": "no-salt" })));
            }
            let up_key = upload_key(&key, &id, &salt).map_err(|_| Fail::Crypto)?;
            let sealed = read_body(req.into_body(), MAX_SEALED_OFFER).await?;
            let plain = link_open_chunk(&up_key, &id, OFFER_FILE, 0, true, &sealed).map_err(|_| Fail::Crypto)?;
            let Ok(offer) = serde_json::from_slice::<Value>(&plain) else { return Ok(json(400, json!({ "error": "bad-offer" }))) };
            let made = uploads.offer(&offer)?;
            if let Some(oid) = made.get("id").and_then(Value::as_str) {
                self.offer_keys.lock().unwrap().set(oid.to_string(), up_key);
            }
            return Ok(json(201, made));
        }
        if method == "GET" && api.len() == 2 {
            return Ok(json(200, uploads.status(api[1])?));
        }
        if method == "PUT" && api.len() == 3 && digits(api[2]) {
            let i = api[2].parse::<f64>().unwrap_or(f64::INFINITY);
            let offset = js_number(q.get("offset"));
            if !is_safe_int(offset) || offset < 0.0 || offset % LINK_CHUNK as f64 != 0.0 {
                return Ok(json(400, json!({ "error": "bad-request" })));
            }
            let st = uploads.status(api[1])?;
            let file = st.get("files").and_then(Value::as_array).and_then(|a| if is_int(i) { a.get(i as usize) } else { None }).cloned();
            let Some(file) = file else { return Ok(json(404, json!({ "error": "not-found" }))) };
            let size = file.get("size").and_then(Value::as_f64).unwrap_or(0.0);
            let sealed = read_body(req.into_body(), LINK_CHUNK as usize + 16).await?;
            let last = offset + sealed.len().saturating_sub(16) as f64 >= size;
            let Some(up_key) = self.offer_keys.lock().unwrap().get(api[1]) else { return Ok(json(403, json!({ "error": "no-key" }))) };
            let plain = link_open_chunk(&up_key, &id, UPLOAD_BASE + i as u32, offset as u64 / LINK_CHUNK, last, &sealed).map_err(|_| Fail::Crypto)?;
            let received = uploads.write_bytes(api[1], Some(i as usize), offset as u64, plain).await?;
            return Ok(json(200, json!({ "received": received })));
        }
        Ok(json(404, json!({ "error": "not-found" })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_sizes() {
        assert!(id_ok(&new_link_id()));
        assert!(!id_ok("short") && !id_ok("aaaaaaaaaaaaaaaaaaaaa/"));
        assert_eq!(sealed_size(0), 16);
        assert_eq!(sealed_size(LINK_CHUNK + 1), LINK_CHUNK + 1 + 32);
        assert_eq!(key_hash(&[0u8; 32]).len(), 64);
    }
}
