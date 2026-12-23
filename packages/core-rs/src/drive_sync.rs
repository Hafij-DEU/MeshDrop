//! Live Sync: one round of keeping a Google Drive folder like a folder on this PC. It scans the folder,
//! finds the changed files, says which to upload (the app queues them), and moves files deleted here to
//! Drive's Trash in mirror mode, unless so many went at once that the person has to confirm it.
//!
//! A round runs as a job: `driveSyncStart`, then `driveSyncWait` until it answers with an `end`. Each
//! answer brings only what is new, so uploads start while the rest is still being compared.

use anyhow::{Context, Result};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::ErrorKind;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, UNIX_EPOCH};
use tokio::sync::Notify;

use crate::drive::{digest, folder, list, need, text, trash};

pub(crate) type Listing = HashMap<String, Vec<Value>>;

fn plural(n: usize) -> &'static str {
    if n == 1 {
        "file"
    } else {
        "files"
    }
}

// ---- the folder on this PC ------------------------------------------------------------------------

pub(crate) struct Found {
    pub path: PathBuf,
    pub rel: String,
    size: u64,
    /// `size:mtime in ms`; what the rule remembers of a file it has handled.
    signature: String,
}

/// Every file below `root` (no links; hidden and `.part` ones only with `hidden`), and whether all of it could be read: a file missing from an
/// incomplete scan is not a deleted file.
pub(crate) fn scan(root: &Path, hidden: bool) -> (Vec<Found>, bool) {
    let (mut found, mut complete) = (Vec::new(), true);
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) => {
                complete &= e.kind() == ErrorKind::NotFound && dir != root;
                continue;
            }
        };
        for entry in entries {
            let looked = entry.and_then(|e| {
                let name = e.file_name();
                let name = name.to_string_lossy();
                if !hidden && (name.starts_with('.') || name.ends_with(".part")) {
                    return Ok(());
                }
                let kind = e.file_type()?;
                if kind.is_dir() {
                    dirs.push(e.path());
                } else if kind.is_file() {
                    let (path, m) = (e.path(), e.metadata()?);
                    let ms = m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis());
                    let rel = crate::os::slashed(path.strip_prefix(root).unwrap_or(&path));
                    found.push(Found { path, rel, size: m.len(), signature: format!("{}:{ms}", m.len()) });
                }
                Ok(())
            });
            complete &= looked.map_or_else(|e| e.kind() == ErrorKind::NotFound, |()| true);
        }
    }
    (found, complete)
}

/// Whether `gone` of `tracked` files is too many to trash without asking.
fn mass_delete(level: &str, gone: usize, tracked: usize) -> bool {
    let all = gone == tracked && tracked >= 2;
    all || match level {
        "strict" => gone >= 3,
        "relaxed" => gone >= 50 || (gone >= 10 && gone * 5 >= tracked * 4),
        _ => gone >= 10 || (gone >= 3 && gone * 2 >= tracked),
    }
}

// ---- the folder on Drive --------------------------------------------------------------------------

/// Drive's folders as far as this round has looked, by id.
pub(crate) struct Remote<'a> {
    token: &'a (dyn Fn() -> String + Sync),
    root: String,
    listings: HashMap<String, Listing>,
    /// Folder ids by path below the root.
    dirs: HashMap<String, String>,
}

