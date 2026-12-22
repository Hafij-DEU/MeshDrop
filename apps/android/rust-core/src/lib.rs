// The engine's JNI entries (RustCore.call and RustCore.listen) come from this crate.
extern crate meshdrop_core;

mod media;
mod pdf;
mod scrypt;

use jni::objects::{JByteArray, JClass, JString};
use jni::sys::jint as JInt;
use jni::sys::{jint, jlong, jstring};
use jni::JNIEnv;
use md5::{Digest, Md5};
use sha2::Sha256;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::net::{SocketAddrV4, UdpSocket};
use std::os::fd::FromRawFd;
use std::time::{Duration, Instant};

const BUF_SIZE: usize = 1024 * 1024; // 1 MiB native streaming buffer (zero JVM GC pressure)

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn sha256_reader<R: Read>(mut reader: R) -> std::io::Result<String> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; BUF_SIZE];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex_lower(&hasher.finalize()))
}

fn hash_both_reader<R: Read>(mut reader: R) -> std::io::Result<(String, String, u64)> {
    let mut sha = Sha256::new();
    let mut md5 = Md5::new();
    let mut buf = vec![0u8; BUF_SIZE];
    let mut total: u64 = 0;
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        sha.update(&buf[..n]);
        md5.update(&buf[..n]);
        total += n as u64;
    }
    Ok((hex_lower(&sha.finalize()), hex_lower(&md5.finalize()), total))
}

