//! The saved Google Drive queue of the PC app (<home>/gdrive-queue.sqlite3, 0600): every transfer as one
//! row, plus one row with the accounts and folder plans, and which transfers start next. The file is the
//! one apps/desktop/src/main/gdrive-queue.ts keeps when the app runs without this core.

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::os::unix::fs::OpenOptionsExt;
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
                tx.execute("INSERT INTO meta VALUES (1, ?) ON CONFLICT(id) DO UPDATE SET data=excluded.data", [meta.to_string()])?;
            }
        }
        tx.commit()?;
        self.order = order;
        Ok(())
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

/// `driveQueue {do, …}`: `open {path}` gives a queue's number; `load`, `write` and `pick` take it as `queue`.
pub fn call(req: &Value) -> Result<Value> {
    static QUEUES: OnceLock<Mutex<Vec<Queue>>> = OnceLock::new();
    let mut queues = QUEUES.get_or_init(Default::default).lock().unwrap();
    let what = req["do"].as_str().unwrap_or("");
    if what == "open" {
        queues.push(Queue::open(Path::new(text(req, "path")?))?);
        return Ok(json!(queues.len() - 1));
    }
    let q = req["queue"].as_u64().and_then(|i| queues.get_mut(i as usize)).context("no such queue")?;
    match what {
        "load" => q.load(),
        "write" => q.write(req).map(|()| Value::Null),
        "pick" => q.pick(req),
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
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
