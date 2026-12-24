// meshdrop-helper phone-setup: "Set up a phone (USB)". Every phone adb sees (USB or wireless
// debugging) gets the keep-alive settings and the permissions MeshDrop would ask for, through adb.
//
//   phone-setup devices   [{"serial","state","model"}], ready phones first, USB before Wi-Fi
//   phone-setup run       [{"serial","model","status","steps":[{"label","ok"}],"hint"?}]
//
// An error (adb missing or silent) goes to stderr with exit 1, worded for the user.

use anyhow::{bail, Result};
use serde::Serialize;
use serde_json::json;
use std::fs;
use std::io::{ErrorKind, Read};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const PKG: &str = "io.github.hafijbge.meshdrop";

struct Out {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// Runs `adb args`, killed after `timeout`. Err(NotFound) when adb is not installed.
fn adb(args: &[&str], timeout: Duration) -> std::io::Result<Out> {
    let mut c = Command::new("adb").args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let (mut o, mut e) = (c.stdout.take().unwrap(), c.stderr.take().unwrap());
    let to = thread::spawn(move || {
        let mut s = String::new();
        let _ = o.read_to_string(&mut s);
        s
    });
    let te = thread::spawn(move || {
        let mut s = String::new();
        let _ = e.read_to_string(&mut s);
        s
    });
    let t0 = Instant::now();
    let code = loop {
        if let Some(s) = c.try_wait()? {
            break s.code();
        }
        if t0.elapsed() > timeout {
            let _ = c.kill();
            let _ = c.wait();
            break None;
        }
        thread::sleep(Duration::from_millis(20));
    };
    Ok(Out { code, stdout: to.join().unwrap_or_default(), stderr: te.join().unwrap_or_default() })
}

/// The command that installs adb here, from /etc/os-release (Debian/Ubuntu by default).
fn install_hint() -> &'static str {
    let os = fs::read_to_string("/etc/os-release").unwrap_or_default();
    let like = |id: &str| {
        os.lines().any(|l| {
            let Some(v) = l.strip_prefix("ID=").or_else(|| l.strip_prefix("ID_LIKE=")) else { return false };
            v.trim_matches('"').split_whitespace().any(|w| w == id)
        })
    };
    if like("fedora") || like("rhel") {
        "sudo dnf install android-tools"
    } else if like("arch") {
        "sudo pacman -S android-tools"
    } else if like("suse") {
        "sudo zypper install android-tools"
    } else {
        "sudo apt install adb"
    }
}

#[derive(Serialize)]
struct Device {
    serial: String,
    state: String,
    model: String,
}

fn devices() -> Result<Vec<Device>> {
    let out = match adb(&["devices", "-l"], Duration::from_secs(15)) {
        Ok(o) if o.code == Some(0) => o.stdout,
        Err(e) if e.kind() == ErrorKind::NotFound => bail!("adb is not installed on this PC. Install it once with: {}", install_hint()),
        _ => bail!("adb did not answer."),
    };
    let mut list: Vec<Device> = out
        .lines()
        .skip(1)
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| {
            let mut w = l.split_whitespace();
            let serial = w.next().unwrap_or("").to_string();
            let state = w.next().unwrap_or("").to_string();
            let model = l
                .split_whitespace()
                .find_map(|t| t.strip_prefix("model:"))
                .map(|m| m.replace('_', " "))
                .unwrap_or_else(|| serial.clone());
            Device { serial, state, model }
        })
        .collect();
    let wifi = |s: &str| s.contains(':') || s.contains("_adb-tls-connect");
    list.sort_by_key(|d| (d.state != "device", wifi(&d.serial)));
    Ok(list)
}

/// `adb -s serial shell args`; `cmd`/`pm` print errors on stdout and still exit 0 on some phones.
fn shell(serial: &str, args: &[&str]) -> Result<String> {
    let mut a = vec!["-s", serial, "shell"];
    a.extend_from_slice(args);
    let o = adb(&a, Duration::from_secs(20))?;
    let all = format!("{}{}", o.stdout, o.stderr);
    let bad = all.lines().any(|l| {
        ["Error", "Exception", "java.", "Security exception", "Unknown"].iter().any(|p| l.starts_with(p))
    });
    if o.code != Some(0) || bad {
        bail!("{}", all.trim());
    }
    Ok(o.stdout)
}

