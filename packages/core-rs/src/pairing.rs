//! Pairing and joining over the LAN: the receiver side of `POST /mesh/v1/pair` (engine.ts
//! `onPair`) and `POST /mesh/v1/join` (mesh/join.ts `createJoinHandler`), and the device side
//! (`pairByLink`'s request, `joinViaLan`, `completeJoin`). Same checks, statuses and errors.
//!
//! Not here yet: a join through the hub (`joinViaHub`, and the inviter forwarding to an online hub
//! link). Those need the hub link (Phase 4); until then an inviter that is not the hub admits the
//! device provisionally, which is what TypeScript does while its hub link is down.

use crate::books::{Consume, InviteBook, PairBook};
use crate::canonical::{self, JVal};
use crate::identity::{device_id_of, pem_encode, sha256_hex, Identity};
use crate::members::{parse_anchor, MembershipStore};
use crate::mesh::{self, join_proof, pair_proof, parse_invite_uri, parse_pair_link_uri, Addr};
use crate::tls;
use crate::trust::{write_file_atomic, TrustStore};
use crate::x509;
use anyhow::{anyhow, bail, Result};
use base64::Engine as _;
use bytes::Bytes;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const MAX_JOIN_BODY: usize = 64 * 1024;
const PENDING_FILE: &str = "mesh-pending.json";
const CONNECT_TIMEOUT: Duration = Duration::from_millis(5000);
const JOIN_TIMEOUT: Duration = Duration::from_millis(15_000);
/// How long the hub may take to sign a newcomer in (`requestJoin`).
const REQUEST_JOIN_TIMEOUT: Duration = Duration::from_millis(10_000);

fn now_ms() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as f64
}

/// `isAlias` of hub/server.ts: 1 to 64 UTF-16 units, no C0/C1 controls.
pub fn is_alias(s: &str) -> bool {
    let n = s.encode_utf16().count();
    (1..=64).contains(&n) && !s.chars().any(|c| (c as u32) <= 0x1f || (0x7f..=0x9f).contains(&(c as u32)))
}

fn bad_request() -> (u16, Value) {
    (400, json!({ "error": "bad-request" }))
}

/// A device asking to pair or join: checked request fields and the key from its certificate.
#[derive(Clone)]
pub struct Newcomer {
    pub device_id: String,
    pub alias: String,
    pub public_key_pem: String,
    pub cert_b64: String,
    pub proof: String,
}

/// The common checks of `onPair` and the join handler. Err is the HTTP answer.
pub fn check_newcomer(peer: &str, body: &Value) -> std::result::Result<Newcomer, (u16, Value)> {
    let b = body.as_object().ok_or_else(bad_request)?;
    if b.get("deviceId").and_then(Value::as_str) != Some(peer) {
        return Err(bad_request());
    }
    let alias = b.get("alias").and_then(Value::as_str).filter(|a| is_alias(a)).ok_or_else(bad_request)?;
    let proof = b.get("proof").and_then(Value::as_str).ok_or_else(bad_request)?;
    let cert = b.get("cert").and_then(Value::as_str).ok_or_else(bad_request)?;
    let body_part = cert.trim_end_matches('=');
    let b64_ok = !body_part.is_empty() && cert.len() - body_part.len() <= 2 && body_part.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'+' || c == b'/');
    if !b64_ok || cert.len() > 8192 {
        return Err(bad_request());
    }
    // Buffer.from(x, 'base64') ignores a wrong padding length; decode the same way
    let der = base64::engine::general_purpose::STANDARD_NO_PAD.decode(body_part).map_err(|_| bad_request())?;
    if device_id_of(&der) != peer {
        return Err(bad_request());
    }
    let point = x509::parse_cert(&der).and_then(|(_, spki, _)| x509::spki_point(spki)).map_err(|_| bad_request())?;
    Ok(Newcomer { device_id: peer.into(), alias: alias.into(), public_key_pem: pem_encode("PUBLIC KEY", &x509::spki_der(&point)), cert_b64: cert.into(), proof: proof.into() })
}

// ---- pair ----------------------------------------------------------------------------------------

/// This device's side of `POST /mesh/v1/pair`.
pub struct PairHandler {
    pub id: Arc<Identity>,
    pub alias: String,
    pub book: Arc<Mutex<PairBook>>,
    pub trust: Arc<Mutex<TrustStore>>,
    pub on_paired: Box<dyn Fn(&str, &str) + Send + Sync>,
}