impl<'a> Remote<'a> {
    pub fn new(root: &str, token: &'a (dyn Fn() -> String + Sync)) -> Remote<'a> {
        Remote { token, root: root.into(), listings: HashMap::new(), dirs: HashMap::new() }
    }

    pub fn token(&self) -> String {
        (self.token)()
    }

    pub async fn listing(&mut self, id: &str) -> Result<&mut Listing> {
        if !self.listings.contains_key(id) {
            let all = list(&json!({ "token": (self.token)(), "parentId": id, "natural": true })).await?;
            let mut by_name = Listing::new();
            for f in all.as_array().into_iter().flatten() {
                by_name.entry(f["name"].as_str().unwrap_or("").into()).or_default().push(f.clone());
            }
            self.listings.insert(id.into(), by_name);
        }
        Ok(self.listings.get_mut(id).expect("just listed"))
    }

    pub fn know(&mut self, dir: &str, id: &str) {
        self.dirs.insert(format!("/{dir}"), id.into());
    }

    /// The folder for `dir` (a path below the root), made when it is not there.
    pub async fn ensure(&mut self, dir: &str) -> Result<String> {
        let (mut id, mut at) = (self.root.clone(), String::new());
        for part in dir.split('/').filter(|p| !p.is_empty()) {
            at = format!("{at}/{part}");
            id = match self.dirs.get(&at) {
                Some(known) => known.clone(),
                None => {
                    let f = folder(&json!({ "token": (self.token)(), "name": part, "parentId": id, "find": true })).await?;
                    let new = need(&f, "id")?.to_owned();
                    self.dirs.insert(at.clone(), new.clone());
                    new
                }
            };
        }
        Ok(id)
    }

    /// The files at `rel` and the folder they are in; none when a folder on the way is not on Drive.
    async fn files_at(&mut self, rel: &str) -> Result<Option<(String, Vec<String>)>> {
        let (dir, name) = rel.rsplit_once('/').unwrap_or(("", rel));
        let mut id = self.root.clone();
        for part in dir.split('/').filter(|p| !p.is_empty()) {
            let next = self.listing(&id).await?.get(part).and_then(|l| l.iter().find(|f| f["isFolder"] == true)).and_then(|f| text(f, "id")).map(String::from);
            match next {
                Some(n) => id = n,
                None => return Ok(None),
            }
        }
        let ids = self.listing(&id).await?.get(name).into_iter().flatten().filter(|f| f["isFolder"] != true).filter_map(|f| text(f, "id")).map(String::from).collect();
        Ok(Some((id, ids)))
    }

    /// Moves the files at `rel` to Trash: how many went, and whether all did.
    async fn trash(&mut self, rel: &str) -> Result<(usize, bool)> {
        let Some((dir, ids)) = self.files_at(rel).await? else { return Ok((0, true)) };
        if ids.is_empty() {
            return Ok((0, true));
        }
        let r = trash(&json!({ "token": (self.token)(), "ids": ids })).await?;
        let all = r["failed"] == 0;
        if all {
            self.listing(&dir).await?.remove(rel.rsplit_once('/').map_or(rel, |(_, name)| name));
        }
        Ok((r["trashed"].as_u64().unwrap_or(0) as usize, all))
    }
}

/// Whether one of the files Drive has under this name is this very file (same size and checksum): the
/// checksum that says so.
pub(crate) async fn on_drive(path: &Path, size: u64, same_name: &[Value]) -> Result<Option<(&'static str, String)>> {
    let same_size: Vec<&Value> = same_name.iter().filter(|f| f["size"].as_u64() == Some(size)).collect();
    // MD5 only for the files that have no SHA-256
    for (algo, key) in [("sha256", "sha256Checksum"), ("md5", "md5Checksum")] {
        let sums: Vec<&str> = same_size.iter().filter(|f| algo == "sha256" || text(f, "sha256Checksum").is_none()).filter_map(|f| text(f, key)).collect();
        if !sums.is_empty() {
            let mine = digest(&File::open(path)?, algo).await?;
            if sums.iter().any(|s| s.eq_ignore_ascii_case(&mine)) {
                return Ok(Some((algo, mine)));
            }
        }
    }
    Ok(None)
}

/// `name (2).ext`, or the next number that is free.
pub(crate) fn numbered(name: &str, folder: bool, taken: impl Fn(&str) -> bool) -> String {
    let (stem, ext) = match name.rfind('.') {
        Some(dot) if dot > 0 && !folder => name.split_at(dot),
        _ => (name, ""),
    };
    (2..).map(|n| format!("{stem} ({n}){ext}")).find(|n| !taken(n)).expect("a free number")
}

// ---- one round ------------------------------------------------------------------------------------

#[derive(Default)]
pub(crate) struct News {
    pub checked: usize,
    pub total: usize,
    /// Folders found or made on Drive, by path: their ids (`drive_folder`).
    pub made: Map<String, Value>,
    /// `{rel, signature, path, parentId, fileName?, updateId?}`: to be queued by the app.
    uploads: Vec<Value>,
    /// Files that are on Drive already, by path: their signatures.
    synced: Map<String, Value>,
    /// Paths the rule no longer follows.
    dropped: Vec<String>,
    end: Option<Value>,
}

pub(crate) struct Job {
    token: Mutex<String>,
    news: Mutex<News>,
    ended: Notify,
    cancelled: AtomicBool,
}

impl Job {
    pub fn token(&self) -> String {
        self.token.lock().unwrap().clone()
    }

