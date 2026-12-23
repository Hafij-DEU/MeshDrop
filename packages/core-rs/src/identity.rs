//! The device identity of `identity.ts`: one P-256 key and a self-signed certificate, stored as
//! `<config>/identity/key.pem` (PKCS#8, 0600) and `<config>/identity/cert.der`.
//! Device id = lowercase hex SHA-256 of the certificate DER. Half an identity is never repaired.

use crate::x509;
use anyhow::{anyhow, bail, Context, Result};
use base64::Engine as _;
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{EcdsaKeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

pub struct Identity {
    pub device_id: String,
    pub key: EcdsaKeyPair,
    /// PKCS#8 DER of the private key.
    pub pkcs8: Vec<u8>,
    pub cert_der: Vec<u8>,
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn sha256_hex(b: &[u8]) -> String {
    hex(ring::digest::digest(&ring::digest::SHA256, b).as_ref())
}

pub fn device_id_of(cert_der: &[u8]) -> String {
    sha256_hex(cert_der)
}

/// The config dir: $MESHDROP_HOME, else $XDG_CONFIG_HOME/meshdrop, else ~/.config/meshdrop; on Windows
/// %LOCALAPPDATA%\MeshDrop (local, not roaming: a device's keys never follow the user to another PC).
pub fn config_dir() -> PathBuf {
    if let Some(h) = std::env::var_os("MESHDROP_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(h);
    }
    if let Some(x) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(x).join("meshdrop");
    }
    if cfg!(windows) {
        let local = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()).map(PathBuf::from);
        return local.unwrap_or_else(|| crate::os::home().join("AppData").join("Local")).join("MeshDrop");
    }
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config").join("meshdrop")
}

pub fn pem_encode(label: &str, der: &[u8]) -> String {
    let b64 = base64::engine::general_purpose::STANDARD.encode(der);
    let lines: Vec<&str> = b64.as_bytes().chunks(64).map(|c| std::str::from_utf8(c).unwrap()).collect();
    format!("-----BEGIN {label}-----\n{}\n-----END {label}-----\n", lines.join("\n"))
}

pub fn pem_decode(label: &str, pem: &str) -> Result<Vec<u8>> {
    let begin = format!("-----BEGIN {label}-----");
    let end = format!("-----END {label}-----");
    let start = pem.find(&begin).ok_or_else(|| anyhow!("no {label} PEM block"))? + begin.len();
    let stop = pem[start..].find(&end).ok_or_else(|| anyhow!("unterminated {label} PEM block"))? + start;
    let body: String = pem[start..stop].chars().filter(|c| !c.is_whitespace()).collect();
    Ok(base64::engine::general_purpose::STANDARD.decode(body)?)
}

/// A key pair from PKCS#8 DER (P-256). Keys without the optional public key (the Android engine
/// writes them that way) are accepted: see [`full_pkcs8`].
pub fn key_from_pkcs8(pkcs8: &[u8]) -> Result<EcdsaKeyPair> {
    let der = full_pkcs8(pkcs8)?;
    EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &der, &SystemRandom::new())
        .map_err(|e| anyhow!("key.pem is not a P-256 PKCS#8 key: {e}"))
}

/// PKCS#8 DER that ring and rustls take: as given when it already carries the public key (Node
/// and ring write it), else re-encoded with the public key derived from the private scalar.
pub fn full_pkcs8(pkcs8: &[u8]) -> Result<Vec<u8>> {
    if EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8, &SystemRandom::new()).is_ok() {
        return Ok(pkcs8.to_vec());
    }
    use p256::pkcs8::{DecodePrivateKey, EncodePrivateKey};
    let sk = p256::SecretKey::from_pkcs8_der(pkcs8).map_err(|e| anyhow!("key.pem is not a P-256 PKCS#8 key: {e}"))?;
    let der = sk.to_pkcs8_der().map_err(|e| anyhow!("cannot re-encode the P-256 key: {e}"))?;
    Ok(der.as_bytes().to_vec())
}

fn read_if_exists(p: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(p) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("read {}", p.display())),
    }
}

fn write_mode(p: &Path, data: &[u8], mode: u32) -> Result<()> {
    fs::write(p, data)?;
    crate::os::set_mode(p, mode)?;
    Ok(())
}

fn from_parts(pkcs8: Vec<u8>, cert_der: Vec<u8>) -> Result<Identity> {
    // TLS and HPKE reuse the DER: keep the form that carries the public key
    let pkcs8 = full_pkcs8(&pkcs8)?;
    let key = key_from_pkcs8(&pkcs8)?;
    Ok(Identity { device_id: device_id_of(&cert_der), key, pkcs8, cert_der })
}

/// An identity the app keeps itself (Android: the key is sealed by the Keystore), given in memory.
#[derive(Clone)]
pub struct GivenIdentity {
    pub pkcs8: Vec<u8>,
    pub cert_der: Vec<u8>,
}

impl std::fmt::Debug for GivenIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GivenIdentity(..)") // never the key
    }
}

/// The identity from its parts; nothing is read from or written to disk.
pub fn from_given(g: &GivenIdentity) -> Result<Identity> {
    let id = from_parts(g.pkcs8.clone(), g.cert_der.clone())?;
    if !x509::verify_cert(&id.cert_der, crate::canonical::public_point(&id.key)) {
        bail!("the given identity cert does not match its key");
    }
    Ok(id)
}

