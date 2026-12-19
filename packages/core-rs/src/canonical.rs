//! Canonical JSON (v1) and domain-separated ECDSA signatures, as in `mesh/canonical.ts`.
//! Frozen vectors: protocol/vectors/canonical-v1.json.
//!
//! The rules follow ECMAScript, so strings here are UTF-16 code units (`Vec<u16>`), not Rust
//! `String`s: keys sort by code unit (Java `String.compareTo`), and a lone surrogate survives and is
//! written as `\udxxx`, exactly like `JSON.stringify`. [`parse`] reads JSON text into that model
//! (numbers as IEEE doubles, like `JSON.parse`).

use anyhow::{anyhow, bail, Result};
use base64::Engine as _;
use ring::signature::{self, EcdsaKeyPair, KeyPair, UnparsedPublicKey};

/// Maximum nesting depth accepted by [`canonical`].
pub const MAX_DEPTH: usize = 64;

/// A JSON value with JavaScript semantics.
#[derive(Debug, Clone, PartialEq)]
pub enum JVal {
    Null,
    Bool(bool),
    Num(f64),
    Str(Vec<u16>),
    Arr(Vec<JVal>),
    /// Members in input order; a later duplicate key replaces the earlier one, like `JSON.parse`.
    Obj(Vec<(Vec<u16>, JVal)>),
}

impl JVal {
    pub fn str(s: &str) -> JVal {
        JVal::Str(s.encode_utf16().collect())
    }
}

// ------------------------------------------------------------------------------------------------
// Parsing (RFC 8259 JSON, the way JSON.parse reads it)

struct Parser<'a> {
    b: &'a [u8],
    at: usize,
}

impl Parser<'_> {
    fn ws(&mut self) {
        while self.at < self.b.len() && matches!(self.b[self.at], b' ' | b'\t' | b'\n' | b'\r') {
            self.at += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.b.get(self.at).copied()
    }

    fn eat(&mut self, lit: &[u8]) -> Result<()> {
        if self.b[self.at..].starts_with(lit) {
            self.at += lit.len();
            Ok(())
        } else {
            bail!("invalid JSON at byte {}", self.at)
        }
    }

    fn value(&mut self, depth: usize) -> Result<JVal> {
        if depth > 512 {
            bail!("JSON nested too deep");
        }
        self.ws();
        match self.peek() {
            Some(b'n') => self.eat(b"null").map(|_| JVal::Null),
            Some(b't') => self.eat(b"true").map(|_| JVal::Bool(true)),
            Some(b'f') => self.eat(b"false").map(|_| JVal::Bool(false)),
            Some(b'"') => self.string().map(JVal::Str),
            Some(b'[') => {
                self.at += 1;
                let mut out = Vec::new();
                self.ws();
                if self.peek() == Some(b']') {
                    self.at += 1;
                    return Ok(JVal::Arr(out));
                }
                loop {
                    out.push(self.value(depth + 1)?);
                    self.ws();
                    match self.peek() {
                        Some(b',') => self.at += 1,
                        Some(b']') => {
                            self.at += 1;
                            return Ok(JVal::Arr(out));
                        }
                        _ => bail!("invalid JSON array at byte {}", self.at),
                    }
                }
            }
            Some(b'{') => {
                self.at += 1;
                let mut out: Vec<(Vec<u16>, JVal)> = Vec::new();
                self.ws();
                if self.peek() == Some(b'}') {
                    self.at += 1;
                    return Ok(JVal::Obj(out));
                }
                loop {
                    self.ws();
                    if self.peek() != Some(b'"') {
                        bail!("invalid JSON object key at byte {}", self.at);
                    }
                    let k = self.string()?;
                    self.ws();
                    self.eat(b":")?;
                    let v = self.value(depth + 1)?;
                    match out.iter_mut().find(|(ok, _)| *ok == k) {
                        Some(slot) => slot.1 = v,
                        None => out.push((k, v)),
                    }
                    self.ws();
                    match self.peek() {
                        Some(b',') => self.at += 1,
                        Some(b'}') => {
                            self.at += 1;
                            return Ok(JVal::Obj(out));
                        }
                        _ => bail!("invalid JSON object at byte {}", self.at),
                    }
                }
            }
            Some(c) if c == b'-' || c.is_ascii_digit() => self.number(),
            _ => bail!("invalid JSON at byte {}", self.at),
        }
    }

    fn number(&mut self) -> Result<JVal> {
        let start = self.at;
        if self.peek() == Some(b'-') {
            self.at += 1;
        }
        match self.peek() {
            Some(b'0') => self.at += 1,
            Some(c) if c.is_ascii_digit() => {
                while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                    self.at += 1;
                }
            }
            _ => bail!("invalid JSON number at byte {start}"),
        }
        if self.peek() == Some(b'.') {
            self.at += 1;
            if !self.peek().is_some_and(|c| c.is_ascii_digit()) {
                bail!("invalid JSON number at byte {start}");
            }
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.at += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.at += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.at += 1;
            }
            if !self.peek().is_some_and(|c| c.is_ascii_digit()) {
                bail!("invalid JSON number at byte {start}");
            }
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.at += 1;
            }
        }
        let text = std::str::from_utf8(&self.b[start..self.at])?;
        // Rust's float parsing rounds correctly, as JSON.parse does
        Ok(JVal::Num(text.parse::<f64>()?))
    }

    fn hex4(&mut self) -> Result<u16> {
        let h = self.b.get(self.at..self.at + 4).ok_or_else(|| anyhow!("short \\u escape"))?;
        self.at += 4;
        u16::from_str_radix(std::str::from_utf8(h)?, 16).map_err(|_| anyhow!("bad \\u escape"))
    }

    fn string(&mut self) -> Result<Vec<u16>> {
        self.at += 1; // the opening quote
        let mut out = Vec::new();
        loop {
            let c = self.peek().ok_or_else(|| anyhow!("unterminated JSON string"))?;
            match c {
                b'"' => {
                    self.at += 1;
                    return Ok(out);
                }
                b'\\' => {
                    self.at += 1;
                    let e = self.peek().ok_or_else(|| anyhow!("unterminated escape"))?;
                    self.at += 1;
                    out.push(match e {
                        b'"' => 0x22,
                        b'\\' => 0x5c,
                        b'/' => 0x2f,
                        b'b' => 0x08,
                        b'f' => 0x0c,
                        b'n' => 0x0a,
                        b'r' => 0x0d,
                        b't' => 0x09,
                        b'u' => self.hex4()?,
                        _ => bail!("bad escape \\{}", e as char),
                    });
                }
                0x00..=0x1f => bail!("control character in JSON string"),
                _ => {
                    // one UTF-8 character, as its UTF-16 code units
                    let len = match c {
                        0x00..=0x7f => 1,
                        0xc0..=0xdf => 2,
                        0xe0..=0xef => 3,
                        _ => 4,
                    };
                    let s = std::str::from_utf8(self.b.get(self.at..self.at + len).ok_or_else(|| anyhow!("bad UTF-8"))?)?;
                    out.extend(s.encode_utf16());
                    self.at += len;
                }
            }
        }
    }
}

