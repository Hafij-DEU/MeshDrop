//! What the desktop's controller.ts and Android's AppController.java decide alike, in one place. The apps keep
//! what only they can do (notices, the clipboard, windows, the camera); this says what is to be done:
//!
//! - `message`: an app message from another device: checked and cleaned, or the answer that refuses it;
//! - `schedule`: the sends that wait for their time (<home>/scheduled.json);
//! - `file`: received files into a folder by kind; `announce`: what to say about them and to copy;
//! - `measure`: how much a send carries; `runnable`: whether a file would start a program;
//! - `page`: a web page to go on with on another device; `watchFind`: the watch party with this code.
//!
//! Text for people is `{t, vars}`: the English text, which is the key of its translation, and what fills its holes
//! (a `{t}` among those is translated too).

use crate::trust::write_file_atomic;
use crate::uploads::{ensure_dir, land};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Map, Value};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const DAY_MS: i64 = 86_400_000;

fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}

fn yes(v: &Value, k: &str) -> bool {
    v[k] == true
}

/// At most `n` UTF-16 units, as JavaScript and Java count.
fn cut(s: &str, n: usize) -> String {
    let mut left = n;
    s.chars().take_while(|c| left.checked_sub(c.len_utf16()).map(|l| left = l).is_some()).collect()
}

/// A line of text from outside: no control characters, at most `n` long.
fn line(v: &Value, n: usize) -> String {
    cut(&v.as_str().unwrap_or("").chars().map(|c| if c < ' ' { ' ' } else { c }).collect::<String>(), n)
}

