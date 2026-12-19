//! Small framed channels: internet link sealing (`links/crypto.ts`), the KVM input lane packet
//! (`kvm/lane.ts`) and btmux framing (`bt/mux.ts`). Vectors: link-v1, kvm-lane, btmux-v1.

use crate::canonical::{self, JVal};
use crate::hpke;
use anyhow::{anyhow, bail, Result};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};

fn gcm(key: &[u8]) -> Result<LessSafeKey> {
    Ok(LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).map_err(|_| anyhow!("key must be 32 bytes"))?))
}

fn seal(key: &[u8], nonce: [u8; 12], aad: &[u8], pt: &[u8]) -> Result<Vec<u8>> {
    let mut buf = pt.to_vec();
    gcm(key)?.seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::from(aad), &mut buf).map_err(|_| anyhow!("seal failed"))?;
    Ok(buf)
}

fn open(key: &[u8], nonce: [u8; 12], aad: &[u8], ct: &[u8]) -> Option<Vec<u8>> {
    if ct.len() < 16 {
        return None;
    }
    let mut buf = ct.to_vec();
    let n = gcm(key).ok()?.open_in_place(Nonce::assume_unique_for_key(nonce), Aad::from(aad), &mut buf).ok()?.len();
    buf.truncate(n);
    Some(buf)
}

// ---- internet links ------------------------------------------------------------------------------

pub const LINK_DOMAIN: &str = "meshdrop-link-v1";
pub const LINK_CHUNK: u64 = 4 * 1024 * 1024;
pub const MANIFEST_FILE: u32 = 0xffff_ffff;
pub const OFFER_FILE: u32 = 0xffff_fffe;
pub const UPLOAD_BASE: u32 = 0x8000_0000;

fn link_nonce(file: u32, chunk: u64) -> [u8; 12] {
    let mut n = [0u8; 12];
    n[..4].copy_from_slice(&file.to_be_bytes());
    n[4..].copy_from_slice(&chunk.to_be_bytes());
    n
}

fn link_aad(link_id: &str, file: u32, chunk: u64, last: bool) -> Vec<u8> {
    [LINK_DOMAIN.as_bytes(), &[0], link_id.as_bytes(), &[0], &file.to_be_bytes(), &chunk.to_be_bytes(), &[last as u8]].concat()
}

pub fn link_seal_chunk(key: &[u8], link_id: &str, file: u32, chunk: u64, last: bool, plain: &[u8]) -> Result<Vec<u8>> {
    seal(key, link_nonce(file, chunk), &link_aad(link_id, file, chunk, last), plain)
}

/// Errors "link data does not decrypt" on a wrong key or any tampering.
pub fn link_open_chunk(key: &[u8], link_id: &str, file: u32, chunk: u64, last: bool, sealed: &[u8]) -> Result<Vec<u8>> {
    if key.len() != 32 {
        bail!("link data does not decrypt");
    }
    open(key, link_nonce(file, chunk), &link_aad(link_id, file, chunk, last), sealed).ok_or_else(|| anyhow!("link data does not decrypt"))
}

/// The manifest is `JSON.stringify(m)` sealed as file 0xffffffff, chunk 0, last.
pub fn link_seal_manifest(key: &[u8], link_id: &str, m: &JVal) -> Result<Vec<u8>> {
    let mut json = String::new();
    canonical::stringify(m, &mut json);
    link_seal_chunk(key, link_id, MANIFEST_FILE, 0, true, json.as_bytes())
}

pub fn link_open_manifest(key: &[u8], link_id: &str, sealed: &[u8]) -> Result<JVal> {
    let plain = link_open_chunk(key, link_id, MANIFEST_FILE, 0, true, sealed)?;
    let m = canonical::parse(&String::from_utf8_lossy(&plain))?;
    let JVal::Obj(o) = &m else { bail!("bad manifest") };
    let get = |k: &str| o.iter().find(|(ok, _)| String::from_utf16_lossy(ok) == k).map(|(_, v)| v);
    if !matches!(get("v"), Some(JVal::Num(n)) if *n == 1.0) || !matches!(get("files"), Some(JVal::Arr(_))) {
        bail!("bad manifest");
    }
    Ok(m)
}