    pub fn stopped(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub fn news<R>(&self, f: impl FnOnce(&mut News) -> R) -> R {
        f(&mut self.news.lock().unwrap())
    }
}

struct Rule {
    local: PathBuf,
    drive: String,
    mode: String,
    protection: String,
    synced: Map<String, Value>,
    /// Uploads already in the app's queue: (Drive folder, local path).
    queued: HashSet<(String, String)>,
}

fn warning(files: &[String], tracked: usize, reason: String) -> Value {
    json!({ "count": files.len(), "totalTracked": tracked, "reason": reason, "files": files })
}

/// `{message, changed, pendingDelete?, clearPending?, finished?}`; None when it was stopped.
async fn round(j: &Job, r: Rule) -> Result<Option<Value>> {
    let stopped = || j.stopped();
    let token = || j.token();
    let mirror = r.mode == "mirror";
    if !r.local.is_dir() {
        if mirror && !r.synced.is_empty() {
            let files: Vec<String> = r.synced.keys().cloned().collect();
            let n = files.len();
            return Ok(Some(json!({
                "message": format!("⚠️ Safety pause: local folder missing ({n} files). Nothing deleted from Google Drive — confirm in Live Sync."), "changed": true,
                "pendingDelete": warning(&files, n, "The local synced folder was deleted, moved, or unmounted.".into()),
            })));
        }
        anyhow::bail!("Live Sync folder is unavailable.");
    }
    let root = r.local.clone();
    let (found, complete) = tokio::task::spawn_blocking(move || scan(&root, true)).await?;
    j.news.lock().unwrap().total = found.len();
    let mut drive = Remote::new(&r.drive, &token);
    let mut tracked: HashSet<&str> = r.synced.keys().map(String::as_str).collect();
    let (mut available, mut queued, mut waiting) = (0, 0, 0);
    for (i, f) in found.iter().enumerate() {
        if stopped() {
            return Ok(None);
        }
        j.news.lock().unwrap().checked = i;
        if r.synced.get(&f.rel).and_then(Value::as_str) == Some(&f.signature) {
            continue;
        }
        let (dir, name) = f.rel.rsplit_once('/').unwrap_or(("", &f.rel));
        let parent = drive.ensure(dir).await?;
        let path = f.path.to_string_lossy().into_owned();
        if r.queued.contains(&(parent.clone(), path.clone())) {
            waiting += 1;
            continue;
        }
        let listing = drive.listing(&parent).await?;
        let same_name: Vec<Value> = listing.get(name).into_iter().flatten().filter(|f| f["isFolder"] != true).cloned().collect();
        let there = match on_drive(&f.path, f.size, &same_name).await {
            Err(_) if !f.path.exists() => continue, // deleted meanwhile: the next round sees it
            r => r?.is_some(),
        };
        if stopped() {
            return Ok(None);
        }
        tracked.insert(&f.rel);
        if there {
            available += 1;
            j.news.lock().unwrap().synced.insert(f.rel.clone(), json!(f.signature));
            continue;
        }
        let mut up = json!({ "rel": f.rel, "signature": f.signature, "path": path, "parentId": parent });
        if let Some(old) = same_name.first() {
            if r.mode == "keep-all-numbered" {
                let free = numbered(name, false, |n| listing.contains_key(n));
                up["fileName"] = json!(free);
                listing.insert(free, vec![json!({ "id": "pending", "isFolder": false, "size": f.size })]);
            } else {
                up["fileName"] = json!(name);
                up["updateId"] = old["id"].clone();
            }
        }
        queued += 1;
        j.news.lock().unwrap().uploads.push(up);
    }

    // files deleted here; an unreadable folder must not pass for deleted files
    let here: HashSet<&str> = found.iter().map(|f| f.rel.as_str()).collect();
    let gone: Vec<String> = if complete { r.synced.keys().filter(|k| !here.contains(k.as_str())).cloned().collect() } else { Vec::new() };
    if mirror && !gone.is_empty() && mass_delete(&r.protection, gone.len(), tracked.len()) {
        let (n, all) = (gone.len(), tracked.len());
        let reason = if n == all { "All tracked files in this folder were deleted or moved.".into() } else { format!("{n} of {all} tracked files were deleted at once.") };
        return Ok(Some(json!({
            "message": format!("⚠️ Safety pause: {n} files deleted locally. Nothing deleted from Google Drive — confirm in Live Sync."), "changed": true, "finished": true,
            "pendingDelete": warning(&gone, all, reason),
        })));
    }
    let clear = complete && gone.is_empty();
    let mut trashed = 0;
    for rel in gone {
        if stopped() {
            return Ok(None);
        }
        if mirror {
            match drive.trash(&rel).await {
                Ok((n, all)) => {
                    trashed += n;
                    if !all {
                        continue; // still followed: the next round tries again
                    }
                }
                Err(_) => continue,
            }
        }
        j.news.lock().unwrap().dropped.push(rel);
    }

    let mut m: Vec<String> = Vec::new();
    if available > 0 {
        m.push(format!("Already available on Google Drive: {available} {}.", plural(available)));
    }
    if queued > 0 {
        m.push(format!("Queued {queued} {} for upload.", plural(queued)));
    }
    if trashed > 0 {
        m.push(format!("Moved {trashed} deleted {} to Drive Trash.", plural(trashed)));
    }
    if waiting > 0 {
        m.push(format!("Already queued: {waiting} {}.", plural(waiting)));
    }
    if !complete {
        m.push("Some folders could not be read, so nothing was deleted from Google Drive.".into());
    }
    let message = if m.is_empty() { "Up to date. No local changes.".into() } else { m.join(" ") };
    Ok(Some(json!({ "message": message, "changed": available + queued + trashed > 0, "finished": true, "clearPending": clear })))
}

fn jobs() -> &'static Mutex<HashMap<u64, Arc<Job>>> {
    static J: OnceLock<Mutex<HashMap<u64, Arc<Job>>>> = OnceLock::new();
    J.get_or_init(Default::default)
}

/// `{token, localPath, driveFolderId, mode, protection, synced, queued: [[folder id, path]]}`: a job's number.
fn start(a: &Value) -> Result<Value> {
    let pair = |v: &Value| Some((v[0].as_str()?.to_owned(), v[1].as_str()?.to_owned()));
    let rule = Rule {
        local: need(a, "localPath")?.into(),
        drive: need(a, "driveFolderId")?.into(),
        mode: need(a, "mode")?.into(),
        protection: need(a, "protection")?.into(),
        synced: a["synced"].as_object().cloned().unwrap_or_default(),
        queued: a["queued"].as_array().into_iter().flatten().filter_map(pair).collect(),
    };
    begin(a.clone(), |j, _| Box::pin(async move { round(&j, rule).await }))
}

type Running = Pin<Box<dyn Future<Output = Result<Option<Value>>> + Send>>;

/// Runs `work` with a new job, for `driveSyncWait` and `driveSyncStop`: its number.
pub(crate) fn begin(a: Value, work: impl FnOnce(Arc<Job>, Value) -> Running) -> Result<Value> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let job = Arc::new(Job { token: Mutex::new(need(&a, "token")?.into()), news: Mutex::default(), ended: Notify::new(), cancelled: AtomicBool::new(false) });
    let id = NEXT.fetch_add(1, Ordering::SeqCst);
    jobs().lock().unwrap().insert(id, job.clone());
    let run = work(job.clone(), a);
    crate::runtime().spawn(async move {
        let end = match run.await {
            Ok(Some(end)) => end,
            Ok(None) => json!({ "stopped": true }),
            Err(e) => json!({ "error": e.to_string() }),
        };
        job.news.lock().unwrap().end = Some(end);
        job.ended.notify_one();
    });
    Ok(json!(id))
}