fn clamped(v: &Value, low: f64, high: f64) -> Option<Value> {
    let n = v.as_f64().filter(|n| n.is_finite())?.clamp(low, high);
    Some(if n.fract() == 0.0 { json!(n as i64) } else { json!(n) })
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn say(t: &str, vars: Value) -> Value {
    json!({ "t": t, "vars": vars })
}

// ---- messages from other devices --------------------------------------------------------------------

/// X keysyms of the keys a Remote page names.
fn keysym(name: &str) -> Option<u32> {
    Some(match name {
        "Return" => 0xff0d,
        "BackSpace" => 0xff08,
        "Tab" => 0xff09,
        "Escape" => 0xff1b,
        "Delete" => 0xffff,
        "space" => 0x20,
        "Left" => 0xff51,
        "Up" => 0xff52,
        "Right" => 0xff53,
        "Down" => 0xff54,
        "Page_Up" => 0xff55,
        "Page_Down" => 0xff56,
        "Home" => 0xff50,
        "End" => 0xff57,
        "Shift" => 0xffe1,
        "Control" => 0xffe3,
        "Alt" => 0xffe9,
        "Super" => 0xffeb,
        "AudioPlay" => 0x1008_ff14,
        "AudioStop" => 0x1008_ff15,
        "AudioPrev" => 0x1008_ff16,
        "AudioNext" => 0x1008_ff17,
        "AudioRaiseVolume" => 0x1008_ff13,
        "AudioLowerVolume" => 0x1008_ff11,
        "AudioMute" => 0x1008_ff12,
        _ => return name.strip_prefix('F').filter(|n| !n.starts_with(['0', '+'])).and_then(|n| n.parse::<u32>().ok()).filter(|n| (1..=12).contains(n)).map(|n| 0xffbd + n),
    })
}

/// The keysym that types a character: Latin-1 as it is, the rest as Unicode keysyms.
fn typed(c: char) -> u32 {
    match (c, c as u32) {
        ('\n', _) => 0xff0d,
        ('\t', _) => 0xff09,
        (_, n) if n < 0x100 => n,
        (_, n) => 0x0100_0000 + n,
    }
}

/// The Remote page's events as what the input helper understands; unknown keys are skipped.
fn input(events: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    let by = |v: &Value, most: f64| clamped(v, -most, most).unwrap_or(json!(0));
    let key = |k: u32, down: bool| json!({ "t": "key", "keysym": k, "down": down });
    for e in events.as_array().into_iter().flatten().take(500) {
        match text(e, "t") {
            "move" => out.push(json!({ "t": "move", "dx": by(&e["dx"], 2000.0), "dy": by(&e["dy"], 2000.0) })),
            "scroll" => out.push(json!({ "t": "axis", "dx": by(&e["dx"], 500.0), "dy": by(&e["dy"], 500.0) })),
            what @ ("button" | "click") => {
                let button = match text(e, "b") {
                    "left" => 272,
                    "right" => 273,
                    "middle" => 274,
                    _ => continue,
                };
                let press = |down: bool| json!({ "t": "button", "button": button, "down": down });
                if what == "button" {
                    out.push(press(yes(e, "down")));
                } else {
                    out.extend([press(true), press(false)]);
                }
            }
            "text" => {
                for c in cut(text(e, "s"), 2000).chars() {
                    out.extend([key(typed(c), true), key(typed(c), false)]);
                }
            }
            // a named key, or one printable character (for shortcuts such as Control+c)
            "key" => {
                let k = text(e, "k");
                let mut one = k.chars();
                let one = one.next().filter(|c| one.next().is_none() && *c >= ' ').map(typed);
                let Some(k) = keysym(k).or(one) else { continue };
                let mods: Vec<u32> = e["mods"].as_array().into_iter().flatten().filter_map(Value::as_str).filter(|m| ["Shift", "Control", "Alt", "Super"].contains(m)).filter_map(keysym).collect();
                out.extend(mods.iter().map(|m| key(*m, true)));
                out.extend([key(k, true), key(k, false)]);
                out.extend(mods.iter().rev().map(|m| key(*m, false)));
            }
            _ => {}
        }
    }
    out
}

fn web(url: &str) -> bool {
    let rest = ["http://", "https://"].iter().find_map(|p| url.get(..p.len()).filter(|s| s.eq_ignore_ascii_case(p)).map(|_| &url[p.len()..]));
    rest.is_some_and(|r| !r.is_empty() && r.len() <= 4000 && !r.contains(char::is_whitespace))
}

/// A hotspot's SSID is 1–32 bytes, its WPA2 password 8–63 printable ASCII.
fn hotspot(ssid: &str, psk: &str) -> bool {
    (1..=32).contains(&ssid.len()) && !ssid.contains(['\0', '\n', '\r']) && (8..=63).contains(&psk.len()) && psk.bytes().all(|b| (0x20..=0x7e).contains(&b))
}

fn host_port(h: &str) -> bool {
    let digits = |s: &str, most: usize| (1..=most).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
    h.split_once(':').is_some_and(|(ip, port)| digits(port, 5) && ip.split('.').count() == 4 && ip.split('.').all(|p| digits(p, 3)))
}

/// `{phone, peer, msg, may, openLinks, clipboardSync, phoneNotifications, webcam}`: `{status, body}` when that is
/// the whole answer, else `{msg}`: the message, cleaned, for the app to do. `may`: `peer` may control this device.
fn message(a: &Value) -> Result<Value> {
    let phone = yes(a, "phone");
    let may = yes(a, "may");
    let no = |status: u16, error: &str| Ok(json!({ "status": status, "body": { "error": error } }));
    let mut m = a["msg"].as_object().cloned().unwrap_or_default();
    let v = a["msg"].clone();
    let kind = text(&v, "kind");
    match (phone, kind) {
        // a phone is the remote, not the controlled device
        (true, "input" | "action" | "apps") => return no(403, "remote-off"),
        (false, "input" | "action" | "apps") | (true, "kvm-start") if !may => return no(403, "remote-off"),
        (false, "input") => {
            m.insert("prims".into(), json!(input(&v["events"])));
        }
        (false, "action") => match text(&v, "a") {
            "open" => {
                let app = text(&v, "app");
                if !(1..=200).contains(&app.len()) || !app.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)) {
                    return no(400, "bad-app");
                }
            }
            "lock" | "sleep" | "shutdown" | "restart" => {}
            _ => return no(400, "bad-action"),
        },
        (_, "audio-transport") => {
            let mode = text(&v, "mode");
            if !["classic", "udp-opus", "adpcm", "ultra"].contains(&mode) && !(phone && mode == "pcm") {
                return no(400, "invalid-mode");
            }
        }
        // a phone works this PC's "Phone as webcam": the phone that is, or would become, the webcam may, unless
        // another phone's camera is on; a phone allowed to control this PC always may
        (false, "webcam") => {
            let cur = &a["webcam"];
            let owner = text(cur, "deviceId");
            if !may && yes(cur, "on") && !owner.is_empty() && owner != text(a, "peer") {
                return no(403, "remote-off");
            }
            let q = &v["set"];
            let ok = |k: &str| match k {
                "on" | "mirror" => q[k].is_boolean(),
                "camera" => q[k] == "front" || q[k] == "back",
                _ => [0, 90, 180, 270].iter().any(|r| q[k].as_f64() == Some(f64::from(*r))),
            };
            let set: Map<String, Value> = ["on", "camera", "mirror", "rotate"].iter().filter(|k| ok(k)).map(|k| (k.to_string(), q[*k].clone())).collect();
            m.insert("set".into(), json!(set));
        }
        (false, "notify") => {
            if !yes(a, "phoneNotifications") {
                return Ok(json!({ "status": 200, "body": { "ok": true, "shown": false } }));
            }
            for (k, n) in [("key", 300), ("app", 100), ("title", 200), ("text", 2000)] {
                m.insert(k.into(), json!(line(&v[k], n)));
            }
            if m["key"] == "" {
                return no(400, "bad-note");
            }
            m.insert("time".into(), if v["time"].is_number() { v["time"].clone() } else { json!(now_ms()) });
            m.insert("replyable".into(), json!(yes(&v, "replyable")));
            m.insert("call".into(), json!(yes(&v, "call")));
        }
        (false, "handoff" | "handoff-open") | (_, "open-url") | (true, "handoff") => {
            if !yes(a, "openLinks") {
                return no(403, "handoff-off");
            }
            // a PC opens a page at its spot; everything else is a plain link
            let good = if phone || kind == "open-url" { web(text(&v, "url")) } else { clean(&v).is_some_and(|p| link(&p).is_some()) };
            if !good {
                return no(400, "bad-url");
            }
        }
        (false, "clipboard-get") if !may && !yes(a, "clipboardSync") => return no(403, "clipboard-off"),
        (_, "hotspot") => {
            if !hotspot(text(&v, "ssid"), text(&v, "psk")) {
                return no(400, "bad-hotspot");
            }
            let hosts: Vec<&str> = v["hosts"].as_array().into_iter().flatten().filter_map(Value::as_str).filter(|h| host_port(h)).take(4).collect();
            m.insert("hosts".into(), json!(hosts));
        }
        (true, "reply") => {
            let t = text(&v, "text");
            if text(&v, "key").is_empty() || t.is_empty() || t.encode_utf16().count() > 4000 {
                return no(400, "bad-reply");
            }
        }
        (true, "phone") => {
            let op = text(&v, "op");
            let to = text(&v, "to").trim();
            if !["sms", "calls", "sendSms", "dial"].contains(&op) {
                return no(400, "unknown");
            }
            if (op == "sendSms" || op == "dial") && !((1..=40).contains(&to.len()) && to.bytes().all(|b| b.is_ascii_digit() || b"+*#() -".contains(&b))) {
                return no(400, "bad-number");
            }
            if op == "sendSms" && !(1..=2000).contains(&text(&v, "text").encode_utf16().count()) {
                return no(400, "bad-text");
            }
            m.insert("to".into(), json!(to));
        }
        // only an invite made by the PC that sends it (its sender is authenticated by TLS)
        (true, "mesh-invite") => {
            let uri = text(&v, "uri").trim();
            if !crate::mesh::parse_invite_uri(uri).is_ok_and(|i| i.inviter == text(a, "peer")) {
                return no(400, "bad-invite");
            }
            m.insert("uri".into(), json!(uri));
        }
        (true, "cast-start") => {
            if !["camera", "mic", "sound"].contains(&text(&v, "what")) {
                return no(400, "bad-request");
            }
            if !may {
                return no(403, "remote-off");
            }
        }
        (_, "fs" | "ring" | "status" | "opened") => {}
        (false, "apps" | "bt-audio-stop" | "bt-audio-start" | "handoff-get" | "watch-create" | "watch-end" | "clipboard-get" | "notify-removed") => {}
        (true, "desk-debugging-request" | "play-sound" | "kvm-start" | "kvm-stop" | "kvm") => {}
        _ => return no(404, "unknown-kind"),
    }
    Ok(json!({ "msg": m }))
}