fn steps() -> Vec<(String, Vec<String>)> {
    let s = |l: &str, a: &[&str]| (l.to_string(), a.iter().map(|x| x.to_string()).collect::<Vec<_>>());
    let listener = format!("{PKG}/{PKG}.NotifyListener");
    let mut v = vec![
        s("Never paused by Doze", &["dumpsys", "deviceidle", "whitelist", &format!("+{PKG}")]),
        s("May run in the background", &["cmd", "appops", "set", PKG, "RUN_ANY_IN_BACKGROUND", "allow"]),
        s("May run in the background (old check)", &["cmd", "appops", "set", PKG, "RUN_IN_BACKGROUND", "allow"]),
        s("App standby: always active", &["am", "set-standby-bucket", PKG, "active"]),
        s("Xiaomi/HyperOS: autostart", &["cmd", "appops", "set", PKG, "10008", "allow"]),
        s("Xiaomi/HyperOS: start in background", &["cmd", "appops", "set", PKG, "10021", "allow"]),
        s("Notifications to the PC", &["cmd", "notification", "allow_listener", &listener]),
    ];
    for p in ["CAMERA", "RECORD_AUDIO", "POST_NOTIFICATIONS", "READ_MEDIA_IMAGES", "READ_MEDIA_VIDEO"] {
        v.push(s(
            &format!("Permission: {}", p.to_lowercase().replace('_', " ")),
            &["pm", "grant", PKG, &format!("android.permission.{p}")],
        ));
    }
    v.push(s("Links from the PC open in the background", &["cmd", "appops", "set", PKG, "SYSTEM_ALERT_WINDOW", "allow"]));
    v
}

fn setup() -> Result<serde_json::Value> {
    let mut out = Vec::new();
    for d in devices()? {
        let status = match d.state.as_str() {
            "unauthorized" => Some("unauthorized"),
            "device" => None,
            _ => Some("offline"),
        };
        if let Some(st) = status {
            out.push(json!({ "serial": d.serial, "model": d.model, "status": st, "steps": [] }));
            continue;
        }
        match shell(&d.serial, &["pm", "path", PKG]) {
            Ok(p) if p.contains("package:") => {}
            Ok(_) => {
                out.push(json!({ "serial": d.serial, "model": d.model, "status": "not-installed", "steps": [] }));
                continue;
            }
            Err(_) => {
                out.push(json!({ "serial": d.serial, "model": d.model, "status": "failed", "steps": [] }));
                continue;
            }
        }
        // a step that fails is not on this phone (e.g. a Xiaomi step elsewhere), or an older MeshDrop
        let done: Vec<_> = steps()
            .into_iter()
            .map(|(label, args)| {
                let a: Vec<&str> = args.iter().map(String::as_str).collect();
                json!({ "label": label, "ok": shell(&d.serial, &a).is_ok() })
            })
            .collect();
        let mut r = json!({ "serial": d.serial, "model": d.model, "status": "done", "steps": done });
        if let Ok(m) = shell(&d.serial, &["getprop", "ro.product.manufacturer"]) {
            let m = m.to_lowercase();
            if m.contains("xiaomi") || m.contains("redmi") || m.contains("poco") {
                r["hint"] = json!("On the phone: Settings > Apps > Reefora Drop > Battery saver > No restrictions.");
            }
        }
        out.push(r);
    }
    Ok(json!(out))
}

pub fn run(args: &[String]) -> Result<()> {
    let v = match args.first().map(String::as_str) {
        Some("devices") => serde_json::to_value(devices()?)?,
        Some("run") => setup()?,
        _ => bail!("usage: phone-setup devices|run"),
    };
    println!("{v}");
    Ok(())
}
