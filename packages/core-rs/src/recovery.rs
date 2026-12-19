//! The passphrase-encrypted recovery file of `mesh/recovery.ts` (root key + signed membership).
//! Vector: protocol/vectors/recovery-v1.json. Error messages are the TypeScript codes.
//!
//! File: {"v":1,"kdf":"scrypt","N":131072,"r":8,"p":1,"salt":<b64>,"nonce":<b64>,"ct":<b64>}
//! key = scrypt(utf8(NFC(passphrase)), salt, 32, N, r, p); ct = AES-256-GCM(key, nonce,
//! AAD "meshdrop-recovery-v1", canonicalJson({rootKeyPem, membership})).

use crate::canonical::{self, JVal};
use crate::identity::{pem_decode, pem_encode};
use crate::{hpke, mesh};
use anyhow::{anyhow, Result};
use base64::Engine as _;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use ring::rand::{SecureRandom, SystemRandom};
use unicode_normalization::UnicodeNormalization;

pub const MIN_PASSPHRASE_CHARS: usize = 10;
const AAD: &[u8] = b"meshdrop-recovery-v1";
const PROD: Kdf = Kdf { n: 131072.0, r: 8.0, p: 1.0 };
const MAX_N: f64 = 1_048_576.0;
const MAXMEM: f64 = 256.0 * 1024.0 * 1024.0;
const MAX_FILE_CHARS: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug)]
pub struct Kdf {
    pub n: f64,
    pub r: f64,
    pub p: f64,
}

fn err(code: &str) -> anyhow::Error {
    anyhow!("{code}")
}

fn int(x: f64) -> bool {
    x.fract() == 0.0 && x.is_finite()
}

fn check_kdf(k: Kdf, weak_ok: bool) -> Result<()> {
    let bad = || err("bad-kdf-params");
    if !int(k.r) || !int(k.p) || k.p < 1.0 || k.p > 4.0 {
        return Err(bad());
    }
    if weak_ok {
        let pow2 = int(k.n) && k.n >= 2.0 && k.n <= MAX_N && (k.n as u64).is_power_of_two();
        if !pow2 || k.r < 1.0 || k.r > 64.0 {
            return Err(bad());
        }
    } else if k.n != PROD.n || k.r != PROD.r {
        return Err(bad());
    }
    if 128.0 * k.r * (k.n + 2.0 + k.p) > MAXMEM {
        return Err(bad());
    }
    Ok(())
}

fn derive(pass: &str, salt: &[u8], k: Kdf) -> Result<[u8; 32]> {
    let params = scrypt::Params::new((k.n as u64).trailing_zeros() as u8, k.r as u32, k.p as u32, 32).map_err(|_| err("bad-kdf-params"))?;
    let mut out = [0u8; 32];
    scrypt::scrypt(pass.as_bytes(), salt, &params, &mut out).map_err(|_| err("bad-kdf-params"))?;
    Ok(out)
}

fn gcm(key: &[u8; 32]) -> LessSafeKey {
    LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).unwrap())
}

fn b64(b: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(b)
}

/// The P-256 public point of a PKCS#8 private-key PEM.
fn root_point(pem: &str) -> Result<Vec<u8>> {
    let sk = hpke::secret_from_pkcs8(&pem_decode("PRIVATE KEY", pem)?)?;
    Ok(hpke::point(&sk.public_key()))
}

/// Writes a recovery file. `test` overrides the KDF, salt and nonce (vectors and fast tests only).
pub fn export(root_key_pem: &str, signed: &JVal, passphrase: &str, test: Option<(Kdf, [u8; 16], [u8; 12])>) -> Result<String> {
    let pass: String = passphrase.nfc().collect();
    if pass.chars().count() < MIN_PASSPHRASE_CHARS {
        return Err(err("passphrase-too-short"));
    }
    let der = pem_decode("PRIVATE KEY", root_key_pem).map_err(|_| anyhow!("exportRecovery: rootKey must be a P-256 private KeyObject"))?;
    let point = root_point(root_key_pem).map_err(|_| anyhow!("exportRecovery: rootKey must be a P-256 private KeyObject"))?;
    // never write a file the reader would refuse: the list must verify against this root key
    let list = mesh::verify_signed(signed, &point)?;
    let JVal::Obj(so) = signed else { unreachable!() };
    let sig = so.iter().find(|(k, _)| String::from_utf16_lossy(k) == "sig").unwrap().1.clone();
    let (kdf, salt, nonce) = match test {
        Some(t) => t,
        None => {
            let (mut s, mut n) = ([0u8; 16], [0u8; 12]);
            SystemRandom::new().fill(&mut s).map_err(|_| anyhow!("no randomness"))?;
            SystemRandom::new().fill(&mut n).map_err(|_| anyhow!("no randomness"))?;
            (PROD, s, n)
        }
    };
    check_kdf(kdf, test.is_some())?;
    let membership = JVal::Obj(vec![("list".encode_utf16().collect(), list), ("sig".encode_utf16().collect(), sig)]);
    let body = JVal::Obj(vec![("rootKeyPem".encode_utf16().collect(), JVal::str(&pem_encode("PRIVATE KEY", &der))), ("membership".encode_utf16().collect(), membership)]);
    let mut ct = canonical::canonical(&body)?.into_bytes();
    let key = derive(&pass, &salt, kdf)?;
    gcm(&key).seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::from(AAD), &mut ct).map_err(|_| anyhow!("seal failed"))?;
    Ok(format!(
        "{{\"v\":1,\"kdf\":\"scrypt\",\"N\":{},\"r\":{},\"p\":{},\"salt\":\"{}\",\"nonce\":\"{}\",\"ct\":\"{}\"}}",
        kdf.n as u64,
        kdf.r as u64,
        kdf.p as u64,
        b64(&salt),
        b64(&nonce),
        b64(&ct)
    ))
}

