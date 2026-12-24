// meshdrop-helper netman: No Wi-Fi on the PC, through NetworkManager (nmcli).
//
//   netman devices                     the parsed `nmcli device show` list, as JSON
//   netman wifi                        {"device","network"} or null
//   netman host                        starts a hotspot: {"ssid","psk","concurrent"?}
//   netman join <ssid> <user> [--data] joins a phone's hotspot; the password is the first stdin line
//   netman stop                        ends a hosted or joined hotspot
//   netman guard                       the tether guard, until stdin closes: every 10 s, a phone
//                                      hotspot MeshDrop joined gets no default route and no DNS.
//                                      Prints {"guarded":[...]} on each change; the stdin line "off"
//                                      puts the guarded links back and exits.
//
// Errors go to stderr as one line and exit 1. Messages are the ones the app shows.

use anyhow::{anyhow, bail, Result};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

pub const HOTSPOT_PROFILE: &str = "MeshDrop hotspot";
pub const JOIN_PROFILE: &str = "MeshDrop join";
const VIRTUAL_AP_IFACE: &str = "meshdrop-ap0";
const DEVICE_SHOW_ARGS: &[&str] =
    &["-t", "-m", "multiline", "-f", "GENERAL.DEVICE,GENERAL.TYPE,GENERAL.STATE,GENERAL.CONNECTION,GENERAL.METERED,GENERAL.DRIVER", "device", "show"];
const NO_ROUTE: &[&str] =
    &["ipv4.never-default", "yes", "ipv6.never-default", "yes", "ipv4.ignore-auto-dns", "yes", "ipv6.ignore-auto-dns", "yes"];

/// Runs a command (LC_ALL=C, 60 s at most) and returns its stdout; the error is its stderr.
fn run(cmd: &str, args: &[&str]) -> Result<String> {
    let mut child = Command::new(cmd)
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| anyhow!("spawn {cmd} ENOENT: {e}"))?;
    let mut out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    let to = thread::spawn(move || {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        s
    });
    let te = thread::spawn(move || {
        let mut s = String::new();
        let _ = err.read_to_string(&mut s);
        s
    });
    let t0 = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break Some(s);
        }
        if t0.elapsed() > Duration::from_secs(60) {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        thread::sleep(Duration::from_millis(15));
    };
    let stdout = to.join().unwrap_or_default();
    let stderr = te.join().unwrap_or_default();
    match status {
        Some(s) if s.success() => Ok(stdout),
        _ => {
            let e = stderr.trim();
            if e.is_empty() {
                bail!("Command failed: {cmd} {}", args.join(" "))
            }
            bail!("{e}")
        }
    }
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct NmDevice {
    device: String,
    #[serde(rename = "type")]
    kind: String,
    state: i64,
    connection: String,
    metered: String,
    driver: String,
}

/// Parses `nmcli -t -m multiline -f GENERAL.… device show`.
pub fn parse_devices(text: &str) -> Vec<NmDevice> {
    let mut out: Vec<NmDevice> = Vec::new();
    for line in text.lines() {
        let Some((k, v)) = line.split_once(':') else { continue };
        let (k, v) = (k.trim(), v.trim());
        if k == "GENERAL.DEVICE" {
            out.push(NmDevice {
                device: v.into(),
                kind: String::new(),
                state: 0,
                connection: String::new(),
                metered: String::new(),
                driver: String::new(),
            });
        } else if let Some(d) = out.last_mut() {
            match k {
                "GENERAL.TYPE" => d.kind = v.into(),
                // like parseInt: the leading number of "100 (connected)"
                "GENERAL.STATE" => d.state = v.split(|c: char| !c.is_ascii_digit()).next().and_then(|n| n.parse().ok()).unwrap_or(0),
                "GENERAL.CONNECTION" => d.connection = if v == "--" { String::new() } else { v.into() },
                "GENERAL.METERED" => d.metered = v.into(),
                "GENERAL.DRIVER" => d.driver = v.into(),
                _ => {}
            }
        }
    }
    out
}