/// `{id, ms, token?}`: what is new after `ms`, or at once when the round ended.
async fn wait(a: &Value) -> Result<Value> {
    let id = a["id"].as_u64().context("missing id")?;
    let j = jobs().lock().unwrap().get(&id).cloned().context("no such round")?;
    if let Some(t) = text(a, "token") {
        *j.token.lock().unwrap() = t.into();
    }
    let _ = tokio::time::timeout(Duration::from_millis(a["ms"].as_u64().unwrap_or(500)), j.ended.notified()).await;
    let mut n = j.news.lock().unwrap();
    let end = n.end.take();
    if end.is_some() {
        jobs().lock().unwrap().remove(&id);
    }
    Ok(json!({
        "checked": n.checked, "total": n.total, "end": end,
        "uploads": std::mem::take(&mut n.uploads), "synced": std::mem::take(&mut n.synced), "dropped": std::mem::take(&mut n.dropped),
        "made": std::mem::take(&mut n.made),
    }))
}

/// `{token, driveFolderId, rels}`: moves the files at these paths to Trash (a confirmed mass delete).
async fn trash_paths(a: &Value) -> Result<Value> {
    let token = need(a, "token")?.to_owned();
    let token = move || token.clone();
    let mut drive = Remote::new(need(a, "driveFolderId")?, &token);
    let mut ids = Vec::new();
    for rel in a["rels"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        if let Ok(Some((_, found))) = drive.files_at(rel).await {
            ids.extend(found);
        }
    }
    trash(&json!({ "token": token(), "ids": ids })).await
}

