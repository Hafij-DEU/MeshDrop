//! RFC 5869 HKDF-SHA256 and RFC 9180 HPKE mode_auth with DHKEM(P-256, HKDF-SHA256) and AES-GCM,
//! as in `crypto/hkdf.ts` and `crypto/hpke.ts`. Vectors: protocol/vectors/hpke-auth-p256.json.

use anyhow::{anyhow, bail, Result};
use p256::{PublicKey, SecretKey};
use ring::aead::{self, Aad, LessSafeKey, Nonce, UnboundKey};
use ring::hmac;

const HASH_LEN: usize = 32;

/// HKDF-Extract (HMAC-SHA256). An empty salt acts as 32 zero bytes, as RFC 5869 says.
pub fn extract(salt: &[u8], ikm: &[u8]) -> [u8; 32] {
    let tag = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, salt), ikm);
    tag.as_ref().try_into().unwrap()
}

/// HKDF-Expand (HMAC-SHA256), at most 255 * 32 bytes.
pub fn expand(prk: &[u8], info: &[u8], len: usize) -> Result<Vec<u8>> {
    if len > 255 * HASH_LEN {
        bail!("hkdfExpand: invalid output length");
    }
    let key = hmac::Key::new(hmac::HMAC_SHA256, prk);
    let mut out = Vec::with_capacity(len + HASH_LEN);
    let mut t: Vec<u8> = Vec::new();
    let mut i = 1u8;
    while out.len() < len {
        let mut ctx = hmac::Context::with_key(&key);
        ctx.update(&t);
        ctx.update(info);
        ctx.update(&[i]);
        t = ctx.sign().as_ref().to_vec();
        out.extend_from_slice(&t);
        i = i.wrapping_add(1);
    }
    out.truncate(len);
    Ok(out)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Aead {
    Aes128Gcm,
    Aes256Gcm,
}

impl Aead {
    fn id(self) -> u16 {
        match self {
            Aead::Aes128Gcm => 1,
            Aead::Aes256Gcm => 2,
        }
    }
    pub fn key_len(self) -> usize {
        match self {
            Aead::Aes128Gcm => 16,
            Aead::Aes256Gcm => 32,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Aead::Aes128Gcm => "aes-128-gcm",
            Aead::Aes256Gcm => "aes-256-gcm",
        }
    }
    pub fn from_name(s: &str) -> Result<Aead> {
        match s {
            "aes-128-gcm" => Ok(Aead::Aes128Gcm),
            "aes-256-gcm" => Ok(Aead::Aes256Gcm),
            _ => bail!("unknown AEAD {s}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Context {
    pub key: Vec<u8>,
    pub base_nonce: [u8; 12],
    pub exporter_secret: [u8; 32],
    pub aead: Aead,
}

const MODE_AUTH: u8 = 0x02;
const KEM_ID: u16 = 0x0010;
const KDF_ID: u16 = 0x0001;
const VERSION: &[u8] = b"HPKE-v1";

fn kem_suite() -> Vec<u8> {
    [&b"KEM"[..], &KEM_ID.to_be_bytes()].concat()
}

fn hpke_suite(aead: Aead) -> Vec<u8> {
    [&b"HPKE"[..], &KEM_ID.to_be_bytes(), &KDF_ID.to_be_bytes(), &aead.id().to_be_bytes()].concat()
}

fn labeled_extract(suite: &[u8], salt: &[u8], label: &str, ikm: &[u8]) -> [u8; 32] {
    extract(salt, &[VERSION, suite, label.as_bytes(), ikm].concat())
}

fn labeled_expand(suite: &[u8], prk: &[u8], label: &str, info: &[u8], len: usize) -> Vec<u8> {
    expand(prk, &[&(len as u16).to_be_bytes()[..], VERSION, suite, label.as_bytes(), info].concat(), len).unwrap()
}

/// Uncompressed SEC1 point 0x04 || X || Y.
pub fn point(pk: &PublicKey) -> Vec<u8> {
    use p256::elliptic_curve::sec1::ToEncodedPoint;
    pk.to_encoded_point(false).as_bytes().to_vec()
}

pub fn public_from_point(p: &[u8]) -> Result<PublicKey> {
    if p.len() != 65 || p[0] != 4 {
        bail!("invalid encapsulated key");
    }
    PublicKey::from_sec1_bytes(p).map_err(|_| anyhow!("invalid encapsulated key"))
}

pub fn secret_from_scalar(d: &[u8]) -> Result<SecretKey> {
    SecretKey::from_slice(d).map_err(|_| anyhow!("invalid P-256 private key"))
}

/// The P-256 secret key of a PKCS#8 DER document (the identity's key.pem).
pub fn secret_from_pkcs8(der: &[u8]) -> Result<SecretKey> {
    use p256::pkcs8::DecodePrivateKey;
    SecretKey::from_pkcs8_der(der).map_err(|e| anyhow!("not a P-256 PKCS#8 key: {e}"))
}

fn dh(sk: &SecretKey, pk: &PublicKey) -> Vec<u8> {
    p256::ecdh::diffie_hellman(sk.to_nonzero_scalar(), pk.as_affine()).raw_secret_bytes().to_vec()
}

fn extract_and_expand(dhs: &[u8], kem_context: &[u8]) -> Vec<u8> {
    let suite = kem_suite();
    let prk = labeled_extract(&suite, &[], "eae_prk", dhs);
    labeled_expand(&suite, &prk, "shared_secret", kem_context, 32)
}

/// RFC 9180 KeySchedule for mode_auth without a PSK.
fn key_schedule(shared: &[u8], info: &[u8], aead: Aead) -> Context {
    let suite = hpke_suite(aead);
    let psk_id_hash = labeled_extract(&suite, &[], "psk_id_hash", &[]);
    let info_hash = labeled_extract(&suite, &[], "info_hash", info);
    let ks = [&[MODE_AUTH][..], &psk_id_hash, &info_hash].concat();
    let secret = labeled_extract(&suite, shared, "secret", &[]);
    Context {
        key: labeled_expand(&suite, &secret, "key", &ks, aead.key_len()),
        base_nonce: labeled_expand(&suite, &secret, "base_nonce", &ks, 12).try_into().unwrap(),
        exporter_secret: labeled_expand(&suite, &secret, "exp", &ks, 32).try_into().unwrap(),
        aead,
    }
}

/// AuthEncap + KeySchedule. `sk_e` fixes the ephemeral key (vectors only); `None` makes a fresh one.
pub fn setup_auth_s(pk_r: &PublicKey, info: &[u8], sk_s: &SecretKey, aead: Aead, sk_e: Option<&SecretKey>) -> (Vec<u8>, Context, Vec<u8>) {
    let fresh;
    let sk_e = match sk_e {
        Some(k) => k,
        None => {
            fresh = SecretKey::random(&mut p256::elliptic_curve::rand_core::OsRng);
            &fresh
        }
    };
    let enc = point(&sk_e.public_key());
    let dhs = [dh(sk_e, pk_r), dh(sk_s, pk_r)].concat();
    let kem_context = [enc.clone(), point(pk_r), point(&sk_s.public_key())].concat();
    let shared = extract_and_expand(&dhs, &kem_context);
    (enc, key_schedule(&shared, info, aead), shared)
}

/// AuthDecap + KeySchedule.
pub fn setup_auth_r(enc: &[u8], sk_r: &SecretKey, info: &[u8], pk_s: &PublicKey, aead: Aead) -> Result<Context> {
    let pk_e = public_from_point(enc)?;
    let dhs = [dh(sk_r, &pk_e), dh(sk_r, pk_s)].concat();
    let kem_context = [enc.to_vec(), point(&sk_r.public_key()), point(pk_s)].concat();
    Ok(key_schedule(&extract_and_expand(&dhs, &kem_context), info, aead))
}

/// baseNonce XOR I2OSP(seq, 12); seq < 2^96.
pub fn nonce_at(ctx: &Context, seq: u128) -> Result<[u8; 12]> {
    if seq >= 1u128 << 96 {
        bail!("seq must be in [0, 2^96)");
    }
    let s = seq.to_be_bytes();
    let mut n = ctx.base_nonce;
    for i in 0..12 {
        n[i] ^= s[4 + i];
    }
    Ok(n)
}

fn aead_key(ctx: &Context) -> LessSafeKey {
    let alg = match ctx.aead {
        Aead::Aes128Gcm => &aead::AES_128_GCM,
        Aead::Aes256Gcm => &aead::AES_256_GCM,
    };
    LessSafeKey::new(UnboundKey::new(alg, &ctx.key).expect("key length matches the AEAD"))
}

/// Ciphertext || 16-byte tag.
pub fn seal_at(ctx: &Context, seq: u128, aad: &[u8], pt: &[u8]) -> Result<Vec<u8>> {
    let mut buf = pt.to_vec();
    aead_key(ctx)
        .seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce_at(ctx, seq)?), Aad::from(aad), &mut buf)
        .map_err(|_| anyhow!("seal failed"))?;
    Ok(buf)
}

/// Errors "HPKE open failed" on any authentication failure.
pub fn open_at(ctx: &Context, seq: u128, aad: &[u8], ct: &[u8]) -> Result<Vec<u8>> {
    let nonce = nonce_at(ctx, seq)?;
    if ct.len() < 16 {
        bail!("ciphertext too short");
    }
    let mut buf = ct.to_vec();
    let n = aead_key(ctx)
        .open_in_place(Nonce::assume_unique_for_key(nonce), Aad::from(aad), &mut buf)
        .map_err(|_| anyhow!("HPKE open failed"))?
        .len();
    buf.truncate(n);
    Ok(buf)
}
