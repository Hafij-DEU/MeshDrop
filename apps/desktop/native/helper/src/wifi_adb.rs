// meshdrop-helper wifi-adb: reconnects paired wireless-debugging phones whose current port ADB's own
// discovery missed (Linux), until stdin closes. Every 2 s: the GUIDs in adb_known_hosts.pb, the
// Avahi announcements of `_adb-tls-connect._tcp` for them (meshdrop-helper adb-discovery, or
// `adb mdns services`), then `adb connect` to a paired phone that is not connected yet. It also
// watches `adb track-devices`. Prints the line "changed" (at most every 80 ms) when adb's device list
// changed or a phone was connected.

use anyhow::Result;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::{self, BufRead, Read, Write};
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

const SERVICE: &str = "_adb-tls-connect._tcp";

pub struct Ann {
    pub name: String,
    pub address: String,
    pub port: i64,
}

fn varint(d: &[u8], at: &mut usize) -> Option<u64> {
    let mut v: u64 = 0;
    for i in 0..10 {
        let b = *d.get(*at)?;
        *at += 1;
        v |= ((b & 0x7f) as u64) << (7 * i);
        if b < 0x80 {
            return Some(v);
        }
    }
    None
}

/// Field 1 (length-delimited) of a protobuf message; None when it is broken.
fn field1(d: &[u8]) -> Option<Vec<&[u8]>> {
    let (mut at, mut out) = (0, Vec::new());
    while at < d.len() {
        let tag = varint(d, &mut at)?;
        if !(8..=0xffff_ffff).contains(&tag) {
            return None;
        }
        match tag % 8 {
            0 => {
                varint(d, &mut at)?;
            }
            1 => at += 8,
            2 => {
                let len = varint(d, &mut at)? as usize;
                let end = at.checked_add(len)?;
                if end > d.len() {
                    return None;
                }
                if tag == 10 {
                    out.push(&d[at..end]);
                }
                at = end;
            }
            5 => at += 4,
            _ => return None,
        }
        if at > d.len() {
            return None;
        }
    }
    Some(out)
}

fn guid_ok(g: &str) -> bool {
    g.len() >= 5 && g.len() <= 63 && g.starts_with("adb-") && g[4..].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// AdbKnownHosts.host_infos and HostInfo.guid are both protobuf field 1.
pub fn known_guids(d: &[u8]) -> HashSet<String> {
    if d.len() > 1024 * 1024 {
        return HashSet::new();
    }
    let mut out = HashSet::new();
    let Some(hosts) = field1(d) else { return out };
    for h in hosts {
        let Some(fields) = field1(h) else { return HashSet::new() };
        for f in fields {
            if let Ok(g) = std::str::from_utf8(f) {
                if guid_ok(g) {
                    out.insert(g.to_string());
                }
            }
        }
    }
    out
}

fn paired_guid(advertised: &str, paired: &HashSet<String>) -> Option<String> {
    let n = advertised.strip_suffix('.').unwrap_or(advertised);
    let n = n.strip_suffix("._adb-tls-connect._tcp").unwrap_or(n);
    if paired.contains(n) {
        return Some(n.to_string());
    }
    // modern Android advertises a random suffix alongside the paired GUID
    let (base, suf) = n.rsplit_once('-')?;
    let ok = (1..=16).contains(&suf.len()) && suf.bytes().all(|b| b.is_ascii_alphanumeric()) && base.starts_with("adb-");
    (ok && paired.contains(base)).then(|| base.to_string())
}

fn local(addr: &str) -> bool {
    let Ok(ip) = addr.parse::<Ipv4Addr>() else { return false };
    let [a, b, ..] = ip.octets();
    a == 10 || (a == 172 && (16..=31).contains(&b)) || (a == 192 && b == 168) || (a == 169 && b == 254) || (a == 100 && (64..=127).contains(&b))
}

/// For each paired phone not yet connected: the endpoints to try, in order.
pub fn plan(anns: &[Ann], paired: &HashSet<String>, active: &HashSet<String>) -> Vec<Vec<String>> {
    let connected: HashSet<Option<String>> = active.iter().map(|s| paired_guid(s, paired)).collect();
    let mut by: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for a in anns {
        let Some(g) = paired_guid(&a.name, paired) else { continue };
        if connected.contains(&Some(g.clone())) || !local(&a.address) || !(1..=65535).contains(&a.port) {
            continue;
        }
        by.entry(g).or_default().insert(format!("{}:{}", a.address, a.port));
    }
    by.into_values().filter(|e| !e.iter().any(|x| active.contains(x))).map(|e| e.into_iter().collect()).collect()
}

fn run_cmd(bin: &str, args: &[&str], input: Option<&str>) -> Option<String> {
    let mut c = Command::new(bin)
        .args(args)
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    if let (Some(i), Some(mut si)) = (input, c.stdin.take()) {
        let _ = si.write_all(i.as_bytes());
    }
    let mut o = c.stdout.take()?;
    let t = thread::spawn(move || {
        let mut s = String::new();
        let _ = o.read_to_string(&mut s);
        s
    });
    let t0 = Instant::now();
    loop {
        match c.try_wait() {
            Ok(Some(s)) => return s.success().then(|| t.join().unwrap_or_default()),
            Ok(None) if t0.elapsed() < Duration::from_secs(6) => thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = c.kill();
                let _ = c.wait();
                return None;
            }
        }
    }
}

