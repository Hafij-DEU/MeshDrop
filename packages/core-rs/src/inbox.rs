//! The receiving inbox of `inbox.ts`, with the same files on disk, so a partial session started by
//! one engine resumes in the other:
//!
//! `<root>/.meshdrop-partial/<sessionId>/{state.json, progress.log, <fileId>.part}`
//! - state.json: `{"manifest":…,"ctxExport":"…","tops":{…}}` (key material: mode 0600).
//! - progress.log: one fsynced JSON line per event: `{"c":[fileId,index]}` chunk durable,
//!   `{"p":[fileId,"rel"]}` about to link/rename, `{"d":[fileId,"rel"]}` finalized, `{"x":fileId}` reset.
//! - Tombstones of delivered sessions: `<root>/.meshdrop-partial/.finished/<sessionId>.json`.
//!
//! A chunk is recorded only after its bytes are fsynced. Finalizing is crash-safe (record "p", link,
//! record "d", unlink the part). Paths from the manifest are untrusted: every one is sanitized, and
//! nothing follows a symlink or lands outside the root.

use crate::canonical::{self, JVal};
use crate::chunk::{self, CHUNK_SIZE};
use crate::sanitize::{safe_rel_path, unique_by, unique_name};
use ring::digest::{Context as Sha, SHA256};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

pub const PARTIAL_DIR: &str = ".meshdrop-partial";
const FINISHED_DIR: &str = ".finished";
const FINISHED_TTL: Duration = Duration::from_secs(7 * 24 * 3600);
const PARTIAL_TTL: Duration = Duration::from_secs(30 * 24 * 3600);
const LOG: &str = "progress.log";
const LOG_SLACK: usize = 4;
const LOG_MIN_LINES: usize = 1024;
const HASH_BUF: usize = 1024 * 1024;

/// The inbox errors of `inbox.ts`; the receiver API maps each to its status.
#[derive(Debug)]
pub enum InboxError {
    UnsafePath(String),
    Integrity(String),
    ChunkRange(String),
    UnknownSession,
    Incomplete(String),
    Io(io::Error),
}

impl std::fmt::Display for InboxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            InboxError::UnsafePath(m) | InboxError::Integrity(m) | InboxError::ChunkRange(m) | InboxError::Incomplete(m) => f.write_str(m),
            InboxError::UnknownSession => f.write_str("unknown session"),
            InboxError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for InboxError {}

impl From<io::Error> for InboxError {
    fn from(e: io::Error) -> Self {
        InboxError::Io(e)
    }
}

pub type Result<T> = std::result::Result<T, InboxError>;

fn session_id_ok(s: &str) -> bool {
    s.len() == 22 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// safeRelPath plus: non-empty, never inside the partial area.
fn inbox_rel_parts(p: &[u16]) -> Result<Vec<String>> {
    let rel = safe_rel_path(p).map_err(|e| InboxError::UnsafePath(e.to_string()))?;
    if rel.is_empty() {
        return Err(InboxError::UnsafePath("empty path".into()));
    }
    let parts: Vec<String> = rel.split('/').map(String::from).collect();
    if parts[0].to_lowercase() == PARTIAL_DIR {
        return Err(InboxError::UnsafePath("reserved directory name".into()));
    }
    Ok(parts)
}

fn chunk_len(size: u64, index: u32) -> u64 {
    let count = chunk::chunk_count(size);
    if index as u64 + 1 == count {
        size - index as u64 * CHUNK_SIZE as u64
    } else {
        CHUNK_SIZE as u64
    }
}

fn json_str(s: &str) -> String {
    let mut out = String::new();
    canonical::write_str(&s.encode_utf16().collect::<Vec<_>>(), &mut out);
    out
}

#[derive(Clone, Debug)]
pub struct FileInfo {
    pub file_id: u32,
    pub path: Vec<u16>,
    pub size: u64,
    pub sha256: String,
    pub mime: String,
}

/// The parts of a normalized manifest the inbox needs.
#[derive(Clone, Debug)]
pub struct ManifestInfo {
    pub json: String,
    pub value: JVal,
    pub files: Vec<FileInfo>,
    pub dirs: Vec<Vec<u16>>,
}

fn obj_get<'a>(v: &'a JVal, k: &str) -> Option<&'a JVal> {
    let JVal::Obj(m) = v else { return None };
    let kk: Vec<u16> = k.encode_utf16().collect();
    m.iter().find(|(mk, _)| *mk == kk).map(|(_, v)| v)
}

