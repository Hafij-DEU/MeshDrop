//! The saved Google Drive queue of the PC app (<home>/gdrive-queue.sqlite3, 0600): every transfer as one
//! row, plus one row with the accounts and folder plans, and which transfers start next. The file is the
//! one apps/desktop/src/main/gdrive-queue.ts keeps when the app runs without this core.

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde_json::{json, Value};
use std::collections::HashSet;
use crate::os::OpenOptionsExt;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

const SCHEMA: &str = "
    PRAGMA busy_timeout = 5000;
    PRAGMA journal_mode = WAL;
    PRAGMA synchronous = FULL;
    CREATE TABLE IF NOT EXISTS meta (id INTEGER PRIMARY KEY CHECK (id = 1), data TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS transfers (
      id TEXT PRIMARY KEY, seq INTEGER NOT NULL, direction TEXT NOT NULL, status TEXT NOT NULL,
      priority INTEGER NOT NULL, retry_at INTEGER NOT NULL, lane INTEGER NOT NULL, data TEXT NOT NULL
    );
    CREATE INDEX IF NOT EXISTS ready_transfers ON transfers (direction, lane, priority DESC, seq DESC)
      WHERE status = 'active';
    CREATE INDEX IF NOT EXISTS delayed_transfers ON transfers (retry_at)
      WHERE status = 'active' AND retry_at > 0;
";

/// The transfers a change is about: those that match every field that is set.
#[derive(Default)]
struct Which<'a> {
    ids: Option<Value>,
    batch: Option<&'a str>,
    direction: Option<&'a str>,
    statuses: &'a [&'a str],
}

const WHICH: &str = "(?1 IS NULL OR id IN (SELECT value FROM json_each(?1))) AND (?2 IS NULL OR json_extract(data, '$.batchId') = ?2)
    AND (?3 IS NULL OR direction = ?3) AND status IN (SELECT value FROM json_each(?4))";
const SAVE_META: &str = "INSERT INTO meta VALUES (1, ?) ON CONFLICT(id) DO UPDATE SET data=excluded.data";
const ANY: &[&str] = &["active", "paused", "failed", "completed"];
const UNFINISHED: &[&str] = &["active", "paused", "failed"];
const RETRY_MS: i64 = 30_000;

/// Merges `patch` into the records (null removes a field): the ids it changed.
fn patch(tx: &Transaction, which: &Which, patch: &Value) -> Result<Vec<String>> {
    let mut q = tx.prepare_cached(&format!(
        "UPDATE transfers SET data = json_patch(data, ?5), status = coalesce(json_extract(?5, '$.status'), status),
           priority = coalesce(json_extract(?5, '$.priority'), priority),
           retry_at = CASE json_type(?5, '$.retryAt') WHEN 'null' THEN 0 ELSE coalesce(json_extract(?5, '$.retryAt'), retry_at) END
         WHERE {WHICH} RETURNING id"
    ))?;
    let ids = q.query_map(params![which.ids.as_ref().map(Value::to_string), which.batch, which.direction, json!(which.statuses).to_string(), patch.to_string()], |r| r.get(0))?;
    Ok(ids.collect::<rusqlite::Result<_>>()?)
}

fn delete(tx: &Transaction, which: &Which) -> Result<Vec<String>> {
    let mut q = tx.prepare_cached(&format!("DELETE FROM transfers WHERE {WHICH} RETURNING id"))?;
    let ids = q.query_map(params![which.ids.as_ref().map(Value::to_string), which.batch, which.direction, json!(which.statuses).to_string()], |r| r.get(0))?;
    Ok(ids.collect::<rusqlite::Result<_>>()?)
}

/// Worth trying again later: no network, a server that is busy, or a disk that is not there now.
fn transient(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    let busy = m.split('(').skip(1).any(|p| p.split_once(')').is_some_and(|(n, _)| n == "429" || (n.len() == 3 && n.starts_with('5') && n.bytes().all(|b| b.is_ascii_digit()))));
    busy || [
        "fetch failed", "enotfound", "eai_again", "econn", "etimedout", "enetunreach", "ehostunreach", "socket", "network", "local file missing", "failed to refresh", "retries exhausted",
    ]
    .iter()
    .any(|k| m.contains(k))
}