impl PairHandler {
    pub fn handle(&self, peer: &str, body: &Value) -> (u16, Value) {
        let n = match check_newcomer(peer, body) {
            Ok(n) if peer != self.id.device_id => n,
            Ok(_) => return bad_request(),
            Err(e) => return e,
        };
        let r = self.book.lock().unwrap().consume(peer, &self.id.device_id, &n.proof);
        if r != Consume::Ok {
            return (403, json!({ "error": r.as_str() }));
        }
        let added = self.trust.lock().unwrap().add(&json!({ "deviceId": peer, "alias": n.alias, "publicKeyPem": n.public_key_pem, "addedAt": now_ms() }));
        if added.is_err() {
            return (500, json!({ "error": "internal" }));
        }
        (self.on_paired)(peer, &n.alias);
        (200, json!({ "alias": self.alias }))
    }
}

fn cert_b64(id: &Identity) -> String {
    base64::engine::general_purpose::STANDARD.encode(&id.cert_der)
}

async fn post_pinned(id: &Identity, a: &Addr, expect: &str, path: &str, body: &Value) -> Result<tls::PinnedResponse> {
    let conn = tls::connect_pinned(&a.host, a.port, tls::client_config(id)?, expect, CONNECT_TIMEOUT).await?;
    tls::pinned_request(conn, "POST", path, Bytes::from(body.to_string()), &[("content-type", "application/json".into())], JOIN_TIMEOUT).await
}

fn refusal(prefix: &str, r: &tls::PinnedResponse) -> anyhow::Error {
    let j = r.json().ok().flatten();
    match j.as_ref().and_then(|j| j["error"].as_str()) {
        Some(e) => anyhow!("{prefix}: {e}"),
        None => anyhow!("{prefix}: {}", r.status),
    }
}

/// The phone side of a pair link: proves the secret to the link's owner (pinned by id).
/// Returns the owner's device id and its pin-checked address; the caller then trusts it.
pub async fn pair_by_link(id: &Identity, uri: &str, alias: &str) -> Result<(String, Addr)> {
    let link = parse_pair_link_uri(uri.trim())?;
    if link.owner == id.device_id {
        bail!("pair: that is this device; you cannot pair with yourself");
    }
    let body = json!({ "deviceId": id.device_id, "alias": alias, "cert": cert_b64(id), "proof": pair_proof(&link.secret, &id.device_id, &link.owner) });
    let mut last = anyhow!("pair: no address of the link answered");
    for a in &link.lan {
        match post_pinned(id, a, &link.owner, "/mesh/v1/pair", &body).await {
            Err(e) => last = e,
            Ok(r) if r.status != 200 => return Err(refusal("pair refused", &r)),
            Ok(_) => return Ok((link.owner.clone(), a.clone())),
        }
    }
    Err(last)
}

// ---- join: the inviter ---------------------------------------------------------------------------

/// Signs a new member in (the hub's `addMember`): returns the new signed list.
/// The manually paired devices a provisional join is trusted in.
pub trait ManualTrust: Send + Sync {
    fn add(&self, d: &Value) -> Result<()>;
    fn remove(&self, device_id: &str) -> Result<()>;
}

impl ManualTrust for Mutex<TrustStore> {
    fn add(&self, d: &Value) -> Result<()> {
        self.lock().unwrap().add(d)
    }
    fn remove(&self, device_id: &str) -> Result<()> {
        self.lock().unwrap().remove(device_id)
    }
}

pub type HubSigner = Box<dyn Fn(&Newcomer) -> Result<JVal> + Send + Sync>;

/// The inviter side of `POST /mesh/v1/join`.
pub struct JoinHandler {
    pub id: Arc<Identity>,
    pub invites: Arc<Mutex<InviteBook>>,
    pub members: Box<dyn Fn() -> Option<Arc<MembershipStore>> + Send + Sync>,
    /// Set on the hub device.
    pub hub: Option<HubSigner>,
    /// Where a provisionally admitted device is trusted until the hub signs it in.
    pub manual_trust: Arc<dyn ManualTrust>,
    /// Joins waiting for the next hub link (`flush` sends them when it comes online).
    pub queued: Mutex<HashMap<String, Newcomer>>,
    /// This device's hub link, if any: an online link signs a newcomer in right away.
    pub hub_client: Option<Box<dyn Fn() -> Option<crate::hub_client::HubClient> + Send + Sync>>,
}

fn new_member(n: &Newcomer) -> Value {
    json!({ "deviceId": n.device_id, "alias": n.alias, "publicKeyPem": n.public_key_pem, "cert": n.cert_b64 })
}