impl ManifestInfo {
    /// From any manifest value: validated and normalized like `normalizeManifest`.
    pub fn new(m: &JVal) -> anyhow::Result<ManifestInfo> {
        let value = chunk::normalize_manifest(m)?;
        let json = chunk::serialize_manifest(&value)?;
        let mut files = Vec::new();
        if let Some(JVal::Arr(a)) = obj_get(&value, "files") {
            for f in a {
                let num = |k| match obj_get(f, k) {
                    Some(JVal::Num(n)) => *n,
                    _ => 0.0,
                };
                let text = |k| match obj_get(f, k) {
                    Some(JVal::Str(s)) => s.clone(),
                    _ => Vec::new(),
                };
                files.push(FileInfo { file_id: num("fileId") as u32, path: text("path"), size: num("size") as u64, sha256: String::from_utf16_lossy(&text("sha256")), mime: String::from_utf16_lossy(&text("mime")) });
            }
        }
        let mut dirs = Vec::new();
        if let Some(JVal::Arr(a)) = obj_get(&value, "dirs") {
            for d in a {
                if let Some(JVal::Str(p)) = obj_get(d, "path") {
                    dirs.push(p.clone());
                }
            }
        }
        Ok(ManifestInfo { json, value, files, dirs })
    }

    pub fn file(&self, id: u32) -> Option<&FileInfo> {
        self.files.iter().find(|f| f.file_id == id)
    }

    pub fn from(&self) -> String {
        match obj_get(&self.value, "from") {
            Some(JVal::Str(s)) => String::from_utf16_lossy(s),
            _ => String::new(),
        }
    }

    pub fn flag(&self, k: &str) -> bool {
        matches!(obj_get(&self.value, k), Some(JVal::Bool(true)))
    }

    pub fn text(&self) -> Option<String> {
        match obj_get(&self.value, "text") {
            Some(JVal::Str(s)) => Some(String::from_utf16_lossy(s)),
            _ => None,
        }
    }
}

struct Session {
    manifest: ManifestInfo,
    ctx_export: String,
    tops: Vec<(String, String)>,
    have: BTreeMap<u32, BTreeSet<u32>>,
    done: BTreeMap<u32, String>,
    pending: BTreeMap<u32, String>,
    log_lines: usize,
    live: usize,
    /// fileId -> (next chunk, SHA-256 of the chunks before it), fed in order as chunks arrive.
    runs: HashMap<u32, (u32, Sha)>,
}

impl Session {
    fn new(manifest: ManifestInfo, ctx_export: String, tops: Vec<(String, String)>) -> Session {
        Session { manifest, ctx_export, tops, have: BTreeMap::new(), done: BTreeMap::new(), pending: BTreeMap::new(), log_lines: 0, live: 0, runs: HashMap::new() }
    }

    fn forget(&mut self, id: u32) {
        self.live -= self.have.get(&id).map_or(0, |s| s.len()) + usize::from(self.pending.contains_key(&id));
        self.have.remove(&id);
        self.pending.remove(&id);
    }

    /// Applies one log record; false if it is malformed.
    fn apply(&mut self, r: &Value) -> bool {
        let is_id = |v: &Value| v.as_f64().filter(|n| n.fract() == 0.0 && *n >= 0.0 && *n <= u32::MAX as f64).map(|n| n as u32).filter(|id| self.manifest.file(*id).is_some());
        let pair = |k: &str| r.get(k).and_then(Value::as_array).filter(|a| a.len() >= 2);
        if let Some(a) = pair("c") {
            if let (Some(id), Some(i)) = (is_id(&a[0]), a[1].as_f64().filter(|n| n.fract() == 0.0)) {
                if self.done.contains_key(&id) {
                    return true;
                }
                if self.have.entry(id).or_default().insert(i as u32) {
                    self.live += 1;
                }
                return true;
            }
        }
        if let Some(a) = pair("p") {
            if let (Some(id), Some(rel)) = (is_id(&a[0]), a[1].as_str()) {
                if self.done.contains_key(&id) {
                    return true;
                }
                if self.pending.insert(id, rel.into()).is_none() {
                    self.live += 1;
                }
                return true;
            }
        }
        if let Some(a) = pair("d") {
            if let (Some(id), Some(rel)) = (is_id(&a[0]), a[1].as_str()) {
                self.forget(id);
                if self.done.insert(id, rel.into()).is_none() {
                    self.live += 1;
                }
                return true;
            }
        }
        if let Some(id) = r.get("x").and_then(|v| is_id(v)) {
            self.forget(id);
            return true;
        }
        false
    }
}