/// Strict padded base64 of exactly `len` bytes (or at least `min`).
fn strict_b64(v: Option<&JVal>, len: Option<usize>, min: usize) -> Option<Vec<u8>> {
    let JVal::Str(s) = v? else { return None };
    let s = String::from_utf16(s).ok()?;
    let b = base64::engine::general_purpose::STANDARD.decode(&s).ok()?;
    if b64(&b) != s || len.map_or(b.len() < min, |l| b.len() != l) {
        return None;
    }
    Some(b)
}

/// Reads a recovery file: the root key PEM and the verified signed membership `{list, sig}`.
pub fn import(text: &str, passphrase: &str, weak_ok: bool) -> Result<(String, JVal)> {
    let corrupt = || err("bad-passphrase-or-corrupt");
    if text.encode_utf16().count() > MAX_FILE_CHARS {
        return Err(corrupt());
    }
    let pass: String = passphrase.nfc().collect();
    let JVal::Obj(f) = canonical::parse(text).map_err(|_| corrupt())? else { return Err(corrupt()) };
    let keys = ["v", "kdf", "N", "r", "p", "salt", "nonce", "ct"];
    if f.len() != keys.len() || !keys.iter().all(|k| f.iter().any(|(fk, _)| String::from_utf16_lossy(fk) == *k)) {
        return Err(corrupt());
    }
    let g = |k: &str| f.iter().find(|(fk, _)| String::from_utf16_lossy(fk) == k).map(|(_, v)| v);
    if !matches!(g("v"), Some(JVal::Num(n)) if *n == 1.0) || g("kdf") != Some(&JVal::str("scrypt")) {
        return Err(corrupt());
    }
    let num = |k: &str| match g(k) {
        Some(JVal::Num(n)) => Some(*n),
        _ => None,
    };
    let (Some(n), Some(r), Some(p)) = (num("N"), num("r"), num("p")) else { return Err(corrupt()) };
    let (Some(salt), Some(nonce), Some(mut ct)) = (strict_b64(g("salt"), Some(16), 0), strict_b64(g("nonce"), Some(12), 0), strict_b64(g("ct"), None, 16)) else {
        return Err(corrupt());
    };
    let kdf = Kdf { n, r, p };
    check_kdf(kdf, weak_ok)?; // before any key derivation
    let key = derive(&pass, &salt, kdf)?;
    let plain_len = gcm(&key)
        .open_in_place(Nonce::assume_unique_for_key(nonce.try_into().unwrap()), Aad::from(AAD), &mut ct)
        .map_err(|_| corrupt())?
        .len();
    ct.truncate(plain_len);

    let invalid = || err("invalid-contents");
    let text = String::from_utf8_lossy(&ct);
    let JVal::Obj(body) = canonical::parse(&text).map_err(|_| invalid())? else { return Err(invalid()) };
    let bg = |k: &str| body.iter().find(|(bk, _)| String::from_utf16_lossy(bk) == k).map(|(_, v)| v);
    let (Some(JVal::Str(pem)), Some(m)) = (bg("rootKeyPem"), bg("membership")) else { return Err(invalid()) };
    if body.len() != 2 {
        return Err(invalid());
    }
    let pem = String::from_utf16(pem).map_err(|_| invalid())?;
    let point = root_point(&pem).map_err(|_| invalid())?;
    let list = mesh::verify_signed(m, &point).map_err(|_| invalid())?;
    let JVal::Obj(mo) = m else { unreachable!() };
    let sig = mo.iter().find(|(k, _)| String::from_utf16_lossy(k) == "sig").unwrap().1.clone();
    Ok((pem, JVal::Obj(vec![("list".encode_utf16().collect(), list), ("sig".encode_utf16().collect(), sig)])))
}
