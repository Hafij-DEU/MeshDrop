//! Folder sync (M8a), a port of `packages/core/src/sync/*.ts` (and Android's `engine/sync/*.java`).
//!
//! - `ignored`: names that are never synced; removed files go to the top-level `Deleted` folder.
//! - `decide`: the three-way decision for one path between this device, a partner and the version
//!   both last agreed on. Versions are content hashes; None means the file is not there.
//! - `scan`: the folder's files with SHA-256 hashes, reusing the cache when size and mtime match.
//! - `SyncStore`: `<home>/sync/` (config.json, index-<key>.json, base-<key>-<id>.json; the 0.3.0
//!   single-folder files are still read).
//! - `routes`: `mesh/v1/sync/{index,file,poke}` for partners this device ticked.
//! - `sync_round`: one pull round against one partner. Nothing is ever destroyed: a replaced or
//!   deleted file goes to `Deleted`, and the losing side of a conflict is kept as a conflict copy.

use crate::sanitize::{safe_rel_path, unique_by, unique_name};
use crate::sender::{BoxFut, Transport};
use crate::uploads::ensure_dir;
use bytes::Bytes;
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashMap};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Removed files land here, at the top of each synced folder (keeping their paths). Never synced.
pub const DELETED_DIR: &str = "Deleted";
/// Where 0.3.0–0.3.2 put removed files; still emptied after 30 days, no longer filled.
const TRASH_DIR: &str = ".meshdrop-trash";
pub const PARTIAL_DIR: &str = ".meshdrop-partial";
const TRASH_DAYS: u64 = 30;
pub const SYNC_SLICE: u64 = 4 * 1024 * 1024;
pub const MAX_SYNC_FOLDERS: usize = 16;
const REQ_TIMEOUT: Duration = Duration::from_secs(60);

fn hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn ignored_segment(seg: &str) -> bool {
    let lower = seg.to_lowercase();
    seg.starts_with(".meshdrop-") || seg.ends_with(".part") || seg.starts_with("~$") || seg.starts_with(".~lock.") || seg == ".DS_Store" || lower == "thumbs.db" || lower == "desktop.ini"
}

/// True if any segment of the "/"-separated relative path is ignored, or it is in the top-level Deleted folder.
pub fn ignored(rel: &str) -> bool {
    if rel == DELETED_DIR || rel.starts_with("Deleted/") {
        return true;
    }
    rel.split('/').any(ignored_segment)
}

// ---- the three-way decision -------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    Agree(Option<String>),
    Take(Option<String>),
    ConflictTake(Option<String>),
    Keep,
}

/// One side of a path: its hash (None: not there) and mtime (ms).
pub struct SideState<'a> {
    pub hash: Option<&'a str>,
    pub mtime: i64,
}

pub fn decide(local: &SideState, remote: &SideState, base: Option<&str>, local_id: &str, remote_id: &str) -> Decision {
    let (l, r) = (local.hash, remote.hash);
    let own = |h: Option<&str>| h.map(str::to_string);
    if l == r {
        return Decision::Agree(own(l));
    }
    if l == base {
        return Decision::Take(own(r));
    }
    if r == base {
        return Decision::Keep;
    }
    // both changed
    if l.is_none() {
        return Decision::Take(own(r)); // our delete loses to their change
    }
    if r.is_none() {
        return Decision::Keep; // their delete loses to our change: they take ours
    }
    let remote_wins = remote.mtime > local.mtime || (remote.mtime == local.mtime && remote_id > local_id);
    if remote_wins {
        Decision::ConflictTake(own(r))
    } else {
        Decision::Keep
    }
}

#[cfg(unix)]
#[repr(C)]
struct Tm {
    sec: i32,
    min: i32,
    hour: i32,
    mday: i32,
    mon: i32,
    year: i32,
    wday: i32,
    yday: i32,
    isdst: i32,
    gmtoff: std::ffi::c_long,
    zone: *const std::ffi::c_char,
}

#[cfg(unix)]
extern "C" {
    fn localtime_r(t: *const i64, out: *mut Tm) -> *mut Tm;
}

/// (year, month, day, hour, minute) in local time, like JavaScript's Date getters.
fn local_parts(ms: u64) -> (i32, i32, i32, i32, i32) {
    #[cfg(unix)]
    {
        let t = (ms / 1000) as i64;
        let mut tm = Tm { sec: 0, min: 0, hour: 0, mday: 0, mon: 0, year: 0, wday: 0, yday: 0, isdst: 0, gmtoff: 0, zone: std::ptr::null() };
        // SAFETY: localtime_r only writes the struct it is given.
        if !unsafe { localtime_r(&t, &mut tm) }.is_null() {
            return (tm.year + 1900, tm.mon + 1, tm.mday, tm.hour, tm.min);
        }
    }
    #[cfg(windows)]
    if let Some((y, mo, d, h, mi, _)) = crate::os::local_parts(ms) {
        return (y, mo, d, h, mi);
    }
    // UTC: days since the epoch to a civil date
    let secs = (ms / 1000) as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y as i32, m as i32, d as i32, (rem / 3600) as i32, (rem % 3600 / 60) as i32)
}