/// Parses JSON text the way `JSON.parse` does.
pub fn parse(text: &str) -> Result<JVal> {
    let mut p = Parser { b: text.as_bytes(), at: 0 };
    let v = p.value(0)?;
    p.ws();
    if p.at != p.b.len() {
        bail!("trailing data after JSON at byte {}", p.at);
    }
    Ok(v)
}

// ------------------------------------------------------------------------------------------------
// Canonical serialisation

const MAX_SAFE: f64 = 9_007_199_254_740_991.0;

/// A string as `JSON.stringify` writes it (well-formed: lone surrogates escaped).
pub fn write_str(s: &[u16], out: &mut String) {
    out.push('"');
    let mut i = 0;
    while i < s.len() {
        let u = s[i];
        match u {
            0x22 => out.push_str("\\\""),
            0x5c => out.push_str("\\\\"),
            0x08 => out.push_str("\\b"),
            0x0c => out.push_str("\\f"),
            0x0a => out.push_str("\\n"),
            0x0d => out.push_str("\\r"),
            0x09 => out.push_str("\\t"),
            0x00..=0x1f => out.push_str(&format!("\\u{u:04x}")),
            0xd800..=0xdbff if s.get(i + 1).is_some_and(|n| (0xdc00..=0xdfff).contains(n)) => {
                let cp = 0x10000 + (((u as u32) - 0xd800) << 10) + (s[i + 1] as u32 - 0xdc00);
                out.push(char::from_u32(cp).unwrap());
                i += 1;
            }
            0xd800..=0xdfff => out.push_str(&format!("\\u{u:04x}")),
            _ => out.push(char::from_u32(u as u32).unwrap()),
        }
        i += 1;
    }
    out.push('"');
}

/// `JSON.stringify` of a value in its own key order (integers only: a fraction is truncated, so callers validate numbers first).
pub fn stringify(v: &JVal, out: &mut String) {
    match v {
        JVal::Null => out.push_str("null"),
        JVal::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        JVal::Num(n) => out.push_str(&format!("{}", *n as i64)),
        JVal::Str(s) => write_str(s, out),
        JVal::Arr(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                stringify(x, out);
            }
            out.push(']');
        }
        JVal::Obj(m) => {
            out.push('{');
            for (i, (k, x)) in m.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_str(k, out);
                out.push(':');
                stringify(x, out);
            }
            out.push('}');
        }
    }
}

/// `JSON.stringify(v, null, 2)` in the value's own key order (integers only, as [`stringify`]).
pub fn stringify_pretty(v: &JVal, out: &mut String) {
    fn go(v: &JVal, depth: usize, out: &mut String) {
        let pad = |out: &mut String, d: usize| {
            out.push('\n');
            for _ in 0..d {
                out.push_str("  ");
            }
        };
        match v {
            JVal::Arr(a) if !a.is_empty() => {
                out.push('[');
                for (i, x) in a.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    pad(out, depth + 1);
                    go(x, depth + 1, out);
                }
                pad(out, depth);
                out.push(']');
            }
            JVal::Obj(m) if !m.is_empty() => {
                out.push('{');
                for (i, (k, x)) in m.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    pad(out, depth + 1);
                    write_str(k, out);
                    out.push_str(": ");
                    go(x, depth + 1, out);
                }
                pad(out, depth);
                out.push('}');
            }
            other => stringify(other, out),
        }
    }
    go(v, 0, out)
}

