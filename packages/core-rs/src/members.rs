//! Device-side mesh state, as `mesh/members.ts`: `<home>/mesh/anchor.pem` (the mesh root public
//! key, pinned at join) and `<home>/mesh/membership.json` (the newest accepted signed list, exactly
//! `JSON.stringify({list, sig}, null, 2) + "\n"`). Both are written atomically at mode 0600.
//! Loading fails closed, and [`MembershipStore::accept`] is the only way the list moves forward.

use crate::canonical::{self, JVal};
use crate::mesh;
use crate::trust::{write_file_atomic, TrustSource, TrustedDevice};
use anyhow::{anyhow, bail, Result};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

fn read_optional(file: &Path) -> Result<Option<String>> {
    match fs::read_to_string(file) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn get<'a>(v: &'a JVal, k: &str) -> Option<&'a JVal> {
    let JVal::Obj(m) = v else { return None };
    let kk: Vec<u16> = k.encode_utf16().collect();
    m.iter().rev().find(|(mk, _)| *mk == kk).map(|(_, x)| x)
}

fn text(v: Option<&JVal>) -> String {
    match v {
        Some(JVal::Str(s)) => String::from_utf16_lossy(s),
        _ => String::new(),
    }
}

/// The uncompressed point of an anchor PEM (`parseAnchor`).
pub fn parse_anchor(pem: &str) -> Result<Vec<u8>> {
    mesh::spki_pem_point(pem).map_err(|_| anyhow!("invalid anchor: expected an EC P-256 SPKI PEM"))
}

/// `{list, sig}` of a signed membership, in that order (what is persisted).
fn list_and_sig(s: &JVal) -> JVal {
    JVal::Obj(vec![
        ("list".encode_utf16().collect(), get(s, "list").cloned().unwrap_or(JVal::Null)),
        ("sig".encode_utf16().collect(), get(s, "sig").cloned().unwrap_or(JVal::Null)),
    ])
}

fn persisted(s: &JVal) -> String {
    let mut out = String::new();
    canonical::stringify_pretty(&list_and_sig(s), &mut out);
    out.push('\n');
    out
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Accept {
    Updated,
    Same,
    Stale,
}

impl Accept {
    pub fn as_str(self) -> &'static str {
        match self {
            Accept::Updated => "updated",
            Accept::Same => "same",
            Accept::Stale => "stale",
        }
    }
}

struct State {
    signed: JVal,
    canon: String,
    version: f64,
    members: HashMap<String, TrustedDevice>,
    revoked: HashSet<String>,
}

impl State {
    fn new(signed: &JVal, list: &JVal) -> Result<State> {
        let mut members = HashMap::new();
        if let Some(JVal::Arr(ms)) = get(list, "members") {
            for m in ms {
                let added_at = match get(m, "addedAt") {
                    Some(JVal::Num(n)) => *n,
                    _ => 0.0,
                };
                let id = text(get(m, "deviceId"));
                members.insert(id.clone(), TrustedDevice { device_id: id, alias: text(get(m, "alias")), public_key_pem: text(get(m, "publicKeyPem")), added_at });
            }
        }
        let revoked = match get(list, "revoked") {
            Some(JVal::Arr(rs)) => rs.iter().map(|r| text(get(r, "deviceId"))).collect(),
            _ => HashSet::new(),
        };
        let version = match get(list, "version") {
            Some(JVal::Num(n)) => *n,
            _ => 0.0,
        };
        Ok(State { signed: list_and_sig(signed), canon: canonical::canonical(list)?, version, members, revoked })
    }
}

pub struct MembershipStore {
    /// Uncompressed point of the mesh root key.
    pub anchor: Vec<u8>,
    file: PathBuf,
    st: RwLock<State>,
}

impl MembershipStore {
    /// Loads the persisted state: None when there is none at all; an error for anything that is not
    /// a fully verifying anchor and list.
    pub fn load(home: &Path) -> Result<Option<MembershipStore>> {
        let dir = home.join("mesh");
        let anchor_pem = read_optional(&dir.join("anchor.pem"))?;
        let raw = read_optional(&dir.join("membership.json"))?;
        let (anchor_pem, raw) = match (anchor_pem, raw) {
            (None, None) => return Ok(None),
            (Some(a), Some(r)) => (a, r),
            _ => bail!("incomplete mesh state: anchor.pem and membership.json must both exist"),
        };
        let anchor = parse_anchor(&anchor_pem)?;
        let signed = canonical::parse(&raw).map_err(|_| anyhow!("corrupt membership.json"))?;
        let list = mesh::verify_signed(&signed, &anchor)?;
        Ok(Some(MembershipStore { anchor, file: dir.join("membership.json"), st: RwLock::new(State::new(&signed, &list)?) }))
    }