enum Rec<'a> {
    C(u32, u32),
    P(u32, &'a str),
    D(u32, &'a str),
    X(u32),
}

impl Rec<'_> {
    fn line(&self) -> String {
        match self {
            Rec::C(id, i) => format!("{{\"c\":[{id},{i}]}}"),
            Rec::P(id, rel) => format!("{{\"p\":[{id},{}]}}", json_str(rel)),
            Rec::D(id, rel) => format!("{{\"d\":[{id},{}]}}", json_str(rel)),
            Rec::X(id) => format!("{{\"x\":{id}}}"),
        }
    }
}

/// What a sink has at a path (`Other`: a symlink or special file, never followed).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SinkKind {
    None,
    Dir,
    File,
    Other,
}

/// Where finished files land when that is not a folder this process may write to (Android's
/// MediaStore). Paths are relative and already sanitized. The root then only holds partial data.
pub trait Sink: Send + Sync {
    fn kind(&self, rel: &str) -> io::Result<SinkKind>;
    fn mkdirs(&self, rel_dir: &str) -> io::Result<()>;
    /// Moves `data` to `rel`; the path it landed at, or None when that name is taken.
    fn publish(&self, rel: &str, data: &Path, mime: &str) -> io::Result<Option<String>>;
    /// SHA-256 (hex) of a landed file, or None when it is not there.
    fn sha256(&self, rel: &str) -> io::Result<Option<String>>;
    /// How the app refers to a landed file.
    fn locate(&self, rel: &str) -> PathBuf;
}

pub struct Inbox {
    pub root: PathBuf,
    sink: Option<Arc<dyn Sink>>,
    sessions: Mutex<HashMap<String, Arc<Mutex<Session>>>>,
}

fn write_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    let tmp = PathBuf::from(format!("{}.tmp", path.display()));
    let mut f = OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
    f.write_all(data)?;
    f.sync_all()?;
    drop(f);
    fs::rename(&tmp, path)
}

