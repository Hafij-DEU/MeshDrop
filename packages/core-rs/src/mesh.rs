//! Mesh wire formats, as in `mesh/membership.ts`, `mesh/envelope.ts`, `mesh/invite.ts`,
//! `mesh/pairlink.ts` and `trust.ts` (canonicalSpki). Vectors: membership-v1, envelope-v1,
//! invite-v1, pair-v1. Values are [`JVal`]s so strings keep their exact UTF-16.

use crate::canonical::{self, JVal};
use crate::identity::{pem_decode, pem_encode, sha256_hex};
use crate::x509;
use anyhow::{anyhow, bail, Result};
use base64::Engine as _;
use ring::hmac;
use ring::signature::EcdsaKeyPair;

const MAX_SAFE: f64 = 9_007_199_254_740_991.0;

fn key(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn field<'a>(m: &'a [(Vec<u16>, JVal)], k: &str) -> Option<&'a JVal> {
    let kk = key(k);
    m.iter().find(|(mk, _)| *mk == kk).map(|(_, v)| v)
}

fn is_hex64_u16(s: &[u16]) -> bool {
    s.len() == 64 && s.iter().all(|c| matches!(c, 0x30..=0x39 | 0x61..=0x66))
}

fn is_hex64(v: Option<&JVal>) -> bool {
    matches!(v, Some(JVal::Str(s)) if is_hex64_u16(s))
}

fn utf8(s: &[u16]) -> String {
    String::from_utf16_lossy(s)
}

fn obj(members: Vec<(&str, JVal)>) -> JVal {
    JVal::Obj(members.into_iter().map(|(k, v)| (key(k), v)).collect())
}

/// The canonical SPKI PEM of an EC P-256 public key, or an error: re-exporting must reproduce the
/// input (modulo CRLF and surrounding whitespace), so a private key or certificate PEM never passes.
pub fn canonical_spki(pem: &str) -> Result<String> {
    let bad = || anyhow!("invalid public key: expected an EC P-256 SPKI PEM");
    let der = pem_decode("PUBLIC KEY", pem).map_err(|_| bad())?;
    let point = x509::spki_point(&der).map_err(|_| bad())?;
    p256::PublicKey::from_sec1_bytes(&point).map_err(|_| bad())?;
    let canonical = pem_encode("PUBLIC KEY", &x509::spki_der(&point));
    if pem.replace("\r\n", "\n").trim() != canonical.trim() {
        return Err(bad());
    }
    Ok(canonical)
}

/// The uncompressed point of a canonical SPKI PEM.
pub fn spki_pem_point(pem: &str) -> Result<Vec<u8>> {
    canonical_spki(pem)?;
    x509::spki_point(&pem_decode("PUBLIC KEY", pem)?)
}

// ---- membership ----------------------------------------------------------------------------------

pub const MEMBERSHIP_DOMAIN: &str = "meshdrop-membership-v1";
pub const MAX_MEMBERS: usize = 256;

fn mbad(msg: impl std::fmt::Display) -> anyhow::Error {
    anyhow!("invalid list: {msg}")
}

fn exact_keys(o: &[(Vec<u16>, JVal)], keys: &[&str], at: &str) -> Result<()> {
    for (k, _) in o {
        if !keys.iter().any(|w| key(w) == *k) {
            return Err(mbad(format!("unknown field {at}.{}", utf8(k))));
        }
    }
    for k in keys {
        if field(o, k).is_none() {
            return Err(mbad(format!("missing field {at}.{k}")));
        }
    }
    Ok(())
}

fn hex_id(v: Option<&JVal>, at: &str) -> Result<Vec<u16>> {
    match v {
        Some(JVal::Str(s)) if is_hex64_u16(s) => Ok(s.clone()),
        _ => Err(mbad(format!("{at} must be 64 lowercase hex characters"))),
    }
}

fn int(v: Option<&JVal>, at: &str, min: Option<f64>) -> Result<f64> {
    match v {
        Some(JVal::Num(n)) if n.fract() == 0.0 && n.abs() <= MAX_SAFE && min.is_none_or(|m| *n >= m) => Ok(*n),
        _ => Err(mbad(format!("{at} must be an integer >= {}", min.map_or("-9007199254740991".into(), |m| format!("{m}"))))),
    }
}

