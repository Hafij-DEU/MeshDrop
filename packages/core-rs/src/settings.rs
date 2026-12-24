//! The apps' settings: one JSON file (0600) next to the engine's config. Every change is validated as
//! a whole; an invalid one changes nothing. The rules of the PC app and of the Android app differ, so
//! each call says whose settings they are (`kind`: "desktop" or "android").
//!
//! Nothing is kept here between calls: on Android the file itself says whether this core is used.

use anyhow::{bail, Context, Result};
use serde_json::{json, Map, Value};
use std::path::Path;

use crate::trust::write_file_atomic;

type Fields = Map<String, Value>;
/// What is wrong with a setting, in words for the user.
type Check = std::result::Result<(), String>;

const ANDROID_INBOX: &str = "Download/MeshDrop";
const BT_KBPS: [i64; 5] = [8, 12, 16, 24, 32];
const TRANSPORTS: [&str; 5] = ["classic", "udp-opus", "adpcm", "ultra", "pcm"];

fn bad<T>(message: impl Into<String>) -> std::result::Result<T, String> {
    Err(message.into())
}

fn hex64(v: &Value) -> bool {
    v.as_str().is_some_and(|s| s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

/// A whole number, also when it came as 5.0.
fn int(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_f64().filter(|f| f.fract() == 0.0 && f.abs() < 9e15).map(|f| f as i64))
}

fn one_of(v: &Value, names: &[&str]) -> bool {
    v.as_str().is_some_and(|s| names.contains(&s))
}

/// Controls and bidi overrides never belong in a name shown to other devices.
fn unprintable(c: char) -> bool {
    matches!(c, '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}' | '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

fn alias(v: &Value) -> Check {
    match v.as_str() {
        Some(s) if !s.is_empty() && s.encode_utf16().count() <= 64 && !s.chars().any(unprintable) => Ok(()),
        _ => bad("The device name must be 1–64 characters, without control characters."),
    }
}

fn port(v: &Value) -> Check {
    match int(v) {
        Some(0 | 1024..=65535) => Ok(()),
        _ => bad("The port must be between 1024 and 65535 (or 0 for any free port)."),
    }
}

fn links(v: &Value) -> Check {
    match v.as_object() {
        Some(m) if m.len() <= 256 && m.iter().all(|(id, mode)| hex64(&json!(id)) && one_of(mode, &["auto", "wifi", "bt"])) => Ok(()),
        _ => bad("Invalid connection choice for a device."),
    }
}

fn bt_sound(v: &Value) -> Check {
    match int(v) {
        Some(k) if BT_KBPS.contains(&k) => Ok(()),
        _ => bad("Sound over Bluetooth must be 8, 12, 16, 24 or 32 kbit/s."),
    }
}

/// A writable directory, or a path whose nearest existing ancestor is one.
fn writable_dir_or_creatable(p: &Path) -> bool {
    match p.ancestors().find(|a| a.exists()) {
        Some(a) => crate::os::writable_dir(a),
        None => false,
    }
}

fn hotkey(v: &Value) -> bool {
    let key = |k: &str| matches!(k, "ctrl" | "shift" | "alt" | "super") || ((1..=3).contains(&k.len()) && k.bytes().all(|b| b.is_ascii_digit()));
    one_of(v, &["superz", "ctrlshift", "shifts", "ctrl2"])
        || v.as_str().and_then(|s| s.strip_prefix("combo:")).is_some_and(|c| (2..=3).contains(&c.split('+').count()) && c.split('+').all(key))
}

fn kvm(v: &Value) -> bool {
    let absent_or = |k: &str, ok: &dyn Fn(&Value) -> bool| v.get(k).is_none_or(ok);
    let Some(targets) = v["targets"].as_array() else { return false };
    let target = |t: &Value| {
        hex64(&t["deviceId"])
            && one_of(&t["side"], &["left", "right", "top", "bottom", "off"])
            && one_of(&t["mode"], &["a11y", "adb"])
            && t.get("serial").is_none_or(|s| s.as_str().is_some_and(|s| s.len() <= 80 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))))
    };
    let mut sides: Vec<&str> = targets.iter().filter_map(|t| t["side"].as_str()).filter(|s| *s != "off").collect();
    let used = sides.len();
    sides.sort_unstable();
    sides.dedup();
    v["on"].is_boolean()
        && targets.len() <= 8
        && targets.iter().all(target)
        && sides.len() == used
        && v["speed"].as_f64().is_some_and(|s| (0.25..=8.0).contains(&s))
        && one_of(&v["rightClick"], &["back", "click"])
        && absent_or("accel", &|a| one_of(a, &["off", "low", "medium", "high"]))
        && absent_or("edges", &Value::is_boolean)
        && absent_or("hotkey", &hotkey)
}

fn desktop(s: &Fields) -> Check {
    let f = |k: &str| s.get(k).unwrap_or(&Value::Null);
    let whole = |k: &str, min: i64, max: i64| int(f(k)).is_some_and(|n| (min..=max).contains(&n));
    let device = |v: &Value| v.get("deviceId").is_none_or(hex64);
    alias(f("alias"))?;
    if !f("inbox").as_str().is_some_and(|p| Path::new(p).is_absolute() && writable_dir_or_creatable(Path::new(p))) {
        return bad(format!("Cannot save received files in {}: choose a folder you can write to.", f("inbox")));
    }
    port(f("port"))?;
    if !whole("guestMinutes", 5, 1440) {
        return bad("A guest link must last between 5 minutes and 24 hours (1440 minutes).");
    }
    if !whole("cleanupDays", 0, 3650) {
        return bad("Clean-up must be 0 (never) or a number of days up to 3650.");
    }
    if !f("remoteFrom").as_array().is_some_and(|l| l.len() <= 64 && l.iter().all(hex64)) {
        return bad("Invalid list of devices that may control this PC.");
    }
    if let Some(w) = s.get("webcam") {
        let turned = int(&w["rotate"]).is_some_and(|r| [0, 90, 180, 270].contains(&r));
        if !(w["on"].is_boolean() && device(w) && one_of(&w["camera"], &["front", "back"]) && w["mirror"].is_boolean() && turned) {
            return bad("Invalid phone webcam setting.");
        }
    }
    if let Some(m) = s.get("phoneMic") {
        if !(m["on"].is_boolean() && device(m)) {
            return bad("Invalid phone microphone setting.");
        }
    }
    if !kvm(f("kvm")) {
        return bad("Invalid keyboard and mouse settings (one phone per screen edge).");
    }
    links(f("deviceLinks"))?;
    bt_sound(f("btSoundKbps"))?;
    if s.get("audioTransport").is_some_and(|t| !one_of(t, &TRANSPORTS)) {
        return bad("Audio transport must be 'classic', 'udp-opus', 'adpcm', or 'ultra'.");
    }
    let word = |w: &str, max: usize| w.len() <= max && !w.contains('/');
    if s.get("phoneBrowsers").is_some_and(|m| !m.as_object().is_some_and(|m| m.len() <= 32 && m.iter().all(|(app, b)| word(app, 50) && b.as_str().is_some_and(|b| word(b, 200))))) {
        return bad("Invalid browser for a phone app.");
    }
    for k in [
        "discovery", "autostart", "startHidden", "closeToTray", "clipboardReceive", "clipboardSync", "notifications", "openLinks", "phoneNotifications", "phoneMusic",
        "printFromDevices", "sortInbox", "sendReceipts", "bluetooth", "allBluetooth", "tetherNoData", "countDevice",
    ] {
        if !f(k).is_boolean() {
            return bad(format!("Invalid value for {k}."));
        }
    }
    Ok(())
}

/// One setting of the phone, checked and as it is kept.
fn android(k: &str, v: &Value) -> std::result::Result<Value, String> {
    let invalid = || format!("Invalid value for {k}.");
    let within = |min: i64, max: i64, message: &str| match v.as_i64() {
        Some(n) if (min..=max).contains(&n) => Ok(()),
        Some(_) => bad(message),
        None => Err(invalid()),
    };
    match k {
        "alias" => alias(v)?,
        "inbox" if v == ANDROID_INBOX => {}
        "inbox" => return bad("On Android, received files always go to Download/MeshDrop for now."),
        "port" => port(v)?,
        "backupTarget" if v == "" || hex64(v) => {}
        "backupSince" if v.as_i64().is_some_and(|n| n >= 0) => {}
        "notifyTo" | "remoteFrom" => {
            let ids = v.as_array().filter(|l| l.len() <= 64 && l.iter().all(hex64)).ok_or_else(invalid)?;
            let mut out: Vec<Value> = Vec::new();
            for id in ids {
                if !out.contains(id) {
                    out.push(id.clone());
                }
            }
            return Ok(Value::Array(out));
        }
        "deviceLinks" => links(v)?,
        "cleanupDays" => within(0, 3650, "Clean-up must be 0 (never) or up to 3650 days.")?,
        "guestMinutes" => within(5, 1440, "A guest link works for 5 minutes to 24 hours.")?,
        "btSoundKbps" => bt_sound(v)?,
        "audioTransport" if one_of(v, &TRANSPORTS) => {}
        "audioTransport" => return bad("audioTransport must be 'classic', 'udp-opus', 'adpcm', or 'ultra'."),
        "discovery" | "autostart" | "startHidden" | "closeToTray" | "clipboardReceive" | "clipboardSync" | "notifications" | "bluetooth" | "allBluetooth" | "tetherNoData"
        | "openLinks" | "phoneNotifications" | "sendReceipts" | "printFromDevices" | "sortInbox" | "shareFiles" | "rustEngine" | "countDevice"
            if v.is_boolean() => {}
        _ => return Err(invalid()),
    }
    Ok(v.clone())
}

/// `current` with `patch` in it, when every value is valid.
fn patched(phone: bool, current: &Fields, patch: &Fields) -> std::result::Result<Fields, String> {
    let mut next = current.clone();
    for (k, v) in patch {
        let Some(slot) = next.get_mut(k) else { return bad(format!("Unknown setting {k}.")) };
        *slot = if phone { android(k, v)? } else { v.clone() };
    }
    if !phone {
        desktop(&next)?;
    }
    Ok(next)
}

/// The saved settings over the defaults. A missing or damaged file: the defaults. On the phone a bad
/// field alone falls back to its default; on the PC the whole file does.
fn load(phone: bool, file: &Path, defaults: &Fields) -> Fields {
    let saved = std::fs::read(file).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    let Some(Value::Object(saved)) = saved else { return defaults.clone() };
    let mut s = defaults.clone();
    for (k, slot) in &mut s {
        match saved.get(k) {
            Some(v) if phone => *slot = android(k, v).unwrap_or_else(|_| slot.clone()),
            Some(v) => *slot = v.clone(),
            None => {}
        }
    }
    if phone || desktop(&s).is_ok() {
        s
    } else {
        defaults.clone()
    }
}

fn save(phone: bool, file: &Path, s: &Fields) -> Result<()> {
    let text = if phone { serde_json::to_vec(s)? } else { serde_json::to_vec_pretty(s)? };
    write_file_atomic(file, &text, false)
}

/// `settings {kind, do, …}`:
/// - `load {file, defaults}`: `{settings}`
/// - `preview {current, patch}`: `{settings}` or `{invalid: message}`; nothing is saved
/// - `set {file, current, patch}`: the same, saved
/// - `restore {file, current}`: saves `current` as it is (rollback after a failed restart)
pub fn call(req: &Value) -> Result<Value> {
    let phone = match req["kind"].as_str() {
        Some("android") => true,
        Some("desktop") => false,
        _ => bail!("bad settings kind"),
    };
    let fields = |k: &str| req[k].as_object().with_context(|| format!("missing {k}"));
    let file = || req["file"].as_str().map(Path::new).context("missing file");
    let what = req["do"].as_str().unwrap_or("");
    let settings = match what {
        "load" => load(phone, file()?, fields("defaults")?),
        "preview" | "set" => match patched(phone, fields("current")?, fields("patch")?) {
            Ok(next) => {
                if what == "set" {
                    save(phone, file()?, &next)?;
                }
                next
            }
            Err(message) => return Ok(json!({ "invalid": message })),
        },
        "restore" => {
            let s = fields("current")?;
            save(phone, file()?, s)?;
            s.clone()
        }
        _ => bail!("bad settings call {what:?}"),
    };
    Ok(json!({ "settings": settings }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pc(inbox: &Path) -> Value {
        json!({
            "alias": "pc", "inbox": inbox, "port": 53318, "discovery": true, "autostart": false, "startHidden": false, "closeToTray": true, "clipboardReceive": true,
            "clipboardSync": false, "notifications": true, "guestMinutes": 60, "remoteFrom": [], "webcam": { "on": false, "camera": "front", "mirror": false, "rotate": 0 },
            "phoneMic": { "on": false }, "phoneMusic": true, "kvm": { "on": false, "targets": [], "speed": 1, "accel": "medium", "rightClick": "back" }, "openLinks": true,
            "shareFiles": true, "phoneNotifications": true, "printFromDevices": true, "sortInbox": false, "sendReceipts": true, "cleanupDays": 0, "bluetooth": true,
            "allBluetooth": false, "deviceLinks": {}, "tetherNoData": true, "btSoundKbps": 12, "audioTransport": "classic", "audioQos": true, "phoneBrowsers": {}, "countDevice": true
        })
    }

    fn preview(kind: &str, current: &Value, patch: Value) -> Value {
        call(&json!({ "kind": kind, "do": "preview", "current": current, "patch": patch })).unwrap()
    }

    #[test]
    fn the_pc_checks_every_setting() {
        let dir = std::env::temp_dir().join(format!("md-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let s = pc(&dir);
        let id = "a".repeat(64);
        let phone = |side: &str| json!({ "deviceId": id, "side": side, "mode": "adb" });
        let keys = |more: Value| {
            let mut k = s["kvm"].clone();
            k.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            json!({ "kvm": k })
        };
        for ok in [
            json!({}), json!({ "port": 0 }), json!({ "alias": "é".repeat(64) }), json!({ "inbox": dir.join("new/inbox") }), json!({ "deviceLinks": { &id: "bt" } }),
            keys(json!({ "targets": [phone("left"), phone("right"), phone("off"), phone("off")] })), keys(json!({ "hotkey": "combo:ctrl+alt+38" })), keys(json!({ "speed": 0.25 })),
            json!({ "webcam": { "on": true, "deviceId": id, "camera": "back", "mirror": true, "rotate": 270 } }), json!({ "phoneBrowsers": { "whatsapp": "brave_brave" } }),
        ] {
            assert!(preview("desktop", &s, ok.clone())["settings"].is_object(), "{ok}");
        }
        for no in [
            json!({ "port": 80 }), json!({ "port": 1.5 }), json!({ "alias": "" }), json!({ "alias": "\u{202e}evil" }), json!({ "alias": "😀".repeat(33) }), json!({ "inbox": "relative" }),
            json!({ "inbox": "/proc/no" }), json!({ "bogus": true }), json!({ "notifications": "yes" }), json!({ "deviceLinks": [] }), json!({ "deviceLinks": { "x": "bt" } }),
            json!({ "btSoundKbps": 20 }), json!({ "audioTransport": "x" }), json!({ "remoteFrom": ["x"] }), keys(json!({ "targets": [phone("left"), phone("left")] })),
            keys(json!({ "hotkey": "combo:ctrl" })), keys(json!({ "hotkey": "combo:ctrl+x" })), keys(json!({ "speed": 9 })), keys(json!({ "accel": null })),
            json!({ "webcam": { "on": true, "camera": "back", "mirror": true, "rotate": 45 } }), json!({ "phoneBrowsers": "x" }), json!({ "phoneBrowsers": { "whatsapp": 1 } }), json!({ "phoneBrowsers": { "whatsapp": "../x" } }),
        ] {
            assert!(preview("desktop", &s, no.clone())["invalid"].is_string(), "{no}");
        }
        // saved and read back; one bad field in the file: all defaults
        let file = dir.join("s.json");
        let set = call(&json!({ "kind": "desktop", "do": "set", "file": file, "current": s, "patch": { "alias": "Laptop ✓" } })).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), serde_json::to_string_pretty(&set["settings"]).unwrap());
        let load = || call(&json!({ "kind": "desktop", "do": "load", "file": file, "defaults": s })).unwrap()["settings"].clone();
        assert_eq!(load(), set["settings"]);
        std::fs::write(&file, r#"{"alias":"x","port":80}"#).unwrap();
        assert_eq!(load(), s);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_phone_keeps_the_good_fields() {
        let id = "b".repeat(64);
        let s = json!({ "alias": "Pixel", "inbox": ANDROID_INBOX, "port": 53318, "guestMinutes": 60, "notifyTo": [], "backupTarget": "", "backupSince": 0, "rustEngine": false });
        assert_eq!(preview("android", &s, json!({ "notifyTo": [id, id] }))["settings"]["notifyTo"], json!([id]));
        for no in [json!({ "inbox": "/sdcard" }), json!({ "backupSince": -1 }), json!({ "guestMinutes": 4 }), json!({ "backupTarget": "x" }), json!({ "rustEngine": 1 }), json!({ "kvm": {} })] {
            assert!(preview("android", &s, no.clone())["invalid"].is_string(), "{no}");
        }
        let file = std::env::temp_dir().join(format!("md-phone-settings-{}.json", std::process::id()));
        std::fs::write(&file, r#"{"alias":"Phone","port":80,"rustEngine":true,"old":1}"#).unwrap();
        let got = call(&json!({ "kind": "android", "do": "load", "file": file, "defaults": s })).unwrap();
        std::fs::remove_file(&file).unwrap();
        assert_eq!((&got["settings"]["alias"], &got["settings"]["port"], &got["settings"]["rustEngine"], got["settings"].get("old")), (&json!("Phone"), &json!(53318), &json!(true), None));
    }
}
