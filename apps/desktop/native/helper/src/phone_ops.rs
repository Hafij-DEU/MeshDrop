//! The phone commands of Android Desk over adb (were in engines.ts): calls, text messages, quick
//! settings and dark mode. `meshdrop-helper phone OP SERIAL ...`; the answer is JSON on stdout.
//!
//! - `calls SERIAL`, `sms SERIAL`: the newest entries (empty when the phone does not allow it).
//! - `dial SERIAL NUMBER`, `compose SERIAL NUMBER` (the text on stdin): starts a call; opens the SMS app.
//! - `set SERIAL ACTION`: one quick setting; `state SERIAL`: all of them now.
//! - `night SERIAL [MODE]`: the dark mode, after setting it to MODE.

use crate::android_desk::{is_serial, output, run};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Map, Value};
use std::io::Read;
use std::time::Duration;

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

/// One argument for the phone's shell (adb shell joins its arguments into one command line).
fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn sh(serial: &str, line: &str) -> Result<String> {
    Ok(String::from_utf8_lossy(&run("adb", &["-s", serial, "shell", line], secs(6))?).trim().to_string())
}

/// The rows of `content query` with these columns, in their order. A value can hold line breaks and commas.
fn rows(out: &str, keys: &[&str]) -> Vec<Vec<String>> {
    let mut texts: Vec<String> = Vec::new();
    for line in out.lines() {
        let start = line.strip_prefix("Row: ").and_then(|l| l.split_once(' ')).filter(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
        match (start, texts.last_mut()) {
            (Some((_, rest)), _) => texts.push(rest.into()),
            (None, Some(t)) => {
                t.push('\n');
                t.push_str(line);
            }
            _ => {}
        }
    }
    let row = |text: &String| {
        let mut rest = text.as_str();
        let mut out = vec![String::new(); keys.len()];
        // from the end: only the second column (a message, a name) can hold what looks like a next one
        for i in (1..keys.len()).rev() {
            let mark = format!(", {}=", keys[i]);
            let at = if i == 1 { rest.find(&mark) } else { rest.rfind(&mark) }?;
            out[i] = rest[at + mark.len()..].trim().into();
            rest = &rest[..at];
        }
        out[0] = rest.strip_prefix(keys[0])?.strip_prefix('=')?.trim().into();
        Some(out)
    };
    texts.iter().filter_map(row).collect()
}

fn query(serial: &str, uri: &str, keys: &[&str], max: usize) -> Vec<Vec<String>> {
    let cols = keys.join(":");
    let out = run("adb", &["-s", serial, "shell", "content", "query", "--uri", uri, "--projection", &cols, "--sort", "'date DESC'"], secs(8)).unwrap_or_default();
    let mut r = rows(&String::from_utf8_lossy(&out), keys);
    r.truncate(max);
    r.retain(|r| !r[0].is_empty());
    r
}

fn num(s: &str) -> i64 {
    s.parse().unwrap_or(0)
}

fn number(s: &str) -> Result<String> {
    let n: String = s.chars().filter(|c| c.is_ascii_digit() || "+*#".contains(*c)).collect();
    ensure!(!n.is_empty(), "Enter a phone number.");
    Ok(n)
}

fn dial(serial: &str, to: &str) -> Result<()> {
    let uri = format!("tel:{}", number(to)?.replace('+', "%2B").replace('#', "%23"));
    let start = |action: &str| output("adb", &["-s", serial, "shell", "am", "start", "-a", action, "-d", &uri], secs(6));
    // a phone that forbids the call itself still opens its dialer
    match start("android.intent.action.CALL") {
        Ok((out, err)) if !["SecurityException", "Permission Denial"].iter().any(|w| out.contains(w) || err.contains(w)) => {}
        _ => {
            start("android.intent.action.DIAL")?;
        }
    }
    Ok(())
}

/// IAudioService transaction codes (getRingerModeExternal, getRingerModeInternal, setRingerModeExternal),
/// read from the framework.jar of the Android versions whose `cmd audio` has no set-ringer-mode.
fn ringer_codes(sdk: i64) -> Option<(u32, u32, u32)> {
    matches!(sdk, 31 | 32).then_some((36, 37, 34))
}

/// The int in `Result: Parcel(00000000 00000002 ...)`, when it is a ringer mode.
fn parcel_mode(out: &str) -> Option<i64> {
    let mut w = out.split_once("Parcel(")?.1.split_whitespace();
    ensure_zero(w.next()?)?;
    i64::from_str_radix(w.next()?.get(..8)?, 16).ok().filter(|v| (0..=2).contains(v))
}

fn ensure_zero(s: &str) -> Option<()> {
    (s == "00000000").then_some(())
}

fn ringer_over_binder(serial: &str, mode: i64) -> Result<()> {
    let sdk = num(&sh(serial, "getprop ro.build.version.sdk")?);
    let (get, internal, set) = ringer_codes(sdk).with_context(|| format!("Setting the ringer mode over ADB is not supported on this phone's Android version (SDK {sdk})."))?;
    let ask = |code: u32| Ok::<_, anyhow::Error>(parcel_mode(&sh(serial, &format!("service call audio {code}"))?));
    // both getters must answer a ringer mode, or the codes are not this build's and the setter is not called
    ensure!(ask(get)?.is_some() && ask(internal)?.is_some(), "This phone's Android build does not match the known AudioService layout; the ringer mode was not changed.");
    sh(serial, &format!("service call audio {set} i32 {mode} s16 com.android.shell"))?;
    ensure!(ask(get)? == Some(mode), "The phone did not change its ringer mode (Do Not Disturb may be blocking it).");
    Ok(())
}

fn set(serial: &str, action: &str) -> Result<()> {
    let bright = |n: u32| format!("settings put system screen_brightness_mode 0 ; settings put system screen_brightness {n}");
    let line = match action {
        "wifi-on" => "svc wifi enable".into(),
        "wifi-off" => "svc wifi disable".into(),
        "bt-on" => "svc bluetooth enable".into(),
        "bt-off" => "svc bluetooth disable".into(),
        "dnd-on" => "cmd notification set_dnd on".into(),
        "dnd-off" => "cmd notification set_dnd off".into(),
        "ringer-normal" => "cmd audio set-ringer-mode NORMAL".into(),
        "ringer-vibrate" => "cmd audio set-ringer-mode VIBRATE".into(),
        "ringer-silent" => "cmd audio set-ringer-mode SILENT".into(),
        "bright-low" => bright(40),
        "bright-med" => bright(140),
        "bright-high" => bright(245),
        "bright-auto" => "settings put system screen_brightness_mode 1".into(),
        "vol-up" => "input keyevent 24".into(),
        "vol-down" => "input keyevent 25".into(),
        "vol-mute" => "input keyevent 164".into(),
        "power" => "input keyevent 26".into(),
        _ => match action.strip_prefix("bright:").filter(|n| (1..=5).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit())) {
            Some(n) => bright(n.parse::<u32>()?.min(16383)),
            None => bail!("Unknown quick setting: {action}"),
        },
    };
    let (out, err) = output("adb", &["-s", serial, "shell", &line], secs(6))?;
    let said = format!("{out}{err}");
    let low = said.to_lowercase();
    let none = low.contains("no shell command implementation") || low.contains("unknown command");
    let ringer = match action {
        "ringer-silent" => Some(0),
        "ringer-vibrate" => Some(1),
        "ringer-normal" => Some(2),
        _ => None,
    };
    match ringer {
        // Android 12 and older have no `cmd audio`: ask AudioService over binder instead
        Some(mode) if none => return ringer_over_binder(serial, mode),
        _ => {}
    }
    // adb shell exits 0 even when the command on the phone failed
    let refused = none || ["exception", "permission denial", "not found"].iter().any(|w| low.contains(w));
    ensure!(!refused, "The phone refused \"{action}\": {}", said.trim().lines().next().unwrap_or(""));
    Ok(())
}