/// The methods `driveSyncStart`, `driveSyncWait`, `driveSyncStop` and `driveTrashPaths`; none of these: nothing.
pub async fn call(m: &str, a: &Value) -> Option<Result<Value>> {
    Some(match m {
        "driveSyncStart" => start(a),
        "driveSyncWait" => wait(a).await,
        "driveSyncStop" => {
            if let Some(j) = a["id"].as_u64().and_then(|id| jobs().lock().unwrap().remove(&id)) {
                j.cancelled.store(true, Ordering::SeqCst);
            }
            Ok(Value::Null)
        }
        "driveTrashPaths" => trash_paths(a).await,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_before_many_deletes() {
        for (level, gone, tracked, asks) in [
            ("normal", 1, 1, false), ("normal", 2, 2, true), ("normal", 2, 3, false), ("normal", 3, 6, true), ("normal", 3, 7, false), ("normal", 9, 100, false), ("normal", 10, 1000, true),
            ("strict", 2, 100, false), ("strict", 3, 100, true), ("strict", 2, 2, true), ("strict", 1, 1, false),
            ("relaxed", 9, 10, false), ("relaxed", 10, 12, true), ("relaxed", 10, 13, false), ("relaxed", 49, 1000, false), ("relaxed", 50, 1000, true), ("relaxed", 3, 3, true),
        ] {
            assert_eq!(mass_delete(level, gone, tracked), asks, "{level} {gone}/{tracked}");
        }
    }

    #[test]
    fn numbers_names() {
        let l: Listing = [("a (2).txt", vec![]), ("x (2)", vec![])].map(|(k, v)| (k.into(), v)).into();
        assert_eq!((numbered("a.txt", false, |n| l.contains_key(n)), numbered("x", false, |n| l.contains_key(n)), numbered(".env", false, |n| l.contains_key(n)), numbered("a.tar.gz", false, |n| l.contains_key(n))), ("a (3).txt".into(), "x (3)".into(), ".env (2)".into(), "a.tar (2).gz".into()));
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_folder_makes_the_scan_incomplete() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("md-sync-{}", std::process::id()));
        fs::create_dir_all(dir.join("in/deep")).unwrap();
        for f in ["a", ".hidden", "in/deep/b"] {
            fs::write(dir.join(f), "x").unwrap();
        }
        std::os::unix::fs::symlink("a", dir.join("link")).unwrap();
        let names = || {
            let (f, complete) = scan(&dir, true);
            let mut n: Vec<String> = f.into_iter().map(|f| f.rel).collect();
            n.sort();
            (n.join(" "), complete)
        };
        assert_eq!(names(), (".hidden a in/deep/b".into(), true));
        fs::set_permissions(dir.join("in"), fs::Permissions::from_mode(0)).unwrap();
        // (root reads everything)
        if fs::read_dir(dir.join("in")).is_err() {
            assert_eq!(names(), (".hidden a".into(), false));
        }
        fs::set_permissions(dir.join("in"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }
}
