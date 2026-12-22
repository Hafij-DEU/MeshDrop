//! The app's book, shared by the desktop's controller.ts and Android's AppController.java: the transfer
//! rows of the UI and the received history (<home>/desktop-history.json, newest first, capped, 0600).
//! An engine bound to a book writes its sender and receiver events there itself, so the app hears only
//! `{source:'rows', type:'changed'}` a few times a second in place of every progress event. A book outlives
//! the engines that are bound to it (the app restarts its engine when some settings change).

use crate::trust::write_file_atomic;
use anyhow::{bail, Context, Result};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_ROWS: usize = 100;
const RATE_WINDOW_MS: i64 = 500;
/// The least time between two `changed` events that stand for progress.
const TICK_MS: i64 = 100;

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn num(v: &Value) -> i64 {
    v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)).unwrap_or(0)
}

#[derive(Default)]
struct Row {
    key: String,
    out: bool,
    device: String,
    /// None: not looked up yet (the reader of the rows does that, outside the engine's locks).
    alias: Option<String>,
    files: i64,
    bytes: i64,
    sent: i64,
    status: String,
    error: Option<String>,
    started: i64,
    opened: Option<i64>,
    tag: Option<String>,
    session: Option<String>,
    done: HashMap<i64, i64>,
    sizes: HashMap<i64, i64>,
    rate: Option<f64>,
    rate_at: Option<(i64, i64)>,
}

impl Row {
    fn sum(&mut self, now: i64) {
        let n: i64 = self.done.values().sum();
        self.sent = if self.bytes > 0 { n.min(self.bytes) } else { n };
        // speed: bytes over windows of at least RATE_WINDOW_MS, smoothed so the time left does not jump
        match self.rate_at {
            None => self.rate_at = Some((now, self.sent)),
            Some((at, sent)) if now - at >= RATE_WINDOW_MS => {
                let r = (self.sent - sent) as f64 * 1000.0 / (now - at) as f64;
                self.rate = Some(self.rate.map_or(r, |old| 0.7 * old + 0.3 * r));
                self.rate_at = Some((now, self.sent));
            }
            _ => {}
        }
    }

    fn view(&self) -> Value {
        let mut v = json!({
            "key": self.key, "direction": if self.out { "out" } else { "in" }, "deviceId": self.device,
            "alias": self.alias.clone().unwrap_or_else(|| self.device.chars().take(8).collect()),
            "files": self.files, "bytes": self.bytes, "sent": self.sent, "status": self.status, "startedAt": self.started,
        });
        if let Some(e) = &self.error {
            v["error"] = json!(e);
        }
        if let Some(r) = self.rate {
            v["bytesPerSec"] = json!(r.round() as i64);
        }
        if let Some(s) = &self.session {
            v["sessionId"] = json!(s);
        }
        if let Some(o) = self.opened {
            v["openedAt"] = json!(o);
        }
        v
    }
}

#[derive(Default)]
struct Rows {
    /// Oldest first.
    rows: Vec<Row>,
    outbox: Vec<Value>,
    ticked: i64,
}

impl Rows {
    fn add(&mut self, r: Row) -> &mut Row {
        self.rows.retain(|x| x.key != r.key);
        self.rows.push(r);
        let over = self.rows.len().saturating_sub(MAX_ROWS);
        self.rows.drain(..over);
        self.rows.last_mut().unwrap()
    }

    /// The outgoing row of an event: by the send's tag, else by session. A resume gets a row on its first
    /// progress; a result for a session that never started ("Resume all" for a device that is away) gets none.
    fn out_row(&mut self, ev: &Value, create: bool, now: i64) -> Option<&mut Row> {
        let device = ev["deviceId"].as_str()?;
        let session = ev["sessionId"].as_str().filter(|s| !s.is_empty());
        let by_tag = ev["tag"].as_str().and_then(|t| self.rows.iter().position(|r| r.device == device && r.tag.as_deref() == Some(t)));
        let at = by_tag.or_else(|| session.and_then(|s| self.rows.iter().position(|r| r.out && r.session.as_deref() == Some(s))));
        let row = match (at, session) {
            (Some(i), _) => &mut self.rows[i],
            (None, Some(s)) if create => {
                let ob = self.outbox.iter().find(|o| o["sessionId"] == s);
                let (files, bytes) = ob.map_or((0, 0), |o| (num(&o["files"]), num(&o["bytes"])));
                self.add(Row { key: format!("{device}:{s}"), out: true, device: device.into(), files, bytes, started: now, ..Row::default() })
            }
            _ => return None,
        };
        if let Some(s) = session {
            row.session = Some(s.into());
        }
        Some(row)
    }