fn state(serial: &str) -> Result<Value> {
    let out = run(
        "adb",
        &["-s", serial, "shell", "settings get global wifi_on; settings get global bluetooth_on; settings get global zen_mode; settings get global mode_ringer; settings get system screen_brightness; settings get system screen_brightness_mode; getprop gsm.sim.state; getprop ro.build.version.sdk"],
        secs(6),
    )?;
    let text = String::from_utf8_lossy(&out);
    let lines: Vec<&str> = text.split('\n').map(str::trim).collect();
    let n = |i: usize| lines.get(i).filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())).and_then(|s| s.parse::<i64>().ok());
    // the mode the person picked (silent turns on Do Not Disturb and keeps "vibrate" in Settings)
    let picked = ringer_codes(n(7).unwrap_or(0)).and_then(|c| parcel_mode(&sh(serial, &format!("service call audio {}", c.0)).ok()?));
    let mut m = Map::new();
    let mut put = |k: &str, v: Option<Value>| {
        if let Some(v) = v {
            m.insert(k.into(), v);
        }
    };
    put("wifi", n(0).map(|v| json!(v > 0)));
    put("bluetooth", n(1).map(|v| json!(v > 0)));
    put("dnd", n(2).map(|v| json!(v > 0)));
    put("ringer", picked.or(n(3)).and_then(|v| ["silent", "vibrate", "normal"].get(v as usize).map(|s| json!(s))));
    put("brightness", n(4).map(|v| json!(v)));
    put("autoBrightness", n(5).map(|v| json!(v == 1)));
    // "LOADED,ABSENT" on a dual-SIM phone; empty on a Wi-Fi-only tablet
    let sim = lines.get(6).copied().unwrap_or("");
    put("sim", Some(json!(sim.contains("LOADED") || sim.contains("READY"))));
    Ok(Value::Object(m))
}

