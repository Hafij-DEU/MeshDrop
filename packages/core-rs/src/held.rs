//! Held files (protocol v1), as `hub/held.ts`: signed request envelopes for an offline device,
//! stored on the hub until it connects. The hub never opens them: it stores the sender's frames
//! verbatim (chunk bodies are HPKE ciphertext) and replays them through the relay path later.
//!
//! Layout: `<dir>/<to>/<sessionId>/{meta.json, offer.env, c-<fileId>-<index>.env, complete-<fileId>.env, finish.env}`.
//! Every file is written tmp + fsync + rename. Delivery notices for an offline sender wait in
//! `<dir>/.notices/<from>/<sessionId>.json`. The same files as the TypeScript store, so either engine
//! can take over a hub's held directory.
//!
//! The store is synchronous (std::fs); the hub calls it from blocking tasks.

use crate::canonical::JVal;
use crate::mesh;
use anyhow::{bail, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub const DEFAULT_HELD_QUOTA_BYTES: u64 = 20 * 1024 * 1024 * 1024;
pub const DEFAULT_HELD_TTL_MS: u64 = 7 * 24 * 3600 * 1000;
const NOTICES: &str = ".notices";

/// The hub's synthetic reply to a held request.
#[derive(Debug, Clone, PartialEq)]
pub struct HeldReply {
    pub status: u16,
    pub body: Option<Value>,
}

fn reply(status: u16, body: Option<Value>) -> HeldReply {
    HeldReply { status, body }
}

fn is_sid(s: &str) -> bool {
    s.len() == 22 && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}

fn is_device(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

/// `0|[1-9][0-9]{0,9}`
fn is_num(s: &str) -> bool {
    !s.is_empty() && s.len() <= 10 && s.bytes().all(|c| c.is_ascii_digit()) && (s == "0" || !s.starts_with('0'))
}

#[derive(Debug, PartialEq)]
enum Route<'a> {
    Chunk(&'a str, &'a str, &'a str),
    Complete(&'a str, &'a str),
    Finish(&'a str),
    Cancel(&'a str),
}

fn route(path: &str) -> Option<Route<'_>> {
    let rest = path.strip_prefix("/mesh/v1/")?;
    let seg: Vec<&str> = rest.split('/').collect();
    match seg.as_slice() {
        ["chunk", sid, f, i] if is_sid(sid) && is_num(f) && is_num(i) => Some(Route::Chunk(sid, f, i)),
        ["complete", sid, f] if is_sid(sid) && is_num(f) => Some(Route::Complete(sid, f)),
        ["finish", sid] if is_sid(sid) => Some(Route::Finish(sid)),
        ["cancel", sid] if is_sid(sid) => Some(Route::Cancel(sid)),
        _ => None,
    }
}

fn hstr(h: &JVal, k: &str) -> Option<String> {
    let JVal::Obj(o) = h else { return None };
    let key: Vec<u16> = k.encode_utf16().collect();
    o.iter().find(|(kk, _)| *kk == key).and_then(|(_, v)| match v {
        JVal::Str(s) => Some(String::from_utf16_lossy(s)),
        _ => None,
    })
}

fn hnum(h: &JVal, k: &str) -> Option<f64> {
    let JVal::Obj(o) = h else { return None };
    let key: Vec<u16> = k.encode_utf16().collect();
    o.iter().find(|(kk, _)| *kk == key).and_then(|(_, v)| match v {
        JVal::Num(n) => Some(*n),
        _ => None,
    })
}

/// The session a held request belongs to, or None if it is not a held-session route.
pub fn held_session_of(header: &JVal, body: &[u8]) -> Option<String> {
    let method = hstr(header, "method")?;
    let path = hstr(header, "path").unwrap_or_default();
    if method == "POST" && path == "/mesh/v1/offer" {
        let v: Value = serde_json::from_slice(body).ok()?;
        return v["sessionId"].as_str().filter(|s| is_sid(s)).map(String::from);
    }
    match route(&path)? {
        Route::Chunk(s, ..) | Route::Complete(s, _) | Route::Finish(s) | Route::Cancel(s) => Some(s.to_string()),
    }
}

/// A finished held session, ready to replay.
#[derive(Debug, Clone)]
pub struct HeldSession {
    pub to: String,
    pub from: String,
    pub session_id: String,
    dir: PathBuf,
}

impl HeldSession {
    /// The stored requests in replay order: offer, chunks (by file, index), completes, finish.
    pub fn envelopes(&self) -> Result<Vec<(JVal, Vec<u8>)>> {
        let names = ls(&self.dir);
        let mut chunks: Vec<(u64, u64, String)> = names.iter().filter_map(|n| chunk_file(n).map(|(f, i)| (f, i, n.clone()))).collect();
        chunks.sort();
        let mut completes: Vec<(u64, String)> = names.iter().filter_map(|n| complete_file(n).map(|f| (f, n.clone()))).collect();
        completes.sort();
        let order = std::iter::once("offer.env".to_string()).chain(chunks.into_iter().map(|c| c.2)).chain(completes.into_iter().map(|c| c.1)).chain(std::iter::once("finish.env".to_string()));
        let mut out = Vec::new();
        for n in order {
            let buf = std::fs::read(self.dir.join(&n))?;
            let (h, b) = mesh::decode_frame(&buf)?;
            out.push((h, b.to_vec()));
        }
        Ok(out)
    }
}

fn chunk_file(n: &str) -> Option<(u64, u64)> {
    let r = n.strip_prefix("c-")?.strip_suffix(".env")?;
    let (f, i) = r.split_once('-')?;
    if f.is_empty() || i.is_empty() || !f.bytes().chain(i.bytes()).all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some((f.parse().ok()?, i.parse().ok()?))
}

fn complete_file(n: &str) -> Option<u64> {
    let f = n.strip_prefix("complete-")?.strip_suffix(".env")?;
    if f.is_empty() || !f.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    f.parse().ok()
}

fn ls(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir).map(|r| r.filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned())).collect()).unwrap_or_default()
}

