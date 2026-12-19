// meshdrop-helper adpcm-send / adpcm-encode: PC sound to a phone as stereo IMA-ADPCM (4:1, no codec
// delay). Both read s16le 48 kHz stereo PCM on stdin.
//
//   adpcm-send HOST PORT [--qos]  self-synced 5 ms UDP packets:
//                                 [predL:i16le, idxL:u8, predR:i16le, idxR:u8, 240 ADPCM bytes] = 246 bytes
//                                 (~394 kbps). --qos marks them DSCP 46 (Wi-Fi WMM voice).
//                                 Prints the bytes sent each second as one line on stdout.
//   adpcm-encode                  ADPCM bytes on stdout (1 byte a frame: low nibble L, high nibble R).

use anyhow::{bail, Context, Result};
use std::io::{self, Read, Write};
use std::net::{IpAddr, UdpSocket};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

const INDEX_TABLE: [i32; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];
const STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66, 73, 80, 88, 97, 107, 118, 130,
    143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449, 494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282,
    1411, 1552, 1707, 1878, 2066, 2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630,
    9493, 10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

/// One channel's encoder state.
#[derive(Default, Clone, Copy)]
pub struct Channel {
    pub pred: i32,
    pub idx: i32,
}

impl Channel {
    pub fn encode(&mut self, sample: i16) -> u8 {
        let mut step = STEP_TABLE[self.idx as usize];
        let mut diff = sample as i32 - self.pred;
        let mut code = 0u8;
        if diff < 0 {
            code = 8;
            diff = -diff;
        }
        let mut delta = step >> 3;
        if diff >= step {
            code |= 4;
            diff -= step;
            delta += step;
        }
        step >>= 1;
        if diff >= step {
            code |= 2;
            diff -= step;
            delta += step;
        }
        step >>= 1;
        if diff >= step {
            code |= 1;
            delta += step;
        }
        self.pred = if code & 8 != 0 { self.pred - delta } else { self.pred + delta }.clamp(-32768, 32767);
        self.idx = (self.idx + INDEX_TABLE[code as usize]).clamp(0, 88);
        code
    }
}

/// Stereo frames (4 bytes each) to ADPCM bytes.
pub fn encode_frames(pcm: &[u8], l: &mut Channel, r: &mut Channel, out: &mut Vec<u8>) {
    for f in pcm.chunks_exact(4) {
        let a = l.encode(i16::from_le_bytes([f[0], f[1]]));
        let b = r.encode(i16::from_le_bytes([f[2], f[3]]));
        out.push((a & 0x0f) | ((b & 0x0f) << 4));
    }
}

const BLOCK_FRAMES: usize = 240; // 5 ms at 48 kHz
const BLOCK_PCM: usize = BLOCK_FRAMES * 4;

fn send(args: &[String]) -> Result<()> {
    let (Some(host), Some(port)) = (args.first(), args.get(1)) else { bail!("usage: adpcm-send HOST PORT [--qos]") };
    let ip: IpAddr = host.strip_prefix("::ffff:").unwrap_or(host).parse().context("host is not an IP address")?;
    let port: u16 = port.parse().context("bad port")?;
    let sock = UdpSocket::bind(if ip.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" })?;
    if args.iter().any(|a| a == "--qos") {
        // DSCP 46 (EF) in the top 6 bits of the TOS byte: Wi-Fi WMM voice priority
        let tos: libc::c_int = 46 << 2;
        unsafe {
            let p = &tos as *const _ as *const libc::c_void;
            let n = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
            if ip.is_ipv4() {
                libc::setsockopt(sock.as_raw_fd(), libc::IPPROTO_IP, libc::IP_TOS, p, n);
            } else {
                libc::setsockopt(sock.as_raw_fd(), libc::IPPROTO_IPV6, libc::IPV6_TCLASS, p, n);
            }
        }
    }
    sock.connect((ip, port))?;
    let sent = Arc::new(AtomicU64::new(0));
    {
        let sent = sent.clone();
        thread::spawn(move || loop {
            thread::sleep(Duration::from_secs(1));
            let mut o = io::stdout();
            if writeln!(o, "{}", sent.swap(0, Ordering::Relaxed)).is_err() || o.flush().is_err() {
                return;
            }
        });
    }
    let (mut l, mut r) = (Channel::default(), Channel::default());
    let mut stdin = io::stdin().lock();
    let mut block = [0u8; BLOCK_PCM];
    let mut pkt = Vec::with_capacity(6 + BLOCK_FRAMES);
    loop {
        if let Err(e) = stdin.read_exact(&mut block) {
            if e.kind() == io::ErrorKind::UnexpectedEof {
                return Ok(());
            }
            return Err(e.into());
        }
        pkt.clear();
        pkt.extend_from_slice(&(l.pred as i16).to_le_bytes());
        pkt.push(l.idx as u8);
        pkt.extend_from_slice(&(r.pred as i16).to_le_bytes());
        pkt.push(r.idx as u8);
        encode_frames(&block, &mut l, &mut r, &mut pkt);
        // a full socket buffer or an unreachable phone loses this packet only
        if sock.send(&pkt).is_ok() {
            sent.fetch_add(pkt.len() as u64, Ordering::Relaxed);
        }
    }
}

fn encode() -> Result<()> {
    let (mut l, mut r) = (Channel::default(), Channel::default());
    let mut stdin = io::stdin().lock();
    let mut stdout = io::stdout().lock();
    let mut buf = vec![0u8; 4096];
    let mut carry: Vec<u8> = Vec::new();
    let mut out = Vec::with_capacity(1024);
    loop {
        let n = stdin.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        carry.extend_from_slice(&buf[..n]);
        let whole = carry.len() - carry.len() % 4;
        out.clear();
        encode_frames(&carry[..whole], &mut l, &mut r, &mut out);
        carry.drain(..whole);
        if !out.is_empty() {
            stdout.write_all(&out)?;
            stdout.flush()?;
        }
    }
}

pub fn run_send(args: &[String]) -> Result<()> {
    send(args)
}

pub fn run_encode() -> Result<()> {
    encode()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_a_sine() {
        let (mut c, mut pred_err) = (Channel::default(), 0i64);
        for i in 0..4800 {
            let s = ((i as f64 * 0.05).sin() * 12000.0) as i16;
            c.encode(s);
            if i > 200 {
                pred_err = pred_err.max((c.pred - s as i32).abs() as i64);
            }
        }
        assert!(pred_err < 1500, "predictor follows the signal ({pred_err})");
    }
}