/// Loads `<dir>/identity/{key.pem,cert.der}`, creating both on first run (neither file there).
pub fn load_or_create(dir: &Path) -> Result<Identity> {
    let id_dir = dir.join("identity");
    let key_path = id_dir.join("key.pem");
    let cert_path = id_dir.join("cert.der");
    let key_pem = read_if_exists(&key_path)?;
    let cert = read_if_exists(&cert_path)?;
    match (key_pem, cert) {
        (Some(k), Some(c)) => {
            let pkcs8 = pem_decode("PRIVATE KEY", std::str::from_utf8(&k).context("key.pem is not text")?)?;
            let id = from_parts(pkcs8, c)?;
            // fail loudly if the stored cert does not belong to the stored key
            if !x509::verify_cert(&id.cert_der, crate::canonical::public_point(&id.key)) {
                bail!("identity cert does not match key in {}", id_dir.display());
            }
            Ok(id)
        }
        (Some(_), None) | (None, Some(_)) => {
            let (missing, other) = if key_path.exists() { ("cert.der", "key.pem") } else { ("key.pem", "cert.der") };
            bail!(
                "identity in {} is incomplete: {missing} is missing. Restore it from a backup, or delete {other} too to create a new device identity (this device will need to be paired again).",
                id_dir.display()
            )
        }
        (None, None) => create(dir, &id_dir),
    }
}

fn create(dir: &Path, id_dir: &Path) -> Result<Identity> {
    let rng = SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)
        .map_err(|_| anyhow!("cannot generate a P-256 key"))?
        .as_ref()
        .to_vec();
    let key = key_from_pkcs8(&pkcs8)?;
    let spki = x509::spki_der(crate::canonical::public_point(&key));
    let mut serial = [0u8; 16];
    rng.fill(&mut serial).map_err(|_| anyhow!("no randomness"))?;
    serial[0] &= 0x7f; // a positive serial
    let cert = x509::self_signed(&key, &serial, &format!("meshdrop-{}", &sha256_hex(&spki)[..8]))?;

    // both files go into a temp dir renamed to identity/ in one step: never half an identity
    fs::create_dir_all(dir)?;
    let mut tag = [0u8; 6];
    rng.fill(&mut tag).map_err(|_| anyhow!("no randomness"))?;
    let tmp = dir.join(format!("identity.{}.{}.tmp", std::process::id(), hex(&tag)));
    fs::create_dir(&tmp)?;
    crate::os::set_mode(&tmp, 0o700)?;
    let res = (|| -> Result<()> {
        write_mode(&tmp.join("key.pem"), pem_encode("PRIVATE KEY", &pkcs8).as_bytes(), 0o600)?;
        write_mode(&tmp.join("cert.der"), &cert, 0o644)?;
        match fs::rename(&tmp, id_dir) {
            Ok(()) => Ok(()),
            Err(_) if id_dir.join("key.pem").exists() || id_dir.join("cert.der").exists() => Ok(()), // lost a race
            Err(_) => {
                // identity/ holds neither file: only leftover *.tmp files may go
                let names: Vec<String> = fs::read_dir(id_dir)?.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
                let unexpected: Vec<&String> = names.iter().filter(|n| !n.ends_with(".tmp")).collect();
                if !unexpected.is_empty() {
                    bail!(
                        "identity dir {} has no key.pem/cert.der but contains unexpected files: {}. Move them away (or restore key.pem and cert.der) and start again.",
                        id_dir.display(),
                        unexpected.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")
                    );
                }
                for n in names {
                    let _ = fs::remove_file(id_dir.join(n));
                }
                fs::remove_dir(id_dir)?;
                fs::rename(&tmp, id_dir)?;
                Ok(())
            }
        }
    })();
    let _ = fs::remove_dir_all(&tmp);
    res?;
    // another process may have won the race: whatever is on disk now is the identity
    load_or_create(dir)
}

#[cfg(test)]
mod pkcs8_tests {
    use super::*;

    /// The Android engine's PKCS#8: version, algorithm, and an ECPrivateKey with no public key.
    fn without_public_key(scalar: &[u8; 32]) -> Vec<u8> {
        let mut d = vec![0x30, 0x41, 0x02, 0x01, 0x00, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x04, 0x27, 0x30, 0x25, 0x02, 0x01, 0x01, 0x04, 0x20];
        d.extend_from_slice(scalar);
        d
    }

    #[test]
    fn a_key_without_its_public_key_loads_and_matches() {
        let full = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &SystemRandom::new()).unwrap();
        use p256::pkcs8::DecodePrivateKey;
        let sk = p256::SecretKey::from_pkcs8_der(full.as_ref()).unwrap();
        let bare = without_public_key(&sk.to_bytes().into());
        assert!(EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &bare, &SystemRandom::new()).is_err());
        let a = key_from_pkcs8(&bare).unwrap();
        let b = key_from_pkcs8(full.as_ref()).unwrap();
        use ring::signature::KeyPair;
        assert_eq!(a.public_key().as_ref(), b.public_key().as_ref());
        assert_eq!(full_pkcs8(full.as_ref()).unwrap(), full.as_ref());
    }
}
