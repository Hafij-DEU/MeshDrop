//! `phone-sessions [PREFERRED_SERIAL]`: what every adb phone is playing, as JSON on stdout (was the
//! polling in phone-media.ts: `adb devices -l`, then one shell call per phone, parsed here). Each phone is
//! asked in its own thread. `[{"serial","model","package","status","title","artist","album","actions"}]`.

use anyhow::Result;
use serde_json::{json, Value};
use std::process::{Command, Stdio};

const AUDIO_MARK: &str = "@@MESHDROP_AUDIO@@";
/// The same shell script as phone-media.ts: the media sessions, then "pid PID PACKAGE" for each app whose
/// media sound is playing now.
const POLL_SCRIPT: &str = "dumpsys media_session; echo @@MESHDROP_AUDIO@@; for p in $(dumpsys audio | grep 'state:started' | grep -E 'usage=USAGE_(MEDIA|GAME)' | sed -n 's/.*u\\/pid:[0-9]*\\/\\([0-9]*\\) .*/\\1/p'); do echo \"pid $p $(tr '\\0' ' ' < /proc/$p/cmdline | cut -d' ' -f1)\"; done";

const NEXT: u32 = 32;
const PREVIOUS: u32 = 16;
const PLAY_PAUSE: u32 = 512 | 4 | 2;

#[derive(Debug, PartialEq)]
pub(crate) struct Session {
    package: String,
    playing: bool,
    title: String,
    artist: String,
    album: String,
    actions: u32,
}

fn clean(s: &str) -> String {
    let s = s.trim();
    if s == "null" { String::new() } else { s.chars().take(250).collect() }
}

/// "Title, Artist, Album" where the title itself may hold commas: the last two fields are the artist and album.
fn split_description(d: &str) -> (String, String, String) {
    let parts: Vec<&str> = d.rsplitn(3, ", ").collect();
    match parts.as_slice() {
        [album, artist, title] => (clean(title), clean(artist), clean(album)),
        _ => (clean(d), String::new(), String::new()),
    }
}

fn app_name(pkg: &str) -> String {
    const SKIP: &[&str] = &["com", "org", "net", "io", "app", "apps", "android", "google", "mobile", "client", "morphe", "vanced", "revanced"];
    let part = pkg.split('.').filter(|p| !SKIP.contains(p)).last().unwrap_or(pkg);
    let mut out = String::new();
    let mut start = true;
    for c in part.chars() {
        let c = if c == '_' || c == '-' { ' ' } else { c };
        out.extend(if start { c.to_uppercase().collect::<Vec<_>>() } else { vec![c] });
        start = !c.is_alphanumeric();
    }
    if let Some(rest) = out.strip_prefix("Youtube") { format!("YouTube{rest}") } else { out }
}

/// One `package=` block of `dumpsys media_session`: (active, (state code, actions), description).
fn block_info(block: &str) -> (bool, Option<(u32, u32)>, String) {
    let active = block.lines().any(|l| l.trim() == "active=true");
    let state = block.lines().find_map(|l| {
        let rest = l.trim().strip_prefix("state=PlaybackState {state=")?;
        let from = rest.split_once('(').map_or(rest, |(_, inner)| inner);
        let code: String = from.chars().take_while(char::is_ascii_digit).collect();
        let actions = l.split("actions=").nth(1).map(|a| a.chars().take_while(char::is_ascii_digit).collect::<String>()).and_then(|a| a.parse().ok()).unwrap_or(0);
        Some((code.parse().ok()?, actions))
    });
    let description = block
        .lines()
        .find_map(|l| l.trim().strip_prefix("metadata:").and_then(|m| m.split_once("description=")).map(|(_, d)| d.to_string()))
        .unwrap_or_default();
    (active, state, description)
}

