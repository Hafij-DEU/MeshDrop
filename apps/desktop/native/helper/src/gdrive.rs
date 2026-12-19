//! Native Rust Google Drive backend for MeshDrop (`meshdrop-helper`).
//!
//! Subcommands:
//! - `gdrive-scan <dir>`       : Parallel rayon recursive folder scan + stat -> JSON array.
//! - `gdrive-hash`             : Parallel rayon SHA-256 hasher (JSON paths on stdin -> JSON map).
//! - `gdrive-api <op>`         : Fast HTTPS Drive API worker via ureq (`list`, `mkdir`, `trash-batch`,
//!                               `upload-multipart`, `download`), reading JSON request on stdin.
//! - `gdrive-watch <dir>`      : Native Linux `notify` (inotify) recursive folder watcher emitting
//!                               debounced JSON `{"event":"changed"}` lines on stdout.
//! - `gdrive-queue <db_path>`  : Native `rusqlite` WAL queue worker (JSON-lines RPC on stdin/stdout)
//!                               compatible with MeshDrop's `gdrive-queue.sqlite3` schema.

use anyhow::{anyhow, Context, Result};
use notify::{Config as NotifyConfig, RecommendedWatcher, RecursiveMode, Watcher};
use rayon::prelude::*;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant, UNIX_EPOCH};

const DRIVE_API: &str = "https://www.googleapis.com/drive/v3";
const DRIVE_UPLOAD_API: &str = "https://www.googleapis.com/upload/drive/v3";
const FOLDER_MIME: &str = "application/vnd.google-apps.folder";

// ---------------------------------------------------------------------------
// 1. Parallel folder scanner (`gdrive-scan`)
// ---------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ScannedFile {
    path: String,
    rel: String,
    size: u64,
    mtime_ms: u64,
}

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut subdirs = Vec::new();
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let p = entry.path();
        if ft.is_dir() {
            subdirs.push(p);
        } else if ft.is_file() {
            out.push(p);
        }
    }
    for sub in subdirs {
        collect_files(&sub, out);
    }
}

pub fn run_scan(args: &[String]) -> Result<()> {
    let dir = args
        .first()
        .context("usage: meshdrop-helper gdrive-scan <dir>")?;
    let root = PathBuf::from(dir);
    let mut paths = Vec::new();
    collect_files(&root, &mut paths);

    let scanned: Vec<ScannedFile> = paths
        .par_iter()
        .filter_map(|p| {
            let meta = fs::metadata(p).ok()?;
            if !meta.is_file() {
                return None;
            }
            let mtime_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            let rel = p.strip_prefix(&root).ok()?.to_string_lossy().into_owned();
            Some(ScannedFile {
                path: p.to_string_lossy().into_owned(),
                rel,
                size: meta.len(),
                mtime_ms,
            })
        })
        .collect();

    println!("{}", serde_json::to_string(&scanned)?);
    Ok(())
}

// ---------------------------------------------------------------------------
// 2. Parallel SHA-256 hasher (`gdrive-hash`)
// ---------------------------------------------------------------------------

fn sha256_file(path: &str) -> Option<(String, String)> {
    digest_file::<Sha256>(path)
}

/// The hex digest of a file with any RustCrypto hasher (SHA-256, MD5).
fn digest_file<D: sha2::Digest>(path: &str) -> Option<(String, String)> {
    let mut file = File::open(path).ok()?;
    let mut hasher = D::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    Some((path.to_string(), hex))
}

pub fn run_hash() -> Result<()> {
    let mut input = String::new();
    io::stdin().read_to_string(&mut input)?;
    let paths: Vec<String> =
        serde_json::from_str(&input).context("expected JSON array of file paths on stdin")?;
    // `gdrive-hash --md5`: MD5 instead, for Drive files that have no SHA-256 checksum
    let md5 = std::env::args().any(|a| a == "--md5");
    let results: HashMap<String, String> = paths
        .par_iter()
        .filter_map(|p| if md5 { digest_file::<md5::Md5>(p) } else { sha256_file(p) })
        .collect();
    println!("{}", serde_json::to_string(&results)?);
    Ok(())
}