impl JoinHandler {
    pub async fn handle(&self, peer: &str, body: &Value) -> (u16, Value) {
        let n = match check_newcomer(peer, body) {
            Ok(n) => n,
            Err(e) => return e,
        };
        let Some(store) = (self.members)() else { return (409, json!({ "error": "no-mesh" })) };
        let r = self.invites.lock().unwrap().consume(peer, &self.id.device_id, &n.proof);
        if r != Consume::Ok {
            return (403, json!({ "error": r.as_str() }));
        }
        let anchor_pem = pem_encode("PUBLIC KEY", &x509::spki_der(&store.anchor));
        if let Some(hub) = &self.hub {
            return match hub(&n) {
                Ok(signed) => {
                    let mut text = String::new();
                    canonical::stringify(&signed, &mut text);
                    let membership: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
                    (200, json!({ "status": "member", "anchorPem": anchor_pem, "membership": membership }))
                }
                Err(_) => (403, json!({ "error": "refused" })),
            };
        }
        if let Some(hc) = self.hub_client.as_ref().and_then(|f| f()).filter(|hc| hc.state() == "online") {
            match hc.request_join(new_member(&n), REQUEST_JOIN_TIMEOUT).await {
                Ok(membership) => return (200, json!({ "status": "member", "anchorPem": anchor_pem, "membership": membership })),
                Err(e) if e.to_string() == "revoked" || e.to_string() == "refused" => return (403, json!({ "error": e.to_string() })),
                Err(_) => {} // hub unreachable after all: fall back to provisional
            }
        }
        let added = self.manual_trust.add(&json!({ "deviceId": n.device_id, "alias": n.alias, "publicKeyPem": n.public_key_pem, "addedAt": now_ms() }));
        if added.is_err() {
            return (500, json!({ "error": "internal" }));
        }
        self.queued.lock().unwrap().insert(n.device_id.clone(), n);
        let own = pem_encode("PUBLIC KEY", &x509::spki_der(crate::canonical::public_point(&self.id.key)));
        (200, json!({ "status": "provisional", "anchorPem": anchor_pem, "inviterKeyPem": own }))
    }

    /// Signs queued (provisional) joins in through the hub link; call when it comes online. A join
    /// that fails stays queued for the next link.
    pub async fn flush(&self, hc: &crate::hub_client::HubClient) {
        let queued: Vec<Newcomer> = self.queued.lock().unwrap().values().cloned().collect();
        for n in queued {
            if hc.request_join(new_member(&n), REQUEST_JOIN_TIMEOUT).await.is_ok() {
                self.queued.lock().unwrap().remove(&n.device_id);
                let _ = self.manual_trust.remove(&n.device_id); // the mesh list covers it now
            }
        }
    }
}

// ---- join: the new device ------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
pub enum Joined {
    Member,
    Provisional,
}

pub(crate) fn mesh_id(anchor_point: &[u8]) -> String {
    sha256_hex(&x509::spki_der(anchor_point))
}

/// Checks the anchor against the invite, verifies the list and that it lists this device, then stores it.
pub(crate) fn adopt(id: &Identity, home: &Path, mesh: &str, anchor_pem: Option<&str>, signed: &Value) -> Result<MembershipStore> {
    let anchor_pem = anchor_pem.ok_or_else(|| anyhow!("no anchor in reply"))?;
    let anchor = parse_anchor(anchor_pem).map_err(|_| anyhow!("invalid anchor"))?;
    if mesh_id(&anchor) != mesh {
        bail!("anchor does not match the invite mesh id");
    }
    let s = canonical::parse(&signed.to_string())?;
    let list = mesh::verify_signed(&s, &anchor)?;
    let me: Vec<u16> = id.device_id.encode_utf16().collect();
    let listed = match &list {
        JVal::Obj(o) => o.iter().any(|(k, v)| *k == "members".encode_utf16().collect::<Vec<_>>() && matches!(v, JVal::Arr(ms) if ms.iter().any(|m| matches!(m, JVal::Obj(mo) if mo.iter().any(|(mk, mv)| *mk == "deviceId".encode_utf16().collect::<Vec<_>>() && *mv == JVal::Str(me.clone())))))),
        _ => false,
    };
    if !listed {
        bail!("the signed list does not include this device");
    }
    MembershipStore::init(home, &anchor, &s)
}