/// "photo (conflict from Phone 2026-10-24 21-30).jpg": the losing version, kept beside the winner.
pub fn conflict_name(name: &str, alias: &str, at_ms: u64) -> String {
    let dot = name.rfind('.').filter(|&d| d > 0);
    let (stem, ext) = match dot {
        Some(d) => (&name[..d], &name[d..]),
        None => (name, ""),
    };
    let (y, mo, d, h, mi) = local_parts(at_ms);
    let who: String = alias.chars().map(|c| if c == '/' || c == '\\' || (c as u32) < 0x20 { '_' } else { c }).collect();
    let who = crate::guest::js_slice(&who, 40);
    format!("{stem} (conflict from {who} {y:04}-{mo:02}-{d:02} {h:02}-{mi:02}){ext}")
}

// ---- scanning ---------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct FileState {
    pub rel: String,
    pub size: u64,
    /// Whole milliseconds.
    pub mtime: i64,
    pub hash: String,
}

impl FileState {
    pub fn to_json(&self) -> Value {
        json!({ "rel": self.rel, "size": self.size, "mtime": self.mtime, "hash": self.hash })
    }

    fn from_json(f: &Value) -> Option<FileState> {
        Some(FileState { rel: f.get("rel")?.as_str()?.into(), size: f.get("size").and_then(Value::as_f64).unwrap_or(0.0) as u64, mtime: f.get("mtime").and_then(Value::as_f64).unwrap_or(0.0) as i64, hash: f.get("hash")?.as_str()?.into() })
    }
}

/// Files by relative path, in the order they were found.
pub type Index = indexmap_lite::OrderedMap<FileState>;

/// A tiny insertion-ordered map (the files keep the scan's order, as a JavaScript Map does).
pub mod indexmap_lite {
    use std::collections::HashMap;

    #[derive(Debug, Clone, Default)]
    pub struct OrderedMap<V> {
        keys: Vec<String>,
        map: HashMap<String, V>,
    }

    impl<V> OrderedMap<V> {
        pub fn new() -> Self {
            OrderedMap { keys: vec![], map: HashMap::new() }
        }
        pub fn get(&self, k: &str) -> Option<&V> {
            self.map.get(k)
        }
        pub fn set(&mut self, k: String, v: V) {
            if self.map.insert(k.clone(), v).is_none() {
                self.keys.push(k);
            }
        }
        pub fn delete(&mut self, k: &str) {
            if self.map.remove(k).is_some() {
                self.keys.retain(|x| x != k);
            }
        }
        pub fn keys(&self) -> impl Iterator<Item = &String> {
            self.keys.iter()
        }
        pub fn values(&self) -> impl Iterator<Item = &V> {
            self.keys.iter().map(|k| &self.map[k])
        }
        pub fn len(&self) -> usize {
            self.keys.len()
        }
        pub fn is_empty(&self) -> bool {
            self.keys.is_empty()
        }
    }
}

pub fn hash_file(path: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        ctx.update(&buf[..n]);
    }
    Ok(crate::identity::hex(ctx.finish().as_ref()))
}

fn mtime_ms(md: &std::fs::Metadata) -> i64 {
    match md.modified() {
        Ok(t) => match t.duration_since(std::time::UNIX_EPOCH) {
            Ok(d) => d.as_millis() as i64,
            Err(e) => -(e.duration().as_secs_f64() * 1000.0).ceil() as i64,
        },
        Err(_) => 0,
    }
}