// ---- a page to go on with on another device --------------------------------------------------------

/// A snapshot of a page, cleaned: it comes from web pages, so it is never more than data.
fn clean(v: &Value) -> Option<Value> {
    let url = v["url"].as_str().filter(|u| u.encode_utf16().count() <= 4096)?;
    let http = |p: &str| url.get(..p.len()).is_some_and(|s| s.eq_ignore_ascii_case(p));
    if !http("http://") && !http("https://") {
        return None;
    }
    let mut p = json!({ "url": url, "at": now_ms() });
    for (k, n) in [("title", 200), ("text", 120)] {
        let s = line(&v[k], n);
        if !s.is_empty() {
            p[k] = json!(s);
        }
    }
    for (k, most) in [("scroll", 1.0), ("time", 1e7)] {
        if let Some(n) = clamped(&v[k], 0.0, most) {
            p[k] = n;
        }
    }
    if v["playing"].is_boolean() {
        p["playing"] = v["playing"].clone();
    }
    Some(p)
}

/// The link that opens a page at the same spot in a plain browser: YouTube gets its time, other pages a
/// scroll-to-text fragment when there is text to aim at.
fn link(p: &Value) -> Option<String> {
    let mut u = url::Url::parse(text(p, "url")).ok().filter(|u| u.scheme() == "https" || u.scheme() == "http")?;
    if ["youtube.com", "www.youtube.com", "m.youtube.com", "music.youtube.com", "youtu.be"].contains(&u.host_str()?) {
        if let Some(t) = p["time"].as_f64().filter(|t| *t > 2.0) {
            let at = ("t".to_string(), format!("{}s", t.floor()));
            let mut all: Vec<(String, String)> = Vec::new();
            for q in u.query_pairs().into_owned() {
                if q.0 != "t" {
                    all.push(q);
                } else if !all.contains(&at) {
                    all.push(at.clone());
                }
            }
            if !all.contains(&at) {
                all.push(at);
            }
            u.query_pairs_mut().clear().extend_pairs(all);
        }
        return Some(u.into());
    }
    let aim = text(p, "text").split_whitespace().collect::<Vec<_>>().join(" ");
    let url = String::from(u.clone());
    if aim.is_empty() || p["scroll"].as_f64().unwrap_or(0.0) <= 0.02 {
        return Some(url);
    }
    let aim: String = aim.bytes().map(|b| if b.is_ascii_alphanumeric() || b"_.!~*'()".contains(&b) { char::from(b).to_string() } else { format!("%{b:02X}") }).collect();
    let hash = if u.fragment().is_some_and(|f| !f.is_empty()) { "" } else { "#" };
    Some(format!("{url}{hash}:~:text={aim}"))
}

