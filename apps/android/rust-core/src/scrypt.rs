//! scrypt (RFC 7914), for the link password records the Node hub checks with crypto.scrypt.
//! Replaces engine/.../util/Scrypt.java (N = 2^15 took seconds in Java on the phone).

use hmac::{Hmac, Mac};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

/// PBKDF2-HMAC-SHA256 with one iteration.
fn pbkdf2(password: &[u8], salt: &[u8], len: usize) -> Vec<u8> {
    let base = HmacSha256::new_from_slice(password).expect("hmac takes any key length");
    let mut out = Vec::with_capacity(len + 32);
    let mut i: u32 = 1;
    while out.len() < len {
        let mut mac = base.clone();
        mac.update(salt);
        mac.update(&i.to_be_bytes());
        out.extend_from_slice(&mac.finalize().into_bytes());
        i += 1;
    }
    out.truncate(len);
    out
}

fn salsa20_8(b: &mut [u32; 16]) {
    let mut x = *b;
    for _ in 0..4 {
        macro_rules! q {
            ($a:expr, $b:expr, $c:expr, $d:expr) => {
                x[$b] ^= x[$a].wrapping_add(x[$d]).rotate_left(7);
                x[$c] ^= x[$b].wrapping_add(x[$a]).rotate_left(9);
                x[$d] ^= x[$c].wrapping_add(x[$b]).rotate_left(13);
                x[$a] ^= x[$d].wrapping_add(x[$c]).rotate_left(18);
            };
        }
        q!(0, 4, 8, 12);
        q!(5, 9, 13, 1);
        q!(10, 14, 2, 6);
        q!(15, 3, 7, 11);
        q!(0, 1, 2, 3);
        q!(5, 6, 7, 4);
        q!(10, 11, 8, 9);
        q!(15, 12, 13, 14);
    }
    for i in 0..16 {
        b[i] = b[i].wrapping_add(x[i]);
    }
}

/// BlockMix on `x` (32*r words) using `y` as scratch; the result is left in `x`.
fn block_mix(x: &mut [u32], y: &mut [u32], r: usize) {
    let mut t = [0u32; 16];
    t.copy_from_slice(&x[(2 * r - 1) * 16..2 * r * 16]);
    for i in 0..2 * r {
        for k in 0..16 {
            t[k] ^= x[i * 16 + k];
        }
        salsa20_8(&mut t);
        // even blocks first, odd blocks after
        let dst = if i % 2 == 0 { i / 2 } else { r + i / 2 };
        y[dst * 16..dst * 16 + 16].copy_from_slice(&t);
    }
    x.copy_from_slice(&y[..32 * r]);
}

fn ro_mix(block: &mut [u8], r: usize, n: usize) {
    let words = 32 * r;
    let mut x: Vec<u32> = block.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
    let mut v = vec![0u32; words * n];
    let mut y = vec![0u32; words];
    for i in 0..n {
        v[i * words..(i + 1) * words].copy_from_slice(&x);
        block_mix(&mut x, &mut y, r);
    }
    for _ in 0..n {
        let j = (x[(2 * r - 1) * 16] as usize) & (n - 1);
        for k in 0..words {
            x[k] ^= v[j * words + k];
        }
        block_mix(&mut x, &mut y, r);
    }
    for (c, w) in block.chunks_exact_mut(4).zip(&x) {
        c.copy_from_slice(&w.to_le_bytes());
    }
}

pub fn derive(password: &[u8], salt: &[u8], n: u32, r: u32, p: u32, dk_len: usize) -> Result<Vec<u8>, &'static str> {
    if n < 2 || !n.is_power_of_two() || r == 0 || p == 0 {
        return Err("bad scrypt parameters");
    }
    // the same 128 * r * N bytes the Java did, refused beyond 256 MiB
    if 128usize.saturating_mul(r as usize).saturating_mul(n as usize) > 256 << 20 {
        return Err("scrypt needs too much memory");
    }
    let (r, n, p) = (r as usize, n as usize, p as usize);
    let mut b = pbkdf2(password, salt, p * 128 * r);
    for i in 0..p {
        ro_mix(&mut b[i * 128 * r..(i + 1) * 128 * r], r, n);
    }
    Ok(pbkdf2(password, &b, dk_len))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    #[test]
    fn rfc7914_vectors() {
        assert_eq!(
            hex(&derive(b"", b"", 16, 1, 1, 64).unwrap()),
            "77d6576238657b203b19ca42c18a0497f16b4844e3074ae8dfdffa3fede21442fcd0069ded0948f8326a753a0fc81f17e8d3e0fb2e0d3628cf35e20c38d18906"
        );
        assert_eq!(
            hex(&derive(b"password", b"NaCl", 1024, 8, 16, 64).unwrap()),
            "fdbabe1c9d3472007856e7190d01e9fe7c6ad7cbc8237830e77376634b3731622eaf30d92e22a3886ff109279d9830dac727afb94a83ee6d8360cbdfa2cc0640"
        );
        assert!(derive(b"x", b"y", 3, 1, 1, 32).is_err());
    }
}
