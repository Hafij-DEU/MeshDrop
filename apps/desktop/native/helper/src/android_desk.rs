//! Android Desk's phone side over adb (was in engines.ts): the app list, app icons, keys, and opening
//! or stopping apps on a display. One operation per run; the answer is JSON on stdout.
//!
//! - `apps SERIAL [SCRCPY]`: `[{"pkg","label","system"}]`, real names from `scrcpy --list-apps`
//!   (SCRCPY_SERVER_PATH from the environment), else package names from `pm list packages -3`.
//! - `icons SERIAL CACHE_DIR DEX PKG...`: fetches the icons missing from CACHE_DIR with the icon
//!   dumper, writes them as PKG.png, answers `{"PKG": "/path/PKG.png"}` for every icon it has.
//! - `key SERIAL KEYCODE [DISPLAY]`, `launcher SERIAL PKG`, `open SERIAL DISPLAY COMPONENT`,
//!   `stop SERIAL PKG`.

use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Map, Value};
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const DEX_REMOTE: &str = "/data/local/tmp/android-desk-icons.dex";

/// An Android package name (they reach adb and scrcpy as arguments).
pub(crate) fn is_pkg(s: &str) -> bool {
    let mut parts = s.split('.');
    let ok_part = |p: &str, first: bool| {
        let mut c = p.chars();
        match c.next() {
            Some(h) if h.is_ascii_alphabetic() || (!first && h == '_') => c.all(|x| x.is_ascii_alphanumeric() || x == '_'),
            _ => false,
        }
    };
    let Some(head) = parts.next() else { return false };
    let rest: Vec<&str> = parts.collect();
    s.len() <= 200 && ok_part(head, true) && !rest.is_empty() && rest.iter().all(|p| ok_part(p, false))
}

pub(crate) fn is_serial(s: &str) -> bool {
    !s.is_empty() && s.len() <= 80 && s.chars().all(|c| c.is_ascii_alphanumeric() || "_.:[]-".contains(c))
}

/// Runs a command, killed after `timeout`; its stdout, or an error with its stderr.
pub(crate) fn run(program: &str, args: &[&str], timeout: Duration) -> Result<Vec<u8>> {
    Ok(both(program, args, timeout)?.0)
}

/// Like `run`: stdout and stderr as text (adb shell reports many errors only there).
pub(crate) fn output(program: &str, args: &[&str], timeout: Duration) -> Result<(String, String)> {
    let (out, err) = both(program, args, timeout)?;
    Ok((String::from_utf8_lossy(&out).into_owned(), String::from_utf8_lossy(&err).into_owned()))
}

fn both(program: &str, args: &[&str], timeout: Duration) -> Result<(Vec<u8>, Vec<u8>)> {
    let mut child = Command::new(program).args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().with_context(|| format!("start {program}"))?;
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let out = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = stdout.read_to_end(&mut b);
        b
    });
    let err = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = stderr.read_to_end(&mut b);
        b
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("{program} took too long");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let (out, err) = (out.join().unwrap_or_default(), err.join().unwrap_or_default());
    ensure!(status.success(), "{}", String::from_utf8_lossy(&err).trim().lines().last().unwrap_or("adb failed").to_string());
    Ok((out, err))
}

/// A readable name for a package without a label: "com.spotify.music" -> "Music".
pub(crate) fn pretty_pkg(pkg: &str) -> String {
    const KNOWN: &[(&str, &str)] = &[
        ("com.android.settings", "Settings"), ("com.android.chrome", "Chrome"), ("com.whatsapp", "WhatsApp"),
        ("org.telegram.messenger", "Telegram"), ("com.google.android.youtube", "YouTube"), ("com.spotify.music", "Spotify"),
        ("com.instagram.android", "Instagram"), ("com.facebook.katana", "Facebook"), ("com.google.android.gm", "Gmail"),
        ("com.google.android.apps.maps", "Maps"), ("com.google.android.apps.photos", "Photos"),
        ("com.google.android.apps.docs", "Google Drive"), ("com.google.android.calendar", "Calendar"),
        ("com.google.android.deskclock", "Clock"), ("com.google.android.calculator", "Calculator"),
        ("com.google.android.apps.messaging", "Messages"), ("com.android.vending", "Play Store"), ("com.brave.browser", "Brave"),
        ("org.mozilla.firefox", "Firefox"), ("com.discord", "Discord"), ("com.zhiliaoapp.musically", "TikTok"),
        ("com.netflix.mediaclient", "Netflix"), ("com.twitter.android", "X"), ("com.reddit.frontpage", "Reddit"),
    ];
    if let Some((_, name)) = KNOWN.iter().find(|(p, _)| *p == pkg) {
        return name.to_string();
    }
    const SKIP: &[&str] = &["com", "org", "net", "io", "android", "app", "apps", "google", "mobile", "client"];
    let raw = pkg.split('.').filter(|p| !SKIP.contains(p)).last().unwrap_or(pkg);
    let spaced: String = raw.chars().map(|c| if c == '_' || c == '-' { ' ' } else { c }).collect();
    let mut out = String::new();
    let mut start = true;
    for c in spaced.chars() {
        out.extend(if start { c.to_uppercase().collect::<Vec<_>>() } else { vec![c] });
        start = !c.is_alphanumeric();
    }
    out
}