    fn event(&mut self, ev: &Value, now: i64) {
        let kind = ev["type"].as_str().unwrap_or_default();
        if ev["source"] == "sender" {
            let progress = kind == "progress";
            let Some(r) = self.out_row(ev, progress, now) else { return };
            if progress {
                r.status = "sending".into();
                r.done.insert(num(&ev["fileId"]), num(&ev["sent"]));
                r.sum(now);
                return;
            }
            r.status = ev["status"].as_str().unwrap_or("failed").into();
            if r.status == "done" {
                r.sent = r.bytes;
            }
            r.error = ev["error"].as_str().map(str::to_string);
            return;
        }
        let device = ev["from"].as_str().unwrap_or_default();
        let key = format!("{device}:{}", ev["sessionId"].as_str().unwrap_or_default());
        if kind == "offer" {
            let m = &ev["manifest"];
            let sizes: HashMap<i64, i64> = m["files"].as_array().map(|a| a.iter().map(|f| (num(&f["fileId"]), num(&f["size"]))).collect()).unwrap_or_default();
            let bytes = sizes.values().sum::<i64>() + m["text"].as_str().map_or(0, |t| t.len() as i64);
            self.add(Row { key, device: device.into(), files: sizes.len() as i64, bytes, sizes, status: "receiving".into(), started: now, ..Row::default() });
            return;
        }
        let Some(r) = self.rows.iter_mut().find(|r| !r.out && r.key == key) else { return };
        let file = num(&ev["fileId"]);
        let size = r.sizes.get(&file).copied().unwrap_or(0);
        match kind {
            "progress" => {
                let got = if num(&ev["total"]) > 0 { size.min(num(&ev["chunks"]) * crate::chunk::CHUNK_SIZE as i64) } else { size };
                r.done.insert(file, got);
                r.sum(now);
            }
            "file" => {
                r.done.insert(file, size);
                r.sum(now);
            }
            "error" => {
                r.status = "failed".into();
                r.error = ev["code"].as_str().map(str::to_string);
            }
            "cancelled" => r.status = "cancelled".into(),
            "received" => {
                r.status = "done".into();
                r.sent = r.bytes;
            }
            _ => {}
        }
    }

    /// The unfinished sends as the UI shows them. A failed send the engine kept because the device was away
    /// (not one the device answered, "http-503 paused") is waiting, not failed; a cancelled one stops waiting.
    fn set_outbox(&mut self, list: &Value) -> Value {
        self.outbox = list.as_array().into_iter().flatten().map(|o| {
            let waiting = o["waiting"] == true;
            let mut v = json!({ "sessionId": o["sessionId"], "deviceId": o["deviceId"], "files": o["files"], "bytes": o["bytes"], "waiting": waiting });
            if o["alias"].is_string() {
                v["alias"] = o["alias"].clone();
            }
            if !waiting && o["lastError"].is_string() {
                v["error"] = o["lastError"].clone();
            }
            v
        }).collect();
        for r in self.rows.iter_mut().filter(|r| r.out) {
            let Some(s) = &r.session else { continue };
            let kept = self.outbox.iter().find(|o| o["sessionId"] == s.as_str());
            if r.status == "failed" && kept.is_some_and(|o| o["waiting"] == true) && !r.error.as_deref().unwrap_or_default().starts_with("http-") {
                r.status = "waiting".into();
                let name = r.alias.clone().unwrap_or_else(|| r.device.chars().take(8).collect());
                r.error = Some(format!("{name} is not reachable now. It gets this when it is back online (or cancel it under Unfinished sends)."));
            } else if r.status == "waiting" && kept.is_none() {
                r.status = "failed".into();
                r.error = Some("Send cancelled.".into());
            }
        }
        json!(self.outbox)
    }
}