/// Checks a membership list against the v1 rules and returns a normalised copy.
pub fn validate_list(l: &JVal) -> Result<JVal> {
    let JVal::Obj(o) = l else { return Err(mbad("expected an object")) };
    exact_keys(o, &["v", "mesh", "version", "issuedAt", "hub", "members", "revoked"], "list")?;
    if !matches!(field(o, "v"), Some(JVal::Num(n)) if *n == 1.0) {
        return Err(mbad("unsupported v"));
    }
    let mesh = hex_id(field(o, "mesh"), "mesh")?;
    let version = int(field(o, "version"), "version", Some(1.0))?;
    let issued_at = int(field(o, "issuedAt"), "issuedAt", None)?;
    let Some(JVal::Obj(hub)) = field(o, "hub") else { return Err(mbad("hub must be an object")) };
    exact_keys(hub, &["deviceId", "urls"], "hub")?;
    let hub_id = hex_id(field(hub, "deviceId"), "hub.deviceId")?;
    let urls = match field(hub, "urls") {
        Some(JVal::Arr(a)) if a.iter().all(|u| matches!(u, JVal::Str(_))) => a.clone(),
        _ => return Err(mbad("hub.urls must be an array of strings")),
    };
    let Some(JVal::Arr(members)) = field(o, "members") else { return Err(mbad("members must be an array")) };
    if members.len() > MAX_MEMBERS {
        return Err(mbad(format!("more than {MAX_MEMBERS} members")));
    }
    let mut seen: Vec<Vec<u16>> = Vec::new();
    let mut out_members = Vec::new();
    let mut hubs = 0;
    for (i, m) in members.iter().enumerate() {
        let at = format!("members[{i}]");
        let JVal::Obj(mo) = m else { return Err(mbad(format!("{at} must be an object"))) };
        exact_keys(mo, &["deviceId", "alias", "publicKeyPem", "role", "addedAt"], &at)?;
        let id = hex_id(field(mo, "deviceId"), &format!("{at}.deviceId"))?;
        if seen.contains(&id) {
            return Err(mbad(format!("duplicate deviceId {at}")));
        }
        seen.push(id.clone());
        let Some(alias @ JVal::Str(_)) = field(mo, "alias") else { return Err(mbad(format!("{at}.alias must be a string"))) };
        let role = match field(mo, "role") {
            Some(JVal::Str(r)) if *r == key("hub") || *r == key("member") => utf8(r),
            _ => return Err(mbad(format!("{at}.role must be \"hub\" or \"member\""))),
        };
        let Some(JVal::Str(pem)) = field(mo, "publicKeyPem") else { return Err(mbad(format!("{at}.publicKeyPem must be a string"))) };
        let pem_ok = String::from_utf16(pem).ok().is_some_and(|p| canonical_spki(&p).is_ok());
        if !pem_ok {
            return Err(mbad(format!("{at}.publicKeyPem is not an EC P-256 SPKI PEM")));
        }
        let added_at = int(field(mo, "addedAt"), &format!("{at}.addedAt"), None)?;
        if role == "hub" {
            hubs += 1;
            if id != hub_id {
                return Err(mbad("hub-role member is not hub.deviceId"));
            }
        }
        out_members.push(obj(vec![
            ("deviceId", JVal::Str(id)),
            ("alias", alias.clone()),
            ("publicKeyPem", JVal::Str(pem.clone())),
            ("role", JVal::str(&role)),
            ("addedAt", JVal::Num(added_at)),
        ]));
    }
    if hubs != 1 {
        return Err(mbad("exactly one member must have role \"hub\""));
    }
    let Some(JVal::Arr(revoked)) = field(o, "revoked") else { return Err(mbad("revoked must be an array")) };
    let mut rev_seen: Vec<Vec<u16>> = Vec::new();
    let mut out_revoked = Vec::new();
    for (i, r) in revoked.iter().enumerate() {
        let at = format!("revoked[{i}]");
        let JVal::Obj(ro) = r else { return Err(mbad(format!("{at} must be an object"))) };
        exact_keys(ro, &["deviceId", "revokedAt"], &at)?;
        let id = hex_id(field(ro, "deviceId"), &format!("{at}.deviceId"))?;
        if seen.contains(&id) {
            return Err(mbad(format!("{at} is also a member")));
        }
        if rev_seen.contains(&id) {
            return Err(mbad(format!("duplicate {at}")));
        }
        rev_seen.push(id.clone());
        let revoked_at = int(field(ro, "revokedAt"), &format!("{at}.revokedAt"), None)?;
        out_revoked.push(obj(vec![("deviceId", JVal::Str(id)), ("revokedAt", JVal::Num(revoked_at))]));
    }
    Ok(obj(vec![
        ("v", JVal::Num(1.0)),
        ("mesh", JVal::Str(mesh)),
        ("version", JVal::Num(version)),
        ("issuedAt", JVal::Num(issued_at)),
        ("hub", obj(vec![("deviceId", JVal::Str(hub_id)), ("urls", JVal::Arr(urls))])),
        ("members", JVal::Arr(out_members)),
        ("revoked", JVal::Arr(out_revoked)),
    ]))
}