fn discover(paired: &HashSet<String>) -> Vec<Ann> {
    let list = serde_json::to_string(&paired.iter().collect::<Vec<_>>()).unwrap();
    let me = std::env::current_exe().ok();
    let from_avahi: Vec<Ann> = me
        .and_then(|exe| run_cmd(&exe.to_string_lossy(), &["adb-discovery"], Some(&list)))
        .and_then(|o| serde_json::from_str::<Value>(&o).ok())
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|e| {
            Some(Ann { name: e.get("name")?.as_str()?.into(), address: e.get("address")?.as_str()?.into(), port: e.get("port")?.as_i64()? })
        })
        .collect();
    if !from_avahi.is_empty() {
        return from_avahi;
    }
    run_cmd("adb", &["mdns", "services"], None)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            let (name, kind, ep) = (w.next()?, w.next()?, w.next()?);
            if kind.trim_end_matches('.') != SERVICE {
                return None;
            }
            let (addr, port) = ep.rsplit_once(':')?;
            addr.parse::<Ipv4Addr>().ok()?;
            Some(Ann { name: name.into(), address: addr.into(), port: port.parse().ok()? })
        })
        .collect()
}

fn active() -> HashSet<String> {
    run_cmd("adb", &["devices", "-l"], None)
        .unwrap_or_default()
        .lines()
        .filter_map(|r| {
            let mut w = r.split_whitespace();
            let (s, st) = (w.next()?, w.next()?);
            (st == "device").then(|| s.to_string())
        })
        .collect()
}

fn known_hosts() -> PathBuf {
    std::env::var_os("ANDROID_USER_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".android"))
        .join("adb_known_hosts.pb")
}

/// One reconnect pass; true when a phone got connected.
fn pass(stop: &AtomicBool) -> bool {
    let paired = std::fs::read(known_hosts()).map(|d| known_guids(&d)).unwrap_or_default();
    if paired.is_empty() || stop.load(Ordering::Relaxed) {
        return false;
    }
    let anns = discover(&paired);
    if anns.is_empty() || stop.load(Ordering::Relaxed) {
        return false;
    }
    let mut connected = false;
    for alts in plan(&anns, &paired, &active()) {
        for ep in alts {
            if stop.load(Ordering::Relaxed) {
                return false;
            }
            let reply = run_cmd("adb", &["connect", &ep], None).unwrap_or_default();
            if reply.lines().any(|l| l.starts_with("connected to ") || l.starts_with("already connected to ")) {
                connected = true;
                break;
            }
        }
    }
    connected
}

pub fn run() -> Result<()> {
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel::<()>();
    // stdin closed: MeshDrop is gone
    {
        let stop = stop.clone();
        thread::spawn(move || {
            for l in io::stdin().lock().lines() {
                if l.is_err() {
                    break;
                }
            }
            stop.store(true, Ordering::Relaxed);
            std::process::exit(0);
        });
    }
    // adb's device list, followed live (restarted after 2 s when adb goes away)
    {
        let (tx, stop) = (tx.clone(), stop.clone());
        thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                if let Ok(mut c) = Command::new("adb").args(["track-devices", "-l"]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn() {
                    let mut out = c.stdout.take().unwrap();
                    let mut buf = [0u8; 4096];
                    while let Ok(n) = out.read(&mut buf) {
                        if n == 0 {
                            break;
                        }
                        let _ = tx.send(());
                    }
                    let _ = c.wait();
                }
                thread::sleep(Duration::from_secs(2));
            }
        });
    }
    // the "changed" line, at most every 80 ms
    thread::spawn(move || {
        while rx.recv().is_ok() {
            thread::sleep(Duration::from_millis(80));
            while rx.try_recv().is_ok() {}
            let mut o = io::stdout();
            if writeln!(o, "changed").is_err() || o.flush().is_err() {
                std::process::exit(0);
            }
        }
    });
    loop {
        // no overlapping checks; a missing network or ADB service gets retried on the next pass
        if pass(&stop) {
            let _ = tx.send(());
        }
        thread::sleep(Duration::from_secs(2));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_reconnects() {
        let paired: HashSet<String> = ["adb-ABC123".to_string()].into();
        let anns = vec![
            Ann { name: "adb-ABC123-xYz9._adb-tls-connect._tcp".into(), address: "192.168.1.5".into(), port: 37000 },
            Ann { name: "adb-OTHER".into(), address: "192.168.1.6".into(), port: 1 },
            Ann { name: "adb-ABC123".into(), address: "8.8.8.8".into(), port: 5555 },
        ];
        assert_eq!(plan(&anns, &paired, &HashSet::new()), vec![vec!["192.168.1.5:37000".to_string()]]);
        let active: HashSet<String> = ["adb-ABC123-xYz9._adb-tls-connect._tcp".to_string()].into();
        assert!(plan(&anns, &paired, &active).is_empty());
    }

    #[test]
    fn reads_known_hosts() {
        // host_infos { guid: "adb-ABC" }
        let guid = b"adb-ABC";
        let mut host = vec![10, guid.len() as u8];
        host.extend_from_slice(guid);
        let mut d = vec![10, host.len() as u8];
        d.extend_from_slice(&host);
        assert!(known_guids(&d).contains("adb-ABC"));
        assert!(known_guids(&[0xff]).is_empty());
    }
}
