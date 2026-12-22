//! Files that only the app can reach (Android: MediaStore and content URIs). The engine asks it over
//! `jsbridge::ask`, one request per step:
//!
//! - `inboxKind {rel}`: "none" | "dir" | "file" | "other"; `inboxMkdirs {rel}`
//! - `inboxPublish {rel, path, mime}`: moves the finished file at `path` to `rel`; the path it landed
//!   at, or null when the name is taken
//! - `inboxHash {rel}`: the SHA-256 of a landed file, or null; `inboxLocate {rel}`: its local name
//! - `srcOpen {ref}`: `{fd, mtimeMs}` (a descriptor the core then owns) or `{path, mtimeMs}`
//! - a picked sync folder (`folder` is its reference): `syncCheck`, `syncList` (`[[rel, size, mtimeMs]]`),
//!   `syncStat {rel}` (`[size, mtimeMs]` or null), `syncOpen {rel}` (as `srcOpen`), `syncExists {rel}`,
//!   `syncCommit {rel, path, mtimeMs}`, `syncRename {rel, to}`, `syncPruneTrash {before}`
//!
//! These calls block; they run where the engine already does blocking file work.

use crate::inbox::{Sink, SinkKind};
use crate::jsbridge::{ask, Emit};
use crate::sender::RefOpener;
use serde_json::{json, Value};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const QUICK: Duration = Duration::from_secs(30);
/// Publishing copies the whole file, hashing reads it.
const WHOLE_FILE: Duration = Duration::from_secs(60 * 60);
/// Open references kept per send (every one holds a descriptor).
const KEEP_OPEN: usize = 16;

fn ask_now(emit: &Emit, req: Value, timeout: Duration) -> io::Result<Value> {
    tokio::task::block_in_place(|| crate::runtime().block_on(ask(emit, req, timeout))).map_err(|e| io::Error::other(e.to_string()))
}

/// How a sink finds the app: the engine it belongs to is made after it.
pub type AskFn = Box<dyn Fn() -> Option<Emit> + Send + Sync>;

/// The app's inbox.
pub struct AppSink(pub AskFn);

impl AppSink {
    fn ask(&self, req: Value, timeout: Duration) -> io::Result<Value> {
        let emit = (self.0)().ok_or_else(|| io::Error::other("the app is gone"))?;
        ask_now(&emit, req, timeout)
    }
}

impl Sink for AppSink {
    fn kind(&self, rel: &str) -> io::Result<SinkKind> {
        match self.ask(json!({ "op": "inboxKind", "rel": rel }), QUICK)?.as_str() {
            Some("none") => Ok(SinkKind::None),
            Some("dir") => Ok(SinkKind::Dir),
            Some("file") => Ok(SinkKind::File),
            Some("other") => Ok(SinkKind::Other),
            _ => Err(io::Error::other("bad inboxKind answer")),
        }
    }

    fn mkdirs(&self, rel_dir: &str) -> io::Result<()> {
        self.ask(json!({ "op": "inboxMkdirs", "rel": rel_dir }), QUICK).map(|_| ())
    }

    fn publish(&self, rel: &str, data: &Path, mime: &str) -> io::Result<Option<String>> {
        let v = self.ask(json!({ "op": "inboxPublish", "rel": rel, "path": data.to_string_lossy(), "mime": mime }), WHOLE_FILE)?;
        Ok(v.as_str().map(String::from))
    }

    fn sha256(&self, rel: &str) -> io::Result<Option<String>> {
        Ok(self.ask(json!({ "op": "inboxHash", "rel": rel }), WHOLE_FILE)?.as_str().map(String::from))
    }

    fn locate(&self, rel: &str) -> PathBuf {
        self.ask(json!({ "op": "inboxLocate", "rel": rel }), QUICK).ok().and_then(|v| v.as_str().map(PathBuf::from)).unwrap_or_else(|| rel.into())
    }
}