/// Validates and signs a list with the mesh root key: `{list, sig}`.
pub fn sign_list(l: &JVal, root: &EcdsaKeyPair) -> Result<JVal> {
    let list = validate_list(l)?;
    let sig = canonical::sign_domain(MEMBERSHIP_DOMAIN, canonical::canonical(&list)?.as_bytes(), root)?;
    Ok(obj(vec![("list", list), ("sig", JVal::str(&sig))]))
}

/// Verifies a signed membership against the pinned anchor point; returns the validated list.
/// Every failure is an error whose message starts as in `verifySigned`.
pub fn verify_signed(s: &JVal, anchor_point: &[u8]) -> Result<JVal> {
    let malformed = || anyhow!("malformed signed membership");
    let JVal::Obj(o) = s else { return Err(malformed()) };
    let (Some(list @ JVal::Obj(lo)), Some(JVal::Str(sig))) = (field(o, "list"), field(o, "sig")) else { return Err(malformed()) };
    if sig.is_empty() {
        return Err(malformed());
    }
    let payload = canonical::canonical(list).map_err(|e| anyhow!("malformed signed membership: {e}"))?;
    if !canonical::verify_domain(MEMBERSHIP_DOMAIN, payload.as_bytes(), &utf8(sig), anchor_point) {
        bail!("bad signature");
    }
    let mesh_ok = matches!(field(lo, "mesh"), Some(JVal::Str(m)) if utf8(m) == sha256_hex(&x509::spki_der(anchor_point)));
    if !mesh_ok {
        bail!("list is for a different mesh");
    }
    validate_list(list)
}

// ---- relay envelopes -----------------------------------------------------------------------------

pub const ENVELOPE_DOMAIN: &str = "meshdrop-envelope-v1";
pub const MAX_HEADER_BYTES: usize = 16384;
const ENVELOPE_KEYS: [&str; 12] = ["v", "kind", "id", "from", "to", "method", "path", "status", "contentType", "bodySha256", "holdBytes", "sig"];

fn ebad(why: impl std::fmt::Display) -> anyhow::Error {
    anyhow!("invalid envelope: {why}")
}

fn ascii(v: Option<&JVal>) -> Option<String> {
    match v {
        Some(JVal::Str(s)) => String::from_utf16(s).ok(),
        _ => None,
    }
}

