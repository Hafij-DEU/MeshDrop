//! A minimal DER encoder and reader, and the self-signed certificate of `x509.ts`.
//! The certificate DER is the root of device identity (device id = SHA-256 of the DER), so the
//! output is byte-stable for a given key, serial and name. Pinned by protocol/vectors/x509-v1.json.

use anyhow::{anyhow, bail, Result};
use ring::rand::SystemRandom;
use ring::signature::{self, EcdsaKeyPair, UnparsedPublicKey};

fn len(n: usize, out: &mut Vec<u8>) {
    if n < 0x80 {
        out.push(n as u8);
        return;
    }
    let bytes: Vec<u8> = n.to_be_bytes().into_iter().skip_while(|b| *b == 0).collect();
    out.push(0x80 | bytes.len() as u8);
    out.extend(bytes);
}

pub fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    len(content.len(), &mut out);
    out.extend_from_slice(content);
    out
}

pub fn seq(items: &[&[u8]]) -> Vec<u8> {
    tlv(0x30, &items.concat())
}
fn set(items: &[&[u8]]) -> Vec<u8> {
    tlv(0x31, &items.concat())
}
fn explicit(n: u8, content: &[u8]) -> Vec<u8> {
    tlv(0xa0 | n, content)
}
fn utf8(s: &str) -> Vec<u8> {
    tlv(0x0c, s.as_bytes())
}
fn octets(b: &[u8]) -> Vec<u8> {
    tlv(0x04, b)
}
fn boolean(v: bool) -> Vec<u8> {
    tlv(0x01, &[if v { 0xff } else { 0 }])
}
fn bit_string(b: &[u8]) -> Vec<u8> {
    tlv(0x03, &[&[0u8][..], b].concat())
}

/// Non-negative INTEGER from big-endian magnitude bytes (minimal form).
pub fn integer(magnitude: &[u8]) -> Vec<u8> {
    let mut body: Vec<u8> = magnitude.iter().copied().skip_while(|b| *b == 0).collect();
    if body.is_empty() {
        body.push(0);
    }
    if body[0] & 0x80 != 0 {
        body.insert(0, 0);
    }
    tlv(0x02, &body)
}

pub fn oid(dotted: &str) -> Vec<u8> {
    let parts: Vec<u64> = dotted.split('.').map(|p| p.parse().unwrap()).collect();
    let mut out = vec![(parts[0] * 40 + parts[1]) as u8];
    for &p in &parts[2..] {
        let mut chunk = vec![(p & 0x7f) as u8];
        let mut v = p >> 7;
        while v > 0 {
            chunk.insert(0, ((v & 0x7f) as u8) | 0x80);
            v >>= 7;
        }
        out.extend(chunk);
    }
    tlv(0x06, &out)
}

const OID_ECDSA_SHA256: &str = "1.2.840.10045.4.3.2";
const OID_COMMON_NAME: &str = "2.5.4.3";
const OID_BASIC_CONSTRAINTS: &str = "2.5.29.19";
const OID_EC_PUBLIC_KEY: &str = "1.2.840.10045.2.1";
const OID_P256: &str = "1.2.840.10045.3.1.7";

/// The SubjectPublicKeyInfo DER of an uncompressed P-256 point.
pub fn spki_der(point: &[u8]) -> Vec<u8> {
    seq(&[&seq(&[&oid(OID_EC_PUBLIC_KEY), &oid(OID_P256)]), &bit_string(point)])
}

/// The uncompressed point inside a P-256 SPKI DER, or an error for anything else.
pub fn spki_point(spki: &[u8]) -> Result<Vec<u8>> {
    let mut r = Reader::new(spki);
    let mut s = Reader::new(r.expect(0x30)?);
    let alg = s.expect(0x30)?;
    if *alg != seq(&[&oid(OID_EC_PUBLIC_KEY), &oid(OID_P256)])[2..] {
        bail!("not a P-256 public key");
    }
    let bits = s.expect(0x03)?;
    if bits.len() != 66 || bits[0] != 0 || bits[1] != 4 {
        bail!("not an uncompressed P-256 point");
    }
    Ok(bits[1..].to_vec())
}