/// Every syncable file under `root` by relative path; `cache` entries are reused when size and mtime match.
pub fn scan(root: &Path, cache: &Index) -> std::io::Result<Index> {
    let mut out = Index::new();
    fn walk(dir: &Path, prefix: &str, cache: &Index, out: &mut Index) -> std::io::Result<()> {
        let entries = match std::fs::read_dir(dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        for e in entries {
            let e = e?;
            let name = e.file_name().to_string_lossy().into_owned();
            let rel = if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
            if ignored(&rel) {
                continue;
            }
            let Ok(ft) = e.file_type() else { continue };
            let abs = dir.join(&name);
            if ft.is_dir() {
                walk(&abs, &rel, cache, out)?;
            } else if ft.is_file() {
                let Ok(st) = std::fs::symlink_metadata(&abs) else { continue }; // gone meanwhile
                let mtime = mtime_ms(&st);
                if let Some(c) = cache.get(&rel).filter(|c| c.size == st.len() && c.mtime == mtime) {
                    out.set(rel, c.clone());
                    continue;
                }
                let Ok(hash) = hash_file(&abs) else { continue };
                out.set(rel.clone(), FileState { rel, size: st.len(), mtime, hash });
            }
        }
        Ok(())
    }
    walk(root, "", cache, &mut out)?;
    Ok(out)
}

/// One file's current state (hash from the cache when size and mtime match), or None when it is not
/// a syncable file inside the folder (a link on the way to somewhere else counts as outside).
pub fn file_state(folder: &Path, rel: &str, cache: &Index) -> Option<FileState> {
    let abs = crate::os::below(folder, rel);
    let st = std::fs::symlink_metadata(&abs).ok()?;
    if !st.is_file() {
        return None;
    }
    let root = crate::os::canonicalize(folder).ok()?;
    let real = crate::os::canonicalize(&abs).ok()?;
    if !real.starts_with(&root) || real == root {
        return None;
    }
    let mtime = mtime_ms(&st);
    if let Some(c) = cache.get(rel).filter(|c| c.size == st.len() && c.mtime == mtime) {
        return Some(c.clone());
    }
    Some(FileState { rel: rel.into(), size: st.len(), mtime, hash: hash_file(&abs).ok()? })
}

// ---- the synced folder ------------------------------------------------------------------------

/// A synced folder only the app can reach (Android: one picked with the system picker), by relative
/// paths. A local change is not seen until the next round: there is no watcher.
pub trait SyncTree: Send + Sync {
    /// Fails when the app lost access to the folder.
    fn check(&self) -> std::io::Result<()>;
    /// Every regular file that is synced: path, size, modification time (ms).
    fn list(&self) -> std::io::Result<Vec<(String, u64, i64)>>;
    fn stat(&self, rel: &str) -> std::io::Result<Option<(u64, i64)>>;
    fn open(&self, rel: &str) -> std::io::Result<std::fs::File>;
    /// Puts the finished download `data` at `rel`, which must be free; parents are created.
    fn commit(&self, data: &Path, rel: &str, mtime: i64) -> std::io::Result<()>;
    fn rename(&self, rel: &str, dest: &str) -> std::io::Result<()>;
    fn exists(&self, rel: &str) -> std::io::Result<bool>;
    fn prune_trash(&self, cutoff_ms: i64) -> std::io::Result<()>;
}

pub type TreeOpener = Box<dyn Fn(&str) -> Option<Arc<dyn SyncTree>> + Send + Sync>;

/// A plain folder, or the app's.
enum Folder {
    Dir(PathBuf),
    App(Arc<dyn SyncTree>, PathBuf),
}

fn hash_open(f: &std::fs::File) -> std::io::Result<String> {
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buf = vec![0u8; 256 * 1024];
    let mut at = 0u64;
    loop {
        let n = crate::os::FileExt::read_at(f, &mut buf, at)?;
        if n == 0 {
            break;
        }
        ctx.update(&buf[..n]);
        at += n as u64;
    }
    Ok(crate::identity::hex(ctx.finish().as_ref()))
}

fn join_rel(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.into()
    } else {
        format!("{dir}/{name}")
    }
}

impl Folder {
    fn scan(&self, cache: &Index) -> std::io::Result<Index> {
        let t = match self {
            Folder::Dir(d) => return scan(d, cache),
            Folder::App(t, _) => t,
        };
        let mut out = Index::new();
        for (rel, size, mtime) in t.list()? {
            if ignored(&rel) {
                continue;
            }
            if let Some(c) = cache.get(&rel).filter(|c| c.size == size && c.mtime == mtime) {
                out.set(rel, c.clone());
                continue;
            }
            let Ok(hash) = t.open(&rel).and_then(|f| hash_open(&f)) else { continue };
            out.set(rel.clone(), FileState { rel, size, mtime, hash });
        }
        Ok(out)
    }

    fn state(&self, rel: &str, cache: &Index) -> Option<FileState> {
        let t = match self {
            Folder::Dir(d) => return file_state(d, rel, cache),
            Folder::App(t, _) => t,
        };
        let (size, mtime) = t.stat(rel).ok()??;
        if let Some(c) = cache.get(rel).filter(|c| c.size == size && c.mtime == mtime) {
            return Some(c.clone());
        }
        Some(FileState { rel: rel.into(), size, mtime, hash: hash_open(&t.open(rel).ok()?).ok()? })
    }

    fn read(&self, rel: &str, offset: u64, len: u64) -> std::io::Result<Vec<u8>> {
        let f = match self {
            Folder::Dir(d) => std::fs::File::open(crate::os::below(d, rel))?,
            Folder::App(t, _) => t.open(rel)?,
        };
        let mut buf = vec![0u8; len as usize];
        let mut got = 0usize;
        while got < buf.len() {
            match crate::os::FileExt::read_at(&f, &mut buf[got..], offset + got as u64)? {
                0 => break,
                n => got += n,
            }
        }
        buf.truncate(got);
        Ok(buf)
    }

    /// Where unfinished downloads are kept: inside a plain folder, or in the app's own files.
    fn partial_dir(&self) -> anyhow::Result<PathBuf> {
        match self {
            Folder::Dir(d) => ensure_dir(d, &[PARTIAL_DIR]),
            Folder::App(_, partials) => ensure_dir(partials, &[]),
        }
    }

    /// The losing side of a conflict becomes a copy next to the winner.
    fn keep_copy(&self, rel: &str, copy: &str) -> anyhow::Result<()> {
        match self {
            Folder::Dir(d) => {
                let abs = crate::os::below(d, rel);
                let dir = abs.parent().expect("inside the folder").to_path_buf();
                std::fs::rename(&abs, dir.join(unique_name(&dir, copy)?))?;
            }
            Folder::App(t, _) => {
                let dir = rel.rsplit_once('/').map_or("", |x| x.0);
                t.rename(rel, &join_rel(dir, &unique_by(copy, |c| t.exists(&join_rel(dir, c)))?))?;
            }
        }
        Ok(())
    }