fn id22(s: &str) -> bool {
    s.len() == 22 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn mesh_path(s: &str) -> bool {
    let Some(rest) = s.strip_prefix("/mesh/v1/") else { return false };
    rest.split('/').all(|seg| !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
}

fn b64_std(s: &str) -> bool {
    let body = s.trim_end_matches('=');
    !body.is_empty() && s.len() - body.len() <= 2 && body.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
}

/// Validates every header field; `sig` is required unless `signed` is false.
pub fn check_header(h: &JVal, signed: bool) -> Result<()> {
    let JVal::Obj(o) = h else { return Err(ebad("header is not an object")) };
    for (k, _) in o {
        if !ENVELOPE_KEYS.iter().any(|w| key(w) == *k) {
            let mut q = String::new();
            canonical::write_str(k, &mut q);
            let cut: Vec<u16> = q.encode_utf16().take(40).collect();
            return Err(ebad(format!("unknown field {}", utf8(&cut))));
        }
    }
    let g = |k: &str| field(o, k);
    if !matches!(g("v"), Some(JVal::Num(n)) if *n == 1.0) {
        return Err(ebad("v"));
    }
    let kind = ascii(g("kind")).filter(|k| k == "req" || k == "res").ok_or_else(|| ebad("kind"))?;
    if !ascii(g("id")).is_some_and(|s| id22(&s)) {
        return Err(ebad("id"));
    }
    if !is_hex64(g("from")) {
        return Err(ebad("from"));
    }
    if !is_hex64(g("to")) {
        return Err(ebad("to"));
    }
    if !is_hex64(g("bodySha256")) {
        return Err(ebad("bodySha256"));
    }
    if let Some(ct) = g("contentType") {
        let ok = matches!(ct, JVal::Str(s) if !s.is_empty() && s.len() <= 128 && (0x21..=0x7e).contains(&s[0]) && s.iter().all(|c| (0x20..=0x7e).contains(c)));
        if !ok {
            return Err(ebad("contentType"));
        }
    }
    let safe_nonneg = |v: &JVal| matches!(v, JVal::Num(n) if n.fract() == 0.0 && *n >= 0.0 && *n <= MAX_SAFE);
    if g("holdBytes").is_some_and(|v| !safe_nonneg(v)) {
        return Err(ebad("holdBytes"));
    }
    if kind == "req" {
        if !ascii(g("method")).is_some_and(|m| ["GET", "POST", "PUT"].contains(&m.as_str())) {
            return Err(ebad("method"));
        }
        if !ascii(g("path")).is_some_and(|p| mesh_path(&p)) {
            return Err(ebad("path"));
        }
        if g("status").is_some() {
            return Err(ebad("status on a req"));
        }
    } else {
        if !matches!(g("status"), Some(JVal::Num(n)) if n.fract() == 0.0 && (100.0..=599.0).contains(n)) {
            return Err(ebad("status"));
        }
        if g("method").is_some() || g("path").is_some() || g("holdBytes").is_some() {
            return Err(ebad("req fields on a res"));
        }
    }
    if signed {
        if !ascii(g("sig")).is_some_and(|s| s.len() <= 200 && b64_std(&s)) {
            return Err(ebad("sig"));
        }
    } else if g("sig").is_some() {
        return Err(ebad("sig"));
    }
    Ok(())
}

fn without(o: &[(Vec<u16>, JVal)], k: &str) -> JVal {
    let kk = key(k);
    JVal::Obj(o.iter().filter(|(mk, _)| *mk != kk).cloned().collect())
}

/// Signs a header (without `sig` and `bodySha256`) for `body`; returns the full header.
pub fn seal_envelope(h: &JVal, body: &[u8], key_pair: &EcdsaKeyPair) -> Result<JVal> {
    let JVal::Obj(o) = h else { return Err(ebad("header is not an object")) };
    let mut unsigned: Vec<(Vec<u16>, JVal)> = o.iter().filter(|(k, _)| *k != key("sig") && *k != key("bodySha256")).cloned().collect();
    unsigned.push((key("bodySha256"), JVal::str(&sha256_hex(body))));
    let unsigned = JVal::Obj(unsigned);
    check_header(&unsigned, false)?;
    let sig = canonical::sign_domain(ENVELOPE_DOMAIN, canonical::canonical(&unsigned)?.as_bytes(), key_pair)?;
    let JVal::Obj(mut full) = unsigned else { unreachable!() };
    full.push((key("sig"), JVal::str(&sig)));
    Ok(JVal::Obj(full))
}

/// Verifies an envelope; `pub_of` maps a sender id to its public point.
pub fn open_envelope(header: &JVal, body: &[u8], pub_of: impl Fn(&str) -> Option<Vec<u8>>) -> Result<()> {
    check_header(header, true)?;
    let JVal::Obj(o) = header else { unreachable!() };
    let unsigned = without(o, "sig");
    let from = ascii(field(o, "from")).unwrap();
    let point = pub_of(&from).ok_or_else(|| ebad("unknown sender"))?;
    if !canonical::verify_domain(ENVELOPE_DOMAIN, canonical::canonical(&unsigned)?.as_bytes(), &ascii(field(o, "sig")).unwrap(), &point) {
        return Err(ebad("bad signature"));
    }
    if ascii(field(o, "bodySha256")).unwrap() != sha256_hex(body) {
        return Err(ebad("body hash mismatch"));
    }
    Ok(())
}

/// u32be(len(H)) || H || body, H = canonical JSON of the header.
pub fn encode_frame(header: &JVal, body: &[u8]) -> Result<Vec<u8>> {
    let head = canonical::canonical(header)?;
    if head.len() > MAX_HEADER_BYTES {
        return Err(ebad("header too long"));
    }
    Ok([&(head.len() as u32).to_be_bytes()[..], head.as_bytes(), body].concat())
}

/// Parses a frame and shape-checks the header (it must still go through [`open_envelope`]).
pub fn decode_frame(buf: &[u8]) -> Result<(JVal, &[u8])> {
    if buf.len() < 4 {
        return Err(ebad("truncated frame"));
    }
    let len = u32::from_be_bytes(buf[..4].try_into().unwrap()) as usize;
    if len > MAX_HEADER_BYTES {
        return Err(ebad("header too long"));
    }
    if buf.len() < 4 + len {
        return Err(ebad("truncated frame"));
    }
    let header = canonical::parse(&String::from_utf8_lossy(&buf[4..4 + len])).map_err(|_| ebad("header is not JSON"))?;
    check_header(&header, true)?;
    Ok((header, &buf[4 + len..]))
}

// ---- invite and pair links -----------------------------------------------------------------------

pub const JOIN_DOMAIN: &str = "meshdrop-join-v1";
pub const PAIR_DOMAIN: &str = "meshdrop-pair-v1";

fn proof(domain: &str, secret: &[u8], a: &str, b: &str) -> String {
    let tag = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, secret), format!("{domain}\0{a}\0{b}").as_bytes());
    base64::engine::general_purpose::STANDARD.encode(tag.as_ref())
}