fn is_no_space(e: &anyhow::Error) -> bool {
    e.downcast_ref::<std::io::Error>().is_some_and(|io| io.raw_os_error() == Some(28))
}

#[derive(Debug)]
struct QuotaExceeded;

impl std::fmt::Display for QuotaExceeded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("quota exceeded")
    }
}

impl std::error::Error for QuotaExceeded {}

pub struct HeldStore {
    pub dir: PathBuf,
    quota: u64,
    ttl: u64,
    now: crate::books::Clock,
    locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    quota_lock: Mutex<()>,
}

impl HeldStore {
    pub fn new(dir: impl Into<PathBuf>, quota: Option<u64>, ttl: Option<u64>, now: crate::books::Clock) -> HeldStore {
        HeldStore { dir: dir.into(), quota: quota.unwrap_or(DEFAULT_HELD_QUOTA_BYTES), ttl: ttl.unwrap_or(DEFAULT_HELD_TTL_MS), now, locks: Mutex::new(HashMap::new()), quota_lock: Mutex::new(()) }
    }

    fn sdir(&self, to: &str, sid: &str) -> Result<PathBuf> {
        if !is_device(to) || !is_sid(sid) {
            bail!("bad held session id");
        }
        Ok(self.dir.join(to).join(sid))
    }

    fn lock(&self, key: &str) -> Arc<Mutex<()>> {
        self.locks.lock().unwrap().entry(key.to_string()).or_default().clone()
    }

