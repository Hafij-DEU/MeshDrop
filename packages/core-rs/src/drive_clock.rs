//! When the PC app's Drive work is due: a Live Sync round when its folder changed, and every two minutes for
//! all; a folder upload that waits for its next try; the queue, for transfers that wait.
//!
//! `driveClockStart` gives a number; `driveClockSet` says what to look after; `driveClockWait` answers when
//! something is due; `driveClockStop` ends it, and a wait that is under way.

use anyhow::{Context, Result};
use notify::event::{AccessKind, AccessMode, EventKind};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::Notify;

use crate::drive::text;

/// How long a folder has to be quiet before its round.
const QUIET: Duration = Duration::from_millis(1500);

struct Folder {
    path: PathBuf,
    /// The watcher, and the folder it is on: one that was replaced needs a new watcher.
    watcher: Option<(RecommendedWatcher, (u64, u64))>,
    changed: Arc<Mutex<Option<Instant>>>,
}

#[derive(Default)]
struct State {
    rules: HashMap<String, Folder>,
    /// Folder uploads that wait, and until when (ms since 1970).
    retries: Vec<(String, i64)>,
    stopped: bool,
}

struct Clock {
    every: Duration,
    next: Mutex<Instant>,
    state: Mutex<State>,
    wake: Notify,
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// Whether something in the folder is different now. Reading a file, as a round does, is not.
fn counts(kind: &EventKind) -> bool {
    match kind {
        EventKind::Access(a) => *a == AccessKind::Close(AccessMode::Write),
        _ => true,
    }
}

fn place(path: &Path) -> Option<(u64, u64)> {
    std::fs::metadata(path).ok().filter(|m| m.is_dir()).map(|m| (m.dev(), m.ino()))
}

impl Clock {
    /// Watches the folders that are there and not watched yet. Setting up a large one takes a while.
    fn watch(self: &Arc<Self>) {
        let todo: Vec<(String, PathBuf, (u64, u64), Arc<Mutex<Option<Instant>>>)> = {
            let mut s = self.state.lock().unwrap();
            let look = |(id, f): (&String, &mut Folder)| {
                let at = place(&f.path);
                if f.watcher.as_ref().is_some_and(|(_, w)| Some(*w) != at) {
                    f.watcher = None;
                }
                (f.watcher.is_none()).then_some(())?;
                Some((id.clone(), f.path.clone(), at?, f.changed.clone()))
            };
            s.rules.iter_mut().filter_map(look).collect()
        };
        for (id, path, at, changed) in todo {
            let (clock, mark) = (Arc::downgrade(self), changed.clone());
            let made = notify::recommended_watcher(move |e: notify::Result<notify::Event>| {
                if e.is_ok_and(|e| counts(&e.kind)) {
                    *mark.lock().unwrap() = Some(Instant::now());
                    if let Some(c) = clock.upgrade() {
                        c.wake.notify_one();
                    }
                }
            });
            // without a watcher (too many folders, say) the round every two minutes still finds changes
            let Ok(mut w) = made else { continue };
            if w.watch(&path, RecursiveMode::Recursive).is_err() {
                continue;
            }
            if let Some(f) = self.state.lock().unwrap().rules.get_mut(&id).filter(|f| f.path == path && f.watcher.is_none()) {
                f.watcher = Some((w, at));
            }
        }
    }