/// The file an answer names: `{fd}` or `{path}`.
fn opened(v: &Value) -> io::Result<File> {
    if let Some(fd) = v["fd"].as_i64().filter(|n| (3..=i32::MAX as i64).contains(n)) {
        use std::os::fd::FromRawFd;
        // SAFETY: the app detached this descriptor for us; nobody else closes it
        return Ok(unsafe { File::from_raw_fd(fd as i32) });
    }
    match v["path"].as_str() {
        Some(p) => File::open(p),
        None => Err(io::Error::other("bad answer to an open request")),
    }
}

/// A picked sync folder.
pub struct AppTree {
    pub emit: Emit,
    pub folder: String,
}

impl AppTree {
    fn ask(&self, op: &str, mut req: Value) -> io::Result<Value> {
        req["op"] = json!(op);
        req["folder"] = json!(self.folder);
        // a big folder takes a while to list, a big file to copy
        ask_now(&self.emit, req, WHOLE_FILE)
    }
}

impl crate::sync::SyncTree for AppTree {
    fn check(&self) -> io::Result<()> {
        self.ask("syncCheck", json!({})).map(|_| ())
    }

    fn list(&self) -> io::Result<Vec<(String, u64, i64)>> {
        let v = self.ask("syncList", json!({}))?;
        let files = v.as_array().ok_or_else(|| io::Error::other("bad syncList answer"))?;
        Ok(files.iter().filter_map(|f| Some((f[0].as_str()?.to_string(), f[1].as_u64()?, f[2].as_i64()?))).collect())
    }

    fn stat(&self, rel: &str) -> io::Result<Option<(u64, i64)>> {
        let v = self.ask("syncStat", json!({ "rel": rel }))?;
        Ok(v[0].as_u64().zip(v[1].as_i64()))
    }

    fn open(&self, rel: &str) -> io::Result<File> {
        opened(&self.ask("syncOpen", json!({ "rel": rel }))?)
    }

    fn commit(&self, data: &Path, rel: &str, mtime: i64) -> io::Result<()> {
        self.ask("syncCommit", json!({ "rel": rel, "path": data.to_string_lossy(), "mtimeMs": mtime })).map(|_| ())
    }

    fn rename(&self, rel: &str, dest: &str) -> io::Result<()> {
        self.ask("syncRename", json!({ "rel": rel, "to": dest })).map(|_| ())
    }

    fn exists(&self, rel: &str) -> io::Result<bool> {
        self.ask("syncExists", json!({ "rel": rel })).map(|v| v == true)
    }

    fn prune_trash(&self, cutoff_ms: i64) -> io::Result<()> {
        self.ask("syncPruneTrash", json!({ "before": cutoff_ms })).map(|_| ())
    }
}

type Opened = Arc<(File, f64)>;

/// Opens references for one send, keeping the last few open so each chunk need not ask again.
pub struct AppOpener {
    emit: Emit,
    open: Mutex<Vec<(String, Opened)>>,
}

impl AppOpener {
    pub fn new(emit: Emit) -> AppOpener {
        AppOpener { emit, open: Mutex::new(Vec::new()) }
    }
}

impl RefOpener for AppOpener {
    fn open(&self, reference: &str) -> io::Result<Opened> {
        {
            let mut o = self.open.lock().unwrap();
            if let Some(i) = o.iter().position(|(r, _)| r == reference) {
                let hit = o.remove(i);
                o.push(hit.clone());
                return Ok(hit.1);
            }
        }
        let v = ask_now(&self.emit, json!({ "op": "srcOpen", "ref": reference }), QUICK)?;
        let file = opened(&v)?;
        let f = Arc::new((file, v["mtimeMs"].as_f64().unwrap_or(0.0)));
        let mut o = self.open.lock().unwrap();
        o.push((reference.to_string(), f.clone()));
        if o.len() > KEEP_OPEN {
            o.remove(0);
        }
        Ok(f)
    }
}