const NIGHT: [&str; 6] = ["yes", "no", "auto", "custom", "custom_schedule", "custom_bedtime"];

fn night(serial: &str, want: Option<&str>) -> Result<String> {
    ensure!(want.is_none_or(|w| NIGHT.contains(&w)), "unknown dark mode");
    let mut a = vec!["-s", serial, "shell", "cmd", "uimode", "night"];
    a.extend(want);
    let out = run("adb", &a, Duration::from_millis(3500))?;
    let said = String::from_utf8_lossy(&out);
    let mode = said.lines().filter_map(|l| l.trim().strip_prefix("Night mode:")).map(str::trim).find(|m| NIGHT.contains(m)).map(str::to_string);
    let mode = match (mode, want) {
        (None, Some(_)) => night(serial, None)?,
        (m, _) => m.context("Android rejected the theme change.")?,
    };
    ensure!(want.is_none_or(|w| w == mode), "Android rejected the theme change.");
    Ok(mode)
}

pub fn run_cli(args: &[String]) -> Result<()> {
    let arg = |i: usize| args.get(i).map(String::as_str).unwrap_or("");
    let serial = arg(1);
    ensure!(is_serial(serial), "Unknown phone.");
    let answer = match arg(0) {
        "calls" => query(serial, "content://call_log/calls", &["number", "name", "date", "type", "duration"], 40)
            .iter()
            .map(|r| {
                let mut v = json!({ "number": r[0], "date": num(&r[2]), "type": num(&r[3]), "duration": num(&r[4]) });
                if !r[1].is_empty() && r[1] != "NULL" {
                    v["name"] = json!(r[1]);
                }
                v
            })
            .collect(),
        "sms" => query(serial, "content://sms", &["address", "body", "date", "type"], 60)
            .iter()
            .map(|r| json!({ "address": r[0], "body": r[1], "date": num(&r[2]), "type": Some(num(&r[3])).filter(|t| *t != 0).unwrap_or(1) }))
            .collect(),
        "dial" => {
            dial(serial, arg(2))?;
            json!({ "ok": true })
        }
        "compose" => {
            let mut body = String::new();
            std::io::stdin().read_to_string(&mut body)?;
            run("adb", &["-s", serial, "shell", "am", "start", "-a", "android.intent.action.SENDTO", "-d", &format!("smsto:{}", number(arg(2))?), "--es", "sms_body", &quote(&body)], secs(6))?;
            json!({ "ok": true })
        }
        "set" => {
            set(serial, arg(2))?;
            json!({ "ok": true })
        }
        "state" => state(serial)?,
        "night" => json!({ "mode": night(serial, args.get(2).map(String::as_str))? }),
        other => bail!("unknown phone operation {other:?}"),
    };
    println!("{answer}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_rows() {
        let out = "Row: 0 address=+49123, body=Hi, date=today\nsecond line, x=1, date=17, type=1\nRow: 1 address=Bank, body=, date=16, type=2\n";
        assert_eq!(rows(out, &["address", "body", "date", "type"]), vec![vec!["+49123", "Hi, date=today\nsecond line, x=1", "17", "1"], vec!["Bank", "", "16", "2"]]);
        assert!(rows("No result found.\n", &["a", "b"]).is_empty());
    }

    #[test]
    fn small_parts() {
        assert_eq!(quote("it's; $x"), "'it'\\''s; $x'");
        assert_eq!(number("+49 (12) 3").unwrap(), "+49123");
        assert!(number("abc").is_err());
        assert_eq!(parcel_mode("Result: Parcel(00000000 00000002   '........')"), Some(2));
        assert_eq!(parcel_mode("Result: Parcel(00000000 00000009   '........')"), None);
        assert_eq!(parcel_mode("Result: Parcel(ffffffff 00000001 '')"), None);
    }
}