/// base64(HMAC-SHA256(secret, "meshdrop-join-v1\0" + newId + "\0" + inviter)).
pub fn join_proof(secret: &[u8], new_id: &str, inviter: &str) -> String {
    proof(JOIN_DOMAIN, secret, new_id, inviter)
}

/// base64(HMAC-SHA256(secret, "meshdrop-pair-v1\0" + phoneId + "\0" + owner)).
pub fn pair_proof(secret: &[u8], phone_id: &str, owner: &str) -> String {
    proof(PAIR_DOMAIN, secret, phone_id, owner)
}

/// ECMAScript encodeURIComponent.
pub fn encode_uri_component(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// ECMAScript decodeURIComponent: errors on a bad escape or bytes that are not UTF-8.
pub fn decode_uri_component(s: &str) -> Result<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let h = b.get(i + 1..i + 3).ok_or_else(|| anyhow!("URI malformed"))?;
            out.push(u8::from_str_radix(std::str::from_utf8(h)?, 16).map_err(|_| anyhow!("URI malformed"))?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| anyhow!("URI malformed"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Addr {
    pub host: String,
    pub port: u16,
}

impl Addr {
    fn fmt(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

fn host_ok(h: &str) -> bool {
    (1..=253).contains(&h.len()) && h.bytes().all(|b| b.is_ascii_alphanumeric() || b".:_-".contains(&b))
}

fn parse_addr(s: &str) -> Option<Addr> {
    let (host, port) = if let Some(rest) = s.strip_prefix('[') {
        let (h, p) = rest.split_once("]:")?;
        if h.is_empty() || !h.bytes().all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.') {
            return None;
        }
        (h, p)
    } else {
        let (h, p) = s.split_once(':')?;
        if h.is_empty() || h.contains(['[', ']']) || p.contains(':') {
            return None;
        }
        (h, p)
    };
    if p_bad(port) {
        return None;
    }
    let port: u32 = port.parse().ok()?;
    if !host_ok(host) || !(1..=65535).contains(&port) {
        return None;
    }
    Some(Addr { host: host.into(), port: port as u16 })
}

fn p_bad(p: &str) -> bool {
    p.is_empty() || p.len() > 5 || !p.bytes().all(|b| b.is_ascii_digit())
}

/// The hub URL rule of `invite.ts` checkUrl: wss://, or ws:// to a loopback host; at most 512 chars.
fn hub_url_ok(u: &str) -> bool {
    if u.len() > 512 {
        return false;
    }
    let Some((scheme, rest)) = u.split_once("://") else { return false };
    let scheme = scheme.to_ascii_lowercase();
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let hostport = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if hostport.starts_with('[') {
        hostport.split_once(']').map(|(h, _)| format!("{h}]")).unwrap_or_default()
    } else {
        hostport.split(':').next().unwrap_or("").to_ascii_lowercase()
    };
    if host.is_empty() {
        return false;
    }
    scheme == "wss" || (scheme == "ws" && ["127.0.0.1", "localhost", "[::1]"].contains(&host.as_str()))
}

fn secret_ok(s: &str) -> bool {
    id22(s)
}

fn b64url(s: &str) -> Vec<u8> {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(s).unwrap_or_default()
}

fn hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

fn expiry_ok(e: &str) -> bool {
    (1..=12).contains(&e.len()) && e.bytes().all(|b| b.is_ascii_digit())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invite {
    pub secret: Vec<u8>,
    pub inviter: String,
    pub mesh: String,
    pub lan: Vec<Addr>,
    pub hub_urls: Vec<String>,
    /// Epoch milliseconds.
    pub expires_at: u64,
}

pub fn invite_uri(i: &Invite) -> String {
    let mut parts = vec!["v=1".to_string(), format!("s={}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&i.secret)), format!("i={}", i.inviter), format!("r={}", i.mesh)];
    parts.extend(i.lan.iter().map(|a| format!("l={}", encode_uri_component(&a.fmt()))));
    parts.extend(i.hub_urls.iter().map(|u| format!("h={}", encode_uri_component(u))));
    parts.push(format!("e={}", i.expires_at / 1000));
    format!("meshdrop://join?{}", parts.join("&"))
}

/// Splits `k=v&...` in a fixed key order where only `repeat` keys may repeat (consecutively).
fn ordered_params(query: &str, order: &[&str], repeat: &[&str], bad: &dyn Fn(String) -> anyhow::Error) -> Result<Vec<(String, String)>> {
    let mut pairs = Vec::new();
    for kv in query.split('&') {
        let eq = kv.find('=').filter(|e| *e > 0).ok_or_else(|| bad("parameter".into()))?;
        let v = decode_uri_component(&kv[eq + 1..]).map_err(|_| bad("encoding".into()))?;
        pairs.push((kv[..eq].to_string(), v));
    }
    let mut last: i32 = -1;
    for (k, _) in &pairs {
        let idx = order.iter().position(|o| o == k).map_or(-1, |p| p as i32);
        if idx < 0 || idx < last || (idx == last && !repeat.contains(&k.as_str())) {
            return Err(bad(format!("parameter {k}")));
        }
        last = idx;
    }
    Ok(pairs)
}

pub fn parse_invite_uri(s: &str) -> Result<Invite> {
    let bad = |why: String| anyhow!("invalid invite: {why}");
    // JS counts UTF-16 units; a URI is ASCII in practice, and longer UTF-8 only rejects sooner
    if s.encode_utf16().count() > 4096 || !s.starts_with("meshdrop://join?") {
        return Err(bad("scheme".into()));
    }
    let pairs = ordered_params(&s["meshdrop://join?".len()..], &["v", "s", "i", "r", "l", "h", "e"], &["l", "h"], &bad)?;
    let (mut lan, mut hub_urls) = (Vec::new(), Vec::new());
    let mut one = std::collections::HashMap::new();
    for (k, v) in pairs {
        match k.as_str() {
            "l" => lan.push(parse_addr(&v).ok_or_else(|| bad("lan address".into()))?),
            "h" => {
                if !hub_url_ok(&v) {
                    return Err(bad("hub url".into()));
                }
                hub_urls.push(v)
            }
            _ => {
                one.insert(k, v);
            }
        }
    }
    for k in ["v", "s", "i", "r", "e"] {
        if !one.contains_key(k) {
            return Err(bad(format!("missing {k}")));
        }
    }
    if one["v"] != "1" {
        return Err(bad("version".into()));
    }
    if !secret_ok(&one["s"]) {
        return Err(bad("secret".into()));
    }
    if !hex64(&one["i"]) {
        return Err(bad("inviter".into()));
    }
    if !hex64(&one["r"]) {
        return Err(bad("mesh".into()));
    }
    if !expiry_ok(&one["e"]) {
        return Err(bad("expiry".into()));
    }
    if lan.len() > 8 || hub_urls.len() > 8 {
        return Err(bad("too many addresses".into()));
    }
    if lan.is_empty() && hub_urls.is_empty() {
        return Err(bad("no address".into()));
    }
    Ok(Invite { secret: b64url(&one["s"]), inviter: one["i"].clone(), mesh: one["r"].clone(), lan, hub_urls, expires_at: one["e"].parse::<u64>()? * 1000 })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairLink {
    pub secret: Vec<u8>,
    pub owner: String,
    pub alias: String,
    pub lan: Vec<Addr>,
    pub expires_at: u64,
}

const MAX_ALIAS: usize = 64;

pub fn pair_link_uri(p: &PairLink) -> String {
    // alias.slice(0, 64) counts UTF-16 units; a cut surrogate pair encodes as U+FFFD here (JS throws)
    let alias: Vec<u16> = p.alias.encode_utf16().take(MAX_ALIAS).collect();
    let mut parts = vec![
        "v=1".to_string(),
        format!("s={}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&p.secret)),
        format!("i={}", p.owner),
        format!("n={}", encode_uri_component(&String::from_utf16_lossy(&alias))),
    ];
    parts.extend(p.lan.iter().map(|a| format!("l={}", encode_uri_component(&a.fmt()))));
    parts.push(format!("e={}", p.expires_at / 1000));
    format!("meshdrop://pair?{}", parts.join("&"))
}

pub fn parse_pair_link_uri(s: &str) -> Result<PairLink> {
    let bad = |why: String| anyhow!("invalid pair link: {why}");
    if s.encode_utf16().count() > 2048 || !s.starts_with("meshdrop://pair?") {
        return Err(bad("scheme".into()));
    }
    let pairs = ordered_params(&s["meshdrop://pair?".len()..], &["v", "s", "i", "n", "l", "e"], &["l"], &bad)?;
    let mut lan = Vec::new();
    let mut one = std::collections::HashMap::new();
    for (k, v) in pairs {
        if k == "l" {
            lan.push(parse_addr(&v).ok_or_else(|| bad("lan address".into()))?);
        } else {
            one.insert(k, v);
        }
    }
    for k in ["v", "s", "i", "n", "e"] {
        if !one.contains_key(k) {
            return Err(bad(format!("missing {k}")));
        }
    }
    if one["v"] != "1" {
        return Err(bad("version".into()));
    }
    if !secret_ok(&one["s"]) {
        return Err(bad("secret".into()));
    }
    if !hex64(&one["i"]) {
        return Err(bad("owner".into()));
    }
    let alias = &one["n"];
    let units = alias.encode_utf16().count();
    if units == 0 || units > MAX_ALIAS || alias.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f) {
        return Err(bad("alias".into()));
    }
    if !expiry_ok(&one["e"]) {
        return Err(bad("expiry".into()));
    }
    if lan.is_empty() {
        return Err(bad("no address".into()));
    }
    if lan.len() > 8 {
        return Err(bad("too many addresses".into()));
    }
    Ok(PairLink { secret: b64url(&one["s"]), owner: one["i"].clone(), alias: alias.clone(), lan, expires_at: one["e"].parse::<u64>()? * 1000 })
}
