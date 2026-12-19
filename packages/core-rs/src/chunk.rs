//! Manifest and chunk sealing on top of HPKE auth mode, as in `chunk.ts`.
//! Vectors: protocol/vectors/chunk-v1.json.
//!
//! The sender runs SetupAuthS once per session with info = "meshdrop/v1 " + sessionId. The manifest
//! is sealed at seq 0 (AAD = sessionId); chunk (fileId, index) at seq ((fileId+1) << 32) | index
//! (AAD = sessionId || u32be(fileId) || u32be(index)). The manifest JSON has a fixed key order and
//! JSON.stringify escaping, so it is byte-exact across engines.

use crate::canonical::{self, JVal};
use crate::hpke::{self, Aead, Context};
use anyhow::{anyhow, bail, Result};
use base64::Engine as _;
use p256::{PublicKey, SecretKey};
use serde_json::{json, Value};

pub const CHUNK_SIZE: usize = 4_194_304;
pub const MAX_MANIFEST_FILES: usize = 100_000;
pub const MAX_MANIFEST_DIRS: usize = 100_000;
pub const MAX_MANIFEST_TEXT_BYTES: usize = 1024 * 1024;
const MAX_SAFE: f64 = 9_007_199_254_740_991.0;
const U32_MAX: f64 = 4_294_967_295.0;

pub fn chunk_count(size: u64) -> u64 {
    size.div_ceil(CHUNK_SIZE as u64)
}

pub fn chunk_seq(file_id: u32, index: u32) -> u128 {
    ((file_id as u128 + 1) << 32) | index as u128
}

pub fn session_info(session_id: &str) -> Vec<u8> {
    format!("meshdrop/v1 {session_id}").into_bytes()
}

pub fn chunk_aad(session_id: &str, file_id: u32, index: u32) -> Vec<u8> {
    [session_id.as_bytes(), &file_id.to_be_bytes(), &index.to_be_bytes()].concat()
}

// ---- manifest shape / serialisation --------------------------------------------------------------

fn bad(msg: &str) -> anyhow::Error {
    anyhow!("invalid manifest: {msg}")
}

fn field<'a>(m: &'a [(Vec<u16>, JVal)], k: &str) -> Option<&'a JVal> {
    let key: Vec<u16> = k.encode_utf16().collect();
    m.iter().find(|(mk, _)| *mk == key).map(|(_, v)| v)
}

fn is_hex64(v: Option<&JVal>) -> bool {
    matches!(v, Some(JVal::Str(s)) if s.len() == 64 && s.iter().all(|c| matches!(c, 0x30..=0x39 | 0x61..=0x66)))
}

fn is_session_id(v: Option<&JVal>) -> bool {
    matches!(v, Some(JVal::Str(s)) if s.len() == 22 && s.iter().all(|&c| c < 0x80 && ((c as u8).is_ascii_alphanumeric() || c == 0x2d || c == 0x5f)))
}

fn safe_nonneg(v: Option<&JVal>) -> bool {
    matches!(v, Some(JVal::Num(n)) if n.fract() == 0.0 && *n >= 0.0 && *n <= MAX_SAFE)
}

fn is_true(v: Option<&JVal>) -> bool {
    matches!(v, Some(JVal::Bool(true)))
}

fn obj(members: Vec<(&str, JVal)>) -> JVal {
    JVal::Obj(members.into_iter().map(|(k, v)| (k.encode_utf16().collect(), v)).collect())
}