    /// Moves `rel` into the Deleted folder, keeping its path (a free name if that is taken).
    fn to_deleted(&self, rel: &str) -> anyhow::Result<()> {
        match self {
            Folder::Dir(d) => to_deleted(d, rel),
            Folder::App(t, _) => {
                let to = format!("{DELETED_DIR}/{rel}");
                let (dir, base) = to.rsplit_once('/').expect("a folder");
                Ok(t.rename(rel, &join_rel(dir, &unique_by(base, |c| t.exists(&join_rel(dir, c)))?))?)
            }
        }
    }

    /// Creates the parents of `rel`; the app's folder does it when a file arrives.
    fn ensure_parent(&self, rel: &str) -> anyhow::Result<()> {
        if let Folder::Dir(d) = self {
            let mut parts: Vec<&str> = rel.split('/').collect();
            parts.pop();
            ensure_dir(d, &parts)?;
        }
        Ok(())
    }

    /// Puts a finished download at `rel` with the partner's modification time (where that can be set).
    fn commit(&self, part: &Path, rel: &str, mtime: i64, now: u64) -> anyhow::Result<()> {
        match self {
            Folder::Dir(d) => {
                let dest = crate::os::below(d, rel);
                crate::os::rename(part, &dest)?;
                let ft = std::fs::FileTimes::new()
                    .set_accessed(std::time::UNIX_EPOCH + Duration::from_millis(now))
                    .set_modified(if mtime >= 0 { std::time::UNIX_EPOCH + Duration::from_millis(mtime as u64) } else { std::time::UNIX_EPOCH - Duration::from_millis(mtime.unsigned_abs()) });
                std::fs::File::options().write(true).open(&dest)?.set_times(ft)?;
            }
            Folder::App(t, _) => {
                t.commit(part, rel, mtime)?;
                let _ = std::fs::remove_file(part);
            }
        }
        Ok(())
    }

    fn prune_trash(&self, now: u64) {
        match self {
            Folder::Dir(d) => prune_trash(d, now),
            Folder::App(t, _) => {
                let _ = t.prune_trash(now as i64 - (TRASH_DAYS * 86_400_000) as i64);
            }
        }
    }
}

// ---- the store --------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct SyncFolderConfig {
    /// Matches this folder with the partners' folders of the same name.
    pub name: String,
    /// Absolute path (Android: a picked folder's URI).
    pub folder: String,
    /// Device ids it is synced with (each must also tick this device for this name).
    pub partners: Vec<String>,
}

impl SyncFolderConfig {
    pub fn to_json(&self) -> Value {
        json!({ "name": self.name, "folder": self.folder, "partners": self.partners })
    }
}

fn js_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// A folder name: 1–64 characters, no control characters, no slash.
pub fn valid_sync_name(n: &str) -> bool {
    crate::guest::js_trim(n) == n && (1..=64).contains(&js_len(n)) && !n.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f || c == '/' || c == '\\')
}

/// A default name for a folder path or URI: its last segment (C:\Users\me\Photos gives Photos too).
pub fn default_sync_name(folder: &str) -> String {
    let trimmed = folder.trim_end_matches(['/', '\\']);
    let last = trimmed.rsplit(['/', '\\', ':']).next().unwrap_or("");
    let last = crate::mesh::decode_uri_component(last).unwrap_or_else(|_| last.to_string());
    let last = crate::guest::js_trim(&last).to_string();
    let pick = if !last.is_empty() {
        last
    } else {
        // path.basename: the last segment, trailing slashes ignored
        let slash = |c: char| c == '/' || (cfg!(windows) && c == '\\');
        let b = folder.trim_end_matches(slash).rsplit(slash).next().unwrap_or("").to_string();
        if b.is_empty() {
            "Sync".into()
        } else {
            b
        }
    };
    let cleaned: String = pick.chars().map(|c| if (c as u32) < 0x20 || c as u32 == 0x7f || c == '/' || c == '\\' { '_' } else { c }).collect();
    let n = crate::guest::js_trim(&crate::guest::js_slice(&cleaned, 64)).to_string();
    if n.is_empty() {
        "Sync".into()
    } else {
        n
    }
}

fn read_json(p: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(p).ok()?).ok()
}

fn key_of(name: &str) -> String {
    crate::identity::hex(ring::digest::digest(&ring::digest::SHA256, name.as_bytes()).as_ref())[..16].to_string()
}

pub struct SyncStore {
    pub dir: PathBuf,
    /// Opens a synced folder that is the app's reference and not a path.
    opener: Option<TreeOpener>,
}

impl SyncStore {
    pub fn new(home: &Path) -> SyncStore {
        SyncStore { dir: home.join("sync"), opener: None }
    }

    pub fn with_opener(home: &Path, opener: TreeOpener) -> SyncStore {
        SyncStore { opener: Some(opener), ..SyncStore::new(home) }
    }

    /// The app's folder behind a reference (None for a path, or without an app to ask).
    pub fn tree(&self, folder: &str) -> Option<Arc<dyn SyncTree>> {
        self.opener.as_ref().filter(|_| crate::sender::is_ref(folder)).and_then(|o| o(folder))
    }

    fn folder(&self, folder: &str) -> anyhow::Result<Folder> {
        if !crate::sender::is_ref(folder) {
            return Ok(Folder::Dir(folder.into()));
        }
        let t = self.tree(folder).ok_or_else(|| anyhow::anyhow!("cannot open {folder} here"))?;
        Ok(Folder::App(t, self.dir.join("partial")))
    }