pub(crate) fn parse(full: &str) -> Option<Session> {
    let (dump, audio) = full.split_once(AUDIO_MARK).unwrap_or((full, ""));
    let preferred = dump.lines().find_map(|l| l.trim().strip_prefix("Media button session is ").and_then(|r| r.split('/').next()).map(str::to_string));
    // blocks start at a line "package=NAME"
    let mut all: Vec<(String, String)> = Vec::new();
    let mut name: Option<String> = None;
    let mut body = String::new();
    for line in dump.lines() {
        if let Some(n) = line.trim().strip_prefix("package=") {
            if let Some(prev) = name.take() {
                all.push((prev, std::mem::take(&mut body)));
            }
            name = Some(n.trim().to_string());
        } else if name.is_some() {
            body.push_str(line);
            body.push('\n');
        }
    }
    if let Some(prev) = name {
        all.push((prev, body));
    }
    let mut records = Vec::new();
    for (package, block) in &all {
        let (active, state, description) = block_info(block);
        let Some((code, actions)) = state else { continue };
        if !active || ![2, 3, 4, 5, 6, 8].contains(&code) {
            continue;
        }
        let (title, artist, album) = split_description(&description);
        records.push(Session { package: package.clone(), playing: code != 2, title, artist, album, actions });
    }
    let pick = records.iter().position(|r| r.playing && Some(&r.package) == preferred.as_ref()).or_else(|| records.iter().position(|r| r.playing));
    if let Some(i) = pick {
        return Some(records.swap_remove(i));
    }
    // sound playing while the app's own session says stopped
    let sounding = audio
        .lines()
        .filter_map(|l| l.strip_prefix("pid "))
        .filter_map(|l| l.split_whitespace().nth(1))
        .map(|c| c.split(':').next().unwrap_or(c))
        .find(|p| p.contains('.') && *p != "io.github.hafijbge.meshdrop" && p.starts_with(|c: char| c.is_ascii_alphabetic()));
    if let Some(pkg) = sounding {
        let (title, artist, album) = all.iter().find(|(n, _)| n == pkg).map(|(_, b)| split_description(&block_info(b).2)).unwrap_or_default();
        let nice = app_name(pkg);
        return Some(Session {
            package: pkg.to_string(),
            playing: true,
            title: if title.is_empty() { format!("Playing in {nice}") } else { title },
            artist: if artist.is_empty() { nice } else { artist },
            album,
            actions: PLAY_PAUSE | NEXT | PREVIOUS,
        });
    }
    let i = records.iter().position(|r| Some(&r.package) == preferred.as_ref()).unwrap_or(0);
    (!records.is_empty()).then(|| records.swap_remove(i))
}

fn adb(args: &[&str]) -> String {
    Command::new("adb").args(args).stdin(Stdio::null()).stderr(Stdio::null()).output().map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default()
}

pub fn run(args: &[String]) -> Result<()> {
    let prior = args.first().cloned().unwrap_or_default();
    let mut devices: Vec<(String, String)> = adb(&["devices", "-l"])
        .lines()
        .filter_map(|row| {
            let mut f = row.split_whitespace();
            let (serial, state) = (f.next()?, f.next()?);
            let model = f.find_map(|x| x.strip_prefix("model:")).map(|m| m.replace('_', " ")).unwrap_or_else(|| "Android".into());
            (state == "device").then(|| (serial.to_string(), model))
        })
        .collect();
    devices.sort_by_key(|(s, _)| *s != prior);
    let handles: Vec<_> = devices
        .into_iter()
        .map(|(serial, model)| {
            std::thread::spawn(move || {
                let dump = adb(&["-s", &serial, "shell", POLL_SCRIPT]);
                parse(&dump).map(|s| {
                    json!({ "serial": serial, "model": model, "package": s.package, "status": if s.playing { "Playing" } else { "Paused" },
                            "title": s.title, "artist": s.artist, "album": s.album, "actions": s.actions })
                })
            })
        })
        .collect();
    let out: Vec<Value> = handles.into_iter().filter_map(|h| h.join().ok().flatten()).collect();
    println!("{}", Value::Array(out));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAYING: &str = "  Media button session is example.music/Player/1\n    package=example.music\n    active=true\n    state=PlaybackState {state=PLAYING(3), position=5, actions=562}\n    metadata: size=3, description=Song, live, Artist, Album\n";

    #[test]
    fn parses_playing_with_commas_in_title() {
        let s = parse(PLAYING).unwrap();
        assert_eq!((s.title.as_str(), s.artist.as_str(), s.album.as_str(), s.playing, s.actions), ("Song, live", "Artist", "Album", true, 562));
        assert!(parse(&PLAYING.replace("active=true", "active=false")).is_none());
    }

    #[test]
    fn sound_without_a_playing_session() {
        let stopped = format!("  package=app.morphe.android.youtube\n    active=false\n    state=PlaybackState {{state=1, actions=8192}}\n    metadata: size=3, description=Video | x, Channel, Channel\n{AUDIO_MARK}\npid 99 io.github.hafijbge.meshdrop\npid 5 app.morphe.android.youtube\n");
        let s = parse(&stopped).unwrap();
        assert_eq!((s.title.as_str(), s.artist.as_str(), s.playing), ("Video | x", "Channel", true));
        let bare = parse(&format!("{AUDIO_MARK}\npid 5 org.example.video_app\n")).unwrap();
        assert_eq!(bare.title, "Playing in Video App");
    }
}