    /// `{stopped}` or `{sync: [rule], folder?, queue}`, when one of them is due; or how long to sleep.
    fn due(&self) -> std::result::Result<Value, Duration> {
        let now = Instant::now();
        let mut s = self.state.lock().unwrap();
        if s.stopped {
            return Ok(json!({ "stopped": true }));
        }
        let mut next = self.next.lock().unwrap();
        let all = now >= *next;
        if all {
            *next = now + self.every;
        }
        let mut sleep = *next - now;
        let mut sync = Vec::new();
        for (id, f) in &s.rules {
            let mut changed = f.changed.lock().unwrap();
            let quiet = changed.map(|at| (at + QUIET).saturating_duration_since(now));
            if all || quiet == Some(Duration::ZERO) {
                *changed = None;
                sync.push(id.clone());
            } else if let Some(left) = quiet {
                sleep = sleep.min(left);
            }
        }
        let ms = now_ms();
        let folder = s.retries.iter().enumerate().min_by_key(|(_, (_, at))| *at).filter(|(_, (_, at))| *at <= ms).map(|(i, _)| i);
        let folder = folder.map(|i| s.retries.remove(i).0);
        if let Some((_, at)) = s.retries.iter().min_by_key(|(_, at)| *at) {
            sleep = sleep.min(Duration::from_millis((at - ms).max(1) as u64));
        }
        if all || folder.is_some() || !sync.is_empty() {
            return Ok(json!({ "sync": sync, "folder": folder, "queue": all }));
        }
        Err(sleep)
    }
}

fn clocks() -> &'static Mutex<HashMap<u64, Arc<Clock>>> {
    static C: OnceLock<Mutex<HashMap<u64, Arc<Clock>>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

fn clock(a: &Value) -> Result<Arc<Clock>> {
    a["id"].as_u64().and_then(|id| clocks().lock().unwrap().get(&id).cloned()).context("no such clock")
}

/// `{everyMs?}`: a clock's number.
fn start(a: &Value) -> Value {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let every = Duration::from_millis(a["everyMs"].as_u64().unwrap_or(120_000).max(1));
    let id = NEXT.fetch_add(1, Ordering::SeqCst);
    clocks().lock().unwrap().insert(id, Arc::new(Clock { every, next: Mutex::new(Instant::now() + every), state: Mutex::default(), wake: Notify::new() }));
    json!(id)
}

/// `{id, rules: [{id, path}], retries: [{batchId, retryAt}]}`: what to look after, from now on.
async fn set(a: &Value) -> Result<Value> {
    let c = clock(a)?;
    {
        let mut s = c.state.lock().unwrap();
        let mut old = std::mem::take(&mut s.rules);
        for r in a["rules"].as_array().into_iter().flatten() {
            let (Some(id), Some(path)) = (text(r, "id"), text(r, "path")) else { continue };
            let kept = old.remove(id).filter(|f| f.path == Path::new(path));
            s.rules.insert(id.into(), kept.unwrap_or_else(|| Folder { path: path.into(), watcher: None, changed: Arc::default() }));
        }
        s.retries = a["retries"].as_array().into_iter().flatten().filter_map(|r| Some((text(r, "batchId")?.to_owned(), r["retryAt"].as_f64()? as i64))).collect();
    }
    c.wake.notify_one();
    let watch = c.clone();
    tokio::task::spawn_blocking(move || watch.watch()).await?;
    Ok(Value::Null)
}

async fn wait(a: &Value) -> Result<Value> {
    let c = clock(a)?;
    loop {
        match c.due() {
            Ok(due) => {
                if due["queue"] == true {
                    let watch = c.clone();
                    tokio::task::spawn_blocking(move || watch.watch());
                }
                return Ok(due);
            }
            Err(sleep) => {
                let _ = tokio::time::timeout(sleep, c.wake.notified()).await;
            }
        }
    }
}

/// The methods `driveClockStart`, `driveClockSet`, `driveClockWait` and `driveClockStop`; none of these: nothing.
pub async fn call(m: &str, a: &Value) -> Option<Result<Value>> {
    Some(match m {
        "driveClockStart" => Ok(start(a)),
        "driveClockSet" => set(a).await,
        "driveClockWait" => wait(a).await,
        "driveClockStop" => {
            if let Some(c) = a["id"].as_u64().and_then(|id| clocks().lock().unwrap().remove(&id)) {
                let mut s = c.state.lock().unwrap();
                s.stopped = true;
                s.rules.clear();
                drop(s);
                c.wake.notify_one();
            }
            Ok(Value::Null)
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[tokio::test(flavor = "multi_thread")]
    async fn says_what_is_due() {
        let dir = std::env::temp_dir().join(format!("md-clock-{}", std::process::id()));
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("sub/old"), "x").unwrap();
        let ask = |m: &'static str, a: Value| async move { call(m, &a).await.unwrap().unwrap() };
        let soon = |id: Value, ms: u64| async move { tokio::time::timeout(Duration::from_millis(ms), ask("driveClockWait", json!({ "id": id }))).await.ok() };
        let id = ask("driveClockStart", json!({ "everyMs": 6000 })).await;
        let rules = json!([{ "id": "r", "path": dir }, { "id": "gone", "path": dir.join("none") }]);
        ask("driveClockSet", json!({ "id": id, "rules": rules, "retries": [{ "batchId": "later", "retryAt": now_ms() + 60_000 }, { "batchId": "b", "retryAt": now_ms() + 200 }] })).await;
        assert_eq!(soon(id.clone(), 1000).await, Some(json!({ "sync": [], "folder": "b", "queue": false })));
        // reading does not count, a change below does, once it is quiet
        fs::read(dir.join("sub/old")).unwrap();
        assert_eq!(soon(id.clone(), 1800).await, None);
        fs::write(dir.join("sub/new"), "y").unwrap();
        let at = Instant::now();
        assert_eq!(soon(id.clone(), 2500).await, Some(json!({ "sync": ["r"], "folder": null, "queue": false })));
        assert!(at.elapsed() >= QUIET);
        let mut all = soon(id.clone(), 6000).await.unwrap();
        all["sync"].as_array_mut().unwrap().sort_by_key(|v| v.to_string());
        assert_eq!(all, json!({ "sync": ["gone", "r"], "folder": null, "queue": true }));
        let waiting = tokio::spawn(soon(id.clone(), 3000));
        tokio::time::sleep(Duration::from_millis(50)).await;
        ask("driveClockStop", json!({ "id": id })).await;
        assert_eq!(waiting.await.unwrap(), Some(json!({ "stopped": true })));
        fs::remove_dir_all(&dir).unwrap();
    }
}