struct History {
    file: PathBuf,
    cap: usize,
    /// None: not read yet (building the store does no disk work: Android does it on its main thread).
    records: Option<Vec<Map<String, Value>>>,
}

fn is_burn_due(r: &Map<String, Value>, now: i64, unopened: i64) -> bool {
    let is = |k: &str| r.get(k) == Some(&json!(true));
    is("burn") && !is("burned") && (r.get("burnAt").is_some_and(|b| b.is_number() && num(b) <= now) || r.get("at").map_or(0, num) + unopened <= now)
}

fn files_of(r: &Map<String, Value>) -> Vec<Value> {
    r.get("files").and_then(Value::as_array).cloned().unwrap_or_default()
}

impl History {
    fn records(&mut self) -> &mut Vec<Map<String, Value>> {
        let (file, cap) = (&self.file, self.cap);
        self.records.get_or_insert_with(|| {
            let read = std::fs::read(file).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok());
            let ok = |r: &Map<String, Value>| {
                r.get("at").is_some_and(Value::is_number) && r.get("from").is_some_and(Value::is_string) && r.get("alias").is_some_and(Value::is_string)
                    && r.get("files").and_then(Value::as_array).is_some_and(|f| f.iter().all(Value::is_string))
            };
            // missing or damaged: empty
            match read {
                Some(Value::Array(a)) => a.into_iter().filter_map(|r| if let Value::Object(m) = r { Some(m) } else { None }).filter(ok).take(cap).collect(),
                _ => vec![],
            }
        })
    }

    fn save(&mut self) -> Result<()> {
        let text = serde_json::to_vec(self.records())?;
        write_file_atomic(&self.file, &text, false)
    }

    /// One change: what it hit (records or files), and all records when something changed.
    fn change(&mut self, req: &Value) -> Result<Value> {
        let mine = |r: &Map<String, Value>| r.get("at").map(num) == Some(num(&req["at"])) && r.get("from") == Some(&req["from"]);
        let mut hit: Vec<Value> = vec![];
        let now = num(&req["now"]);
        let cap = self.cap;
        let list = self.records();
        match req["change"].as_str().unwrap_or_default() {
            "list" => return Ok(json!({ "hit": [], "records": list })),
            "add" => {
                let r = req["record"].as_object().context("missing record")?.clone();
                hit.push(json!(r));
                list.insert(0, r);
                list.truncate(cap);
            }
            // the first open starts the burn-after-reading clock
            "opened" => {
                for r in list.iter_mut().filter(|r| !r.contains_key("openedAt") && files_of(r).contains(&req["file"])) {
                    r.insert("openedAt".into(), json!(now));
                    if r.get("burn") == Some(&json!(true)) {
                        r.insert("burnAt".into(), json!(now + num(&req["burnAfterMs"])));
                    }
                    hit.push(json!(r));
                }
            }
            "burnDue" => {
                for r in list.iter_mut().filter(|r| is_burn_due(r, now, num(&req["unopenedMs"]))) {
                    hit.extend(files_of(r));
                    r.insert("files".into(), json!([]));
                    r.shift_remove("text");
                    r.insert("burned".into(), json!(true));
                }
            }
            "cleanOld" => {
                let old = |r: &Map<String, Value>| r.get("at").map_or(0, num) <= num(&req["before"]) && !files_of(r).is_empty() && ["burned", "cleaned"].iter().all(|k| r.get(*k) != Some(&json!(true)));
                for r in list.iter_mut().filter(|r| old(r)) {
                    hit.extend(files_of(r));
                    r.insert("cleaned".into(), json!(true));
                    r.insert("files".into(), json!([]));
                }
            }
            "pin" => {
                for r in list.iter_mut().filter(|r| mine(r)) {
                    if req["pinned"] == true {
                        r.insert("pinned".into(), json!(true));
                    } else {
                        r.shift_remove("pinned");
                    }
                    hit.push(json!(r));
                }
            }
            "remove" => list.retain(|r| !mine(r) || {
                hit.push(json!(r));
                false
            }),
            "clear" => list.retain(|r| r.get("pinned") == Some(&json!(true)) || {
                hit.push(json!(r));
                false
            }),
            other => bail!("unknown history change {other}"),
        }
        Ok(json!({ "hit": hit }))
    }
}