/// What becomes of a transfer that ended without being finished: `{direction, message, now, error?}`,
/// `message` being what it showed last and `error` `{message, code?, wait?, network?}`. The change to it.
fn after(a: &Value) -> Value {
    let now = whole(&a["now"]);
    let later = |message: &str| json!({ "speedBps": 0, "message": message, "updatedAt": now, "retryAt": now + RETRY_MS });
    let e = &a["error"];
    if e.is_null() {
        return later("Transfer interrupted — retrying automatically");
    }
    let message = e["message"].as_str().unwrap_or("");
    let upload = a["direction"] == "upload";
    let no_storage = e["code"].as_str().is_some_and(|c| ["ENOENT", "ENOTDIR", "ENODEV", "ENXIO", "ESTALE", "EIO"].contains(&c));
    if e["wait"] == true {
        later(message)
    } else if upload && no_storage && a["message"].as_str().is_some_and(|m| m.starts_with("Waiting for source file")) {
        missing_source(now)
    } else if no_storage || e["code"] == "ENOSPC" {
        later(if upload { "Waiting for source file — retrying automatically" } else { "Waiting for destination storage — retrying automatically" })
    } else if e["network"] == true || transient(message) {
        later("Waiting for network or disk — retrying automatically")
    } else {
        json!({ "status": "failed", "speedBps": 0, "message": message, "updatedAt": now })
    }
}

/// What becomes of a folder that could not be made ready for upload: `{attempts, message, wait?, network?,
/// now}`: when to try again (each time later, up to 5 minutes), or the error to show.
fn folder_after(a: &Value) -> Value {
    let message = a["message"].as_str().unwrap_or("");
    let m = message.to_ascii_lowercase();
    let limited = m.contains("quota exceeded") || m.match_indices("rate").any(|(i, _)| {
        let rest = &m[i + 4..];
        rest.starts_with("limit") || rest.char_indices().nth(1).is_some_and(|(n, _)| rest[n..].starts_with("limit"))
    });
    if a["wait"] == true || a["network"] == true || transient(message) || limited {
        let attempts = (whole(&a["attempts"]) + 1).clamp(1, 5);
        json!({ "attempts": attempts, "retryAt": whole(&a["now"]) + (RETRY_MS << (attempts - 1)).min(300_000) })
    } else {
        json!({ "error": message })
    }
}

fn missing_source(now: i64) -> Value {
    json!({
        "status": "paused", "sourceMissing": true, "speedBps": 0, "updatedAt": now, "retryAt": null,
        "message": "Source moved or unavailable. Restore it to the original path, then click Resume.",
    })
}

struct Queue {
    db: Connection,
    /// The highest `seq`: a new row goes in front of all others.
    order: i64,
}

fn whole(v: &Value) -> i64 {
    v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)).unwrap_or(0)
}

fn text<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str().with_context(|| format!("missing {k}"))
}

fn list<'a>(v: &'a Value, k: &str) -> &'a [Value] {
    v[k].as_array().map_or(&[], Vec::as_slice)
}

