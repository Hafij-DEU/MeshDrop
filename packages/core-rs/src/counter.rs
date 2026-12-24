//! Counts this device once a day at the developer's counter (apps/user-counter): the app's name, its
//! version, the system and a code. The code is a hash of the app, the month and the device's own machine
//! number: the same all month, also after a reinstall, and another one next month. The machine number
//! never leaves the device. The "Count this device" setting turns it off.

use anyhow::{bail, Context, Result};
use bytes::Bytes;
use ring::digest::{digest, SHA256};
use serde_json::{json, Value};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::time::timeout;

use crate::drive::{need, send, text};
use crate::trust::write_file_atomic;

/// The address of apps/user-counter, "https://…"; empty: nothing is ever counted.
pub(crate) const SERVER: &str = "https://app-counter.hafijbd.workers.dev";
/// A new device waits this long, so that the setting can be turned off before anything is sent.
const FIRST_WAIT: u64 = 24 * 3600;

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// "2026-12-24" of a Unix time, UTC.
fn date(now: u64) -> String {
    // Howard Hinnant's days-to-civil
    let z = (now / 86_400) as i64 + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    format!("{:04}-{m:02}-{d:02}", yoe + era * 400 + i64::from(m <= 2))
}

fn code(app: &str, day: &str, machine: &str) -> String {
    hex(digest(&SHA256, format!("{app}|{}|{machine}", &day[..7]).as_bytes()).as_ref())
}

/// The number the system itself gives this computer; the same after a reinstall of the app.
#[cfg(windows)]
fn machine() -> Option<String> {
    use std::os::windows::process::CommandExt;
    let out = std::process::Command::new("reg")
        .args(["query", r"HKLM\SOFTWARE\Microsoft\Cryptography", "/v", "MachineGuid"])
        .creation_flags(0x0800_0000) // no console window
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout).split_whitespace().last().filter(|s| s.len() == 36).map(String::from)
}

#[cfg(not(windows))]
fn machine() -> Option<String> {
    std::fs::read_to_string("/etc/machine-id").ok().map(|s| s.trim().to_string()).filter(|s| s.len() == 32)
}

/// `{app, version, os, file, machine?, server?, now?}`, asked for now and then: sends when this device was not
/// counted today. `file` keeps the days. Answers `{sent, why?}`. `server` is for the tests: only this computer.
pub(crate) async fn tick(a: &Value) -> Result<Value> {
    let server = match text(a, "server") {
        Some(s) if s.starts_with("http://127.0.0.1:") => s,
        Some(_) => bail!("bad counter address"),
        None => SERVER,
    };
    let no = |why: &str| Ok(json!({ "sent": false, "why": why }));
    if server.is_empty() {
        return no("off");
    }
    let (app, version, os, file) = (need(a, "app")?, need(a, "version")?, need(a, "os")?, Path::new(need(a, "file")?));
    let now = match a["now"].as_u64() {
        Some(n) => n,
        None => SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
    };
    let day = date(now);
    let mut kept: Value = std::fs::read(file).ok().and_then(|b| serde_json::from_slice(&b).ok()).filter(Value::is_object).unwrap_or_else(|| json!({}));
    let Some(since) = kept["since"].as_u64() else {
        kept["since"] = json!(now);
        write_file_atomic(file, kept.to_string().as_bytes(), false)?;
        return no("new");
    };
    // a clock that was ahead once does not keep the device waiting for ever
    if now >= since && now - since < FIRST_WAIT {
        return no("new");
    }
    if kept["day"] == json!(day) {
        return no("today");
    }
    let id = text(a, "machine").map(String::from).or_else(machine).context("no machine number")?;
    let body = json!({ "app": app, "version": version, "os": os, "code": code(app, &day, &id) }).to_string();
    let url = format!("{server}/v1/count");
    let r = timeout(Duration::from_secs(20), send("POST", &url, &[("content-type", "application/json")], Bytes::from(body))).await.context("the counter does not answer")??;
    if r.status != 204 {
        bail!("the counter answered {}", r.status);
    }
    kept["day"] = json!(day);
    write_file_atomic(file, kept.to_string().as_bytes(), false)?;
    Ok(json!({ "sent": true }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn dates() {
        for (t, d) in [(0, "1970-01-01"), (951_782_400, "2000-02-29"), (1_798_761_599, "2026-12-31"), (1_798_761_600, "2027-01-01")] {
            assert_eq!(date(t), d);
        }
    }

    #[test]
    fn the_code_changes_with_the_month_only() {
        let of = |day: &str| code("reefora-drop", day, "m");
        assert_eq!(of("2026-12-01"), of("2026-12-31"));
        assert_ne!(of("2026-12-31"), of("2027-01-01"));
        assert_ne!(of("2026-12-01"), code("other", "2026-12-01", "m"));
        assert_eq!(of("2026-12-01").len(), 64);
    }

    #[tokio::test]
    async fn once_a_day_after_the_first_day_and_again_when_it_failed() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let server = format!("http://{}", l.local_addr().unwrap());
        let got = std::thread::spawn(move || {
            let mut out = Vec::new();
            for status in ["500 No", "204 No Content", "204 No Content"] {
                let (mut s, _) = l.accept().unwrap();
                let mut b = Vec::new();
                while !b.ends_with(b"}") {
                    let mut part = [0; 2048];
                    let n = s.read(&mut part).unwrap();
                    b.extend_from_slice(&part[..n]);
                }
                write!(s, "HTTP/1.1 {status}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").unwrap();
                out.push(String::from_utf8(b).unwrap());
            }
            out
        });
        let file = std::env::temp_dir().join(format!("md-count-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&file);
        let start = 1_798_600_000u64; // 2026-12-30
        let at = |h: u64| json!({ "app": "reefora-drop", "version": "1.0", "os": "linux", "machine": "secret-number", "file": file, "server": server, "now": start + h * 3600 });
        assert_eq!(tick(&at(0)).await.unwrap()["why"], "new");
        assert_eq!(tick(&at(23)).await.unwrap()["why"], "new");
        assert!(tick(&at(25)).await.is_err());
        assert_eq!(tick(&at(26)).await.unwrap()["sent"], true);
        assert_eq!(tick(&at(27)).await.unwrap()["why"], "today");
        assert_eq!(tick(&at(60)).await.unwrap()["sent"], true);
        let sent = got.join().unwrap();
        assert!(sent.iter().all(|s| s.starts_with("POST /v1/count ") && !s.contains("secret-number")));
        let codes: Vec<String> = sent.iter().map(|s| serde_json::from_str::<Value>(s.split("\r\n\r\n").nth(1).unwrap()).unwrap()["code"].to_string()).collect();
        assert_eq!(codes[0], codes[1]);
        assert_ne!(codes[1], codes[2]); // January
        std::fs::remove_file(&file).unwrap();
        assert!(tick(&json!({ "server": "https://example.org" })).await.is_err());
    }
}