// ---- sends that wait for their time ----------------------------------------------------------------

/// `{file, change: "add" {job, now} | "cancel" {id} | "due" {now} | "list"}`: `{list, due}`: what waits, without its
/// items, and the sends whose time came, which are taken out.
fn schedule(a: &Value) -> Result<Value> {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let file = Path::new(a["file"].as_str().context("missing file")?);
    let saved = fs::read(file).ok().and_then(|b| serde_json::from_slice::<Vec<Value>>(&b).ok()).unwrap_or_default();
    let mut jobs: Vec<Value> = saved.into_iter().filter(|j| j["id"].is_string() && j["at"].is_number() && j["items"].is_array() && j["targets"].is_array()).collect();
    let before = jobs.len();
    let at = |j: &Value| j["at"].as_f64().unwrap_or(0.0) as i64;
    let now = a["now"].as_i64().unwrap_or_else(now_ms);
    let mut due = Vec::new();
    match text(a, "change") {
        "add" => {
            let mut j = a["job"].clone();
            ensure!(j["targets"].as_array().is_some_and(|t| !t.is_empty()), "Pick a device.");
            ensure!(at(&j) <= now + 366 * DAY_MS, "Pick a time within a year.");
            if j["names"].is_null() {
                let name = |i: &Value| if i["kind"] == "text" { "Text".into() } else { Path::new(text(i, "path")).file_name().unwrap_or_default().to_string_lossy().into_owned() };
                j["names"] = j["items"].as_array().into_iter().flatten().map(name).collect();
            }
            jobs.push(j);
            jobs.sort_by_key(at);
        }
        "cancel" => jobs.retain(|j| j["id"] != a["id"]),
        "due" => (due, jobs) = jobs.into_iter().partition(|j| at(j) <= now),
        "list" => {}
        other => bail!("unknown change {other:?}"),
    }
    if jobs.len() != before {
        write_file_atomic(file, serde_json::to_string(&jobs)?.as_bytes(), false)?;
    }
    for j in &mut jobs {
        j.as_object_mut().map(|j| j.remove("items"));
    }
    Ok(json!({ "list": jobs, "due": due }))
}

// ---- received files --------------------------------------------------------------------------------

fn extension(name: &str) -> String {
    Path::new(name).file_name().map(|n| n.to_string_lossy().into_owned()).and_then(|n| n.rsplit_once('.').map(|(_, e)| e.to_lowercase())).unwrap_or_default()
}