fn devices() -> Result<Vec<NmDevice>> {
    Ok(parse_devices(&run("nmcli", DEVICE_SHOW_ARGS)?))
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/".into()))
}

/// SSID 1–32 bytes without NUL/CR/LF; WPA2 password 8–63 printable ASCII.
pub fn valid_hotspot(ssid: &str, psk: &str) -> bool {
    !ssid.is_empty()
        && ssid.len() <= 32
        && !ssid.contains(['\0', '\n', '\r'])
        && (8..=63).contains(&psk.len())
        && psk.bytes().all(|b| (0x20..=0x7e).contains(&b))
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::getrandom(&mut b).expect("random");
    b
}

fn new_hotspot() -> (String, String) {
    const ABC: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";
    // rejection sampling keeps every letter equally likely
    let mut psk = String::new();
    while psk.len() < 12 {
        for b in random_bytes::<32>() {
            if (b as usize) < 256 - 256 % ABC.len() && psk.len() < 12 {
                psk.push(ABC[b as usize % ABC.len()] as char);
            }
        }
    }
    let id = random_bytes::<2>();
    (format!("MeshDrop-{:02X}{:02X}", id[0], id[1]), psk)
}

/// Persistent SSID and password, so phones remember the hotspot and reconnect.
fn saved_hotspot() -> (String, String) {
    let store = home().join(".config/meshdrop/hotspot.json");
    if let Ok(v) = fs::read_to_string(&store).map_err(|_| ()).and_then(|t| serde_json::from_str::<Value>(&t).map_err(|_| ())) {
        if let (Some(s), Some(p)) = (v.get("ssid").and_then(Value::as_str), v.get("psk").and_then(Value::as_str)) {
            if valid_hotspot(s, p) {
                return (s.into(), p.into());
            }
        }
    }
    let (ssid, psk) = new_hotspot();
    if let Some(dir) = store.parent() {
        let _ = fs::create_dir_all(dir);
    }
    if fs::write(&store, serde_json::to_string_pretty(&json!({ "ssid": ssid, "psk": psk })).unwrap()).is_ok() {
        let _ = fs::set_permissions(&store, fs::Permissions::from_mode(0o600));
    }
    (ssid, psk)
}

/// Harbor's concurrent hostapd hotspot (`/run/harbor-hotspot`), when it is running.
fn harbor_hotspot() -> Option<(String, String)> {
    let dir = Path::new("/run/harbor-hotspot");
    let rd = |f: &str| fs::read_to_string(dir.join(f)).ok().map(|s| s.trim().to_string());
    let iface = rd("iface")?;
    let pid = rd("hostapd.pid")?;
    if iface.is_empty() || pid.is_empty() || !Path::new(&format!("/proc/{pid}")).exists() || !Path::new(&format!("/sys/class/net/{iface}")).exists() {
        return None;
    }
    let (ssid, psk) = (rd("ssid")?, rd("password")?);
    valid_hotspot(&ssid, &psk).then_some((ssid, psk))
}

fn wifi() -> Result<Option<(String, String)>> {
    let Some(w) = devices()?.into_iter().find(|d| d.kind == "wifi") else { return Ok(None) };
    let ours = w.connection == HOTSPOT_PROFILE || w.connection == JOIN_PROFILE;
    Ok(Some((w.device, if w.state == 100 && !ours { w.connection } else { String::new() })))
}