/// The TBSCertificate of the Node engine's profile (v3, ECDSA-with-SHA256, CN = issuer = subject,
/// validity 2020-01-01 to 9999-12-31, critical basicConstraints cA FALSE).
pub fn tbs(spki: &[u8], serial: &[u8], common_name: &str) -> Vec<u8> {
    let sig_alg = seq(&[&oid(OID_ECDSA_SHA256)]);
    let name = seq(&[&set(&[&seq(&[&oid(OID_COMMON_NAME), &utf8(common_name)])])]);
    // RFC 5280 4.1.2.5: UTCTime through 2049, GeneralizedTime from 2050 ("no expiry")
    let validity = seq(&[&tlv(0x17, b"200101000000Z"), &tlv(0x18, b"99991231235959Z")]);
    let basic = seq(&[&oid(OID_BASIC_CONSTRAINTS), &boolean(true), &octets(&seq(&[]))]);
    seq(&[
        &explicit(0, &integer(&[2])),
        &integer(serial),
        &sig_alg,
        &name,
        &validity,
        &name,
        spki,
        &explicit(3, &seq(&[&basic])),
    ])
}

/// A self-signed certificate DER for `key`.
pub fn self_signed(key: &EcdsaKeyPair, serial: &[u8], common_name: &str) -> Result<Vec<u8>> {
    let spki = spki_der(super::canonical::public_point(key));
    let t = tbs(&spki, serial, common_name);
    let sig = key.sign(&SystemRandom::new(), &t).map_err(|_| anyhow!("signing failed"))?;
    Ok(seq(&[&t, &seq(&[&oid(OID_ECDSA_SHA256)]), &bit_string(sig.as_ref())]))
}

// ------------------------------------------------------------------------------------------------

/// Walks DER: one TLV at a time.
pub struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    pub fn new(b: &'a [u8]) -> Self {
        Reader { b, at: 0 }
    }

    /// The next TLV: (tag, content, whole encoding).
    pub fn next(&mut self) -> Result<(u8, &'a [u8], &'a [u8])> {
        let start = self.at;
        let tag = *self.b.get(self.at).ok_or_else(|| anyhow!("DER: truncated"))?;
        let first = *self.b.get(self.at + 1).ok_or_else(|| anyhow!("DER: truncated"))?;
        self.at += 2;
        let n = if first < 0x80 {
            first as usize
        } else {
            let k = (first & 0x7f) as usize;
            if k == 0 || k > 4 {
                bail!("DER: bad length");
            }
            let mut n = 0usize;
            for _ in 0..k {
                n = (n << 8) | *self.b.get(self.at).ok_or_else(|| anyhow!("DER: truncated"))? as usize;
                self.at += 1;
            }
            n
        };
        let end = self.at.checked_add(n).filter(|e| *e <= self.b.len()).ok_or_else(|| anyhow!("DER: truncated"))?;
        let content = &self.b[self.at..end];
        self.at = end;
        Ok((tag, content, &self.b[start..end]))
    }

    pub fn expect(&mut self, tag: u8) -> Result<&'a [u8]> {
        let (t, c, _) = self.next()?;
        if t != tag {
            bail!("DER: expected tag {tag:#04x}, got {t:#04x}");
        }
        Ok(c)
    }
}

/// The parts of a certificate: (TBS encoding, SPKI DER, signature DER).
pub fn parse_cert(der: &[u8]) -> Result<(&[u8], &[u8], &[u8])> {
    let mut outer = Reader::new(der);
    let cert = outer.expect(0x30)?;
    let mut c = Reader::new(cert);
    let (tag, tbs_content, tbs_all) = c.next()?;
    if tag != 0x30 {
        bail!("not a certificate");
    }
    c.expect(0x30)?; // signatureAlgorithm
    let bits = c.expect(0x03)?;
    if bits.first() != Some(&0) {
        bail!("bad signature bit string");
    }
    // TBS: [0] version?, serial, sigAlg, issuer, validity, subject, spki, ...
    let mut t = Reader::new(tbs_content);
    let (mut tag, _, _) = t.next()?;
    if tag == 0xa0 {
        tag = t.next()?.0; // serial
    }
    if tag != 0x02 {
        bail!("certificate without a serial");
    }
    for _ in 0..4 {
        t.next()?; // sigAlg, issuer, validity, subject
    }
    let (st, _, spki) = t.next()?;
    if st != 0x30 {
        bail!("certificate without a public key");
    }
    Ok((tbs_all, spki, &bits[1..]))
}

/// Whether `der` is signed by the key with uncompressed point `point` (ECDSA-with-SHA256).
pub fn verify_cert(der: &[u8], point: &[u8]) -> bool {
    let Ok((tbs, _, sig)) = parse_cert(der) else { return false };
    UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_ASN1, point).verify(tbs, sig).is_ok()
}