    /// Starts mesh state from a trusted anchor and a list that verifies against it. Refuses to
    /// replace a complete existing state; a half-written one is completed.
    pub fn init(home: &Path, anchor: &[u8], s: &JVal) -> Result<MembershipStore> {
        let dir = home.join("mesh");
        let list = mesh::verify_signed(s, anchor)?;
        if read_optional(&dir.join("anchor.pem"))?.is_some() && read_optional(&dir.join("membership.json"))?.is_some() {
            bail!("mesh state already exists");
        }
        let pem = crate::identity::pem_encode("PUBLIC KEY", &crate::x509::spki_der(anchor));
        write_file_atomic(&dir.join("anchor.pem"), pem.as_bytes(), false)?;
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
        }
        let file = dir.join("membership.json");
        write_file_atomic(&file, persisted(s).as_bytes(), false)?;
        Ok(MembershipStore { anchor: anchor.to_vec(), file, st: RwLock::new(State::new(s, &list)?) })
    }

    /// The newest accepted signed list, `{list, sig}`.
    pub fn current(&self) -> JVal {
        self.st.read().unwrap().signed.clone()
    }

    /// The current signed list as JSON (`{list, sig}`).
    pub fn current_json(&self) -> serde_json::Value {
        let mut t = String::new();
        canonical::stringify(&self.current(), &mut t);
        serde_json::from_str(&t).unwrap_or(serde_json::Value::Null)
    }

    /// The hub's device id and URLs per the current list.
    pub fn hub(&self) -> (String, Vec<String>) {
        let cur = self.current_json();
        let h = &cur["list"]["hub"];
        let urls = h["urls"].as_array().map(|a| a.iter().filter_map(|u| u.as_str().map(String::from)).collect()).unwrap_or_default();
        (h["deviceId"].as_str().unwrap_or_default().into(), urls)
    }

    /// Whether `device_id` is listed as a member.
    pub fn is_member(&self, device_id: &str) -> bool {
        self.st.read().unwrap().members.contains_key(device_id)
    }

    /// A member's key point.
    pub fn point_of(&self, device_id: &str) -> Option<Vec<u8>> {
        self.st.read().unwrap().members.get(device_id).and_then(|d| d.point().ok())
    }

    pub fn version(&self) -> f64 {
        self.st.read().unwrap().version
    }

    /// Offers a signed list: it must verify against the anchor. Lower version: stale. Identical:
    /// same. Same version but different: error "fork". Higher: persisted, then adopted.
    pub fn accept(&self, s: &JVal) -> Result<Accept> {
        let list = mesh::verify_signed(s, &self.anchor)?;
        let mut st = self.st.write().unwrap();
        let version = match get(&list, "version") {
            Some(JVal::Num(n)) => *n,
            _ => 0.0,
        };
        if version < st.version {
            return Ok(Accept::Stale);
        }
        if version == st.version {
            if get(s, "sig") == get(&st.signed, "sig") && canonical::canonical(&list)? == st.canon {
                return Ok(Accept::Same);
            }
            bail!("fork");
        }
        write_file_atomic(&self.file, persisted(s).as_bytes(), false)?;
        *st = State::new(s, &list)?;
        Ok(Accept::Updated)
    }

    /// True when the current list revokes `device_id`.
    pub fn is_revoked(&self, device_id: &str) -> bool {
        self.st.read().unwrap().revoked.contains(device_id)
    }
}

impl TrustSource for MembershipStore {
    fn is_trusted(&self, device_id: &str) -> bool {
        self.st.read().unwrap().members.contains_key(device_id)
    }
    fn get(&self, device_id: &str) -> Option<TrustedDevice> {
        self.st.read().unwrap().members.get(device_id).cloned()
    }
}

/// Mesh members plus manually paired devices. A device the mesh list revokes is untrusted even if
/// the manual store lists it; for a device in both, the mesh list wins.
pub struct CompositeTrust<M: TrustSource> {
    pub members: Option<std::sync::Arc<MembershipStore>>,
    pub manual: M,
}

impl<M: TrustSource> TrustSource for CompositeTrust<M> {
    fn is_trusted(&self, device_id: &str) -> bool {
        if let Some(m) = &self.members {
            if m.is_trusted(device_id) {
                return true;
            }
            if m.is_revoked(device_id) {
                return false;
            }
        }
        self.manual.is_trusted(device_id)
    }
    fn get(&self, device_id: &str) -> Option<TrustedDevice> {
        if let Some(m) = &self.members {
            if let Some(d) = TrustSource::get(m.as_ref(), device_id) {
                return Some(d);
            }
            if m.is_revoked(device_id) {
                return None;
            }
        }
        self.manual.get(device_id)
    }
}