/// Redeems an invite over the LAN.
pub async fn join_via_lan(id: &Identity, uri: &str, alias: &str, home: &Path) -> Result<Joined> {
    let invite = parse_invite_uri(uri)?;
    if invite.lan.is_empty() {
        bail!("the invite has no LAN address");
    }
    let body = json!({ "deviceId": id.device_id, "alias": alias, "cert": cert_b64(id), "proof": join_proof(&invite.secret, &id.device_id, &invite.inviter) });
    let mut last = anyhow!("no LAN address answered");
    for a in &invite.lan {
        let r = match post_pinned(id, a, &invite.inviter, "/mesh/v1/join", &body).await {
            Ok(r) => r,
            Err(e) => {
                last = e;
                continue;
            }
        };
        let j = r.json().ok().flatten();
        let Some(j) = j.filter(|_| r.status == 200) else { return Err(refusal("join refused", &r)) };
        return match j["status"].as_str() {
            Some("member") => {
                adopt(id, home, &invite.mesh, j["anchorPem"].as_str(), &j["membership"])?;
                Ok(Joined::Member)
            }
            Some("provisional") => {
                let anchor_pem = j["anchorPem"].as_str().filter(|p| parse_anchor(p).is_ok_and(|a| mesh_id(&a) == invite.mesh)).ok_or_else(|| anyhow!("anchor does not match the invite mesh id"))?;
                let inviter_pem = j["inviterKeyPem"].as_str().ok_or_else(|| anyhow!("bad reply"))?;
                let canon = mesh::canonical_spki(inviter_pem)?;
                // the inviter is the device we pinned by id; trust it until the mesh list arrives
                TrustStore::open(&home.join("trust.json"))?.add(&json!({ "deviceId": invite.inviter, "alias": "inviter", "publicKeyPem": canon, "addedAt": now_ms() }))?;
                let lan: Vec<Value> = invite.lan.iter().map(|a| json!({ "host": a.host, "port": a.port })).collect();
                let pending = json!({ "anchorPem": anchor_pem, "mesh": invite.mesh, "inviter": invite.inviter, "lan": lan });
                write_file_atomic(&home.join(PENDING_FILE), pending.to_string().as_bytes(), false)?;
                Ok(Joined::Provisional)
            }
            _ => bail!("bad reply"),
        };
    }
    Err(last)
}

/// Finishes a provisional join: fetches the signed list from the inviter once it lists this device.
pub async fn complete_join(id: &Identity, home: &Path) -> Result<MembershipStore> {
    let p: Value = std::fs::read_to_string(home.join(PENDING_FILE)).ok().and_then(|t| serde_json::from_str(&t).ok()).ok_or_else(|| anyhow!("no pending join"))?;
    let inviter = p["inviter"].as_str().filter(|s| s.len() == 64 && s.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))).ok_or_else(|| anyhow!("bad pending join"))?;
    let mesh = p["mesh"].as_str().unwrap_or_default();
    let mut last = anyhow!("inviter unreachable");
    for a in p["lan"].as_array().cloned().unwrap_or_default() {
        let (Some(host), Some(port)) = (a["host"].as_str(), a["port"].as_u64()) else { continue };
        let go = async {
            let conn = tls::connect_pinned(host, port as u16, tls::client_config(id)?, inviter, CONNECT_TIMEOUT).await?;
            let r = tls::pinned_request(conn, "GET", "/mesh/v1/membership", Bytes::new(), &[], JOIN_TIMEOUT).await?;
            if r.status != 200 {
                bail!("membership unavailable ({})", r.status);
            }
            let j = r.json()?.ok_or_else(|| anyhow!("membership unavailable (200)"))?;
            let store = adopt(id, home, mesh, p["anchorPem"].as_str(), &j)?;
            let _ = std::fs::remove_file(home.join(PENDING_FILE));
            Ok(store)
        };
        match go.await {
            Ok(s) => return Ok(s),
            Err(e) => last = e,
        }
    }
    Err(last)
}

// ---- LAN propagation of the list (mesh/propagate.ts) ---------------------------------------------

/// Pulls a peer's membership list if its `GET info` advertises a newer version (`mv`). "none": no
/// newer list there. A list that does not verify against our anchor is an error.
pub async fn pull_membership(id: &Identity, store: &MembershipStore, device_id: &str, host: &str, port: u16) -> Result<&'static str> {
    let timeout = Duration::from_millis(5000);
    let get = |path: &'static str| async move {
        let conn = tls::connect_pinned(host, port, tls::client_config(id)?, device_id, timeout).await?;
        tls::pinned_request(conn, "GET", path, Bytes::new(), &[], timeout).await
    };
    let info = get("/mesh/v1/info").await?;
    let mv = info.json().ok().flatten().and_then(|j| j.get("mv").and_then(Value::as_f64)).filter(|n| n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0);
    let Some(mv) = mv else { return Ok("none") };
    if mv <= store.version() {
        return Ok("same");
    }
    let res = get("/mesh/v1/membership").await?;
    let Some(j) = res.json().ok().flatten().filter(|_| res.status == 200) else { return Ok("none") };
    Ok(store.accept(&canonical::parse(&j.to_string())?)?.as_str())
}