pub struct Book {
    rows: Mutex<Rows>,
    history: Mutex<History>,
}

impl Book {
    /// An engine's event. False: the app does not need it (progress; `tick` says when to tell it so).
    pub fn event(&self, ev: &Value, tick: impl FnOnce()) -> bool {
        if ev["source"] != "sender" && ev["source"] != "receiver" {
            return true;
        }
        let now = now_ms();
        let mut rows = self.rows.lock().unwrap();
        rows.event(ev, now);
        if ev["type"] != "progress" && ev["type"] != "file" {
            return true;
        }
        let due = (now - rows.ticked).abs() >= TICK_MS;
        if due {
            rows.ticked = now;
        }
        drop(rows);
        if due {
            tick();
        }
        false
    }

    /// Fills in the names of rows made since the last look. `name` is called without the book's lock.
    pub fn name_rows(&self, name: impl Fn(&[String]) -> HashMap<String, String>) {
        let ids: Vec<String> = self.rows.lock().unwrap().rows.iter().filter(|r| r.alias.is_none()).map(|r| r.device.clone()).collect();
        if ids.is_empty() {
            return;
        }
        let names = name(&ids);
        for r in self.rows.lock().unwrap().rows.iter_mut().filter(|r| r.alias.is_none()) {
            r.alias = names.get(&r.device).cloned();
        }
    }

    pub fn set_outbox(&self, list: &Value) -> Value {
        self.rows.lock().unwrap().set_outbox(list)
    }

    fn rows_call(&self, req: &Value) -> Result<Value> {
        let mut b = self.rows.lock().unwrap();
        Ok(match req["rows"].as_str().unwrap_or_default() {
            "view" => Value::Array(b.rows.iter().rev().map(Row::view).collect()),
            // one 'preparing' row per target, tied to this send by its tag: {targets: [{deviceId, alias}], tag, files, bytes}
            "start" => {
                let (tag, now) = (req["tag"].as_str().context("missing tag")?, now_ms());
                for t in req["targets"].as_array().context("missing targets")? {
                    let id = t["deviceId"].as_str().context("missing deviceId")?;
                    b.add(Row {
                        key: format!("{id}:{tag}"), out: true, device: id.into(), alias: t["alias"].as_str().map(str::to_string), files: num(&req["files"]), bytes: num(&req["bytes"]),
                        status: "preparing".into(), started: now, tag: Some(tag.into()), ..Row::default()
                    });
                }
                Value::Null
            }
            // the send of `tag` failed as a whole
            "fail" => {
                for r in b.rows.iter_mut().filter(|r| r.tag.is_some() && r.tag.as_deref() == req["tag"].as_str() && ["preparing", "sending"].contains(&r.status.as_str())) {
                    r.status = "failed".into();
                    r.error = Some(req["error"].as_str().unwrap_or_default().into());
                }
                Value::Null
            }
            // read receipt: whether a row got it for the first time
            "opened" => {
                let mut any = false;
                for r in b.rows.iter_mut().filter(|r| r.out && r.opened.is_none() && r.session.is_some() && r.session.as_deref() == req["sessionId"].as_str() && r.device == req["deviceId"].as_str().unwrap_or_default()) {
                    r.opened = Some(now_ms());
                    any = true;
                }
                json!(any)
            }
            other => bail!("unknown rows call {other}"),
        })
    }