/// HKDF-SHA256(ikm = link key, salt = 16 bytes, info = "meshdrop-link-upload-v1" 0x00 linkId, 32).
pub fn upload_key(link_key: &[u8], link_id: &str, salt: &[u8]) -> Result<Vec<u8>> {
    if link_key.len() != 32 || salt.len() != 16 {
        bail!("bad upload key input");
    }
    let prk = hpke::extract(salt, link_key);
    hpke::expand(&prk, &[b"meshdrop-link-upload-v1".as_slice(), &[0], link_id.as_bytes()].concat(), 32)
}

/// Chunks of a file of `size` bytes (an empty file is one empty, last chunk).
pub fn link_chunk_count(size: u64) -> u64 {
    size.div_ceil(LINK_CHUNK).max(1)
}

// ---- KVM input lane ------------------------------------------------------------------------------

pub const LANE_VERSION: u8 = 1;

fn lane_nonce(dir: u8, seq: u64) -> [u8; 12] {
    let mut n = [0u8; 12];
    n[0] = dir;
    n[4..].copy_from_slice(&seq.to_be_bytes());
    n
}

/// 'M' 'K' | ver | type | seq u64 BE | AES-256-GCM(body) | tag; the 12-byte header is the AAD.
pub fn lane_seal(key: &[u8], dir: u8, ty: u8, seq: u64, body: &[u8]) -> Result<Vec<u8>> {
    let mut head = vec![0x4d, 0x4b, LANE_VERSION, ty];
    head.extend_from_slice(&seq.to_be_bytes());
    let ct = seal(key, lane_nonce(dir, seq), &head, body)?;
    Ok([head, ct].concat())
}

/// (type, seq, body), or None when it is not a lane packet or does not authenticate.
pub fn lane_open(key: &[u8], dir: u8, pkt: &[u8]) -> Option<(u8, u64, Vec<u8>)> {
    if pkt.len() < 28 || pkt[0] != 0x4d || pkt[1] != 0x4b || pkt[2] != LANE_VERSION {
        return None;
    }
    let seq = u64::from_be_bytes(pkt[4..12].try_into().unwrap());
    let body = open(key, lane_nonce(dir, seq), &pkt[..12], &pkt[12..])?;
    Some((pkt[3], seq, body))
}

// ---- btmux framing -------------------------------------------------------------------------------

pub const BT_MAX_PAYLOAD: usize = 16 * 1024;
pub const BT_RESET: u8 = 7;

/// u8 type | u32be stream | u32be len | payload.
pub fn bt_encode(ty: u8, stream: u32, payload: &[u8]) -> Result<Vec<u8>> {
    if payload.len() > BT_MAX_PAYLOAD {
        bail!("btmux: payload too large");
    }
    Ok([&[ty][..], &stream.to_be_bytes(), &(payload.len() as u32).to_be_bytes(), payload].concat())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BtFrame {
    pub ty: u8,
    pub stream: u32,
    pub payload: Vec<u8>,
}

/// Splits a byte stream into frames; errors on an unknown type or an oversized payload.
#[derive(Default)]
pub struct BtReader {
    buf: Vec<u8>,
}

impl BtReader {
    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<BtFrame>> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        let mut at = 0;
        while self.buf.len() - at >= 9 {
            let ty = self.buf[at];
            let len = u32::from_be_bytes(self.buf[at + 5..at + 9].try_into().unwrap()) as usize;
            if ty > BT_RESET {
                bail!("btmux: unknown frame type {ty}");
            }
            if len > BT_MAX_PAYLOAD {
                bail!("btmux: frame too large");
            }
            if self.buf.len() - at < 9 + len {
                break;
            }
            out.push(BtFrame { ty, stream: u32::from_be_bytes(self.buf[at + 1..at + 5].try_into().unwrap()), payload: self.buf[at + 9..at + 9 + len].to_vec() });
            at += 9 + len;
        }
        self.buf.drain(..at);
        Ok(out)
    }
}