    fn write(path: &Path, data: &[u8]) -> Result<()> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut r = [0u8; 4];
        ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut r).map_err(|_| anyhow::anyhow!("randomness"))?;
        let tmp = PathBuf::from(format!("{}.{}.{}.tmp", path.display(), std::process::id(), crate::identity::hex(&r)));
        {
            let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
            f.write_all(data)?;
            f.sync_all()?;
        }
        if let Err(e) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        Ok(())
    }

    fn meta(&self, to: &str, sid: &str) -> Option<Value> {
        let p = self.sdir(to, sid).ok()?.join("meta.json");
        serde_json::from_str(&std::fs::read_to_string(p).ok()?).ok()
    }

    /// True if an unfinished held session exists (later requests of it are stored, not relayed).
    pub fn is_open(&self, to: &str, sid: &str) -> bool {
        self.meta(to, sid).is_some_and(|m| m["finished"] != true)
    }

    fn used(&self) -> u64 {
        let mut used = 0;
        for to in ls(&self.dir).into_iter().filter(|t| is_device(t)) {
            for sid in ls(&self.dir.join(&to)).into_iter().filter(|s| is_sid(s)) {
                if let Some(m) = self.meta(&to, &sid) {
                    used += m["holdBytes"].as_u64().unwrap_or(0);
                }
            }
        }
        used
    }

    /// Stores one request of a held session and returns the hub's synthetic reply.
    pub fn put(&self, header: &JVal, body: &[u8]) -> Result<HeldReply> {
        let to = hstr(header, "to").unwrap_or_default();
        let Some(sid) = held_session_of(header, body) else { return Ok(reply(503, Some(json!({ "error": "offline" })))) };
        let lock = self.lock(&format!("{to}/{sid}"));
        let _g = lock.lock().unwrap();
        let sdir = self.sdir(&to, &sid)?;
        match self.put_locked(header, body, &to, &sid, &sdir) {
            Ok(r) => Ok(r),
            Err(e) if e.downcast_ref::<QuotaExceeded>().is_some() || is_no_space(&e) => {
                let _ = std::fs::remove_dir_all(&sdir);
                let err = if e.downcast_ref::<QuotaExceeded>().is_some() { "hub-quota" } else { "hub-no-space" };
                Ok(reply(507, Some(json!({ "error": err }))))
            }
            Err(e) => Err(e),
        }
    }

    fn put_locked(&self, header: &JVal, body: &[u8], to: &str, sid: &str, sdir: &Path) -> Result<HeldReply> {
        let method = hstr(header, "method").unwrap_or_default();
        let path = hstr(header, "path").unwrap_or_default();
        let from = hstr(header, "from").unwrap_or_default();
        let frame = mesh::encode_frame(header, body)?;
        let meta = self.meta(to, sid);
        if meta.as_ref().is_some_and(|m| m["from"] != from.as_str()) {
            return Ok(reply(403, Some(json!({ "error": "forbidden" }))));
        }
        if method == "POST" && path == "/mesh/v1/offer" {
            if meta.is_some() {
                // re-offer (sender restarted): the same offer body, or another session under the same id
                let stored = std::fs::read(sdir.join("offer.env"))?;
                let (_, sb) = mesh::decode_frame(&stored)?;
                if sb != body {
                    return Ok(reply(409, Some(json!({ "error": "session-conflict" }))));
                }
                return Ok(reply(200, Some(json!({ "have": self.have(sdir), "held": true }))));
            }
            let Some(hold) = hnum(header, "holdBytes") else { return Ok(reply(503, Some(json!({ "error": "offline" })))) };
            // reserving is check-then-write: one new offer at a time, so two cannot both fit the quota
            let _q = self.quota_lock.lock().unwrap();
            if hold > self.quota.saturating_sub(self.used()) as f64 {
                return Ok(reply(507, Some(json!({ "error": "hub-quota" }))));
            }
            std::fs::create_dir_all(sdir)?;
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(sdir, std::fs::Permissions::from_mode(0o700));
            let m = json!({ "from": from, "holdBytes": hold as u64, "storedBytes": frame.len(), "createdAt": (self.now)(), "completes": [], "finished": false });
            Self::write(&sdir.join("offer.env"), &frame)?;
            Self::write(&sdir.join("meta.json"), m.to_string().as_bytes())?;
            return Ok(reply(200, Some(json!({ "have": {}, "held": true }))));
        }
        let Some(mut meta) = meta else { return Ok(reply(503, Some(json!({ "error": "offline" })))) };
        let r = route(&path);
        if meta["finished"] == true {
            // complete and owned by the hub: a repeated complete/finish (its reply was lost) gets the
            // same answer; nothing, not even a cancel, may delete it now
            if method == "POST" && matches!(r, Some(Route::Finish(_) | Route::Complete(..))) {
                return Ok(reply(200, Some(json!({ "held": true }))));
            }
            return Ok(reply(409, Some(json!({ "error": "held-finished" }))));
        }
        if method == "POST" && matches!(r, Some(Route::Cancel(_))) {
            std::fs::remove_dir_all(sdir)?;
            return Ok(reply(204, None));
        }
        let (name, status, rbody) = match (method.as_str(), r) {
            ("PUT", Some(Route::Chunk(_, f, i))) => (format!("c-{f}-{i}.env"), 204, None),
            ("POST", Some(Route::Complete(_, f))) => {
                let f: u64 = f.parse()?;
                let cs = meta["completes"].as_array_mut().expect("completes");
                if !cs.iter().any(|c| c.as_u64() == Some(f)) {
                    cs.push(json!(f));
                }
                (format!("complete-{f}.env"), 200, Some(json!({ "held": true })))
            }
            ("POST", Some(Route::Finish(_))) => {
                meta["finished"] = json!(true);
                ("finish.env".to_string(), 200, Some(json!({ "held": true })))
            }
            _ => return Ok(reply(400, Some(json!({ "error": "bad-envelope" })))),
        };
        let prev = std::fs::metadata(sdir.join(&name)).map(|m| m.len()).unwrap_or(0);
        let stored = meta["storedBytes"].as_u64().unwrap_or(0) - prev.min(meta["storedBytes"].as_u64().unwrap_or(0)) + frame.len() as u64;
        // the sender declared holdBytes up front; it may not store more than that (plus framing)
        if stored > meta["holdBytes"].as_u64().unwrap_or(0) {
            return Err(QuotaExceeded.into());
        }
        meta["storedBytes"] = json!(stored);
        Self::write(&sdir.join(&name), &frame)?;
        Self::write(&sdir.join("meta.json"), meta.to_string().as_bytes())?;
        Ok(reply(status, rbody))
    }

    fn have(&self, sdir: &Path) -> Value {
        let mut have: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
        for n in ls(sdir) {
            if let Some((f, i)) = chunk_file(&n) {
                have.entry(f).or_default().push(i);
            }
        }
        let mut o = serde_json::Map::new();
        for (f, mut v) in have {
            v.sort();
            o.insert(f.to_string(), json!(v));
        }
        Value::Object(o)
    }

    /// Finished sessions for `to`, oldest first.
    pub fn pending(&self, to: &str) -> Vec<HeldSession> {
        if !is_device(to) {
            return vec![];
        }
        let mut out: Vec<(f64, HeldSession)> = Vec::new();
        for sid in ls(&self.dir.join(to)).into_iter().filter(|s| is_sid(s)) {
            let Some(m) = self.meta(to, &sid) else { continue };
            if m["finished"] != true {
                continue;
            }
            let Ok(dir) = self.sdir(to, &sid) else { continue };
            out.push((m["createdAt"].as_f64().unwrap_or(0.0), HeldSession { to: to.into(), from: m["from"].as_str().unwrap_or_default().into(), session_id: sid, dir }));
        }
        out.sort_by(|a, b| a.0.total_cmp(&b.0));
        out.into_iter().map(|x| x.1).collect()
    }

    pub fn remove(&self, to: &str, sid: &str) {
        let lock = self.lock(&format!("{to}/{sid}"));
        let _g = lock.lock().unwrap();
        if let Ok(d) = self.sdir(to, sid) {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    /// Deletes sessions older than the TTL (hub clock) and returns (from, to, sessionId) of each.
    pub fn prune_expired(&self) -> Vec<(String, String, String)> {
        let now = (self.now)() as f64;
        let mut out = Vec::new();
        for to in ls(&self.dir).into_iter().filter(|t| is_device(t)) {
            for sid in ls(&self.dir.join(&to)).into_iter().filter(|s| is_sid(s)) {
                if let Some(m) = self.meta(&to, &sid) {
                    if now - m["createdAt"].as_f64().unwrap_or(0.0) > self.ttl as f64 {
                        self.remove(&to, &sid);
                        out.push((m["from"].as_str().unwrap_or_default().to_string(), to.clone(), sid));
                    }
                }
            }
        }
        out
    }

    /// Removes every held session to or from `device_id` (it was revoked).
    pub fn purge_device(&self, device_id: &str) {
        if !is_device(device_id) {
            return;
        }
        let _ = std::fs::remove_dir_all(self.dir.join(device_id));
        for to in ls(&self.dir).into_iter().filter(|t| is_device(t)) {
            for sid in ls(&self.dir.join(&to)).into_iter().filter(|s| is_sid(s)) {
                if self.meta(&to, &sid).is_some_and(|m| m["from"] == device_id) {
                    self.remove(&to, &sid);
                }
            }
        }
        let _ = std::fs::remove_dir_all(self.dir.join(NOTICES).join(device_id));
    }

    pub fn queue_notice(&self, from: &str, sid: &str, notice: &Value) {
        if !is_device(from) || !is_sid(sid) {
            return;
        }
        let d = self.dir.join(NOTICES).join(from);
        if std::fs::create_dir_all(&d).is_ok() {
            let _ = Self::write(&d.join(format!("{sid}.json")), notice.to_string().as_bytes());
        }
    }

    /// Returns and deletes the notices waiting for `from`.
    pub fn take_notices(&self, from: &str) -> Vec<Value> {
        if !is_device(from) {
            return vec![];
        }
        let d = self.dir.join(NOTICES).join(from);
        let mut out = Vec::new();
        for n in ls(&d).into_iter().filter(|n| n.ends_with(".json")) {
            let p = d.join(&n);
            if let Some(v) = std::fs::read_to_string(&p).ok().and_then(|t| serde_json::from_str(&t).ok()) {
                out.push(v);
            }
            let _ = std::fs::remove_file(p);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes() {
        let sid = "AAAAAAAAAAAAAAAAAAAAAA";
        assert_eq!(route(&format!("/mesh/v1/chunk/{sid}/0/12")), Some(Route::Chunk(sid, "0", "12")));
        assert_eq!(route(&format!("/mesh/v1/chunk/{sid}/01/2")), None);
        assert_eq!(route(&format!("/mesh/v1/finish/{sid}")), Some(Route::Finish(sid)));
        assert_eq!(chunk_file("c-3-10.env"), Some((3, 10)));
        assert_eq!(complete_file("complete-2.env"), Some(2));
    }
}