/// Validates the v1 shape (the checks and messages of `normalizeManifest`) and returns a copy with
/// keys in the fixed order.
pub fn normalize_manifest(x: &JVal) -> Result<JVal> {
    let JVal::Obj(m) = x else { return Err(bad("not an object")) };
    if !matches!(field(m, "v"), Some(JVal::Num(n)) if *n == 1.0) {
        return Err(bad("v must be 1"));
    }
    let g = |k: &'static str| field(m, k);
    if !is_session_id(g("sessionId")) {
        return Err(bad("sessionId"));
    }
    if !is_hex64(g("from")) {
        return Err(bad("from"));
    }
    if !is_hex64(g("to")) {
        return Err(bad("to"));
    }
    if !safe_nonneg(g("createdAt")) {
        return Err(bad("createdAt"));
    }
    let Some(JVal::Arr(files)) = g("files") else { return Err(bad("files")) };
    let Some(JVal::Arr(dirs)) = g("dirs") else { return Err(bad("dirs")) };
    let text = match g("text") {
        None => None,
        Some(JVal::Str(s)) => Some(s),
        Some(_) => return Err(bad("text")),
    };
    if files.len() > MAX_MANIFEST_FILES {
        return Err(bad("too many files"));
    }
    if dirs.len() > MAX_MANIFEST_DIRS {
        return Err(bad("too many dirs"));
    }
    if text.is_some_and(|t| String::from_utf16_lossy(t).len() > MAX_MANIFEST_TEXT_BYTES) {
        return Err(bad("text too large"));
    }
    let flag = |k: &'static str, ok: bool| -> Result<bool> {
        match g(k) {
            None => Ok(false),
            Some(v) if is_true(Some(v)) && ok => Ok(true),
            Some(_) => Err(bad(k)),
        }
    };
    let clipboard = flag("clipboard", text.is_some() && files.is_empty() && dirs.is_empty())?;
    let backup = flag("backup", true)?;
    let clipboard_files = flag("clipboardFiles", !files.is_empty())?;
    let burn = flag("burn", true)?;
    let print = flag("print", !files.is_empty())?;

    let mut seen = std::collections::HashSet::new();
    let mut out_files = Vec::with_capacity(files.len());
    for f in files {
        let JVal::Obj(fm) = f else { return Err(bad("file entry")) };
        let fg = |k: &'static str| field(fm, k);
        let id = match fg("fileId") {
            Some(JVal::Num(n)) if n.fract() == 0.0 && *n >= 0.0 && *n <= U32_MAX => *n,
            _ => return Err(bad("fileId")),
        };
        if !seen.insert(id as u32) {
            return Err(bad("duplicate fileId"));
        }
        let Some(path @ JVal::Str(_)) = fg("path") else { return Err(bad("file path")) };
        if !safe_nonneg(fg("size")) {
            return Err(bad("file size"));
        }
        let Some(mime @ JVal::Str(_)) = fg("mime") else { return Err(bad("file mime")) };
        if !is_hex64(fg("sha256")) {
            return Err(bad("file sha256"));
        }
        out_files.push(obj(vec![
            ("fileId", JVal::Num(id)),
            ("path", path.clone()),
            ("size", fg("size").unwrap().clone()),
            ("mime", mime.clone()),
            ("sha256", fg("sha256").unwrap().clone()),
        ]));
    }
    let mut out_dirs = Vec::with_capacity(dirs.len());
    for d in dirs {
        match d {
            JVal::Obj(dm) if matches!(field(dm, "path"), Some(JVal::Str(_))) => out_dirs.push(obj(vec![("path", field(dm, "path").unwrap().clone())])),
            _ => return Err(bad("dir entry")),
        }
    }
    let mut out = vec![
        ("v", JVal::Num(1.0)),
        ("sessionId", g("sessionId").unwrap().clone()),
        ("from", g("from").unwrap().clone()),
        ("to", g("to").unwrap().clone()),
        ("createdAt", g("createdAt").unwrap().clone()),
        ("files", JVal::Arr(out_files)),
        ("dirs", JVal::Arr(out_dirs)),
    ];
    if let Some(t) = text {
        out.push(("text", JVal::Str(t.clone())));
    }
    for (k, on) in [("clipboard", clipboard), ("backup", backup), ("clipboardFiles", clipboard_files), ("burn", burn), ("print", print)] {
        if on {
            out.push((k, JVal::Bool(true)));
        }
    }
    Ok(obj(out))
}

/// Deterministic manifest JSON. Validates the shape.
pub fn serialize_manifest(m: &JVal) -> Result<String> {
    let mut out = String::new();
    canonical::stringify(&normalize_manifest(m)?, &mut out);
    Ok(out)
}

fn session_id_of(m: &JVal) -> String {
    let JVal::Obj(o) = m else { unreachable!() };
    let Some(JVal::Str(s)) = field(o, "sessionId") else { unreachable!() };
    String::from_utf16_lossy(s)
}

// ---- sealing -------------------------------------------------------------------------------------

pub fn seal_manifest(ctx: &Context, m: &JVal) -> Result<Vec<u8>> {
    let pt = serialize_manifest(m)?;
    hpke::seal_at(ctx, 0, session_id_of(m).as_bytes(), pt.as_bytes())
}

pub fn open_manifest(ctx: &Context, session_id: &str, ct: &[u8]) -> Result<JVal> {
    let pt = hpke::open_at(ctx, 0, session_id.as_bytes(), ct)?;
    let text = std::str::from_utf8(&pt).map_err(|_| bad("not JSON"))?;
    normalize_manifest(&canonical::parse(text).map_err(|_| bad("not JSON"))?)
}

pub fn seal_chunk(ctx: &Context, session_id: &str, file_id: u32, index: u32, pt: &[u8]) -> Result<Vec<u8>> {
    if pt.len() > CHUNK_SIZE {
        bail!("chunk plaintext exceeds CHUNK_SIZE");
    }
    hpke::seal_at(ctx, chunk_seq(file_id, index), &chunk_aad(session_id, file_id, index), pt)
}