/// `scrcpy --list-apps` lines: "* Label   pkg" (system) or "- Label   pkg" (user), sorted by label.
pub(crate) fn parse_list_apps(out: &str) -> Vec<(String, String, bool)> {
    let mut seen = std::collections::HashSet::new();
    let mut list = Vec::new();
    for line in out.lines() {
        let line = line.trim();
        let Some(mark) = line.chars().next().filter(|c| *c == '*' || *c == '-') else { continue };
        let body = line[1..].trim();
        let Some(split) = body.rfind(char::is_whitespace) else { continue };
        let (label, pkg) = (body[..split].trim(), body[split..].trim());
        if !is_pkg(pkg) || !seen.insert(pkg.to_string()) {
            continue;
        }
        list.push((pkg.to_string(), if label.is_empty() { pretty_pkg(pkg) } else { label.to_string() }, mark == '*'));
    }
    list.sort_by_key(|a| a.1.to_lowercase());
    list
}

/// The icon dumper's stream: "ADICONS1", then (u16 name length, name, u32 png length, png)…, u16 0.
pub(crate) fn parse_icon_stream(data: &[u8]) -> Vec<(String, Vec<u8>)> {
    let Some(start) = data.windows(8).position(|w| w == b"ADICONS1") else { return Vec::new() };
    let mut pos = start + 8;
    let mut out = Vec::new();
    while pos + 2 <= data.len() {
        let n = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
        pos += 2;
        if n == 0 || n > 512 || pos + n + 4 > data.len() {
            break;
        }
        let pkg = String::from_utf8_lossy(&data[pos..pos + n]).to_string();
        pos += n;
        let len = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        pos += 4;
        if len == 0 || len > 262_144 || pos + len > data.len() {
            break;
        }
        let png = &data[pos..pos + len];
        pos += len;
        if is_pkg(&pkg) && png.starts_with(b"\x89PNG") {
            out.push((pkg, png.to_vec()));
        }
    }
    out
}

fn apps(serial: &str, scrcpy: Option<&str>) -> Result<Value> {
    if let Some(bin) = scrcpy {
        let listed = run(bin, &["-s", serial, "--list-apps"], Duration::from_secs(25));
        if let Err(e) = &listed {
            eprintln!("android-desk: {bin} --list-apps: {e:#}");
        }
        if let Ok(out) = listed {
            let list = parse_list_apps(&String::from_utf8_lossy(&out));
            if !list.is_empty() {
                return Ok(list.into_iter().map(|(pkg, label, system)| json!({ "pkg": pkg, "label": label, "system": system })).collect());
            }
        }
    }
    let out = run("adb", &["-s", serial, "shell", "pm", "list", "packages", "-3"], Duration::from_secs(10))?;
    let mut list: Vec<(String, String)> = String::from_utf8_lossy(&out)
        .lines()
        .filter_map(|l| l.trim().strip_prefix("package:").map(str::to_string))
        .filter(|p| is_pkg(p))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .map(|p| {
            let label = pretty_pkg(&p);
            (p, label)
        })
        .collect();
    list.sort_by_key(|a| a.1.to_lowercase());
    Ok(list.into_iter().map(|(pkg, label)| json!({ "pkg": pkg, "label": label, "system": false })).collect())
}

fn icons(serial: &str, dir: &Path, dex: &str, pkgs: &[String]) -> Result<Value> {
    let mut found = Map::new();
    let mut missing = Vec::new();
    for pkg in pkgs.iter().filter(|p| is_pkg(p)).take(600) {
        let file = dir.join(format!("{pkg}.png"));
        if file.exists() {
            found.insert(pkg.clone(), json!(file));
        } else {
            missing.push(pkg.clone());
        }
    }
    if missing.is_empty() || dex.is_empty() || !Path::new(dex).exists() {
        return Ok(Value::Object(found));
    }
    run("adb", &["-s", serial, "push", dex, DEX_REMOTE], Duration::from_secs(20))?;
    std::fs::create_dir_all(dir)?;
    for batch in missing.chunks(40) {
        let command = format!("CLASSPATH={DEX_REMOTE} app_process / IconDumper {}", batch.join(" "));
        let out = match run("adb", &["-s", serial, "exec-out", &command], Duration::from_secs(30)) {
            Ok(out) => out,
            Err(e) => {
                eprintln!("android-desk: icons: {e:#}");
                continue;
            }
        };
        for (pkg, png) in parse_icon_stream(&out) {
            let file = dir.join(format!("{pkg}.png"));
            // written whole, then moved into place: a reader never sees half an icon
            let part = dir.join(format!("{pkg}.png.part"));
            if std::fs::write(&part, &png).and_then(|_| std::fs::rename(&part, &file)).is_ok() {
                found.insert(pkg, json!(file));
            }
        }
    }
    Ok(Value::Object(found))
}