fn category(name: &str) -> &'static str {
    match &*extension(name) {
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "heic" | "heif" | "bmp" | "svg" | "tif" | "tiff" | "avif" => "Images",
        "mp4" | "mkv" | "mov" | "webm" | "avi" | "m4v" | "3gp" | "mpg" | "mpeg" => "Videos",
        "mp3" | "m4a" | "ogg" | "opus" | "wav" | "flac" | "aac" | "oga" => "Audio",
        "pdf" | "doc" | "docx" | "odt" | "txt" | "md" | "xls" | "xlsx" | "ods" | "ppt" | "pptx" | "odp" | "csv" | "rtf" | "epub" | "html" => "Documents",
        "zip" | "rar" | "7z" | "tar" | "gz" | "xz" | "bz2" | "zst" | "deb" | "apk" | "iso" => "Archives",
        _ => "Other",
    }
}

/// `{inbox, files}`: moves files into a folder by kind; where they are now. A received folder stays together, and a
/// file that cannot be moved stays where it is.
fn file(a: &Value) -> Result<Value> {
    let inbox = Path::new(a["inbox"].as_str().context("missing inbox")?);
    let place = |f: &str| -> Option<PathBuf> {
        let mut inside = Path::new(f).strip_prefix(inbox).ok()?.components();
        let (Some(Component::Normal(name)), None) = (inside.next(), inside.next()) else { return None };
        land(Path::new(f), &ensure_dir(inbox, &[category(f)]).ok()?, name.to_str()?).ok()
    };
    Ok(a["files"].as_array().into_iter().flatten().filter_map(Value::as_str).map(|f| place(f).map_or(json!(f), |p| json!(p))).collect())
}

/// Would run as a program when opened: by its name, or by the executable bit.
fn runnable(path: &str) -> bool {
    const KINDS: &[&str] = &["desktop", "sh", "bash", "zsh", "run", "bin", "appimage", "deb", "rpm", "snap", "flatpak", "exe", "msi", "bat", "cmd", "com", "scr", "ps1", "vbs", "js", "jar", "py", "pl", "rb", "apk", "lnk"];
    KINDS.contains(&&*extension(path)) || crate::os::is_program(Path::new(path))
}