fn to_jstring(env: &mut JNIEnv, s: &str) -> jstring {
    env.new_string(s)
        .map(|js| js.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

/// Returns JSON describing the active Rust native engine (arch, version, buffer size).
#[no_mangle]
pub extern "system" fn Java_io_github_hafijbge_meshdrop_NativeEngine_nativeInfo(
    mut env: JNIEnv,
    _class: JClass,
) -> jstring {
    let arch = std::env::consts::ARCH;
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let json = format!(
        r#"{{"engine":"rust","version":"0.1.0","arch":"{}","threads":{},"sha256":true,"md5":true,"udpDiscovery":true}}"#,
        arch, cpus
    );
    to_jstring(&mut env, &json)
}

/// Computes lowercase hex SHA-256 of a filesystem path using a 1 MiB native Rust buffer.
#[no_mangle]
pub extern "system" fn Java_io_github_hafijbge_meshdrop_NativeEngine_nativeSha256File(
    mut env: JNIEnv,
    _class: JClass,
    path: JString,
) -> jstring {
    let p: String = match env.get_string(&path) {
        Ok(s) => s.into(),
        Err(_) => return std::ptr::null_mut(),
    };
    match File::open(&p).and_then(sha256_reader) {
        Ok(hex) => to_jstring(&mut env, &hex),
        Err(_) => std::ptr::null_mut(),
    }
}

/// Single-pass simultaneous SHA-256 + MD5 + byte count for a filesystem path.
/// Returns "sha256|md5|bytes" (or null on I/O error).
#[no_mangle]
pub extern "system" fn Java_io_github_hafijbge_meshdrop_NativeEngine_nativeHashFileBoth(
    mut env: JNIEnv,
    _class: JClass,
    path: JString,
) -> jstring {
    let p: String = match env.get_string(&path) {
        Ok(s) => s.into(),
        Err(_) => return std::ptr::null_mut(),
    };
    match File::open(&p).and_then(hash_both_reader) {
        Ok((sha, md5, total)) => to_jstring(&mut env, &format!("{}|{}|{}", sha, md5, total)),
        Err(_) => std::ptr::null_mut(),
    }
}

/// Single-pass simultaneous SHA-256 + MD5 + byte count from a duplicated Android POSIX fd
/// (from ParcelFileDescriptor.detachFd() so Android content:// URIs hash at full native speed).
#[no_mangle]
pub extern "system" fn Java_io_github_hafijbge_meshdrop_NativeEngine_nativeHashFdBoth(
    mut env: JNIEnv,
    _class: JClass,
    fd: jint,
) -> jstring {
    if fd < 0 {
        return std::ptr::null_mut();
    }
    // SAFETY: Caller passes a detached fd owned exclusively by this call; File closes it on drop.
    let mut file = unsafe { File::from_raw_fd(fd) };
    let _ = file.seek(SeekFrom::Start(0));
    match hash_both_reader(file) {
        Ok((sha, md5, total)) => to_jstring(&mut env, &format!("{}|{}|{}", sha, md5, total)),
        Err(_) => std::ptr::null_mut(),
    }
}

/// Native Rust UDP broadcast discovery helper.
/// Sends `query` to 255.255.255.255:`port`, collects replies starting with `replyPrefix`
/// until `timeoutMs`, and returns newline-delimited "ip|payload" lines.
#[no_mangle]
pub extern "system" fn Java_io_github_hafijbge_meshdrop_NativeEngine_nativeUdpDiscover(
    mut env: JNIEnv,
    _class: JClass,
    port: jint,
    query: JString,
    reply_prefix: JString,
    timeout_ms: jlong,
) -> jstring {
    let q: String = match env.get_string(&query) {
        Ok(s) => s.into(),
        Err(_) => return to_jstring(&mut env, ""),
    };
    let prefix: String = match env.get_string(&reply_prefix) {
        Ok(s) => s.into(),
        Err(_) => String::new(),
    };
    let sock = match UdpSocket::bind("0.0.0.0:0") {
        Ok(s) => s,
        Err(_) => return to_jstring(&mut env, ""),
    };
    let _ = sock.set_broadcast(true);
    let _ = sock.set_read_timeout(Some(Duration::from_millis(200)));
    let target = SocketAddrV4::new(std::net::Ipv4Addr::BROADCAST, port as u16);
    let _ = sock.send_to(q.as_bytes(), target);

    let deadline = Instant::now() + Duration::from_millis(timeout_ms.clamp(200, 5000) as u64);
    let mut buf = [0u8; 512];
    let mut seen = std::collections::BTreeMap::<String, String>::new();
    while Instant::now() < deadline {
        match sock.recv_from(&mut buf) {
            Ok((n, src)) => {
                if let Ok(text) = std::str::from_utf8(&buf[..n]) {
                    let trimmed = text.trim();
                    if prefix.is_empty() || trimmed.starts_with(&prefix) {
                        seen.insert(src.ip().to_string(), trimmed.to_string());
                    }
                }
            }
            Err(_) => continue,
        }
    }
    let out: Vec<String> = seen
        .into_iter()
        .map(|(ip, payload)| format!("{}|{}", ip, payload))
        .collect();
    to_jstring(&mut env, &out.join("\n"))
}

/// A JPEG photo as a one-page PDF (rust-core/src/pdf.rs). Null when it is not a usable JPEG.
#[no_mangle]
pub extern "system" fn Java_io_github_hafijbge_meshdrop_NativeEngine_nativeJpegToPdf<'l>(
    env: JNIEnv<'l>,
    _class: JClass<'l>,
    jpeg: JByteArray<'l>,
) -> JByteArray<'l> {
    let null = || unsafe { JByteArray::from_raw(std::ptr::null_mut()) };
    let Ok(bytes) = env.convert_byte_array(&jpeg) else { return null() };
    match pdf::from_jpeg(&bytes) {
        Ok(out) => env.byte_array_from_slice(&out).unwrap_or_else(|_| null()),
        Err(_) => null(),
    }
}

/// scrypt (rust-core/src/scrypt.rs). Null on bad parameters.
#[no_mangle]
pub extern "system" fn Java_io_github_hafijbge_meshdrop_NativeEngine_nativeScrypt<'l>(
    env: JNIEnv<'l>,
    _class: JClass<'l>,
    password: JByteArray<'l>,
    salt: JByteArray<'l>,
    n: JInt,
    r: JInt,
    p: JInt,
    dk_len: JInt,
) -> JByteArray<'l> {
    let null = || unsafe { JByteArray::from_raw(std::ptr::null_mut()) };
    let (Ok(pw), Ok(salt)) = (env.convert_byte_array(&password), env.convert_byte_array(&salt)) else { return null() };
    if n <= 0 || r <= 0 || p <= 0 || !(1..=1024).contains(&dk_len) {
        return null();
    }
    match scrypt::derive(&pw, &salt, n as u32, r as u32, p as u32, dk_len as usize) {
        Ok(out) => env.byte_array_from_slice(&out).unwrap_or_else(|_| null()),
        Err(_) => null(),
    }
}