fn host() -> Result<Value> {
    if let Some((ssid, psk)) = harbor_hotspot() {
        return Ok(json!({ "ssid": ssid, "psk": psk, "concurrent": true }));
    }
    let ctl = home().join(".local/bin/harbor-hotspot-ctl");
    let Some((device, network)) = wifi()? else { bail!("This PC has no Wi-Fi to host a hotspot.") };
    if !network.is_empty() && ctl.exists() {
        match run(&ctl.to_string_lossy(), &["on"]) {
            Ok(_) => {
                if let Some((ssid, psk)) = harbor_hotspot() {
                    return Ok(json!({ "ssid": ssid, "psk": psk, "concurrent": true }));
                }
            }
            Err(e) => {
                let msg = e.to_string();
                let low = msg.to_lowercase();
                if low.contains("setuid root") || low.contains("nonewprivs") || low.contains("not authorized") {
                    bail!("Turn on Hotspot from your top-right Quick Settings menu or Reefora Settings, then toggle Direct Wi-Fi on here.");
                }
                bail!("Could not start concurrent hotspot while keeping \"{network}\" connected: {msg}");
            }
        }
    }
    let (ssid, psk) = saved_hotspot();
    if !network.is_empty() {
        bail!("Turn on Hotspot from your top-right Quick Settings menu or Reefora Settings so your router Wi-Fi stays connected.");
    }
    let _ = run("nmcli", &["connection", "delete", "id", HOTSPOT_PROFILE]);
    run(
        "nmcli",
        &["device", "wifi", "hotspot", "ifname", &device, "con-name", HOTSPOT_PROFILE, "ssid", &ssid, "band", "bg", "password", &psk],
    )?;
    Ok(json!({ "ssid": ssid, "psk": psk }))
}

fn join(ssid: &str, user: &str, psk: &str, no_data: bool) -> Result<()> {
    let _ = run("nmcli", &["connection", "delete", "id", JOIN_PROFILE]);
    let perm = format!("user:{user}");
    let mut add = vec![
        "connection", "add", "type", "wifi", "con-name", JOIN_PROFILE, "ifname", "*", "ssid", ssid,
        "wifi-sec.key-mgmt", "wpa-psk", "wifi-sec.psk-flags", "0", "connection.autoconnect", "no", "connection.permissions", &perm,
    ];
    if no_data {
        add.extend_from_slice(NO_ROUTE);
    }
    run("nmcli", &add)?;
    // the password goes in a 0600 passwd-file, never on a command line
    let dir = std::env::temp_dir().join(format!("meshdrop-nm-{}", random_bytes::<6>().iter().map(|b| format!("{b:02x}")).collect::<String>()));
    let res = (|| -> Result<()> {
        fs::create_dir(&dir)?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        let file = dir.join("secrets");
        let mut f = fs::OpenOptions::new().write(true).create_new(true).mode_0600().open(&file)?;
        writeln!(f, "802-11-wireless-security.psk:{psk}")?;
        drop(f);
        run("nmcli", &["connection", "up", "id", JOIN_PROFILE, "passwd-file", &file.to_string_lossy()])?;
        Ok(())
    })();
    let _ = fs::remove_dir_all(&dir);
    if res.is_err() {
        let _ = run("nmcli", &["connection", "delete", "id", JOIN_PROFILE]);
    }
    res
}

trait Mode0600 {
    fn mode_0600(&mut self) -> &mut Self;
}
impl Mode0600 for fs::OpenOptions {
    fn mode_0600(&mut self) -> &mut Self {
        use std::os::unix::fs::OpenOptionsExt;
        self.mode(0o600)
    }
}

fn stop() {
    for id in [HOTSPOT_PROFILE, JOIN_PROFILE] {
        let _ = run("nmcli", &["connection", "delete", "id", id]);
    }
    let ctl = home().join(".local/bin/harbor-hotspot-ctl");
    if harbor_hotspot().is_some() && ctl.exists() {
        let _ = run(&ctl.to_string_lossy(), &["off"]);
    }
    if run("iw", &["dev", VIRTUAL_AP_IFACE, "info"]).is_ok() {
        let _ = run("pkexec", &["iw", "dev", VIRTUAL_AP_IFACE, "del"]);
    }
}