pub fn run_cli(args: &[String]) -> Result<()> {
    println!("{}", op(args)?);
    Ok(())
}

/// One operation; its answer.
pub(crate) fn op(args: &[String]) -> Result<Value> {
    let arg = |i: usize| args.get(i).map(String::as_str).unwrap_or("");
    let serial = arg(1);
    ensure!(is_serial(serial), "unknown phone");
    let timeout = Duration::from_secs(8);
    Ok(match arg(0) {
        "apps" => apps(serial, args.get(2).map(String::as_str).filter(|s| !s.is_empty()))?,
        "icons" => icons(serial, Path::new(arg(2)), arg(3), args.get(4..).unwrap_or(&[]))?,
        "key" => {
            let keycode: u32 = arg(2).parse().context("keycode")?;
            let display: Option<u32> = args.get(3).and_then(|d| d.parse().ok());
            let (k, d) = (keycode.to_string(), display.map(|d| d.to_string()));
            let mut a = vec!["-s", serial, "shell", "input"];
            if let Some(d) = &d {
                a.extend(["-d", d.as_str()]);
            }
            a.extend(["keyevent", k.as_str()]);
            run("adb", &a, Duration::from_secs(5))?;
            json!({ "ok": true })
        }
        "launcher" => {
            ensure!(is_pkg(arg(2)), "unknown app");
            let out = run("adb", &["-s", serial, "shell", "cmd", "package", "resolve-activity", "--brief", "-c", "android.intent.category.LAUNCHER", arg(2)], Duration::from_secs(6))?;
            let text = String::from_utf8_lossy(&out);
            let comp = text.trim().lines().last().unwrap_or("").trim().to_string();
            let valid = comp.split_once('/').is_some_and(|(a, b)| !a.is_empty() && !b.is_empty() && comp.chars().all(|c| c.is_ascii_alphanumeric() || "_./$".contains(c)));
            ensure!(valid, "That app has no window to open.");
            json!({ "component": comp })
        }
        "open" => {
            let display: u32 = arg(2).parse().context("display")?;
            let comp = arg(3);
            ensure!(comp.contains('/') && comp.chars().all(|c| c.is_ascii_alphanumeric() || "_./$".contains(c)), "unknown app");
            run("adb", &["-s", serial, "shell", "am", "start", "--display", &display.to_string(), "-f", "0x10200000", "-n", comp], timeout)?;
            json!({ "ok": true })
        }
        "stop" => {
            ensure!(is_pkg(arg(2)), "unknown app");
            run("adb", &["-s", serial, "shell", "am", "force-stop", "--user", "current", arg(2)], Duration::from_secs(6))?;
            json!({ "ok": true })
        }
        other => bail!("unknown android-desk operation {other:?}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packages_and_names() {
        assert!(is_pkg("com.whatsapp") && is_pkg("io.github.hafijbge.meshdrop") && is_pkg("a.b_c"));
        assert!(!is_pkg("whatsapp") && !is_pkg("com..x") && !is_pkg("com.x; rm -rf") && !is_pkg("1com.x"));
        assert_eq!(pretty_pkg("com.whatsapp"), "WhatsApp");
        assert_eq!(pretty_pkg("com.example.my_cool-app"), "My Cool App");
    }

    #[test]
    fn list_apps_lines() {
        let out = "[server] INFO: List of apps:\n * Settings              com.android.settings\n - Brave                 com.brave.browser\n - Brave                 com.brave.browser\n - My App   bad pkg!\n";
        assert_eq!(
            parse_list_apps(out),
            vec![("com.brave.browser".into(), "Brave".into(), false), ("com.android.settings".into(), "Settings".into(), true)]
        );
    }

    #[test]
    fn icon_stream() {
        let mut data = b"noiseADICONS1".to_vec();
        for (pkg, png) in [("com.a.b", b"\x89PNGxx".as_slice()), ("bad", b"\x89PNG".as_slice())] {
            data.extend((pkg.len() as u16).to_be_bytes());
            data.extend(pkg.as_bytes());
            data.extend((png.len() as u32).to_be_bytes());
            data.extend(png);
        }
        data.extend([0, 0]);
        assert_eq!(parse_icon_stream(&data), vec![("com.a.b".to_string(), b"\x89PNGxx".to_vec())]);
    }
}