pub fn open_chunk(ctx: &Context, session_id: &str, file_id: u32, index: u32, ct: &[u8]) -> Result<Vec<u8>> {
    hpke::open_at(ctx, chunk_seq(file_id, index), &chunk_aad(session_id, file_id, index), ct)
}

// ---- offers --------------------------------------------------------------------------------------

fn b64(b: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(b)
}

/// Sender side: the offer JSON and the session context. `device_id` is the sender's; `sk_e` is for
/// the frozen vector only.
pub fn create_offer(device_id: &str, sk: &SecretKey, peer: &PublicKey, m: &JVal, sk_e: Option<&SecretKey>) -> Result<(Value, Context)> {
    let norm = normalize_manifest(m)?;
    let JVal::Obj(o) = &norm else { unreachable!() };
    let text = |k: &'static str| match field(o, k) {
        Some(JVal::Str(s)) => String::from_utf16_lossy(s),
        _ => unreachable!(),
    };
    if text("from") != device_id {
        bail!("manifest.from does not match the sending identity");
    }
    let session_id = text("sessionId");
    let (enc, ctx, _) = hpke::setup_auth_s(peer, &session_info(&session_id), sk, Aead::Aes256Gcm, sk_e);
    let sealed = seal_manifest(&ctx, &norm)?;
    let offer = json!({ "v": 1, "sessionId": session_id, "from": text("from"), "to": text("to"), "enc": b64(&enc), "sealedManifest": b64(&sealed) });
    Ok((offer, ctx))
}

/// Receiver side. `sender` must come from the trust store, never from the offer.
pub fn accept_offer(device_id: &str, sk: &SecretKey, sender: &PublicKey, offer: &Value) -> Result<(JVal, Context)> {
    let s = |k: &str| offer.get(k).and_then(Value::as_str);
    let hex64 = |v: &str| v.len() == 64 && v.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'));
    let (Some(session_id), Some(to), Some(from), Some(enc), Some(sealed)) = (s("sessionId"), s("to"), s("from"), s("enc"), s("sealedManifest")) else {
        bail!("invalid offer")
    };
    if offer.get("v").and_then(Value::as_f64) != Some(1.0) || !hex64(from) {
        bail!("invalid offer");
    }
    if to != device_id {
        bail!("offer is not addressed to this device");
    }
    let dec = |v: &str| base64::engine::general_purpose::STANDARD.decode(v).map_err(|_| anyhow!("invalid offer"));
    let ctx = hpke::setup_auth_r(&dec(enc)?, sk, &session_info(session_id), sender, Aead::Aes256Gcm)?;
    let m = open_manifest(&ctx, session_id, &dec(sealed)?)?;
    let JVal::Obj(o) = &m else { unreachable!() };
    let text = |k: &'static str| match field(o, k) {
        Some(JVal::Str(s)) => String::from_utf16_lossy(s),
        _ => unreachable!(),
    };
    if text("sessionId") != session_id {
        bail!("manifest sessionId does not match offer sessionId");
    }
    if text("from") != from {
        bail!("manifest from does not match offer from");
    }
    if text("to") != device_id {
        bail!("manifest to does not match this device");
    }
    Ok((m, ctx))
}

// ---- context persistence (resume state) ----------------------------------------------------------

pub fn export_ctx(ctx: &Context) -> String {
    // the key order of `exportCtx` (resume state on disk is byte-identical across engines)
    format!(
        "{{\"aead\":\"{}\",\"key\":\"{}\",\"baseNonce\":\"{}\",\"exporterSecret\":\"{}\"}}",
        ctx.aead.name(),
        b64(&ctx.key),
        b64(&ctx.base_nonce),
        b64(&ctx.exporter_secret)
    )
}

pub fn import_ctx(s: &str) -> Result<Context> {
    let o: Value = serde_json::from_str(s)?;
    if !o.is_object() {
        bail!("invalid ctx");
    }
    let aead = o.get("aead").and_then(Value::as_str).and_then(|a| Aead::from_name(a).ok()).ok_or_else(|| anyhow!("invalid ctx: aead"))?;
    let dec = |k: &str, len: usize| -> Result<Vec<u8>> {
        let b = o.get(k).and_then(Value::as_str).and_then(|v| base64::engine::general_purpose::STANDARD.decode(v).ok()).unwrap_or_default();
        if b.len() != len {
            bail!("invalid ctx: {k}");
        }
        Ok(b)
    };
    Ok(Context {
        key: dec("key", aead.key_len())?,
        base_nonce: dec("baseNonce", 12)?.try_into().unwrap(),
        exporter_secret: dec("exporterSecret", 32)?.try_into().unwrap(),
        aead,
    })
}