    fn history_call(&self, req: &Value) -> Result<Value> {
        let mut h = self.history.lock().unwrap();
        let before = if req["change"] == "list" { None } else { Some(h.records().clone()) };
        let mut r = h.change(req)?;
        if let Some(old) = before.filter(|old| *old != *h.records()) {
            if let Err(e) = h.save() {
                h.records = Some(old);
                return Err(e);
            }
            r["records"] = json!(h.records());
        }
        Ok(r)
    }
}

fn books() -> &'static Mutex<HashMap<u64, Arc<Book>>> {
    static BOOKS: OnceLock<Mutex<HashMap<u64, Arc<Book>>>> = OnceLock::new();
    BOOKS.get_or_init(Default::default)
}

pub fn get(handle: u64) -> Result<Arc<Book>> {
    books().lock().unwrap().get(&handle).cloned().context("no such book")
}

/// `bookOpen {file, cap}`: a book's handle.
pub fn open(req: &Value) -> Result<Value> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let file = Path::new(req["file"].as_str().context("missing file")?).to_path_buf();
    let cap = req["cap"].as_u64().unwrap_or(500) as usize;
    let h = NEXT.fetch_add(1, Ordering::SeqCst);
    books().lock().unwrap().insert(h, Arc::new(Book { rows: Mutex::default(), history: Mutex::new(History { file, cap, records: None }) }));
    Ok(json!(h))
}

