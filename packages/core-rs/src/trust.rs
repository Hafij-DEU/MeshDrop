//! The trust store of `trust.ts`: `trust.json`, `{"devices": [...]}` written with
//! `JSON.stringify(x, null, 2) + "\n"`, atomically. A corrupt file is an error, never an empty store.

use crate::mesh::canonical_spki;
use anyhow::{anyhow, Context, Result};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
pub struct TrustedDevice {
    pub device_id: String,
    pub alias: String,
    pub public_key_pem: String,
    /// Epoch milliseconds (any finite number, as in TypeScript).
    pub added_at: f64,
}

fn hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

/// A JavaScript number as JSON: integers without a fraction, like `JSON.stringify`.
fn js_number(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9.007_199_254_740_992e15 {
        json!(n as i64)
    } else {
        json!(n)
    }
}

impl TrustedDevice {
    fn validate(v: &Value) -> Result<TrustedDevice> {
        let device_id = v.get("deviceId").and_then(Value::as_str).filter(|s| hex64(s)).ok_or_else(|| anyhow!("invalid device id: expected 64 lowercase hex characters"))?;
        let alias = v.get("alias").and_then(Value::as_str).ok_or_else(|| anyhow!("invalid alias"))?;
        let added_at = v.get("addedAt").and_then(Value::as_f64).filter(|n| n.is_finite()).ok_or_else(|| anyhow!("invalid addedAt"))?;
        let pem = v.get("publicKeyPem").and_then(Value::as_str).ok_or_else(|| anyhow!("invalid public key: expected an SPKI PEM"))?;
        Ok(TrustedDevice { device_id: device_id.into(), alias: alias.into(), public_key_pem: canonical_spki(pem)?, added_at })
    }

    pub fn to_json(&self) -> Value {
        json!({ "deviceId": self.device_id, "alias": self.alias, "publicKeyPem": self.public_key_pem, "addedAt": js_number(self.added_at) })
    }

    /// The uncompressed public point of the device key.
    pub fn point(&self) -> Result<Vec<u8>> {
        crate::mesh::spki_pem_point(&self.public_key_pem)
    }
}

/// What the receiver API asks: is this peer allowed, and what is its key.
pub trait TrustSource: Send + Sync {
    fn is_trusted(&self, device_id: &str) -> bool;
    fn get(&self, device_id: &str) -> Option<TrustedDevice>;
}

pub struct TrustStore {
    file: PathBuf,
    /// Insertion order, as a JavaScript Map keeps it.
    order: Vec<String>,
    devices: BTreeMap<String, TrustedDevice>,
}

impl TrustStore {
    pub fn open(file: &Path) -> Result<TrustStore> {
        let mut st = TrustStore { file: file.to_path_buf(), order: Vec::new(), devices: BTreeMap::new() };
        let raw = match fs::read_to_string(file) {
            Ok(r) => r,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(st),
            Err(e) => return Err(e.into()),
        };
        let load = || -> Result<Vec<TrustedDevice>> {
            let v: Value = serde_json::from_str(&raw)?;
            let list = v.get("devices").and_then(Value::as_array).ok_or_else(|| anyhow!("missing \"devices\" array"))?;
            list.iter().map(TrustedDevice::validate).collect()
        };
        for d in load().map_err(|e| anyhow!("corrupt trust store {}: {e}", file.display()))? {
            st.put(d);
        }
        Ok(st)
    }

    fn put(&mut self, d: TrustedDevice) {
        if !self.devices.contains_key(&d.device_id) {
            self.order.push(d.device_id.clone());
        }
        self.devices.insert(d.device_id.clone(), d);
    }

    pub fn list(&self) -> Vec<TrustedDevice> {
        self.order.iter().map(|id| self.devices[id].clone()).collect()
    }

    /// Adds a device (replacing one with the same id); on a failed write memory is rolled back.
    pub fn add(&mut self, d: &Value) -> Result<()> {
        let v = TrustedDevice::validate(d)?;
        let (order, devices) = (self.order.clone(), self.devices.clone());
        self.put(v);
        self.persist().inspect_err(|_| {
            self.order = order;
            self.devices = devices;
        })
    }

    pub fn remove(&mut self, device_id: &str) -> Result<()> {
        if !self.devices.contains_key(device_id) {
            return Ok(());
        }
        let (order, devices) = (self.order.clone(), self.devices.clone());
        self.devices.remove(device_id);
        self.order.retain(|i| i != device_id);
        self.persist().inspect_err(|_| {
            self.order = order;
            self.devices = devices;
        })
    }

    fn persist(&self) -> Result<()> {
        let devices: Vec<Value> = self.list().iter().map(TrustedDevice::to_json).collect();
        let text = serde_json::to_string_pretty(&json!({ "devices": devices }))? + "\n";
        write_file_atomic(&self.file, text.as_bytes(), false)
    }
}

impl TrustSource for TrustStore {
    fn is_trusted(&self, device_id: &str) -> bool {
        self.devices.contains_key(device_id)
    }
    fn get(&self, device_id: &str) -> Option<TrustedDevice> {
        self.devices.get(device_id).cloned()
    }
}

/// `writeFileAtomic`: a unique 0600 tmp file in the same (0700) directory, fsync, rename (or a hard
/// link with `no_clobber`, which fails if `file` exists), then a best-effort directory fsync.
pub fn write_file_atomic(file: &Path, data: &[u8], no_clobber: bool) -> Result<()> {
    let dir = file.parent().context("file has no directory")?;
    fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let mut tag = [0u8; 6];
    SystemRandom::new().fill(&mut tag).map_err(|_| anyhow!("no randomness"))?;
    let tmp = PathBuf::from(format!("{}.{}.{}.tmp", file.display(), std::process::id(), crate::identity::hex(&tag)));
    let res = (|| -> std::io::Result<()> {
        let mut f = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
        if no_clobber {
            match fs::hard_link(&tmp, file) {
                Ok(()) => fs::remove_file(&tmp),
                // tiny window: the name is checked just before the rename
                Err(e) if crate::uploads::no_hardlink(&e) => match file.symlink_metadata() {
                    Ok(_) => Err(std::io::ErrorKind::AlreadyExists.into()),
                    Err(_) => fs::rename(&tmp, file),
                },
                Err(e) => Err(e),
            }
        } else {
            fs::rename(&tmp, file)
        }
    })();
    if let Err(e) = res {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    if let Ok(d) = fs::File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

/// The 6-digit pairing code both devices show ("123 456").
pub fn pairing_code(a: &str, b: &str) -> String {
    let (x, y) = if a <= b { (a, b) } else { (b, a) };
    let d = ring::digest::digest(&ring::digest::SHA256, format!("meshdrop-pair-v1\0{x}\0{y}").as_bytes());
    let n = u32::from_be_bytes(d.as_ref()[..4].try_into().unwrap()) % 1_000_000;
    let s = format!("{n:06}");
    format!("{} {}", &s[..3], &s[3..])
}

#[cfg(test)]
mod tests {
    #[test]
    fn rejects_bad_files() {
        let dir = std::env::temp_dir().join(format!("md-trust-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("trust.json");
        std::fs::write(&f, "{}").unwrap();
        assert!(super::TrustStore::open(&f).err().unwrap().to_string().contains("missing \"devices\" array"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