/// One guard check: drops links that went away, guards new phone links. True when the set changed.
fn guard_tick(guarded: &mut HashMap<String, String>) -> bool {
    let Ok(devs) = devices() else { return false };
    let before = guarded.len();
    guarded.retain(|dev, conn| devs.iter().any(|d| &d.device == dev && d.state == 100 && &d.connection == conn));
    let mut changed = guarded.len() != before;
    for d in devs {
        if d.state != 100 || d.connection != JOIN_PROFILE || guarded.get(&d.device) == Some(&d.connection) {
            continue;
        }
        let mut a = vec!["device", "modify", d.device.as_str()];
        a.extend_from_slice(NO_ROUTE);
        // not allowed (no polkit rule) or gone: tried again next time
        if run("nmcli", &a).is_ok() {
            guarded.insert(d.device.clone(), d.connection.clone());
            changed = true;
        }
    }
    changed
}

fn print_guarded(guarded: &HashMap<String, String>) {
    let mut keys: Vec<&String> = guarded.keys().collect();
    keys.sort();
    let mut o = io::stdout();
    let _ = writeln!(o, "{}", json!({ "guarded": keys }));
    let _ = o.flush();
}

fn guard() -> Result<()> {
    let (tx, rx) = mpsc::channel::<Option<String>>();
    thread::spawn(move || {
        for line in io::stdin().lock().lines() {
            let Ok(l) = line else { break };
            if tx.send(Some(l)).is_err() {
                return;
            }
        }
        let _ = tx.send(None);
    });
    let mut guarded = HashMap::new();
    print_guarded(&guarded);
    loop {
        if guard_tick(&mut guarded) {
            print_guarded(&guarded);
        }
        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Some(l)) if l.trim() == "off" => {
                let had = !guarded.is_empty();
                for dev in guarded.keys() {
                    let _ = run("nmcli", &["device", "reapply", dev]);
                }
                guarded.clear();
                if had {
                    print_guarded(&guarded);
                }
                return Ok(());
            }
            Ok(Some(_)) | Err(mpsc::RecvTimeoutError::Timeout) => {}
            // the app quit: guarded links stay guarded until they disconnect
            Ok(None) | Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
        }
    }
}

pub fn run_cli(args: &[String]) -> Result<()> {
    let a = |i: usize| args.get(i).map(String::as_str);
    let out = match a(0) {
        Some("devices") => serde_json::to_value(devices()?)?,
        Some("wifi") => match wifi()? {
            Some((device, network)) => json!({ "device": device, "network": network }),
            None => Value::Null,
        },
        Some("host") => host()?,
        Some("join") => {
            let (Some(ssid), Some(user)) = (a(1), a(2)) else { bail!("usage: netman join <ssid> <user> [--data]") };
            let mut psk = String::new();
            io::stdin().lock().read_line(&mut psk)?;
            let psk = psk.trim_end_matches(['\n', '\r']);
            join(ssid, user, psk, !args.iter().any(|x| x == "--data"))?;
            json!({ "ok": true })
        }
        Some("stop") => {
            stop();
            json!({ "ok": true })
        }
        Some("guard") => return guard(),
        _ => bail!("usage: netman devices|wifi|host|join|stop|guard"),
    };
    println!("{out}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_devices() {
        let t = "GENERAL.DEVICE:wlan0\nGENERAL.TYPE:wifi\nGENERAL.STATE:100 (connected)\nGENERAL.CONNECTION:MeshDrop join\nGENERAL.METERED:no\nGENERAL.DRIVER:iwlwifi\nGENERAL.DEVICE:lo\nGENERAL.TYPE:loopback\nGENERAL.STATE:10 (unmanaged)\nGENERAL.CONNECTION:--\n";
        let d = parse_devices(t);
        assert_eq!(d.len(), 2);
        assert_eq!(d[0].state, 100);
        assert_eq!(d[0].connection, JOIN_PROFILE);
        assert_eq!(d[1].connection, "");
    }

    #[test]
    fn hotspots() {
        let (s, p) = new_hotspot();
        assert!(valid_hotspot(&s, &p));
        assert!(s.starts_with("MeshDrop-") && s.len() == 13);
        assert!(!valid_hotspot("x", "short"));
        assert!(!valid_hotspot("", "longenough"));
    }
}