/// `book {book, rows | change, …}`: one call.
pub fn call(req: &Value) -> Result<Value> {
    let b = get(req["book"].as_u64().context("missing book")?)?;
    if req["rows"].is_string() {
        b.rows_call(req)
    } else {
        b.history_call(req)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(source: &str, kind: &str, more: Value) -> Value {
        let mut v = json!({ "source": source, "type": kind });
        v.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        v
    }

    #[test]
    fn rows_follow_a_send() {
        let mut b = Rows::default();
        let row = |tag: &str| Row { key: format!("d:{tag}"), out: true, device: "d".into(), alias: Some("Phone".into()), files: 1, bytes: 100, status: "preparing".into(), tag: Some(tag.into()), ..Row::default() };
        b.add(row("t"));
        for (at, sent) in [(0, 10), (100, 20), (600, 70)] {
            b.event(&ev("sender", "progress", json!({ "deviceId": "d", "sessionId": "s", "tag": "t", "fileId": 0, "sent": sent, "total": 100 })), at);
        }
        let v = b.rows[0].view();
        assert_eq!((v["status"].as_str(), v["sent"].as_i64(), v["bytesPerSec"].as_i64(), v["sessionId"].as_str()), (Some("sending"), Some(70), Some(100), Some("s")));
        // away: failed, then waiting while the outbox keeps it, then cancelled
        b.event(&ev("sender", "result", json!({ "deviceId": "d", "sessionId": "s", "status": "failed", "error": "no-route" })), 700);
        let out = b.set_outbox(&json!([{ "sessionId": "s", "deviceId": "d", "files": 1, "bytes": 100, "waiting": true, "lastError": "x" }]));
        assert!(out[0].get("error").is_none());
        assert_eq!(b.rows[0].status, "waiting");
        assert!(b.rows[0].error.as_deref().unwrap().starts_with("Phone is not reachable now."));
        b.set_outbox(&json!([]));
        assert_eq!((b.rows[0].status.as_str(), b.rows[0].error.as_deref()), ("failed", Some("Send cancelled.")));
        // one the device answered stays failed
        b.event(&ev("sender", "result", json!({ "deviceId": "d", "sessionId": "s", "status": "failed", "error": "http-503 paused" })), 800);
        b.set_outbox(&json!([{ "sessionId": "s", "deviceId": "d", "files": 1, "bytes": 100, "waiting": true }]));
        assert_eq!(b.rows[0].status, "failed");
        // a resume with no row gets one from the outbox; a result alone gets none
        b.set_outbox(&json!([{ "sessionId": "r", "deviceId": "d", "files": 3, "bytes": 9, "waiting": true }]));
        b.event(&ev("sender", "result", json!({ "deviceId": "d", "sessionId": "r", "status": "failed" })), 900);
        assert_eq!(b.rows.len(), 1);
        b.event(&ev("sender", "progress", json!({ "deviceId": "d", "sessionId": "r", "fileId": 0, "sent": 1 })), 900);
        assert_eq!((b.rows[1].files, b.rows[1].bytes, b.rows[1].key.as_str()), (3, 9, "d:r"));
        for i in 0..150 {
            b.add(row(&i.to_string()));
        }
        assert_eq!((b.rows.len(), b.rows[0].key.as_str()), (100, "d:50"));
    }

    #[test]
    fn rows_follow_a_receive() {
        let mut b = Rows::default();
        let at = |kind: &str, more: Value| {
            let mut v = ev("receiver", kind, more);
            v["from"] = json!("d");
            v["sessionId"] = json!("s");
            v
        };
        b.event(&at("offer", json!({ "manifest": { "files": [{ "fileId": 0, "size": 5_000_000 }, { "fileId": 1, "size": 7 }], "text": "ü" } })), 0);
        assert_eq!((b.rows[0].files, b.rows[0].bytes), (2, 5_000_009));
        b.event(&at("progress", json!({ "fileId": 0, "chunks": 1, "total": 2 })), 1);
        assert_eq!(b.rows[0].sent, crate::chunk::CHUNK_SIZE as i64);
        b.event(&at("file", json!({ "fileId": 0 })), 2);
        assert_eq!(b.rows[0].sent, 5_000_000);
        b.event(&at("received", json!({})), 3);
        assert_eq!((b.rows[0].status.as_str(), b.rows[0].sent), ("done", 5_000_009));
    }

    #[test]
    fn history_changes() {
        let dir = std::env::temp_dir().join(format!("book-{}", std::process::id()));
        let file = dir.join("h.json");
        let open = || get(super::open(&json!({ "file": file, "cap": 3 })).unwrap().as_u64().unwrap()).unwrap();
        let b = open();
        let go = |v: Value| b.history_call(&v).unwrap();
        for i in 0..5 {
            go(json!({ "change": "add", "record": { "at": i, "from": "f", "alias": "a", "files": [format!("/x/{i}")], "burn": i == 4, "text": "t" } }));
        }
        assert_eq!(open().history_call(&json!({ "change": "list" })).unwrap()["records"].as_array().unwrap().len(), 3);
        let r = go(json!({ "change": "opened", "file": "/x/4", "now": 10, "burnAfterMs": 5 }));
        assert_eq!((r["hit"][0]["burnAt"].as_i64(), r["records"][0]["openedAt"].as_i64()), (Some(15), Some(10)));
        let r = go(json!({ "change": "opened", "file": "/x/4", "now": 11, "burnAfterMs": 5 }));
        assert!(r["hit"].as_array().unwrap().is_empty() && r.get("records").is_none());
        assert!(go(json!({ "change": "burnDue", "now": 14, "unopenedMs": 1000 }))["hit"].as_array().unwrap().is_empty());
        let r = go(json!({ "change": "burnDue", "now": 15, "unopenedMs": 1000 }));
        assert_eq!(r["hit"], json!(["/x/4"]));
        assert_eq!(r["records"][0], json!({ "at": 4, "from": "f", "alias": "a", "files": [], "burn": true, "openedAt": 10, "burnAt": 15, "burned": true }));
        go(json!({ "change": "pin", "at": 3, "from": "f", "pinned": true }));
        assert_eq!(go(json!({ "change": "cleanOld", "before": 2 }))["hit"], json!(["/x/2"]));
        assert_eq!(go(json!({ "change": "clear" }))["records"].as_array().unwrap().len(), 1);
        assert_eq!(go(json!({ "change": "remove", "at": 3, "from": "f" }))["hit"][0]["pinned"], json!(true));
        std::fs::write(&file, "{broken").unwrap();
        assert_eq!(open().history_call(&json!({ "change": "list" })).unwrap()["records"], json!([]));
        let _ = std::fs::remove_dir_all(dir);
    }
}
