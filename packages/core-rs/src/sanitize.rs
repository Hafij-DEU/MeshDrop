//! The filesystem trust boundary of `sanitize.ts`: an untrusted relative path from a remote manifest
//! becomes a clean '/'-joined path that cannot escape the directory it is joined onto.
//! Input is UTF-16 (from [`crate::canonical::JVal`]) so lone surrogates are handled like JavaScript.

use anyhow::{bail, Result};

const MAX_PATH_SEGMENTS: usize = 32;
const MAX_SEGMENT_BYTES: usize = 240;
const MAX_EXT_BYTES: usize = 16;
const MAX_PATH_BYTES: usize = 3072;

/// Longest prefix of `s` within `max` UTF-8 bytes, cut on a code-point boundary.
fn cut_bytes(s: &str, max: usize) -> &str {
    let mut end = 0;
    for (i, ch) in s.char_indices() {
        if i + ch.len_utf8() > max {
            break;
        }
        end = i + ch.len_utf8();
    }
    &s[..end]
}

fn limit_segment(seg: String) -> String {
    if seg.len() <= MAX_SEGMENT_BYTES {
        return seg;
    }
    if let Some(dot) = seg.rfind('.').filter(|d| *d > 0) {
        let ext = &seg[dot..];
        if ext.len() <= MAX_EXT_BYTES {
            return format!("{}{ext}", cut_bytes(&seg[..dot], MAX_SEGMENT_BYTES - ext.len()));
        }
    }
    cut_bytes(&seg, MAX_SEGMENT_BYTES).to_string()
}

fn reserved_stem(stem: &str) -> bool {
    let s = stem.to_ascii_lowercase();
    matches!(s.as_str(), "con" | "prn" | "aux" | "nul")
        || ((s.starts_with("com") || s.starts_with("lpt")) && s.len() == 4 && matches!(s.as_bytes()[3], b'1'..=b'9'))
}

/// `safeRelPath`: errors with the same messages for NUL, absolute, drive-letter, traversal,
/// too-deep and too-long paths.
pub fn safe_rel_path(p: &[u16]) -> Result<String> {
    if p.contains(&0) {
        bail!("path contains NUL");
    }
    if p.first().is_some_and(|c| *c == b'/' as u16 || *c == b'\\' as u16) {
        bail!("absolute path");
    }
    let letter = p.first().is_some_and(|c| *c < 0x80 && (*c as u8).is_ascii_alphabetic());
    if letter && p.get(1) == Some(&(b':' as u16)) && p.get(2).is_none_or(|c| *c == b'/' as u16 || *c == b'\\' as u16) {
        bail!("drive-letter path");
    }
    let mut segs = Vec::new();
    for raw in p.split(|c| *c == b'/' as u16 || *c == b'\\' as u16) {
        if raw.is_empty() || raw == [b'.' as u16] {
            continue;
        }
        if raw == [b'.' as u16, b'.' as u16] {
            bail!("path traversal");
        }
        // bad characters and lone surrogates become '_'
        let mut units = Vec::with_capacity(raw.len());
        let mut i = 0;
        while i < raw.len() {
            let u = raw[i];
            let pair = (0xd800..=0xdbff).contains(&u) && raw.get(i + 1).is_some_and(|n| (0xdc00..=0xdfff).contains(n));
            if pair {
                units.extend_from_slice(&raw[i..i + 2]);
                i += 2;
                continue;
            }
            let bad = u < 0x20 || u == 0x7f || (0xd800..=0xdfff).contains(&u) || [b'<', b'>', b':', b'"', b'|', b'?', b'*'].iter().any(|b| *b as u16 == u);
            units.push(if bad { b'_' as u16 } else { u });
            i += 1;
        }
        let mut seg = String::from_utf16(&units).expect("well-formed after replacement");
        let stem = seg.split('.').next().unwrap_or("");
        if reserved_stem(if cfg!(windows) { stem.trim_end_matches(' ') } else { stem }) {
            seg = format!("_{seg}");
        }
        seg = limit_segment(seg);
        // Windows drops dots and spaces at the end of a name: "a." would land on "a", ".. " on ".."
        if cfg!(windows) && seg.ends_with(['.', ' ']) {
            seg.pop();
            seg.push('_');
        }
        segs.push(seg);
    }
    if segs.len() > MAX_PATH_SEGMENTS {
        bail!("path too deep");
    }
    let rel = segs.join("/");
    if rel.len() > MAX_PATH_BYTES {
        bail!("path too long");
    }
    Ok(rel)
}

/// (stem, ext): ".bashrc" has no extension.
pub fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(d) if d > 0 => (&name[..d], &name[d..]),
        _ => (name, ""),
    }
}

/// `name`, or `stem (n).ext` for the smallest n >= 1 that does not exist in `dir`.
pub fn unique_name(dir: &std::path::Path, name: &str) -> std::io::Result<String> {
    unique_by(name, |c| match std::fs::symlink_metadata(dir.join(c)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
        Ok(_) => Ok(true),
    })
}

/// The same for any place that can tell whether a name is `taken`.
pub fn unique_by(name: &str, mut taken: impl FnMut(&str) -> std::io::Result<bool>) -> std::io::Result<String> {
    let (stem, ext) = split_ext(name);
    for n in 0u64.. {
        let c = if n == 0 { name.to_string() } else { format!("{stem} ({n}){ext}") };
        if !taken(&c)? {
            return Ok(c);
        }
    }
    unreachable!()
}