fn ser(v: &JVal, depth: usize, path: &str, out: &mut String) -> Result<()> {
    match v {
        JVal::Null => out.push_str("null"),
        JVal::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        JVal::Num(n) => {
            if !n.is_finite() || n.fract() != 0.0 || n.abs() > MAX_SAFE {
                bail!("{path}: number is not a safe integer");
            }
            // -0 prints as 0
            out.push_str(&format!("{}", if *n == 0.0 { 0 } else { *n as i64 }));
        }
        JVal::Str(s) => write_str(s, out),
        JVal::Arr(a) => {
            if depth > MAX_DEPTH {
                bail!("{path}: nested deeper than {MAX_DEPTH}");
            }
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                ser(x, depth + 1, &format!("{path}[{i}]"), out)?;
            }
            out.push(']');
        }
        JVal::Obj(m) => {
            if depth > MAX_DEPTH {
                bail!("{path}: nested deeper than {MAX_DEPTH}");
            }
            let mut members: Vec<&(Vec<u16>, JVal)> = m.iter().collect();
            // ascending by UTF-16 code unit, like Array.prototype.sort on strings
            members.sort_by(|a, b| a.0.cmp(&b.0));
            out.push('{');
            for (i, (k, x)) in members.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_str(k, out);
                out.push(':');
                ser(x, depth + 1, &format!("{path}.{}", String::from_utf16_lossy(k)), out)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

/// Canonical JSON of `v` (rules v1). Errors on fractions, unsafe integers and too-deep nesting.
pub fn canonical(v: &JVal) -> Result<String> {
    let mut out = String::new();
    ser(v, 0, "$", &mut out)?;
    Ok(out)
}

/// Canonical JSON of JSON text.
pub fn canonical_text(json: &str) -> Result<String> {
    canonical(&parse(json)?)
}

// ------------------------------------------------------------------------------------------------
// Signatures: ECDSA P-256 / SHA-256, DER, standard padded base64, over utf8(domain) || 0x00 || payload

fn valid_domain(d: &str) -> bool {
    !d.is_empty() && d.bytes().all(|b| (0x21..=0x7e).contains(&b))
}

fn signed_message(domain: &str, payload: &[u8]) -> Vec<u8> {
    let mut m = Vec::with_capacity(domain.len() + 1 + payload.len());
    m.extend_from_slice(domain.as_bytes());
    m.push(0);
    m.extend_from_slice(payload);
    m
}

/// Base64 DER signature of `payload` under `domain`.
pub fn sign_domain(domain: &str, payload: &[u8], key: &EcdsaKeyPair) -> Result<String> {
    if !valid_domain(domain) {
        bail!("signDomain: domain must be non-empty printable ASCII (0x21-0x7E)");
    }
    let rng = ring::rand::SystemRandom::new();
    let sig = key.sign(&rng, &signed_message(domain, payload)).map_err(|_| anyhow!("signing failed"))?;
    Ok(base64::engine::general_purpose::STANDARD.encode(sig.as_ref()))
}

/// Checks a [`sign_domain`] signature against an uncompressed P-256 point (65 bytes). Never panics.
pub fn verify_domain(domain: &str, payload: &[u8], sig_b64: &str, public_point: &[u8]) -> bool {
    if !valid_domain(domain) || public_point.len() != 65 || public_point[0] != 4 {
        return false;
    }
    let Ok(sig) = base64::engine::general_purpose::STANDARD.decode(sig_b64) else { return false };
    if sig.is_empty() {
        return false;
    }
    UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_ASN1, public_point)
        .verify(&signed_message(domain, payload), &sig)
        .is_ok()
}

/// The uncompressed public point of a key pair.
pub fn public_point(key: &EcdsaKeyPair) -> &[u8] {
    key.public_key().as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_order_and_escapes() {
        assert_eq!(canonical_text(r#"{"b":1,"a":[{"d":2,"c":"é\n"}]}"#).unwrap(), "{\"a\":[{\"c\":\"é\\n\",\"d\":2}],\"b\":1}");
        // U+1F600 (D83D DE00) sorts before U+FF5E
        assert_eq!(canonical_text("{\"～\":1,\"😀\":2}").unwrap(), "{\"😀\":2,\"～\":1}");
        assert_eq!(canonical_text(r#"{"s":"\ud800x\udc00"}"#).unwrap(), r#"{"s":"\ud800x\udc00"}"#);
        assert_eq!(canonical_text("-0").unwrap(), "0");
        assert_eq!(canonical_text("1.0").unwrap(), "1");
        assert!(canonical_text("1.5").is_err());
        assert!(canonical_text("9007199254740992").is_err());
    }
}
