//! Relay hubs (M9a), as `mesh/relays.ts`: the main hub names members that also run a hub server,
//! in a list signed by the mesh root under its own domain:
//!   {v:1, mesh, version, issuedAt, relays:[{deviceId, urls:[wss://…]}]}
//! Every device keeps the newest verified list in `<home>/relays.json`.

use crate::canonical::{self, JVal};
use anyhow::{bail, Result};
use ring::signature::EcdsaKeyPair;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const RELAYS_DOMAIN: &str = "meshdrop-relays-v1";
const MAX_RELAYS: usize = 8;

fn jv(v: &Value) -> JVal {
    canonical::parse(&v.to_string()).expect("serde JSON parses")
}

fn safe_int(v: &Value) -> Option<i64> {
    let n = v.as_f64()?;
    (n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0).then_some(n as i64)
}

fn hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

/// The list in its normal form, or the reason it is invalid.
pub fn validate(x: &Value) -> Result<Value> {
    let o = match x.as_object() {
        Some(o) if o.get("v") == Some(&json!(1)) => o,
        _ => bail!("invalid relay list"),
    };
    let mesh = o.get("mesh").and_then(Value::as_str).filter(|m| !m.is_empty());
    let Some(mesh) = mesh else { bail!("invalid relay list: mesh") };
    let Some(version) = o.get("version").and_then(safe_int).filter(|v| *v >= 1) else { bail!("invalid relay list: version") };
    let Some(issued) = o.get("issuedAt").and_then(safe_int).filter(|v| *v >= 0) else { bail!("invalid relay list: issuedAt") };
    let Some(list) = o.get("relays").and_then(Value::as_array).filter(|a| a.len() <= MAX_RELAYS) else { bail!("invalid relay list: relays") };
    let mut seen = std::collections::HashSet::new();
    let mut relays = Vec::new();
    for r in list {
        let id = r.get("deviceId").and_then(Value::as_str).filter(|d| hex64(d) && !seen.contains(*d));
        let Some(id) = id else { bail!("invalid relay list: relay") };
        seen.insert(id.to_string());
        let Some(urls) = r.get("urls").and_then(Value::as_array).filter(|u| u.len() <= 4) else { bail!("invalid relay list: urls") };
        let mut out = Vec::new();
        for u in urls {
            let Some(u) = u.as_str().filter(|u| u.len() <= 512) else { bail!("invalid relay list: url") };
            let Ok(p) = url::Url::parse(u) else { bail!("invalid relay list: url") };
            if p.scheme() != "wss" && p.scheme() != "ws" {
                bail!("invalid relay list: url must be wss://");
            }
            out.push(json!(u));
        }
        relays.push(json!({ "deviceId": id, "urls": out }));
    }
    Ok(json!({ "v": 1, "mesh": mesh, "version": version, "issuedAt": issued, "relays": relays }))
}

/// `{list, sig}` signed with the mesh root key.
pub fn sign(list: &Value, root: &EcdsaKeyPair) -> Result<Value> {
    let l = validate(list)?;
    let sig = canonical::sign_domain(RELAYS_DOMAIN, canonical::canonical(&jv(&l))?.as_bytes(), root)?;
    Ok(json!({ "list": l, "sig": sig }))
}

/// The list, if `s` is a relay list for `mesh` signed by the mesh root (`anchor`: its public point).
pub fn verify(s: &Value, anchor: &[u8], mesh: &str) -> Result<Value> {
    let Some(sig) = s.get("sig").and_then(Value::as_str) else { bail!("malformed signed relay list") };
    let l = validate(s.get("list").unwrap_or(&Value::Null))?;
    if l["mesh"] != mesh {
        bail!("relay list for another mesh");
    }
    if !canonical::verify_domain(RELAYS_DOMAIN, canonical::canonical(&jv(&l))?.as_bytes(), sig, anchor) {
        bail!("relay list signature does not verify");
    }
    Ok(l)
}

/// The newest verified relay list this device has seen (`<home>/relays.json`).
pub struct RelayStore {
    file: PathBuf,
    signed: Mutex<Option<Value>>,
}

impl RelayStore {
    pub fn new(home: &Path) -> RelayStore {
        let file = home.join("relays.json");
        let signed = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok());
        RelayStore { file, signed: Mutex::new(signed) }
    }

    /// Verified against the mesh: a stored list that no longer verifies counts as none.
    pub fn list(&self, anchor: &[u8], mesh: &str) -> Option<Value> {
        self.signed.lock().unwrap().as_ref().and_then(|s| verify(s, anchor, mesh).ok())
    }

    pub fn current(&self) -> Option<Value> {
        self.signed.lock().unwrap().clone()
    }

    /// Keeps `s` if it verifies and is newer: "updated", "same" or "stale".
    pub fn accept(&self, s: &Value, anchor: &[u8], mesh: &str) -> Result<&'static str> {
        let l = verify(s, anchor, mesh)?;
        if let Some(cur) = self.list(anchor, mesh) {
            let (c, n) = (cur["version"].as_i64().unwrap_or(0), l["version"].as_i64().unwrap_or(0));
            if c > n {
                return Ok("stale");
            }
            if c == n {
                return Ok("same");
            }
        }
        let v = json!({ "list": l, "sig": s["sig"] });
        crate::trust::write_file_atomic(&self.file, v.to_string().as_bytes(), false)?;
        *self.signed.lock().unwrap() = Some(v);
        Ok("updated")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_verify_store() {
        let dir = std::env::temp_dir().join(format!("md-relays-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let der = crate::rootkey::load_or_create_root_key(&dir).unwrap();
        let root = crate::identity::key_from_pkcs8(&der).unwrap();
        let anchor = canonical::public_point(&root).to_vec();
        let id = "a".repeat(64);
        let list = |v: u64| json!({ "v": 1, "mesh": "m1", "version": v, "issuedAt": 1, "relays": [{ "deviceId": id, "urls": ["wss://r.example/mesh"] }] });
        let s1 = sign(&list(1), &root).unwrap();
        assert_eq!(verify(&s1, &anchor, "m1").unwrap()["version"], 1);
        assert!(verify(&s1, &anchor, "other").is_err());
        let mut bad = s1.clone();
        bad["list"]["version"] = json!(9);
        assert!(verify(&bad, &anchor, "m1").is_err());
        assert!(sign(&json!({ "v": 1, "mesh": "m1", "version": 1, "issuedAt": 1, "relays": [{ "deviceId": id, "urls": ["http://x"] }] }), &root).is_err());

        let store = RelayStore::new(&dir);
        assert_eq!(store.accept(&s1, &anchor, "m1").unwrap(), "updated");
        assert_eq!(store.accept(&s1, &anchor, "m1").unwrap(), "same");
        let s2 = sign(&list(2), &root).unwrap();
        assert_eq!(store.accept(&s2, &anchor, "m1").unwrap(), "updated");
        assert_eq!(store.accept(&s1, &anchor, "m1").unwrap(), "stale");
        assert_eq!(RelayStore::new(&dir).list(&anchor, "m1").unwrap()["version"], 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
