//! The mesh root key, as `mesh/rootkey.ts`: `<home>/hub/root-key.pem`, PKCS#8 PEM (P-256), mode
//! 0600 in a 0700 directory. Only the hub holds it. Created files never replace existing ones.

use crate::identity::{pem_decode, pem_encode};
use anyhow::{bail, Result};
use p256::pkcs8::DecodePrivateKey;
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

fn key_file(home: &Path) -> PathBuf {
    home.join("hub").join("root-key.pem")
}

/// Checks a PKCS#8 document is a P-256 private key.
fn check_p256(der: &[u8], file: &Path) -> Result<()> {
    if p256::SecretKey::from_pkcs8_der(der).is_ok() {
        return Ok(());
    }
    if p256::pkcs8::PrivateKeyInfo::try_from(der).is_ok() {
        bail!("corrupt root key {}: not an EC P-256 key", file.display());
    }
    bail!("corrupt root key {}: not a PEM private key", file.display())
}

/// The key file's PKCS#8 DER; None when it does not exist. A bad file is an error (never replaced).
fn read_key(file: &Path) -> Result<Option<Vec<u8>>> {
    let pem = match fs::read_to_string(file) {
        Ok(p) => p,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let Ok(der) = pem_decode("PRIVATE KEY", &pem) else { bail!("corrupt root key {}: not a PEM private key", file.display()) };
    check_p256(&der, file)?;
    if fs::metadata(file)?.permissions().mode() & 0o777 != 0o600 {
        fs::set_permissions(file, fs::Permissions::from_mode(0o600))?;
    }
    Ok(Some(der))
}

pub fn has_root_key(home: &Path) -> bool {
    fs::metadata(key_file(home)).is_ok()
}

/// Loads the root key (PKCS#8 DER), creating it on first use. Concurrent first calls end with one key.
pub fn load_or_create_root_key(home: &Path) -> Result<Vec<u8>> {
    let file = key_file(home);
    if let Some(k) = read_key(&file)? {
        return Ok(k);
    }
    let der = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &SystemRandom::new()).map_err(|_| anyhow::anyhow!("key generation failed"))?;
    match crate::trust::write_file_atomic(&file, pem_encode("PRIVATE KEY", der.as_ref()).as_bytes(), true) {
        Ok(()) => Ok(der.as_ref().to_vec()),
        Err(e) if e.downcast_ref::<std::io::Error>().is_some_and(|io| io.kind() == ErrorKind::AlreadyExists) => read_key(&file)?.ok_or(e),
        Err(e) => Err(e),
    }
}

/// Installs a recovered root key; refuses if this home already has one.
pub fn save_root_key(home: &Path, pkcs8: &[u8]) -> Result<()> {
    if p256::SecretKey::from_pkcs8_der(pkcs8).is_err() {
        bail!("root key must be an EC P-256 private key");
    }
    crate::trust::write_file_atomic(&key_file(home), pem_encode("PRIVATE KEY", pkcs8).as_bytes(), true)
}