// ---------------------------------------------------------------------------
// 3. Rust Google Drive API Worker (`gdrive-api <op>`)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TrashBatchReq {
    token: String,
    file_ids: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TrashBatchRes {
    trashed: usize,
    failed: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListReq {
    token: String,
    parent_id: String,
    search: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MultipartUploadReq {
    token: String,
    local_path: String,
    parent_id: String,
    file_name: String,
    update_drive_file_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DownloadReq {
    token: String,
    file_id: String,
    dest_path: String,
}

fn build_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(120))
        .timeout_write(Duration::from_secs(120))
        .build()
}

pub fn run_api(args: &[String]) -> Result<()> {
    let op = args
        .first()
        .map(String::as_str)
        .context("usage: meshdrop-helper gdrive-api trash-batch|list|upload-multipart|download")?;
    let mut input = String::new();
    io::stdin().read_to_string(&mut input)?;

    match op {
        "trash-batch" => {
            let req: TrashBatchReq = serde_json::from_str(&input)?;
            let agent = build_agent();
            let auth = format!("Bearer {}", req.token);
            let outcomes: Vec<bool> = req
                .file_ids
                .par_iter()
                .map(|id| {
                    let url = format!("{DRIVE_API}/files/{}", urlencoding_simple(id));
                    let resp = agent
                        .request("PATCH", &url)
                        .set("Authorization", &auth)
                        .set("Content-Type", "application/json")
                        .send_string(r#"{"trashed":true}"#);
                    matches!(resp, Ok(r) if r.status() < 300)
                })
                .collect();
            let trashed = outcomes.iter().filter(|&&ok| ok).count();
            let failed = outcomes.len() - trashed;
            println!(
                "{}",
                serde_json::to_string(&TrashBatchRes { trashed, failed })?
            );
            Ok(())
        }
        "list" => {
            let req: ListReq = serde_json::from_str(&input)?;
            let agent = build_agent();
            let auth = format!("Bearer {}", req.token);
            let q = if let Some(ref s) = req.search {
                if !s.trim().is_empty() {
                    format!(
                        "trashed = false and name contains '{}'",
                        s.trim().replace('\'', "\\'")
                    )
                } else {
                    format!("'{}' in parents and trashed = false", req.parent_id)
                }
            } else {
                format!("'{}' in parents and trashed = false", req.parent_id)
            };

            let mut all_files: Vec<serde_json::Value> = Vec::new();
            let mut page_token: Option<String> = None;
            loop {
                let mut r = agent
                    .get(&format!("{DRIVE_API}/files"))
                    .set("Authorization", &auth)
                    .query("q", &q)
                    .query("pageSize", "1000")
                    .query("orderBy", "folder,name")
                    .query(
                        "fields",
                        "nextPageToken,files(id,name,mimeType,size,modifiedTime,md5Checksum,sha256Checksum)",
                    );
                if let Some(ref pt) = page_token {
                    r = r.query("pageToken", pt);
                }
                let val: serde_json::Value = r.call()?.into_json()?;
                if let Some(arr) = val.get("files").and_then(|v| v.as_array()) {
                    for f in arr {
                        let is_folder = f
                            .get("mimeType")
                            .and_then(|v| v.as_str())
                            .map(|m| m == FOLDER_MIME)
                            .unwrap_or(false);
                        let size = f
                            .get("size")
                            .and_then(|v| v.as_str())
                            .and_then(|s| s.parse::<u64>().ok())
                            .unwrap_or(0);
                        let mut obj = f.clone();
                        if let Some(map) = obj.as_object_mut() {
                            map.insert("isFolder".into(), serde_json::Value::Bool(is_folder));
                            map.insert("size".into(), serde_json::Value::Number(size.into()));
                        }
                        all_files.push(obj);
                    }
                }
                match val.get("nextPageToken").and_then(|v| v.as_str()) {
                    Some(pt) if !pt.is_empty() => page_token = Some(pt.to_string()),
                    _ => break,
                }
            }
            println!("{}", serde_json::to_string(&all_files)?);
            Ok(())
        }
        "upload-multipart" => {
            let req: MultipartUploadReq = serde_json::from_str(&input)?;
            let data = fs::read(&req.local_path)?;
            let boundary = format!("meshdrop_rust_{}", std::process::id());
            let meta = if req.update_drive_file_id.is_some() {
                serde_json::json!({ "name": req.file_name }).to_string()
            } else {
                serde_json::json!({ "name": req.file_name, "parents": [req.parent_id] }).to_string()
            };
            let mut body = Vec::with_capacity(data.len() + 512);
            body.extend_from_slice(
                format!(
                    "--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{meta}\r\n--{boundary}\r\nContent-Type: application/octet-stream\r\n\r\n"
                )
                .as_bytes(),
            );
            body.extend_from_slice(&data);
            body.extend_from_slice(format!("\r\n--{boundary}--").as_bytes());

            let (method, url) = match req.update_drive_file_id {
                Some(ref id) => (
                    "PATCH",
                    format!(
                        "{DRIVE_UPLOAD_API}/files/{}?uploadType=multipart&fields=id,md5Checksum,sha256Checksum",
                        urlencoding_simple(id)
                    ),
                ),
                None => (
                    "POST",
                    format!("{DRIVE_UPLOAD_API}/files?uploadType=multipart&fields=id,md5Checksum,sha256Checksum"),
                ),
            };
            let agent = build_agent();
            let auth = format!("Bearer {}", req.token);
            let ct = format!("multipart/related; boundary={boundary}");
            let mut last_err = String::new();
            for attempt in 1..=5 {
                match agent
                    .request(method, &url)
                    .set("Authorization", &auth)
                    .set("Content-Type", &ct)
                    .send_bytes(&body)
                {
                    Ok(resp) => {
                        let out: serde_json::Value = resp.into_json()?;
                        println!("{}", serde_json::to_string(&out)?);
                        return Ok(());
                    }
                    Err(ureq::Error::Status(code, _))
                        if (code == 429 || code == 403 || code >= 500) && attempt < 5 =>
                    {
                        last_err = format!("HTTP {code}");
                        std::thread::sleep(Duration::from_millis(400 * (1 << attempt)));
                    }
                    Err(e) => return Err(anyhow!("Rust multipart upload failed: {e}")),
                }
            }
            Err(anyhow!("Rust multipart upload failed after retries: {last_err}"))
        }
        "download" => {
            let req: DownloadReq = serde_json::from_str(&input)?;
            let agent = build_agent();
            let auth = format!("Bearer {}", req.token);
            let url = format!("{DRIVE_API}/files/{}?alt=media", urlencoding_simple(&req.file_id));
            let resp = agent.get(&url).set("Authorization", &auth).call()?;
            if let Some(parent) = Path::new(&req.dest_path).parent() {
                fs::create_dir_all(parent)?;
            }
            let mut reader = resp.into_reader();
            let mut out = File::create(&req.dest_path)?;
            let mut hasher = Sha256::new();
            let mut buf = vec![0u8; 256 * 1024];
            let mut total: u64 = 0;
            loop {
                let n = reader.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                out.write_all(&buf[..n])?;
                hasher.update(&buf[..n]);
                total += n as u64;
            }
            out.flush()?;
            let sha256: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
            println!(
                "{}",
                serde_json::to_string(&serde_json::json!({ "bytes": total, "sha256": sha256 }))?
            );
            Ok(())
        }
        _ => Err(anyhow!("unknown gdrive-api op: {op}")),
    }
}

fn urlencoding_simple(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

// ---------------------------------------------------------------------------
// 4. Native Linux `notify` Live Sync Watcher (`gdrive-watch <dir>`)
// ---------------------------------------------------------------------------

pub fn run_watch(args: &[String]) -> Result<()> {
    let dir = args
        .first()
        .context("usage: meshdrop-helper gdrive-watch <dir>")?;
    let (tx, rx) = mpsc::channel();
    let mut watcher = RecommendedWatcher::new(
        move |res| {
            let _ = tx.send(res);
        },
        NotifyConfig::default(),
    )?;
    watcher.watch(Path::new(dir), RecursiveMode::Recursive)?;

    let mut pending_since: Option<Instant> = None;
    let debounce = Duration::from_millis(1500);
    let stdout = io::stdout();
    loop {
        match rx.recv_timeout(Duration::from_millis(300)) {
            Ok(Ok(_event)) => {
                pending_since = Some(Instant::now());
            }
            Ok(Err(_)) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Some(t) = pending_since {
                    if t.elapsed() >= debounce {
                        pending_since = None;
                        let mut lock = stdout.lock();
                        if writeln!(lock, r#"{{"event":"changed"}}"#).is_err() {
                            break;
                        }
                        let _ = lock.flush();
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 5. Native Rust SQLite Queue Worker (`gdrive-queue <db_path>`)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
enum QueueReq {
    Load,
    Write {
        changed: Vec<serde_json::Value>,
        removed: Vec<String>,
        metadata: Option<serde_json::Value>,
        #[serde(default)]
        move_to_front: bool,
    },
    Ready {
        direction: String,
        now: i64,
        limit: i64,
        small: bool,
    },
    NextRetry {
        now: i64,
    },
}

pub fn run_queue(args: &[String]) -> Result<()> {
    let db_path = args
        .first()
        .context("usage: meshdrop-helper gdrive-queue <db_path>")?;
    if let Some(parent) = Path::new(db_path).parent() {
        fs::create_dir_all(parent)?;
    }
    let conn = Connection::open(db_path)?;
    conn.execute_batch(
        "PRAGMA busy_timeout = 5000;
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
           WHERE status = 'active' AND retry_at > 0;",
    )?;

    let mut order: i64 = conn.query_row(
        "SELECT coalesce(max(seq), 0) FROM transfers",
        [],
        |r| r.get(0),
    )?;

    let stdin = io::stdin();
    let stdout = io::stdout();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let resp: serde_json::Value = match serde_json::from_str::<QueueReq>(&line) {
            Ok(QueueReq::Load) => {
                let meta: Option<String> = conn
                    .query_row("SELECT data FROM meta WHERE id = 1", [], |r| r.get(0))
                    .ok();
                if let Some(meta_str) = meta {
                    let mut stmt = conn.prepare("SELECT data FROM transfers ORDER BY seq DESC")?;
                    let transfers: Vec<serde_json::Value> = stmt
                        .query_map([], |r| r.get::<_, String>(0))?
                        .filter_map(|s| s.ok().and_then(|j| serde_json::from_str(&j).ok()))
                        .collect();
                    let mut obj: serde_json::Value = serde_json::from_str(&meta_str)?;
                    if let Some(map) = obj.as_object_mut() {
                        map.insert("transfers".into(), serde_json::Value::Array(transfers));
                    }
                    serde_json::json!({ "ok": true, "data": obj })
                } else {
                    serde_json::json!({ "ok": true, "data": null })
                }
            }
            Ok(QueueReq::Write {
                changed,
                removed,
                metadata,
                move_to_front,
            }) => {
                let tx = conn.unchecked_transaction()?;
                for id in &removed {
                    tx.execute("DELETE FROM transfers WHERE id = ?", params![id])?;
                }
                for item in changed.iter().rev() {
                    order += 1;
                    let id = item.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    let direction = item.get("direction").and_then(|v| v.as_str()).unwrap_or("upload");
                    let status = item.get("status").and_then(|v| v.as_str()).unwrap_or("active");
                    let priority = item.get("priority").and_then(|v| v.as_i64()).unwrap_or(0);
                    let retry_at = item.get("retryAt").and_then(|v| v.as_i64()).unwrap_or(0);
                    let lane = i64::from(item.get("uploadLane").and_then(|v| v.as_str()) == Some("small"));
                    let data = serde_json::to_string(item)?;
                    tx.execute(
                        "INSERT INTO transfers VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                         ON CONFLICT(id) DO UPDATE SET status=excluded.status, priority=excluded.priority,
                           retry_at=excluded.retry_at, lane=excluded.lane, data=excluded.data,
                           seq=CASE WHEN ?9 THEN excluded.seq ELSE transfers.seq END",
                        params![id, order, direction, status, priority, retry_at, lane, data, i64::from(move_to_front)],
                    )?;
                }
                if let Some(meta) = metadata {
                    tx.execute(
                        "INSERT INTO meta VALUES (1, ?1) ON CONFLICT(id) DO UPDATE SET data=excluded.data",
                        params![serde_json::to_string(&meta)?],
                    )?;
                }
                tx.commit()?;
                serde_json::json!({ "ok": true })
            }
            Ok(QueueReq::Ready {
                direction,
                now,
                limit,
                small,
            }) => {
                let mut stmt = conn.prepare(
                    "SELECT id FROM transfers WHERE direction = ?1 AND lane = ?2 AND status = 'active' AND retry_at <= ?3
                     ORDER BY priority DESC, seq DESC LIMIT ?4",
                )?;
                let ids: Vec<String> = stmt
                    .query_map(params![direction, i64::from(small), now, limit], |r| r.get(0))?
                    .filter_map(Result::ok)
                    .collect();
                serde_json::json!({ "ok": true, "ids": ids })
            }
            Ok(QueueReq::NextRetry { now }) => {
                let next: Option<i64> = conn
                    .query_row(
                        "SELECT retry_at FROM transfers WHERE status = 'active' AND retry_at > 0 AND retry_at > ?1 ORDER BY retry_at LIMIT 1",
                        params![now],
                        |r| r.get(0),
                    )
                    .ok();
                serde_json::json!({ "ok": true, "next": next })
            }
            Err(e) => serde_json::json!({ "ok": false, "error": e.to_string() }),
        };
        let mut lock = stdout.lock();
        writeln!(lock, "{}", serde_json::to_string(&resp)?)?;
        lock.flush()?;
    }
    Ok(())
}