    fn write(&self, name: &str, v: &Value) -> anyhow::Result<()> {
        let mut b = std::fs::DirBuilder::new();
        b.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
        b.create(&self.dir)?;
        crate::trust::write_file_atomic(&self.dir.join(name), v.to_string().as_bytes(), false)
    }

    pub fn config(&self) -> Vec<SyncFolderConfig> {
        let j = read_json(&self.dir.join("config.json"));
        let partners_of = |x: Option<&Value>| -> Vec<String> { x.and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).filter(|p| hex64(p)).map(str::to_string).collect()).unwrap_or_default() };
        let Some(j) = j.filter(Value::is_object) else { return vec![] };
        if let Some(folder) = j.get("folder").and_then(Value::as_str) {
            // 0.3.0: one folder
            return if folder.is_empty() { vec![] } else { vec![SyncFolderConfig { name: default_sync_name(folder), folder: folder.into(), partners: partners_of(j.get("partners")) }] };
        }
        let mut out: Vec<SyncFolderConfig> = vec![];
        for f in j.get("folders").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default() {
            let (Some(name), Some(folder)) = (f.get("name").and_then(Value::as_str), f.get("folder").and_then(Value::as_str)) else { continue };
            if !valid_sync_name(name) || folder.is_empty() || out.iter().any(|x| x.name == name) {
                continue;
            }
            out.push(SyncFolderConfig { name: name.into(), folder: folder.into(), partners: partners_of(f.get("partners")) });
        }
        out
    }

    /// True while the config is still the 0.3.0 single-folder one.
    fn legacy(&self) -> bool {
        read_json(&self.dir.join("config.json")).is_some_and(|j| j.get("folder").is_some_and(Value::is_string))
    }

    pub fn set_config(&self, folders: &[SyncFolderConfig]) -> anyhow::Result<()> {
        if self.legacy() {
            if let Some(first) = self.config().first() {
                self.write("legacy.json", &json!({ "name": first.name }))?;
            }
        }
        self.write("config.json", &json!({ "folders": folders.iter().map(SyncFolderConfig::to_json).collect::<Vec<_>>() }))
    }

    /// The folder that took over the 0.3.0 files (its old cache and bases are still read).
    fn legacy_name(&self) -> Option<String> {
        if self.legacy() {
            return self.config().first().map(|f| f.name.clone());
        }
        read_json(&self.dir.join("legacy.json")).and_then(|j| j.get("name").and_then(Value::as_str).map(str::to_string))
    }

    pub fn cache(&self, name: &str) -> Index {
        let mut j = read_json(&self.dir.join(format!("index-{}.json", key_of(name))));
        if j.is_none() && self.legacy_name().as_deref() == Some(name) {
            j = read_json(&self.dir.join("index.json"));
        }
        let mut m = Index::new();
        for f in j.as_ref().and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default() {
            if let Some(s) = FileState::from_json(f) {
                m.set(s.rel.clone(), s);
            }
        }
        m
    }

    pub fn set_cache(&self, name: &str, m: &Index) -> anyhow::Result<()> {
        self.write(&format!("index-{}.json", key_of(name)), &Value::Array(m.values().map(FileState::to_json).collect()))
    }

    pub fn base(&self, name: &str, partner: &str) -> anyhow::Result<Vec<(String, String)>> {
        anyhow::ensure!(hex64(partner), "invalid device id");
        let mut j = read_json(&self.dir.join(format!("base-{}-{partner}.json", key_of(name))));
        if j.is_none() && self.legacy_name().as_deref() == Some(name) {
            j = read_json(&self.dir.join(format!("base-{partner}.json")));
        }
        Ok(j.as_ref().and_then(Value::as_object).map(|o| o.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect()).unwrap_or_default())
    }

    pub fn set_base(&self, name: &str, partner: &str, m: &[(String, String)]) -> anyhow::Result<()> {
        anyhow::ensure!(hex64(partner), "invalid device id");
        let o: Map<String, Value> = m.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
        self.write(&format!("base-{}-{partner}.json", key_of(name)), &Value::Object(o))
    }

    /// Forgets a folder's cache and bases (it was removed from sync; its files stay where they are).
    pub fn forget(&self, name: &str) {
        let k = key_of(name);
        let Ok(rd) = std::fs::read_dir(&self.dir) else { return };
        for e in rd.flatten() {
            let f = e.file_name().to_string_lossy().into_owned();
            if f == format!("index-{k}.json") || f.starts_with(&format!("base-{k}-")) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

// ---- routes -----------------------------------------------------------------------------------

/// A sync route's answer: status, content type, body.
pub type SyncReply = (u16, Option<&'static str>, Bytes);

/// The receiver's `sync/...` handler: (peer, method, segments after "sync", raw query).
pub type SyncHook = Box<dyn Fn(String, String, Vec<String>, Option<String>) -> BoxFut<'static, SyncReply> + Send + Sync>;

fn json_reply(status: u16, body: Option<Value>) -> SyncReply {
    match body {
        Some(v) => (status, Some("application/json"), Bytes::from(v.to_string())),
        None => (status, None, Bytes::new()),
    }
}

/// `mesh/v1/sync/...` for partners this device ticked:
///   GET  index?f=<name>                         {v:1, files:[{rel,size,mtime,hash}]}
///   GET  file?f=<name>&rel=&hash=&offset=&len=  raw bytes (len <= 4 MiB); 409 changed if the file no longer has that hash
///   POST poke?f=<name>                          "I changed": the partner pulls soon (204)
/// Folders are matched by name; without f (a 0.3.0 partner) the first folder shared with the peer.
pub fn routes(store: Arc<SyncStore>, on_poke: Arc<dyn Fn(&str, Option<&str>) + Send + Sync>) -> SyncHook {
    Box::new(move |peer, method, seg, query| {
        let (store, on_poke) = (store.clone(), on_poke.clone());
        Box::pin(async move { tokio::task::spawn_blocking(move || route(&store, &*on_poke, &peer, &method, &seg, query.as_deref())).await.unwrap_or_else(|_| json_reply(500, Some(json!({ "error": "internal" })))) })
    })
}

fn route(store: &SyncStore, on_poke: &(dyn Fn(&str, Option<&str>) + Send + Sync), peer: &str, method: &str, seg: &[String], query: Option<&str>) -> SyncReply {
    let q = crate::localsend::query(query);
    let folders = store.config();
    let f = q.get("f");
    let mine: Vec<&SyncFolderConfig> = folders.iter().filter(|x| x.partners.iter().any(|p| p == peer)).collect();
    if method == "POST" && seg.len() == 1 && seg[0] == "poke" {
        if mine.is_empty() {
            return json_reply(403, Some(json!({ "error": "not-a-sync-partner" })));
        }
        on_poke(peer, f.map(String::as_str));
        return json_reply(204, None);
    }
    let cfg = match f {
        None => mine.first().copied(),
        Some(f) => folders.iter().find(|x| &x.name == f),
    };
    let Some(cfg) = cfg else { return json_reply(404, Some(json!({ "error": "no-such-folder" }))) };
    if !cfg.partners.iter().any(|p| p == peer) {
        return json_reply(403, Some(json!({ "error": "not-a-sync-partner" })));
    }
    let Ok(folder) = store.folder(&cfg.folder) else { return json_reply(500, Some(json!({ "error": "internal" }))) };
    if method == "GET" && seg.len() == 1 && seg[0] == "index" {
        let files = match folder.scan(&store.cache(&cfg.name)) {
            Ok(f) => f,
            Err(_) => return json_reply(500, Some(json!({ "error": "internal" }))),
        };
        let _ = store.set_cache(&cfg.name, &files);
        return json_reply(200, Some(json!({ "v": 1, "files": files.values().map(FileState::to_json).collect::<Vec<_>>() })));
    }
    if method == "GET" && seg.len() == 1 && seg[0] == "file" {
        let raw: Vec<u16> = q.get("rel").map(String::as_str).unwrap_or("").encode_utf16().collect();
        let Ok(rel) = safe_rel_path(&raw) else { return json_reply(400, Some(json!({ "error": "bad-path" }))) };
        let num = |k: &str, dflt: f64| match q.get(k) {
            None => dflt,
            Some(v) => crate::guest::js_number(Some(v)),
        };
        let (offset, len) = (num("offset", 0.0), num("len", SYNC_SLICE as f64));
        let int = |n: f64| n.is_finite() && n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0;
        if rel.is_empty() || ignored(&rel) || !int(offset) || offset < 0.0 || !int(len) || len < 1.0 || len > SYNC_SLICE as f64 {
            return json_reply(400, Some(json!({ "error": "bad-request" })));
        }
        let Some(st) = folder.state(&rel, &store.cache(&cfg.name)) else { return json_reply(404, Some(json!({ "error": "not-found" }))) };
        if Some(&st.hash) != q.get("hash") {
            return json_reply(409, Some(json!({ "error": "changed" })));
        }
        let want = (len as u64).min(st.size.saturating_sub(offset as u64));
        return match folder.read(&rel, offset as u64, want) {
            Ok(b) => (200, Some("application/octet-stream"), Bytes::from(b)),
            Err(_) => json_reply(500, Some(json!({ "error": "internal" }))),
        };
    }
    json_reply(404, Some(json!({ "error": "not-found" })))
}

// ---- one round --------------------------------------------------------------------------------

pub struct RoundOptions {
    pub folder: PathBuf,
    /// The folder's sync name (matches the partner's folder; sent as ?f=).
    pub name: String,
    pub store: Arc<SyncStore>,
    pub transport: Arc<dyn Transport>,
    /// This device's id and the partner's (for tie-breaks), and the partner's name (for conflict copies).
    pub self_id: String,
    pub partner: String,
    pub partner_alias: String,
    pub cancel: Option<Arc<AtomicBool>>,
    /// Now (ms); None: the clock.
    pub now: Option<u64>,
}

#[derive(Debug, Default, Clone)]
pub struct RoundResult {
    pub pulled: u64,
    pub deleted: u64,
    pub conflicts: u64,
    /// Paths that could not be done this round (retried next round).
    pub errors: Vec<(String, String)>,
    /// The scan found changes since the last one: the partner should pull.
    pub local_changed: bool,
}

impl RoundResult {
    pub fn to_json(&self) -> Value {
        json!({ "pulled": self.pulled, "deleted": self.deleted, "conflicts": self.conflicts, "errors": self.errors.iter().map(|(r, e)| json!({ "rel": r, "error": e })).collect::<Vec<_>>() })
    }
}

/// URLSearchParams encoding of one value.
fn form(s: &str) -> String {
    s.bytes().map(|c| if c.is_ascii_alphanumeric() || b"*-._".contains(&c) { (c as char).to_string() } else if c == b' ' { "+".into() } else { format!("%{c:02X}") }).collect()
}

fn parse_index(j: &Value) -> anyhow::Result<Index> {
    let files = j.get("files").and_then(Value::as_array).ok_or_else(|| anyhow::anyhow!("bad sync index"))?;
    let mut out = Index::new();
    for f in files {
        let (Some(rel), Some(hash)) = (f.get("rel").and_then(Value::as_str), f.get("hash").and_then(Value::as_str)) else { continue };
        if !hex64(hash) {
            continue;
        }
        let size = f.get("size").and_then(Value::as_f64).filter(|s| s.is_finite() && s.fract() == 0.0 && *s >= 0.0 && *s <= 9_007_199_254_740_991.0);
        let mtime = f.get("mtime").and_then(Value::as_f64).filter(|m| m.is_finite());
        let (Some(size), Some(mtime)) = (size, mtime) else { continue };
        let units: Vec<u16> = rel.encode_utf16().collect();
        let Ok(safe) = safe_rel_path(&units) else { continue };
        if safe.is_empty() || safe != rel || ignored(&safe) {
            continue;
        }
        out.set(safe.clone(), FileState { rel: safe, size: size as u64, mtime: mtime.floor() as i64, hash: hash.into() });
    }
    Ok(out)
}

/// Moves `rel` into the Deleted folder, keeping its path (a free name if that is taken).
fn to_deleted(folder: &Path, rel: &str) -> anyhow::Result<()> {
    let mut parts: Vec<&str> = std::iter::once(DELETED_DIR).chain(rel.split('/')).collect();
    let base = parts.pop().expect("a name");
    let dir = ensure_dir(folder, &parts)?;
    std::fs::rename(crate::os::below(folder, rel), dir.join(unique_name(&dir, base)?))?;
    Ok(())
}

/// Empties rounds of the old hidden trash (0.3.0–0.3.2) older than TRASH_DAYS.
fn prune_trash(folder: &Path, now: u64) {
    let dir = folder.join(TRASH_DIR);
    let Ok(rd) = std::fs::read_dir(&dir) else { return };
    for e in rd.flatten() {
        let Ok(st) = std::fs::symlink_metadata(e.path()) else { continue };
        if (now as i64 - mtime_ms(&st)) as f64 > (TRASH_DAYS * 86_400_000) as f64 {
            let p = e.path();
            let _ = if st.is_dir() { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) };
        }
    }
}

async fn download(o: &RoundOptions, folder: &Folder, r: &FileState) -> anyhow::Result<PathBuf> {
    let part = folder.partial_dir()?.join(&r.hash);
    let mut have = match std::fs::symlink_metadata(&part) {
        Ok(st) if st.is_file() && st.len() <= r.size => st.len(), // resume
        _ => 0,
    };
    let mut h = std::fs::OpenOptions::new().write(true).create(true).truncate(have == 0).open(&part)?;
    while have < r.size {
        let len = SYNC_SLICE.min(r.size - have);
        let path = format!("/mesh/v1/sync/file?f={}&rel={}&hash={}&offset={have}&len={len}", form(&o.name), form(&r.rel), form(&r.hash));
        let res = o.transport.request("GET", &path, Bytes::new(), None, REQ_TIMEOUT).await?;
        if res.status == 409 {
            anyhow::bail!("changed on the partner");
        }
        if res.status != 200 || res.body.is_empty() {
            anyhow::bail!("http-{}", res.status);
        }
        h.seek(SeekFrom::Start(have))?;
        h.write_all(&res.body)?;
        have += res.body.len() as u64;
    }
    drop(h);
    if hash_file(&part)? != r.hash {
        let _ = std::fs::remove_file(&part);
        anyhow::bail!("integrity");
    }
    Ok(part)
}

fn utf16_order(a: &String, b: &String) -> std::cmp::Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// One pull round against one partner.
pub async fn sync_round(o: &RoundOptions) -> anyhow::Result<RoundResult> {
    let now = o.now.unwrap_or_else(crate::guest::now_ms);
    let cache = o.store.cache(&o.name);
    let folder = o.store.folder(&o.folder.to_string_lossy())?;
    let mut local = folder.scan(&cache)?;
    let local_changed = local.len() != cache.len() || local.values().any(|f| cache.get(&f.rel).map(|c| &c.hash) != Some(&f.hash));
    let res = o.transport.request("GET", &format!("/mesh/v1/sync/index?f={}", form(&o.name)), Bytes::new(), None, REQ_TIMEOUT).await?;
    if res.status != 200 {
        let err = res.json().ok().flatten().and_then(|j| j.get("error").and_then(Value::as_str).map(|e| format!(" {e}"))).unwrap_or_default();
        anyhow::bail!("sync: the partner answered {}{err}", res.status);
    }
    let remote = parse_index(&res.json()?.ok_or_else(|| anyhow::anyhow!("bad sync index"))?)?;
    let base_list = o.store.base(&o.name, &o.partner)?;
    let mut base: HashMap<String, String> = base_list.iter().cloned().collect();
    let mut base_order: Vec<String> = base_list.into_iter().map(|(k, _)| k).collect();
    let mut out = RoundResult { local_changed, ..Default::default() };
    let rels: BTreeSet<String> = local.keys().chain(remote.keys()).chain(base.keys()).cloned().collect();
    let mut rels: Vec<String> = rels.into_iter().collect();
    rels.sort_by(utf16_order);
    for rel in rels {
        if o.cancel.as_ref().is_some_and(|c| c.load(Ordering::SeqCst)) {
            break;
        }
        let l = local.get(&rel).cloned();
        let r = remote.get(&rel).cloned();
        let d = decide(
            &SideState { hash: l.as_ref().map(|x| x.hash.as_str()), mtime: l.as_ref().map(|x| x.mtime).unwrap_or(0) },
            &SideState { hash: r.as_ref().map(|x| x.hash.as_str()), mtime: r.as_ref().map(|x| x.mtime).unwrap_or(0) },
            base.get(&rel).map(String::as_str),
            &o.self_id,
            &o.partner,
        );
        let step = async {
            let new_base = match &d {
                Decision::Keep => return Ok(None),
                Decision::Agree(b) => b.clone(),
                Decision::Take(b) | Decision::ConflictTake(b) => {
                    // act only if the local file is still what the decision saw (else: next round)
                    let cur = folder.state(&rel, &cache);
                    if cur.map(|c| c.hash) != l.as_ref().map(|x| x.hash.clone()) {
                        return Ok(None);
                    }
                    if matches!(d, Decision::ConflictTake(_)) && l.is_some() {
                        folder.keep_copy(&rel, &conflict_name(rel.rsplit('/').next().unwrap_or(&rel), &o.partner_alias, now))?;
                        local.delete(&rel);
                        out.conflicts += 1;
                    }
                    if let Some(r) = &r {
                        let part = download(o, &folder, r).await?;
                        folder.ensure_parent(&rel)?;
                        if matches!(d, Decision::Take(_)) && l.is_some() {
                            folder.to_deleted(&rel)?; // the replaced version
                        }
                        folder.commit(&part, &rel, r.mtime, now)?;
                        local.set(rel.clone(), r.clone());
                        out.pulled += 1;
                    } else if l.is_some() {
                        folder.to_deleted(&rel)?;
                        local.delete(&rel);
                        out.deleted += 1;
                    }
                    b.clone()
                }
            };
            anyhow::Ok(Some(new_base))
        };
        let result = step.await;
        match result {
            Ok(None) => {}
            Ok(Some(None)) => {
                base.remove(&rel);
                base_order.retain(|k| k != &rel);
            }
            Ok(Some(Some(h))) => {
                if base.insert(rel.clone(), h).is_none() {
                    base_order.push(rel.clone());
                }
            }
            Err(e) => out.errors.push((rel.clone(), e.to_string())),
        }
    }
    o.store.set_cache(&o.name, &local)?;
    let base_out: Vec<(String, String)> = base_order.iter().filter_map(|k| Some((k.clone(), base.get(k)?.clone()))).collect();
    o.store.set_base(&o.name, &o.partner, &base_out)?;
    folder.prune_trash(now);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decisions_and_names() {
        let s = |h: Option<&'static str>, m: i64| SideState { hash: h, mtime: m };
        assert_eq!(decide(&s(Some("a"), 1), &s(Some("a"), 2), None, "x", "y"), Decision::Agree(Some("a".into())));
        assert_eq!(decide(&s(Some("a"), 1), &s(Some("b"), 2), Some("a"), "x", "y"), Decision::Take(Some("b".into())));
        assert_eq!(decide(&s(Some("b"), 1), &s(Some("a"), 2), Some("a"), "x", "y"), Decision::Keep);
        assert_eq!(decide(&s(None, 0), &s(Some("b"), 2), Some("a"), "x", "y"), Decision::Take(Some("b".into())));
        assert_eq!(decide(&s(Some("b"), 1), &s(None, 0), Some("a"), "x", "y"), Decision::Keep);
        assert_eq!(decide(&s(Some("b"), 5), &s(Some("c"), 5), Some("a"), "x", "y"), Decision::ConflictTake(Some("c".into())));
        assert_eq!(decide(&s(Some("b"), 5), &s(Some("c"), 5), Some("a"), "y", "x"), Decision::Keep);
        assert!(ignored("a/.meshdrop-partial/x") && ignored("Deleted/x") && ignored("x.part") && ignored("THUMBS.DB") && !ignored("Deletedx") && !ignored("a/b.txt"));
        assert!(conflict_name("photo.jpg", "Ph/one", 0).starts_with("photo (conflict from Ph_one ") && conflict_name(".bashrc", "x", 0).ends_with(')'));
        assert_eq!(default_sync_name("C:\\Users\\me\\Photos\\"), "Photos");
        assert_eq!(default_sync_name("content://x/tree/primary%3ADCIM"), "primary:DCIM");
        assert!(valid_sync_name("Photos") && !valid_sync_name(" x") && !valid_sync_name("a/b") && !valid_sync_name(""));
    }
}