impl Queue {
    fn open(path: &Path) -> Result<Queue> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::OpenOptions::new().append(true).create(true).mode(0o600).open(path)?;
        let db = Connection::open(path)?;
        db.execute_batch(SCHEMA)?;
        let order = db.query_row("SELECT coalesce(max(seq), 0) FROM transfers", [], |r| r.get(0))?;
        Ok(Queue { db, order })
    }

    /// `{meta, transfers}` as the JSON texts that were saved, newest first; null for a new queue.
    fn load(&self) -> Result<Value> {
        let meta: Option<String> = self.db.query_row("SELECT data FROM meta WHERE id = 1", [], |r| r.get(0)).optional()?;
        let Some(meta) = meta else { return Ok(Value::Null) };
        let mut all = self.db.prepare("SELECT data FROM transfers ORDER BY seq DESC")?;
        let rows = all.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(json!({ "meta": meta, "transfers": rows }))
    }

    /// `{changed, removed (ids), meta?, front}`: all of it or nothing.
    fn write(&mut self, req: &Value) -> Result<()> {
        let front = req["front"] == true;
        let mut order = self.order;
        let tx = self.db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        {
            let mut remove = tx.prepare_cached("DELETE FROM transfers WHERE id = ?")?;
            for id in list(req, "removed") {
                remove.execute([id.as_str().context("bad id")?])?;
            }
            let mut insert = tx.prepare_cached(
                "INSERT INTO transfers VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(id) DO UPDATE SET status=excluded.status, priority=excluded.priority,
                   retry_at=excluded.retry_at, lane=excluded.lane, data=excluded.data,
                   seq=CASE WHEN ?9 THEN excluded.seq ELSE transfers.seq END",
            )?;
            // new and reprioritized records come newest first
            for t in list(req, "changed").iter().rev() {
                order += 1;
                let small = t["uploadLane"] == "small";
                insert.execute(params![text(t, "id")?, order, text(t, "direction")?, text(t, "status")?, whole(&t["priority"]), whole(&t["retryAt"]), small, t.to_string(), front])?;
            }
            if let Some(meta) = req.get("meta") {
                tx.execute(SAVE_META, [meta.to_string()])?;
            }
        }
        tx.commit()?;
        self.order = order;
        Ok(())
    }

    /// `{what, id?, batch?, direction?, now, meta?, …}`: `{changes: [{ids, patch}], removed, yield}`, saved
    /// as one. Without `id` and `batch` it is about the whole queue.
    /// - `pause`, `resume`
    /// - `remove` (one, whatever its state), `cancel` (what is not finished), `clear` (what is), `forget`
    ///   (a batch's uploads, finished or not)
    /// - `priority {batch, priority, running}`: also moves a high one to the front; the running transfers
    ///   in `yield` are to make room
    /// - `restore {missing}`: after a start; `missing` are the source folders that are gone
    fn change(&mut self, a: &Value) -> Result<Value> {
        let now = whole(&a["now"]);
        let (id, batch) = (a["id"].as_str(), a["batch"].as_str());
        let scoped = |one: &'static str, of_batch: &'static str, all: &'static str| if id.is_some() { one } else if batch.is_some() { of_batch } else { all };
        let which = |statuses: &'static [&'static str]| Which { ids: id.map(|i| json!([i])), batch, direction: a["direction"].as_str(), statuses };
        let mut changes: Vec<(Vec<String>, Value)> = Vec::new();
        let (mut removed, mut make_room) = (Vec::new(), Vec::new());
        let mut order = self.order;
        let tx = self.db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut set = |w: &Which, p: Value| -> Result<()> {
            let ids = patch(&tx, w, &p)?;
            if !ids.is_empty() {
                changes.push((ids, p));
            }
            Ok(())
        };
        match text(a, "what")? {
            "pause" => {
                let message = scoped("Paused — will resume from exact byte", "Batch paused — click Resume to continue from exact byte", "Paused — click Resume All to continue from exact byte");
                set(&which(&["active"]), json!({ "status": "paused", "speedBps": 0, "message": message, "updatedAt": now, "retryAt": null }))?;
            }
            "resume" => {
                let message = scoped("Resuming from last saved byte...", "Resuming batch from last saved byte...", "Queued to resume from last saved byte...");
                let from = if id.is_some() { ANY } else { &["paused", "failed"] };
                set(&which(from), json!({ "status": "active", "message": message, "updatedAt": now, "retryAt": null, "sourceMissing": null }))?;
            }
            "remove" => {
                id.context("missing id")?;
                removed = delete(&tx, &which(ANY))?;
            }
            "cancel" => removed = delete(&tx, &which(UNFINISHED))?,
            "clear" => removed = delete(&tx, &which(&["completed"]))?,
            "forget" => {
                batch.context("missing batch")?;
                removed = delete(&tx, &Which { direction: Some("upload"), ..which(ANY) })?;
            }
            "priority" => {
                let batch = batch.context("missing batch")?;
                let priority = match whole(&a["priority"]) {
                    1.. => 2,
                    0 => 0,
                    _ => -1,
                };
                let running = &a["running"];
                set(&which(ANY), json!({ "priority": priority }))?;
                let (pending, direction): (Vec<String>, Option<String>) = {
                    let mut q = tx.prepare_cached(
                        "SELECT id FROM transfers WHERE json_extract(data, '$.batchId') = ?1 AND status = 'active' AND retry_at <= ?2 AND id NOT IN (SELECT value FROM json_each(?3))",
                    )?;
                    let ids = q.query_map(params![batch, now, json!(list(a, "running")).to_string()], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
                    (ids, tx.query_row("SELECT direction FROM transfers WHERE json_extract(data, '$.batchId') = ? ORDER BY seq DESC LIMIT 1", [batch], |r| r.get(0)).optional()?)
                };
                if priority > 0 {
                    let mut fresh = tx.prepare_cached("SELECT id FROM transfers WHERE retry_at = 0 AND id IN (SELECT value FROM json_each(?))")?;
                    let ids: Vec<String> = fresh.query_map([json!(pending).to_string()], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
                    set(&Which { ids: Some(json!(ids)), statuses: ANY, ..Which::default() }, json!({ "message": "High priority — taking next available upload slot..." }))?;
                    // in front of all others, in the order they have
                    order += tx.execute(
                        "UPDATE transfers SET seq = ?1 + r.n FROM (SELECT id AS i, row_number() OVER (ORDER BY seq) AS n FROM transfers WHERE json_extract(data, '$.batchId') = ?2) AS r WHERE id = r.i",
                        params![order, batch],
                    )? as i64;
                }
                if !pending.is_empty() {
                    let mut q = tx.prepare_cached(
                        "SELECT id FROM transfers WHERE id IN (SELECT value FROM json_each(?1)) AND direction = ?2 AND coalesce(json_extract(data, '$.batchId'), '') <> ?3 AND priority < ?4",
                    )?;
                    make_room = q.query_map(params![running.to_string(), direction, batch, priority], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<_>>()?;
                }
            }
            "restore" => {
                let mut gone = tx.prepare_cached(
                    "SELECT id FROM transfers WHERE status = 'active' AND direction = 'upload' AND json_extract(data, '$.batchRootLocal') IN (SELECT value FROM json_each(?))",
                )?;
                let ids: Vec<String> = gone.query_map([json!(list(a, "missing")).to_string()], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
                let mut failed = tx.prepare_cached("SELECT id, coalesce(json_extract(data, '$.message'), '') FROM transfers WHERE status = 'failed'")?;
                let failed: Vec<(String, String)> = failed.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
                let again: Vec<String> = failed.into_iter().filter(|(_, m)| transient(m)).map(|(id, _)| id).collect();
                set(&Which { ids: Some(json!(ids)), statuses: ANY, ..Which::default() }, missing_source(now))?;
                set(&Which { ids: Some(json!(again)), statuses: ANY, ..Which::default() }, json!({ "status": "active", "message": "Queued to resume from last saved byte..." }))?;
            }
            other => anyhow::bail!("bad queue change {other:?}"),
        }
        if let Some(meta) = a.get("meta") {
            tx.execute(SAVE_META, [meta.to_string()])?;
        }
        tx.commit()?;
        self.order = order;
        let changes: Vec<Value> = changes.into_iter().map(|(ids, patch)| json!({ "ids": ids, "patch": patch })).collect();
        Ok(json!({ "changes": changes, "removed": removed, "yield": make_room }))
    }

    /// The transfers to start now: `large` and `small` uploads and `large` downloads run at once, each
    /// kind on its own, so uploads never hold up downloads. With it, when the next waiting one is due.
    fn pick(&self, req: &Value) -> Result<Value> {
        let now = whole(&req["now"]);
        let running: HashSet<&str> = list(req, "running").iter().filter_map(Value::as_str).collect();
        let mut busy = [0usize; 3]; // downloads, large uploads, small uploads
        let mut kind = self.db.prepare_cached("SELECT direction, lane FROM transfers WHERE id = ?")?;
        for id in &running {
            let row: Option<(String, i64)> = kind.query_row([id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
            // one that was removed still runs until it notices
            busy[row.map_or(1, |(direction, lane)| if direction == "download" { 0 } else { 1 + usize::from(lane == 1) })] += 1;
        }
        let mut ready = self.db.prepare_cached(
            "SELECT id FROM transfers WHERE direction = ? AND lane = ? AND status = 'active' AND retry_at <= ?
             ORDER BY priority DESC, seq DESC LIMIT ?",
        )?;
        let max = |k: &str| whole(&req[k]).max(1) as usize;
        let mut start: Vec<String> = Vec::new();
        for (i, (direction, lane, max)) in [("download", 0, max("large")), ("upload", 0, max("large")), ("upload", 1, max("small"))].into_iter().enumerate() {
            let free = max.saturating_sub(busy[i]);
            if free == 0 {
                continue;
            }
            let ids = ready.query_map(params![direction, lane, now, (free + running.len()) as i64], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            start.extend(ids.into_iter().filter(|id| !running.contains(id.as_str())).take(free));
        }
        let next: Option<i64> = self
            .db
            .prepare_cached("SELECT retry_at FROM transfers WHERE status = 'active' AND retry_at > 0 AND retry_at > ? ORDER BY retry_at LIMIT 1")?
            .query_row([now], |r| r.get(0))
            .optional()?;
        Ok(json!({ "start": start, "next": next }))
    }
}

/// `driveQueue {do, …}`: `open {path}` gives a queue's number; `load`, `write`, `pick` and `change` take
/// it as `queue`. `after` and `folderAfter` need none.
pub fn call(req: &Value) -> Result<Value> {
    static QUEUES: OnceLock<Mutex<Vec<Queue>>> = OnceLock::new();
    let mut queues = QUEUES.get_or_init(Default::default).lock().unwrap();
    let what = req["do"].as_str().unwrap_or("");
    if what == "open" {
        queues.push(Queue::open(Path::new(text(req, "path")?))?);
        return Ok(json!(queues.len() - 1));
    }
    if what == "after" {
        return Ok(after(req));
    }
    if what == "folderAfter" {
        return Ok(folder_after(req));
    }
    let q = req["queue"].as_u64().and_then(|i| queues.get_mut(i as usize)).context("no such queue")?;
    match what {
        "load" => q.load(),
        "write" => q.write(req).map(|()| Value::Null),
        "pick" => q.pick(req),
        "change" => q.change(req),
        _ => anyhow::bail!("bad queue call {what:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_and_picks_transfers() {
        let dir = std::env::temp_dir().join(format!("md-queue-{}", std::process::id()));
        let path = dir.join("q.sqlite3");
        let mut q = Queue::open(&path).unwrap();
        assert_eq!(q.load().unwrap(), Value::Null);
        let t = |id: &str, direction: &str, small: bool, retry: i64| {
            let mut t = json!({ "id": id, "direction": direction, "status": "active", "retryAt": retry, "speedBps": 0.5 });
            if small {
                t["uploadLane"] = json!("small");
            }
            t
        };
        let all = [t("u3", "upload", false, 0), t("u2", "upload", false, 0), t("u1", "upload", false, 0), t("s1", "upload", true, 0), t("d2", "download", false, 900), t("d1", "download", false, 0)];
        q.write(&json!({ "changed": all, "meta": { "a": 1 } })).unwrap();
        let pick = |q: &Queue, running: &[&str], now: i64| q.pick(&json!({ "now": now, "running": running, "large": 2, "small": 1 })).unwrap();
        assert_eq!(pick(&q, &[], 100), json!({ "start": ["d1", "u3", "u2", "s1"], "next": 900 }));
        assert_eq!(pick(&q, &["u3", "d1", "s1"], 100)["start"], json!(["u2"]));
        // a removed one that still runs counts as a large upload
        assert_eq!(pick(&q, &["u3", "gone", "s1"], 900), json!({ "start": ["d2", "d1"], "next": null }));
        // moved to the front with a priority, one removed; the rest keeps its order
        let mut first = t("u1", "upload", false, 0);
        first["priority"] = json!(2);
        q.write(&json!({ "changed": [first], "removed": ["u2"], "front": true })).unwrap();
        q.write(&json!({ "changed": [all[0]] })).unwrap();
        assert_eq!(pick(&q, &["d1", "d2"], 100)["start"], json!(["u1", "u3", "s1"]));
        // a bad record undoes the whole change
        assert!(q.write(&json!({ "changed": [{ "id": "x" }], "removed": ["u1"] })).is_err());
        let saved = Queue::open(&path).unwrap().load().unwrap();
        assert_eq!((saved["meta"].as_str(), saved["transfers"].as_array().unwrap().len()), (Some(r#"{"a":1}"#), 5));
        assert_eq!(saved["transfers"][1], all[0].to_string());
        drop(q); // Windows removes no open file
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn says_what_becomes_of_an_ended_transfer() {
        let go = |direction: &str, shown: &str, error: Value| after(&json!({ "direction": direction, "message": shown, "now": 1000, "error": error }));
        let is = |v: &Value, retry: bool, words: &str| assert!(v["message"].as_str().unwrap().contains(words) && (v["retryAt"] == 31_000) == retry, "{v}");
        is(&go("upload", "", Value::Null), true, "interrupted");
        is(&go("upload", "", json!({ "message": "Waiting for unmetered Wi-Fi", "wait": true })), true, "unmetered");
        is(&go("upload", "", json!({ "message": "x", "code": "ENOENT" })), true, "source file");
        let gone = go("upload", "Waiting for source file — retrying automatically", json!({ "message": "x", "code": "ENOENT" }));
        is(&gone, false, "Source moved");
        assert_eq!((&gone["status"], &gone["sourceMissing"]), (&json!("paused"), &json!(true)));
        is(&go("download", "", json!({ "message": "x", "code": "ENOSPC" })), true, "destination storage");
        for busy in ["network: timed out", "Upload failed (503)", "Drive list failed (429): slow down", "read ECONNRESET", "Failed to refresh Google token (500)"] {
            is(&go("upload", "", json!({ "message": busy })), true, "network or disk");
        }
        for no in ["Upload failed (403)", "Quota (5000)", "Token has been expired or revoked."] {
            let v = go("upload", "", json!({ "message": no }));
            is(&v, false, no);
            assert_eq!(v["status"], "failed");
        }
    }
}