/// `{phone, alias, files, text?, clipboard, clipboardFiles, burn, backup, print, clipboardReceive, notifications,
/// printFromDevices}`: `{print: [files], copyText?, copyFiles, say: [{title, body, open?}]}`. What arrived is only
/// ever placed on the clipboard or printed: never opened, run or interpreted.
fn announce(a: &Value) -> Value {
    let on = |k: &str| yes(a, k);
    let phone = on("phone");
    let files: Vec<&str> = a["files"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    let (n, name, words) = (files.len(), &a["alias"], a["text"].as_str());
    let mut notes: Vec<Value> = Vec::new();
    let mut note = |title: Value, body: Value, open: Option<&&str>| {
        if on("notifications") {
            let mut v = json!({ "title": title, "body": body });
            if let Some(f) = open {
                v["open"] = json!(f);
            }
            notes.push(v);
        }
    };
    let mut print: Vec<&str> = Vec::new();
    if on("print") && n > 0 {
        if on("printFromDevices") {
            print = files.iter().copied().filter(|f| !runnable(f)).collect();
            note(say("Printing", json!({})), if n == 1 { say("1 file from {name}", json!({ "name": name })) } else { say("{n} files from {name}", json!({ "n": n, "name": name })) }, None);
        } else {
            note(say("Not printed", json!({})), say("{name} asked to print; printing from devices is off in Settings.", json!({ "name": name })), None);
        }
    }
    let copy = on("clipboardReceive");
    // a plain text send goes on the PC's clipboard too, to be pasted at once
    let plain = !phone && !on("clipboard") && !on("clipboardFiles") && !on("burn") && n == 0 && words.is_some();
    if on("clipboard") {
        note(say("Clipboard", json!({})), say(if copy { "Copied text from {name}" } else { "Text from {name} (see Inbox)" }, json!({ "name": name })), None);
    } else if on("clipboardFiles") {
        let picture = !phone && files.first().is_some_and(|f| ["png", "jpg", "jpeg", "webp", "gif", "bmp"].contains(&&*extension(f)));
        let what = if n != 1 { say("{n} files", json!({ "n": n })) } else { say(if picture { "an image" } else { "a file" }, json!({})) };
        note(say("Clipboard", json!({})), say(if copy { "Copied {what} from {name}: paste it anywhere" } else { "{what} from {name} (see Received)" }, json!({ "what": what, "name": name })), None);
    } else {
        let body = match (n, words) {
            (0, w) => say("Text: {text}", json!({ "text": cut(w.unwrap_or(""), 120) })),
            (1, Some(_)) => say("1 file received with a message", json!({})),
            (1, None) => say("1 file received", json!({})),
            (_, Some(_)) => say("{n} files received with a message", json!({ "n": n })),
            (_, None) => say("{n} files received", json!({ "n": n })),
        };
        if plain && copy {
            note(say("Copied text from {name}", json!({ "name": name })), body, None);
        } else if on("backup") && !phone {
            let saved = if n == 1 { say("1 photo or video saved", json!({})) } else { say("{n} photos or videos saved", json!({ "n": n })) };
            note(say("Photo backup from {name}", json!({ "name": name })), saved, files.first());
        } else {
            note(say("From {name}", json!({ "name": name })), body, files.first());
        }
    }
    let mut out = json!({ "print": print, "copyFiles": copy && on("clipboardFiles") && n > 0, "say": notes });
    if let Some(w) = words.filter(|_| copy && (on("clipboard") || plain)) {
        out["copyText"] = json!(w);
    }
    out
}

// ---- sending --------------------------------------------------------------------------------------

/// `{items}`: `{files, bytes}` a send carries; links inside folders are left out, as the sender does.
fn measure(a: &Value) -> Result<Value> {
    let (mut files, mut bytes) = (0u64, 0u64);
    let items = || a["items"].as_array().into_iter().flatten();
    for i in items() {
        ensure!(if i["kind"] == "text" { i["text"].is_string() } else { i["path"].as_str().is_some_and(|p| Path::new(p).is_absolute()) }, "Invalid item to send.");
    }
    let at = |p: &Path, e: std::io::Error| anyhow::anyhow!("{}: {e}", p.display());
    for i in items() {
        let path = PathBuf::from(text(i, "path"));
        match text(i, "kind") {
            "text" => bytes += text(i, "text").len() as u64,
            "file" => {
                files += 1;
                bytes += fs::metadata(&path).map_err(|e| at(&path, e))?.len();
            }
            _ => {
                let mut todo = vec![path];
                while let Some(dir) = todo.pop() {
                    for e in fs::read_dir(&dir).map_err(|e| at(&dir, e))? {
                        let e = e?;
                        let kind = e.file_type()?;
                        if kind.is_dir() {
                            todo.push(e.path());
                        } else if kind.is_file() {
                            files += 1;
                            bytes += e.metadata()?.len();
                        }
                    }
                }
            }
        }
    }
    Ok(json!({ "files": files, "bytes": bytes }))
}

/// `{code, rooms: [{code, links}], hubs: [wss url], devices: [{reach, host, deviceType}]}`: the link of the room with
/// this code: here, at the hub's internet address, or on another MeshDrop PC of this network; null when none has it.
async fn watch_find(a: &Value) -> Result<Value> {
    let code = text(a, "code").trim().to_uppercase();
    ensure!(code.len() == 6 && code.bytes().all(|b| b.is_ascii_alphanumeric()), "A room code has 6 letters or digits.");
    let list = |k: &str| a[k].as_array().into_iter().flatten();
    if let Some(r) = list("rooms").find(|r| r["code"] == *code) {
        return Ok(r["links"][0].clone());
    }
    let hub = |u: &Value| {
        let u = url::Url::parse(u.as_str()?).ok()?;
        Some(format!("{}://{}", if u.scheme() == "wss" { "https" } else { "http" }, &u[url::Position::BeforeHost..url::Position::AfterPort]))
    };
    let pc = |d: &Value| {
        let host = d["host"].as_str().filter(|h| !h.is_empty() && d["reach"] == "lan" && d["deviceType"] != "mobile")?;
        Some(if host.contains(':') { format!("http://[{host}]:53320") } else { format!("http://{host}:53320") })
    };
    for base in list("hubs").filter_map(hub).chain(list("devices").filter_map(pc)) {
        let url = format!("{base}/w/api/{code}");
        let asked = crate::drive::send("GET", &url, &[], bytes::Bytes::new());
        if matches!(tokio::time::timeout(Duration::from_secs(4), asked).await, Ok(Ok(r)) if (200..300).contains(&r.status)) {
            return Ok(json!(format!("{base}/w/{code}")));
        }
    }
    Ok(Value::Null)
}

/// `app {do, ...}`.
pub async fn call(a: &Value) -> Result<Value> {
    Ok(match text(a, "do") {
        "message" => message(a)?,
        "schedule" => schedule(a)?,
        "announce" => announce(a),
        "runnable" => json!(runnable(text(a, "path"))),
        "page" => match clean(&a["page"]) {
            Some(p) => json!({ "url": link(&p), "page": p }),
            None => Value::Null,
        },
        // these read or move files, or ask other computers
        "file" | "measure" => {
            let a = a.clone();
            tokio::task::spawn_blocking(move || if a["do"] == "file" { file(&a) } else { measure(&a) }).await??
        }
        "watchFind" => watch_find(a).await?,
        other => bail!("unknown app call {other:?}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(msg: Value, more: Value) -> Value {
        let mut a = json!({ "peer": "p", "msg": msg });
        a.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        message(&a).unwrap()
    }

    #[test]
    fn messages_to_a_pc() {
        let refused = |v: Value| (v["status"].as_u64(), v["body"]["error"].as_str().map(String::from));
        let no = |s: u64, e: &str| (Some(s), Some(e.to_string()));
        assert_eq!(refused(ask(json!({ "kind": "input", "events": [] }), json!({}))), no(403, "remote-off"));
        let r = ask(json!({ "kind": "input", "events": [{ "t": "move", "dx": 5000, "dy": 1.5 }, { "t": "key", "k": "c", "mods": ["Control", "x"] }, { "t": "key", "k": "F12" }, { "t": "key", "k": "F13" }, { "t": "text", "s": "é\n€" }] }), json!({ "may": true }));
        let p = r["msg"]["prims"].as_array().unwrap();
        assert_eq!(p[0], json!({ "t": "move", "dx": 2000, "dy": 1.5 }));
        assert_eq!(p[1..].iter().filter(|k| k["down"] == true).map(|k| k["keysym"].as_u64().unwrap()).collect::<Vec<_>>(), [0xffe3, 0x63, 0xffc9, 0xe9, 0xff0d, 0x0100_20ac]);
        assert_eq!(refused(ask(json!({ "kind": "action", "a": "open", "app": "a b" }), json!({ "may": true }))), no(400, "bad-app"));
        assert_eq!(refused(ask(json!({ "kind": "kvm-start" }), json!({ "may": true }))), no(404, "unknown-kind"));
        assert_eq!(refused(ask(json!({ "kind": "open-url", "url": "file:///etc" }), json!({ "openLinks": true }))), no(400, "bad-url"));
        assert_eq!(refused(ask(json!({ "kind": "webcam" }), json!({ "webcam": { "on": true, "deviceId": "q" } }))), no(403, "remote-off"));
        assert_eq!(ask(json!({ "kind": "webcam", "set": { "on": true, "rotate": 45, "camera": "back" } }), json!({}))["msg"]["set"], json!({ "on": true, "camera": "back" }));
        let n = ask(json!({ "kind": "notify", "key": "k", "title": "a\nb", "time": 5 }), json!({ "phoneNotifications": true }));
        assert_eq!((&n["msg"]["title"], &n["msg"]["time"], &n["msg"]["replyable"]), (&json!("a b"), &json!(5), &json!(false)));
        let ring = |c: Value| ask(json!({ "kind": "notify", "key": "k", "call": c }), json!({ "phoneNotifications": true }))["msg"]["call"].clone();
        assert_eq!((ring(json!(true)), ring(json!("yes"))), (json!(true), json!(false)));
        let h = ask(json!({ "kind": "hotspot", "ssid": "net", "psk": "12345678", "hosts": ["1.2.3.4:5", "x:1", "1.2.3.4"] }), json!({}));
        assert_eq!(h["msg"]["hosts"], json!(["1.2.3.4:5"]));
        assert_eq!(refused(ask(json!({ "kind": "hotspot", "ssid": "net", "psk": "short" }), json!({}))), no(400, "bad-hotspot"));
    }

    #[test]
    fn messages_to_a_phone() {
        let e = |m: Value, may: bool| ask(m, json!({ "phone": true, "may": may, "openLinks": true }))["body"]["error"].as_str().unwrap_or("").to_string();
        assert_eq!(e(json!({ "kind": "input" }), true), "remote-off");
        assert_eq!(e(json!({ "kind": "phone", "op": "dial", "to": "12;34" }), false), "bad-number");
        assert_eq!(e(json!({ "kind": "phone", "op": "dial", "to": " +90 12 " }), false), "");
        assert_eq!(e(json!({ "kind": "cast-start", "what": "mic" }), false), "remote-off");
        assert_eq!(e(json!({ "kind": "mesh-invite", "uri": "x" }), false), "bad-invite");
        assert_eq!(e(json!({ "kind": "handoff", "url": "HTTPS://a.b/c" }), false), "");
        assert_eq!((e(json!({ "kind": "audio-transport", "mode": "pcm" }), false), e(json!({ "kind": "webcam" }), true)), (String::new(), "unknown-kind".into()));
    }

    #[test]
    fn pages() {
        let url = |p: Value| link(&clean(&p).unwrap()).unwrap();
        assert_eq!(url(json!({ "url": "https://www.youtube.com/watch?v=a&t=5s&x=1", "time": 90.7 })), "https://www.youtube.com/watch?v=a&t=90s&x=1");
        assert_eq!(url(json!({ "url": "https://youtu.be/a", "time": 1 })), "https://youtu.be/a");
        assert_eq!(url(json!({ "url": "https://a.b/c#d", "scroll": 0.5, "text": "one  two-three" })), "https://a.b/c#d:~:text=one%20two%2Dthree");
        assert_eq!(url(json!({ "url": "https://a.b/c", "scroll": 0.5, "text": "é" })), "https://a.b/c#:~:text=%C3%A9");
        assert!(clean(&json!({ "url": "javascript:alert(1)" })).is_none());
    }

    #[test]
    fn waiting_sends_and_filing() {
        let dir = std::env::temp_dir().join(format!("md-app-{}", std::process::id()));
        fs::create_dir_all(dir.join("in/folder")).unwrap();
        let f = dir.join("scheduled.json");
        let go = |more: Value| {
            let mut a = json!({ "file": f, "now": 1000 });
            a.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            schedule(&a)
        };
        let job = |id: &str, at: i64| json!({ "change": "add", "job": { "id": id, "at": at, "targets": ["x"], "items": [{ "kind": "file", "path": "/a/b.txt" }, { "kind": "text", "text": "hi" }] } });
        go(job("late", 5000)).unwrap();
        let l = go(job("soon", 2000)).unwrap();
        assert_eq!(l["list"][0], json!({ "id": "soon", "at": 2000, "targets": ["x"], "names": ["b.txt", "Text"] }));
        assert_eq!(go(job("far", 400 * DAY_MS)).unwrap_err().to_string(), "Pick a time within a year.");
        let d = go(json!({ "change": "due", "now": 3000 })).unwrap();
        assert_eq!((&d["due"][0]["id"], &d["due"][0]["items"][1]["text"], &d["list"][0]["id"]), (&json!("soon"), &json!("hi"), &json!("late")));
        assert_eq!(go(json!({ "change": "cancel", "id": "late" })).unwrap()["list"], json!([]));

        let inbox = dir.join("in");
        for n in ["a.JPG", "b", "folder/c.pdf"] {
            fs::write(inbox.join(n), "12345").unwrap();
        }
        let moved = file(&json!({ "inbox": inbox, "files": [inbox.join("a.JPG"), inbox.join("b"), inbox.join("folder/c.pdf"), inbox.join("gone.pdf")] })).unwrap();
        assert_eq!(moved, json!([inbox.join("Images").join("a.JPG"), inbox.join("Other").join("b"), inbox.join("folder/c.pdf"), inbox.join("gone.pdf")]));
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc", inbox.join("folder/link")).unwrap();
        assert_eq!(measure(&json!({ "items": [{ "kind": "dir", "path": inbox }, { "kind": "text", "text": "é" }] })).unwrap(), json!({ "files": 3, "bytes": 17 }));
        assert!(measure(&json!({ "items": [{ "kind": "file", "path": "a" }] })).is_err());
        assert!(runnable("/x/a.SH") && !runnable("/etc/hostname"));
        assert_eq!(runnable("/bin/true"), cfg!(unix));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn what_is_said() {
        let a = |v: Value| announce(&{
            let mut a = json!({ "alias": "Bee", "files": [], "clipboardReceive": true, "notifications": true });
            a.as_object_mut().unwrap().extend(v.as_object().unwrap().clone());
            a
        });
        let r = a(json!({ "text": "hi" }));
        assert_eq!((&r["copyText"], &r["say"][0]["title"]["t"]), (&json!("hi"), &json!("Copied text from {name}")));
        let r = a(json!({ "text": "hi", "phone": true }));
        assert_eq!((&r["copyText"], &r["say"][0]["title"]["t"]), (&Value::Null, &json!("From {name}")));
        let r = a(json!({ "files": ["/i/a.png"], "clipboardFiles": true }));
        assert_eq!((&r["copyFiles"], &r["say"][0]["body"]["vars"]["what"]["t"]), (&json!(true), &json!("an image")));
        let r = a(json!({ "files": ["/i/a.pdf", "/i/b.sh"], "print": true, "printFromDevices": true }));
        assert_eq!((&r["print"], r["say"].as_array().unwrap().len(), &r["say"][1]["open"]), (&json!(["/i/a.pdf"]), 2, &json!("/i/a.pdf")));
        assert_eq!(a(json!({ "text": "x", "burn": true, "notifications": false })), json!({ "print": [], "copyFiles": false, "say": [] }));
    }
}