fn read_opt(p: &Path) -> io::Result<Option<String>> {
    match fs::read_to_string(p) {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn lstat_opt(p: &Path) -> io::Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(p) {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn hash_file(path: &Path, size: u64) -> io::Result<String> {
    let mut f = File::open(path)?;
    if f.metadata()?.len() != size {
        return Ok("size-mismatch".into());
    }
    let mut h = Sha::new(&SHA256);
    let mut buf = vec![0u8; HASH_BUF];
    let mut pos = 0u64;
    while pos < size {
        let want = HASH_BUF.min((size - pos) as usize);
        let n = f.read(&mut buf[..want])?;
        if n == 0 {
            return Ok("short-read".into());
        }
        h.update(&buf[..n]);
        pos += n as u64;
    }
    Ok(crate::identity::hex(h.finish().as_ref()))
}

/// `link` failures that mean "this filesystem has no hard links": fall back to rename.
fn no_hardlink(e: &io::Error) -> bool {
    // EPERM, ENOTSUP/EOPNOTSUPP, ENOSYS, EXDEV, EMLINK, EACCES (Linux numbers)
    e.raw_os_error().is_some_and(|n| [1, 95, 38, 18, 31, 13].contains(&n))
}

impl Inbox {
    pub fn new(root: impl Into<PathBuf>) -> Inbox {
        Inbox { root: root.into(), sink: None, sessions: Mutex::new(HashMap::new()) }
    }

    /// An inbox that keeps partial data under `root` and hands finished files to `sink`.
    pub fn with_sink(root: impl Into<PathBuf>, sink: Arc<dyn Sink>) -> Inbox {
        Inbox { sink: Some(sink), ..Inbox::new(root) }
    }

    /// The first free name for a new top-level folder: an upload is never merged into one already there.
    pub fn free_top(&self, name: &str) -> anyhow::Result<String> {
        Ok(match &self.sink {
            Some(sink) => unique_by(name, |c| Ok(sink.kind(c)? != SinkKind::None))?,
            None => unique_name(&self.root, name)?,
        })
    }

    /// Moves a finished upload that is not a mesh session (a guest's, a link's) into folder `parts` as
    /// `base` or the next free name; returns where it is.
    pub fn land(&self, part: &Path, parts: &[&str], base: &str, mime: &str) -> anyhow::Result<PathBuf> {
        let Some(sink) = &self.sink else {
            return crate::uploads::land(part, &crate::uploads::ensure_dir(&self.root, parts)?, base);
        };
        let dir = parts.join("/");
        sink.mkdirs(&dir)?;
        let under = |c: &str| if dir.is_empty() { c.to_string() } else { format!("{dir}/{c}") };
        loop {
            let rel = under(&unique_by(base, |c| Ok(sink.kind(&under(c))? != SinkKind::None))?);
            if let Some(landed) = sink.publish(&rel, part, mime)? {
                let _ = fs::remove_file(part);
                return Ok(sink.locate(&landed));
            }
        }
    }

    /// Takes back a file `land` placed. A sink's files stay: the app's store has no delete.
    pub fn unland(&self, path: &Path) {
        if self.sink.is_none() {
            let _ = fs::remove_file(path);
        }
    }

    /// Where a finished file (`rel`, as `finalize` returns it) is.
    pub fn locate(&self, rel: &str) -> PathBuf {
        match &self.sink {
            Some(s) => s.locate(rel),
            None => self.root.join(rel),
        }
    }

    fn session_dir(&self, id: &str) -> Result<PathBuf> {
        if !session_id_ok(id) {
            return Err(InboxError::UnsafePath("invalid sessionId".into()));
        }
        Ok(self.root.join(PARTIAL_DIR).join(id))
    }

    fn compact(&self, id: &str, s: &mut Session) -> Result<()> {
        let mut lines = Vec::new();
        for (fid, set) in &s.have {
            for i in set {
                lines.push(Rec::C(*fid, *i).line());
            }
        }
        for (fid, rel) in &s.pending {
            lines.push(Rec::P(*fid, rel).line());
        }
        for (fid, rel) in &s.done {
            lines.push(Rec::D(*fid, rel).line());
        }
        let text = if lines.is_empty() { String::new() } else { lines.join("\n") + "\n" };
        write_atomic(&self.session_dir(id)?.join(LOG), text.as_bytes())?;
        s.log_lines = lines.len();
        s.live = lines.len();
        Ok(())
    }

    fn append(&self, id: &str, s: &mut Session, r: Rec) -> Result<()> {
        let line = r.line();
        let mut f = OpenOptions::new().append(true).create(true).mode(0o600).open(self.session_dir(id)?.join(LOG))?;
        f.write_all(format!("{line}\n").as_bytes())?;
        f.sync_all()?;
        s.apply(&serde_json::from_str(&line).unwrap());
        s.log_lines += 1;
        if s.log_lines > LOG_SLACK * s.live + LOG_MIN_LINES {
            self.compact(id, s)?;
        }
        Ok(())
    }

    fn load_session(&self, id: &str) -> Result<Option<Session>> {
        let dir = self.session_dir(id)?;
        let Some(text) = read_opt(&dir.join("state.json"))? else { return Ok(None) };
        let st = canonical::parse(&text).map_err(|e| InboxError::Io(io::Error::new(ErrorKind::InvalidData, e.to_string())))?;
        let manifest = obj_get(&st, "manifest").ok_or_else(|| InboxError::Io(io::Error::new(ErrorKind::InvalidData, "state.json without manifest")))?;
        let manifest = ManifestInfo::new(manifest).map_err(|e| InboxError::Io(io::Error::new(ErrorKind::InvalidData, e.to_string())))?;
        let ctx = match obj_get(&st, "ctxExport") {
            Some(JVal::Str(s)) => String::from_utf16_lossy(s),
            _ => String::new(),
        };
        let tops = match obj_get(&st, "tops") {
            Some(JVal::Obj(m)) if m.iter().all(|(_, v)| matches!(v, JVal::Str(_))) => m
                .iter()
                .map(|(k, v)| (String::from_utf16_lossy(k), if let JVal::Str(s) = v { String::from_utf16_lossy(s) } else { unreachable!() }))
                .collect(),
            _ => Vec::new(),
        };
        let mut s = Session::new(manifest, ctx, tops);
        let Some(log) = read_opt(&dir.join(LOG))? else { return Ok(Some(s)) };
        let (mut lines, mut bad) = (0, 0);
        for line in log.split('\n').filter(|l| !l.is_empty()) {
            lines += 1;
            match serde_json::from_str::<Value>(line) {
                Ok(r) if s.apply(&r) => {}
                _ => bad += 1,
            }
        }
        s.log_lines = lines;
        if bad > 0 || !log.ends_with('\n') || lines > s.live {
            self.compact(id, &mut s)?;
        }
        Ok(Some(s))
    }

    fn get(&self, id: &str) -> Result<Option<Arc<Mutex<Session>>>> {
        self.session_dir(id)?;
        let mut map = self.sessions.lock().unwrap();
        if let Some(s) = map.get(id) {
            return Ok(Some(s.clone()));
        }
        let Some(s) = self.load_session(id)? else { return Ok(None) };
        let s = Arc::new(Mutex::new(s));
        map.insert(id.into(), s.clone());
        Ok(Some(s))
    }

    fn require(&self, id: &str) -> Result<Arc<Mutex<Session>>> {
        self.get(id)?.ok_or(InboxError::UnknownSession)
    }

    /// Creates the directory for `parts` under the root, refusing symlinks.
    fn ensure_dir(&self, parts: &[String]) -> Result<PathBuf> {
        fs::create_dir_all(&self.root)?;
        let mut cur = self.root.clone();
        for part in parts {
            cur.push(part);
            let st = match lstat_opt(&cur)? {
                Some(m) => m,
                None => {
                    match fs::create_dir(&cur) {
                        Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(e.into()),
                        _ => {}
                    }
                    fs::symlink_metadata(&cur)?
                }
            };
            if st.file_type().is_symlink() {
                return Err(InboxError::UnsafePath("symlink in destination path".into()));
            }
            if !st.is_dir() {
                return Err(InboxError::Io(io::Error::new(ErrorKind::NotADirectory, format!("{} exists and is not a directory", cur.display()))));
            }
        }
        Ok(cur)
    }

    fn map_tops(&self, m: &ManifestInfo) -> Result<Vec<(String, String)>> {
        let mut folders: Vec<String> = Vec::new();
        for f in &m.files {
            let parts = inbox_rel_parts(&f.path)?;
            if parts.len() > 1 && !folders.contains(&parts[0]) {
                folders.push(parts[0].clone());
            }
        }
        for d in &m.dirs {
            let p = inbox_rel_parts(d)?.remove(0);
            if !folders.contains(&p) {
                folders.push(p);
            }
        }
        let mut tops = Vec::new();
        for name in folders {
            if let Some(sink) = &self.sink {
                if matches!(sink.kind(&name)?, SinkKind::File | SinkKind::Other) {
                    tops.push((name.clone(), unique_by(&name, |c| Ok(sink.kind(c)? != SinkKind::None))?));
                }
                continue;
            }
            if lstat_opt(&self.root.join(&name))?.is_some_and(|m| !m.is_dir()) {
                fs::create_dir_all(&self.root)?;
                tops.push((name.clone(), unique_name(&self.root, &name)?));
            }
        }
        Ok(tops)
    }

    fn dest_parts(s: &Session, p: &[u16], is_dir: bool) -> Result<Vec<String>> {
        let mut parts = inbox_rel_parts(p)?;
        if parts.len() > 1 || is_dir {
            if let Some((_, to)) = s.tops.iter().find(|(from, _)| *from == parts[0]) {
                parts[0] = to.clone();
            }
        }
        Ok(parts)
    }

    fn state_json(m: &ManifestInfo, ctx: &str, tops: &[(String, String)]) -> String {
        let tops: Vec<String> = tops.iter().map(|(k, v)| format!("{}:{}", json_str(k), json_str(v))).collect();
        format!("{{\"manifest\":{},\"ctxExport\":{},\"tops\":{{{}}}}}", m.json, json_str(ctx), tops.join(","))
    }

    // ---- public API ------------------------------------------------------------------------------

    pub fn begin(&self, id: &str, m: &ManifestInfo, ctx_export: &str) -> Result<()> {
        let dir = self.session_dir(id)?;
        for f in &m.files {
            inbox_rel_parts(&f.path)?;
        }
        for d in &m.dirs {
            inbox_rel_parts(d)?;
        }
        if let Some(existing) = self.get(id)? {
            let mut s = existing.lock().unwrap();
            if s.manifest.json == m.json {
                write_atomic(&dir.join("state.json"), Self::state_json(m, ctx_export, &s.tops).as_bytes())?;
                s.ctx_export = ctx_export.into();
                return self.compact(id, &mut s);
            }
        }
        self.sessions.lock().unwrap().remove(id);
        match fs::remove_dir_all(&dir) {
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
        let tops = self.map_tops(m)?;
        write_atomic(&dir.join("state.json"), Self::state_json(m, ctx_export, &tops).as_bytes())?;
        self.sessions.lock().unwrap().insert(id.into(), Arc::new(Mutex::new(Session::new(m.clone(), ctx_export.into(), tops))));
        Ok(())
    }

    pub fn load(&self, id: &str) -> Result<Option<(ManifestInfo, String)>> {
        Ok(self.get(id)?.map(|s| {
            let s = s.lock().unwrap();
            (s.manifest.clone(), s.ctx_export.clone())
        }))
    }

    /// Chunk indices on disk per file (a finalized file reports all of its chunks).
    pub fn have(&self, id: &str) -> Result<BTreeMap<u32, Vec<u32>>> {
        let mut out = BTreeMap::new();
        let Some(s) = self.get(id)? else { return Ok(out) };
        let s = s.lock().unwrap();
        for (fid, set) in &s.have {
            if !set.is_empty() {
                out.insert(*fid, set.iter().copied().collect());
            }
        }
        for fid in s.done.keys() {
            let n = chunk::chunk_count(s.manifest.file(*fid).unwrap().size) as u32;
            if n > 0 {
                out.insert(*fid, (0..n).collect());
            }
        }
        Ok(out)
    }

    pub fn have_count(&self, id: &str, fid: u32) -> Result<u64> {
        let Some(s) = self.get(id)? else { return Ok(0) };
        let s = s.lock().unwrap();
        if let (Some(f), true) = (s.manifest.file(fid), s.done.contains_key(&fid)) {
            return Ok(chunk::chunk_count(f.size));
        }
        Ok(s.have.get(&fid).map_or(0, |h| h.len() as u64))
    }

    pub fn is_done(&self, id: &str, fid: u32) -> Result<bool> {
        Ok(self.require(id)?.lock().unwrap().done.contains_key(&fid))
    }

    pub fn write_chunk(&self, id: &str, fid: u32, index: u32, pt: &[u8]) -> Result<()> {
        let sess = self.require(id)?;
        let file = {
            let s = sess.lock().unwrap();
            let file = s.manifest.file(fid).cloned().ok_or_else(|| InboxError::ChunkRange(format!("unknown fileId {fid}")))?;
            let count = chunk::chunk_count(file.size);
            if index as u64 >= count {
                return Err(InboxError::ChunkRange(format!("chunk index {index} out of range")));
            }
            let expected = chunk_len(file.size, index);
            if pt.len() as u64 != expected {
                return Err(InboxError::ChunkRange(format!("chunk {index} must be {expected} bytes, got {}", pt.len())));
            }
            if s.done.contains_key(&fid) {
                return Ok(());
            }
            file
        };
        let part = self.session_dir(id)?.join(format!("{fid}.part"));
        let f = OpenOptions::new().read(true).write(true).create(true).mode(0o666).open(&part)?;
        f.write_all_at(pt, index as u64 * CHUNK_SIZE as u64)?;
        f.sync_all()?;
        drop(f);
        let mut s = sess.lock().unwrap();
        if !s.done.contains_key(&fid) && !s.have.get(&fid).is_some_and(|h| h.contains(&index)) {
            self.append(id, &mut s, Rec::C(fid, index))?;
        }
        Self::advance_hash(&mut s, &part, &file, index, pt);
        Ok(())
    }

    /// Feeds chunk `index` (and later ones already on disk) to the file's running hash, in order.
    fn advance_hash(s: &mut Session, part: &Path, file: &FileInfo, index: u32, pt: &[u8]) {
        if s.done.contains_key(&file.file_id) {
            return;
        }
        let mut run = match s.runs.remove(&file.file_id) {
            Some(r) => r,
            None if index == 0 => (0, Sha::new(&SHA256)),
            None => return,
        };
        if run.0 != index {
            s.runs.insert(file.file_id, run);
            return;
        }
        run.1.update(pt);
        run.0 += 1;
        let count = chunk::chunk_count(file.size) as u32;
        let have = s.have.get(&file.file_id).cloned().unwrap_or_default();
        if run.0 < count && have.contains(&run.0) {
            let Ok(f) = File::open(part) else { return };
            while run.0 < count && have.contains(&run.0) {
                let len = chunk_len(file.size, run.0) as usize;
                let mut buf = vec![0u8; len];
                if f.read_exact_at(&mut buf, run.0 as u64 * CHUNK_SIZE as u64).is_err() {
                    return; // finalize reads the file instead
                }
                run.1.update(&buf);
                run.0 += 1;
            }
        }
        s.runs.insert(file.file_id, run);
    }

    fn reset_file(&self, id: &str, s: &mut Session, fid: u32) -> Result<()> {
        s.runs.remove(&fid);
        self.append(id, s, Rec::X(fid))?;
        let _ = fs::remove_file(self.session_dir(id)?.join(format!("{fid}.part")));
        Ok(())
    }

    fn recover(&self, id: &str, s: &mut Session, file: &FileInfo, rel: &str) -> Result<Option<String>> {
        let parts = inbox_rel_parts(&rel.encode_utf16().collect::<Vec<_>>())?;
        if parts.join("/") != rel {
            return Ok(None);
        }
        if let Some(sink) = &self.sink {
            // with the part still here it was not moved yet: finalize normally
            let part = self.session_dir(id)?.join(format!("{}.part", file.file_id));
            if part.exists() || sink.sha256(rel)?.as_deref() != Some(file.sha256.as_str()) {
                return Ok(None);
            }
            self.append(id, s, Rec::D(file.file_id, rel))?;
            return Ok(Some(rel.into()));
        }
        self.ensure_dir(&parts[..parts.len() - 1])?;
        let final_path = self.root.join(rel);
        let part = self.session_dir(id)?.join(format!("{}.part", file.file_id));
        let Some(fst) = lstat_opt(&final_path)?.filter(|m| m.is_file()) else { return Ok(None) };
        if let Some(pst) = lstat_opt(&part)? {
            if pst.ino() != fst.ino() || pst.dev() != fst.dev() {
                return Ok(None);
            }
            self.append(id, s, Rec::D(file.file_id, rel))?;
            let _ = fs::remove_file(&part);
            return Ok(Some(rel.into()));
        }
        if fst.len() != file.size || hash_file(&final_path, file.size)? != file.sha256 {
            return Ok(None);
        }
        self.append(id, s, Rec::D(file.file_id, rel))?;
        Ok(Some(rel.into()))
    }

    /// Verifies the file's SHA-256 and links it to its final name (or hands it to the sink);
    /// returns the path relative to the inbox (see `locate`).
    pub fn finalize(&self, id: &str, fid: u32) -> Result<String> {
        let sess = self.require(id)?;
        let mut s = sess.lock().unwrap();
        let file = s.manifest.file(fid).cloned().ok_or_else(|| InboxError::ChunkRange(format!("unknown fileId {fid}")))?;
        if let Some(rel) = s.done.get(&fid) {
            return Ok(rel.clone());
        }
        if let Some(rel) = s.pending.get(&fid).cloned() {
            if let Some(p) = self.recover(id, &mut s, &file, &rel)? {
                return Ok(p);
            }
        }
        let part = self.session_dir(id)?.join(format!("{fid}.part"));
        let count = chunk::chunk_count(file.size) as u32;
        let have = s.have.get(&fid).cloned().unwrap_or_default();
        if let Some(i) = (0..count).find(|i| !have.contains(i)) {
            return Err(InboxError::Incomplete(format!("file {fid} is missing chunk {i}")));
        }
        if file.size == 0 {
            OpenOptions::new().write(true).create(true).mode(0o666).open(&part)?;
        }
        let run = s.runs.remove(&fid);
        let actual = match run {
            Some((next, h)) if next == count => match fs::metadata(&part) {
                Ok(m) if m.len() == file.size => Ok(crate::identity::hex(h.finish().as_ref())),
                Ok(_) => Ok("size-mismatch".into()),
                Err(e) => Err(e),
            },
            _ => hash_file(&part, file.size),
        };
        let actual = match actual {
            Ok(a) => a,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                self.reset_file(id, &mut s, fid)?;
                return Err(InboxError::Incomplete(format!("file {fid}: partial data is missing")));
            }
            Err(e) => return Err(e.into()),
        };
        if actual != file.sha256 {
            self.reset_file(id, &mut s, fid)?;
            return Err(InboxError::Integrity(format!("sha256 mismatch for file {fid}")));
        }
        let mut parts = Self::dest_parts(&s, &file.path, false)?;
        let base = parts.pop().unwrap();
        if let Some(sink) = &self.sink {
            let dir = parts.join("/");
            sink.mkdirs(&dir)?;
            let under = |c: &str| if dir.is_empty() { c.to_string() } else { format!("{dir}/{c}") };
            loop {
                let rel = under(&unique_by(&base, |c| Ok(sink.kind(&under(c))? != SinkKind::None))?);
                self.append(id, &mut s, Rec::P(fid, &rel))?;
                let Some(landed) = sink.publish(&rel, &part, &file.mime)? else { continue };
                self.append(id, &mut s, Rec::D(fid, &landed))?;
                let _ = fs::remove_file(&part);
                return Ok(landed);
            }
        }
        let dest_dir = self.ensure_dir(&parts)?;
        loop {
            let name = unique_name(&dest_dir, &base)?;
            let rel = [parts.clone(), vec![name.clone()]].concat().join("/");
            let final_path = dest_dir.join(&name);
            self.append(id, &mut s, Rec::P(fid, &rel))?;
            let linked = match fs::hard_link(&part, &final_path) {
                Ok(()) => true,
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) if no_hardlink(&e) => {
                    fs::rename(&part, &final_path)?;
                    false
                }
                Err(e) => return Err(e.into()),
            };
            self.append(id, &mut s, Rec::D(fid, &rel))?;
            if linked {
                let _ = fs::remove_file(&part);
            }
            return Ok(rel);
        }
    }

    pub fn finalize_dirs(&self, id: &str) -> Result<()> {
        let sess = self.require(id)?;
        let s = sess.lock().unwrap();
        for d in &s.manifest.dirs {
            if let Some(sink) = &self.sink {
                sink.mkdirs(&Self::dest_parts(&s, d, true)?.join("/"))?;
                continue;
            }
            self.ensure_dir(&Self::dest_parts(&s, d, true)?)?;
        }
        Ok(())
    }

    pub fn completed(&self, id: &str) -> Result<Vec<u32>> {
        Ok(self.require(id)?.lock().unwrap().done.keys().copied().collect())
    }

    pub fn mark_finished(&self, id: &str, from: &str, files: &[String]) -> Result<()> {
        self.session_dir(id)?;
        let dir = self.root.join(PARTIAL_DIR).join(FINISHED_DIR);
        fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
        let files: Vec<String> = files.iter().map(|f| json_str(f)).collect();
        write_atomic(&dir.join(format!("{id}.json")), format!("{{\"from\":{},\"files\":[{}]}}", json_str(from), files.join(",")).as_bytes())?;
        self.prune_tombstones();
        Ok(())
    }

    fn prune_tombstones(&self) {
        let dir = self.root.join(PARTIAL_DIR).join(FINISHED_DIR);
        let Ok(rd) = fs::read_dir(&dir) else { return };
        let cutoff = SystemTime::now() - FINISHED_TTL;
        for e in rd.flatten() {
            let old = e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t < cutoff);
            if e.file_name().to_string_lossy().ends_with(".json") && old {
                let _ = fs::remove_file(e.path());
            }
        }
    }

    /// Removes partial sessions untouched for `max_age` (default 30 days) and old tombstones.
    pub fn prune(&self, max_age: Option<Duration>) -> Result<Vec<String>> {
        let base = self.root.join(PARTIAL_DIR);
        let rd = match fs::read_dir(&base) {
            Ok(r) => r,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        let cutoff = SystemTime::now() - max_age.unwrap_or(PARTIAL_TTL);
        let mut names: Vec<String> = rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| session_id_ok(n)).collect();
        names.sort();
        let mut pruned = Vec::new();
        for name in names {
            let dir = base.join(&name);
            let newest = [dir.clone(), dir.join("state.json"), dir.join(LOG)].iter().filter_map(|p| fs::symlink_metadata(p).and_then(|m| m.modified()).ok()).max();
            if newest.is_some_and(|t| t < cutoff) {
                self.sessions.lock().unwrap().remove(&name);
                let _ = fs::remove_dir_all(&dir);
                pruned.push(name);
            }
        }
        self.prune_tombstones();
        Ok(pruned)
    }

    /// The tombstone of a delivered session: (from, inbox-relative files).
    pub fn finished(&self, id: &str) -> Result<Option<(String, Vec<String>)>> {
        self.session_dir(id)?;
        let Some(t) = read_opt(&self.root.join(PARTIAL_DIR).join(FINISHED_DIR).join(format!("{id}.json")))? else { return Ok(None) };
        let Ok(v) = serde_json::from_str::<Value>(&t) else { return Ok(None) };
        let from = v.get("from").and_then(Value::as_str);
        let files: Option<Vec<String>> = v.get("files").and_then(Value::as_array).and_then(|a| a.iter().map(|f| f.as_str().map(String::from)).collect());
        Ok(from.zip(files).map(|(f, l)| (f.to_string(), l)))
    }

    pub fn drop_session(&self, id: &str) -> Result<()> {
        let dir = self.session_dir(id)?;
        self.sessions.lock().unwrap().remove(id);
        match fs::remove_dir_all(dir) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }
}
