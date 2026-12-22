//! `desk`: Android Desk's windows (was in engines.ts): one process for as long as the app runs. It starts
//! scrcpy for a phone's desktop, its screen, one app or an App Group, fills the dock of those windows, does
//! what their toolbar asks, and keeps a phone's theme like the PC's.
//!
//! JSON lines. In: `{id, op, ...}`, first `setup {engine?, toolbar?, plain?, dex?, icons, hold, dark}`; then
//! `launch {opts}`, `group {opts}`, `groupClose {window, pkg}`, `orient {window, orient}`, `close {window}`,
//! `closeAll`, `apps {serial}`, `theme {serial, enabled?}`, `dark {dark}`, `quit`. Out: `{id, value}` or
//! `{id, error}`; `{windows}` whenever they changed; `{problem}` for what a toolbar could not do.
//! When the input ends, the windows close and the phones get their own settings back.

use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use unicode_normalization::{char::is_combining_mark, UnicodeNormalization};

use crate::android_desk::{is_pkg, is_serial, op, output, pretty_pkg};
use crate::desk_awake::Awake;

#[derive(Default)]
struct Setup {
    /// scrcpy with MeshDrop's toolbar, any scrcpy, and the plain one (it can turn a phone's panel off).
    toolbar: Option<String>,
    engine: Option<String>,
    plain: Option<String>,
    dex: String,
    icons: PathBuf,
}

struct App {
    pkg: String,
    label: String,
}

struct Desk {
    child: Arc<Mutex<Child>>,
    opts: Value,
    kind: &'static str,
    label: String,
    audio: bool,
    orient: Option<&'static str>,
    display: Option<u32>,
    /// An App Group's apps, and the one in front.
    apps: Vec<String>,
    active: Option<String>,
    /// A toolbar action is under way.
    moving: bool,
    dock: Option<PathBuf>,
    /// Icons asked of the phone already.
    asked: HashSet<String>,
    asking: Arc<Mutex<()>>,
}

impl Desk {
    fn serial(&self) -> &str {
        self.opts["serial"].as_str().unwrap_or("")
    }

    /// The app in front.
    fn app(&self) -> Option<String> {
        if self.kind == "group" {
            self.active.clone()
        } else {
            text(&self.opts, "pkg").map(String::from)
        }
    }

    fn view(&self, id: u64) -> Value {
        let mut v = json!({ "id": id, "serial": self.serial(), "kind": self.kind, "label": self.label, "audio": self.audio });
        for (key, value) in [("pkg", text(&self.opts, "pkg").map(Value::from)), ("displayId", self.display.map(Value::from)), ("orient", self.orient.map(Value::from)), ("active", self.active.clone().map(Value::from))] {
            if let Some(value) = value {
                v[key] = value;
            }
        }
        if self.kind == "group" {
            v["apps"] = json!(self.apps);
        }
        v
    }
}

#[derive(Default)]
struct State {
    setup: Setup,
    desks: BTreeMap<u64, Desk>,
    last: u64,
    /// Phones a window is being opened on: they stay awake although they have none yet.
    opening: Vec<String>,
    dark: bool,
    /// Each phone's apps, and when they were read.
    catalog: HashMap<String, (Instant, Vec<App>)>,
    /// Phones whose theme follows the PC: what it was before, and what was set.
    themes: HashMap<String, (String, String)>,
    /// One at a time for each of these ("group SERIAL", "apps SERIAL", "theme SERIAL").
    turns: HashMap<String, Arc<Mutex<()>>>,
}

pub struct Session {
    state: Mutex<State>,
    changed: Condvar,
    awake: Awake,
}

fn text<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v[k].as_str().filter(|s| !s.is_empty())
}

fn say(v: &Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{v}");
    let _ = out.flush();
}

fn problem(e: &anyhow::Error) {
    say(&json!({ "problem": e.to_string() }));
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// "1280x800" or "1280x800/180": the two sides and what follows them.
fn sides(size: &str) -> Option<(u32, u32, &str)> {
    let (wh, dpi) = size.split_once('/').map_or((size, ""), |(a, _)| (a, &size[a.len()..]));
    let (w, h) = wh.split_once('x')?;
    let digits = |s: &str, from: usize, to: usize| (from..=to).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
    (digits(w, 3, 4) && digits(h, 3, 4) && (dpi.is_empty() || digits(&dpi[1..], 2, 3))).then(|| (w.parse().unwrap_or(0), h.parse().unwrap_or(0), dpi))
}

fn size_of<'a>(v: Option<&'a str>, or: &'a str) -> &'a str {
    v.filter(|s| sides(s).is_some()).unwrap_or(or)
}

/// The size turned portrait (taller than wide) or landscape; the dpi stays.
fn turned(size: &str, orient: &str) -> String {
    let Some((a, b, dpi)) = sides(size) else { return size.into() };
    let (long, short) = (a.max(b), a.min(b));
    if orient == "portrait" {
        format!("{short}x{long}{dpi}")
    } else {
        format!("{long}x{short}{dpi}")
    }
}

/// A window's virtual display, from scrcpy's log ("… on display 48", "New display: … (id=48)").
fn display_from(line: &str) -> Option<u32> {
    let number = |after: &str| {
        let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
        digits.parse().ok()
    };
    let lower = line.to_ascii_lowercase();
    line.split_once("on display ")
        .and_then(|(_, r)| number(r))
        .or_else(|| line.split_once("New display").and_then(|(_, r)| r.split_once("(id=")).and_then(|(_, r)| number(r)))
        .or_else(|| lower.split_once("display id").and_then(|(_, r)| number(r.trim_start_matches([':', '=', ' ']))))
}

/// A name the toolbar can draw: plain ASCII.
fn dock_label(label: &str, pkg: &str) -> String {
    let plain: String = label.nfkd().filter(|c| !is_combining_mark(*c)).map(|c| if (' '..='~').contains(&c) { c } else { ' ' }).collect();
    let plain = plain.split(' ').filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
    if plain.is_empty() { pretty_pkg(pkg) } else { plain }.chars().take(80).collect()
}

fn private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?.write_all(data)
}

/// scrcpy's arguments for a window, and its title.
fn arguments(o: &Value, audio: bool, toolbar: bool, takes_over: bool) -> (Vec<String>, String) {
    let serial = o["serial"].as_str().unwrap_or("");
    let (mode, pkg) = (o["mode"].as_str().unwrap_or(""), text(o, "pkg"));
    let prefix = format!("Android Desk · {}", text(o, "deviceLabel").unwrap_or(serial));
    let mut args: Vec<String> = vec!["-s".into(), serial.into(), "--shortcut-mod=lalt,lsuper".into()];
    let resolution = text(o, "resolution").filter(|r| *r != "native");
    let with_dpi = |s: &str| if s.contains('/') { s.to_owned() } else { format!("{s}/160") };
    let title;
    if mode == "desktop" {
        title = format!("{prefix} · Desktop");
        args.push(format!("--new-display={}", with_dpi(size_of(resolution, "1920x1080"))));
    } else if mode == "group" || (mode == "app" && pkg.is_some()) {
        const VIDEO: &[&str] = &["youtube", "revanced", "morphe", "netflix", "twitch", "primevideo", "disney", "tiktok", "vimeo", "vlc", "mxtech", "plex", "jellyfin", "bilibili", "hotstar", "jiocinema"];
        let size = size_of(text(o, "appSize"), "1280x800/180");
        let portrait = sides(size).is_some_and(|(w, h, _)| w < h);
        let video = pkg.is_some_and(|p| VIDEO.iter().any(|v| p.to_ascii_lowercase().contains(v)));
        let size = match text(o, "displayQuality").unwrap_or("auto") {
            "720p" => if portrait { "720x1280/160" } else { "1280x720/160" },
            "auto" if video => if portrait { "720x1280/160" } else { "1280x720/160" },
            "1080p" => if portrait { "1080x1920/180" } else { "1920x1080/160" },
            _ => size,
        };
        title = format!("{prefix} · {}", if mode == "group" { "App Group".into() } else { label_of(o) });
        args.push(format!("--new-display={}", with_dpi(size)));
        if let Some(p) = pkg {
            // "+" restarts the app; moving it to a turned window keeps it as it is
            args.push(format!("--start-app={}{p}", if takes_over { "" } else { "+" }));
        }
        if toolbar {
            args.push("--no-vd-system-decorations".into());
        }
    } else {
        title = format!("{prefix} · Mirror");
        if let Some(r) = resolution {
            let width = r.split('x').next().and_then(|w| w.parse::<u32>().ok()).filter(|w| *w > 0).unwrap_or(1920);
            args.push(format!("--max-size={width}"));
        }
    }
    if o["keepAppOnClose"] == true && args.iter().any(|a| a.starts_with("--new-display")) {
        args.push("--no-vd-destroy-content".into());
    }
    let wireless = serial.contains(':') || serial.contains("_adb-tls-connect");
    let hotspot = wireless && serial.starts_with("10.42.");
    args.push(format!("--window-title={title}"));
    if o["turnScreenOff"] == true {
        args.push("--turn-screen-off".into());
    }
    if audio {
        let (buffer, rate) = if hotspot { (80, 96) } else if wireless { (120, 64) } else { (50, 128) };
        args.extend(["--audio-codec=opus".into(), format!("--audio-buffer={buffer}"), format!("--audio-bit-rate={rate}K")]);
    } else {
        args.push("--no-audio".into());
    }
    if o["stayAwake"] == true {
        args.push("--stay-awake".into());
    }
    // H.264 unless asked: MediaTek and mid-range H.265 encoding of virtual displays stalls picture and sound
    args.push(format!("--video-codec={}", if o["videoCodec"] == "h265" { "h265" } else { "h264" }));
    let within = |v: &Value, low: f64, high: u32| v.as_f64().filter(|v| *v != 0.0).map(|v| (v + 0.5).floor().max(low).min(high as f64) as u32);
    let fps = if !wireless || hotspot { 60 } else { 30 };
    args.push(format!("--max-fps={}", within(&o["fps"], 15.0, fps).unwrap_or(fps)));
    let (cap, usual) = if !wireless { (12, 8) } else if hotspot { (8, 8) } else { (4, 4) };
    args.push(format!("--video-bit-rate={}M", within(&o["bitrate"], 2.0, cap).unwrap_or(usual)));
    (args, title)
}

fn label_of(o: &Value) -> String {
    text(o, "label").map(|l| l.chars().take(80).collect()).unwrap_or_else(|| text(o, "pkg").map(pretty_pkg).unwrap_or_default())
}

/// The phone's night mode, after setting it to `set`.
fn night(serial: &str, set: Option<&str>) -> Result<String> {
    let mut args = vec!["-s", serial, "shell", "cmd", "uimode", "night"];
    args.extend(set);
    let (out, _) = output("adb", &args, Duration::from_millis(3500))?;
    let mode = out.lines().rev().find_map(|l| l.split_once("Night mode:")).map(|(_, m)| m.trim().to_owned());
    let mode = mode.filter(|m| ["yes", "no", "auto", "custom", "custom_schedule", "custom_bedtime"].contains(&&**m));
    let mode = match (mode, set) {
        (None, Some(_)) => Some(night(serial, None)?),
        (m, _) => m,
    };
    mode.filter(|m| set.is_none_or(|s| s == m)).context("Android rejected the theme change.")
}

impl Session {
    fn turn(&self, what: &str, serial: &str) -> Arc<Mutex<()>> {
        lock(&self.state).turns.entry(format!("{what} {serial}")).or_default().clone()
    }

    fn windows(&self, s: &State) {
        say(&json!({ "windows": s.desks.iter().map(|(id, d)| d.view(*id)).collect::<Vec<_>>() }));
        self.changed.notify_all();
    }

    // ---- the dock -------------------------------------------------------------------------------

    /// Writes what the window's dock shows: the phone's apps, the group's and the one in front.
    fn write_dock(s: &State, id: u64, failed: bool) {
        let Some(d) = s.desks.get(&id) else { return };
        let Some(dir) = &d.dock else { return };
        let catalog = s.catalog.get(d.serial()).map(|(_, l)| l);
        let mut seen = HashSet::new();
        let mut lines = vec![format!("{}\t{}", if catalog.is_some() { "ready" } else if failed { "unavailable" } else { "loading" }, if s.dark { "dark" } else { "light" })];
        for pkg in d.apps.iter().chain(catalog.into_iter().flatten().map(|a| &a.pkg)).filter(|p| p.len() <= 200) {
            if !seen.insert(pkg) {
                continue;
            }
            let known = catalog.and_then(|l| l.iter().find(|a| a.pkg == *pkg)).map(|a| a.label.clone());
            let label = known.or_else(|| text(&d.opts, "label").filter(|_| text(&d.opts, "pkg") == Some(pkg)).map(String::from)).unwrap_or_else(|| pretty_pkg(pkg));
            let mark = if d.active.as_ref() == Some(pkg) { 2 } else { u8::from(d.apps.contains(pkg)) };
            lines.push(format!("{mark}\t{pkg}\t{}", dock_label(&label, pkg)));
        }
        lines.push(String::new());
        let new = dir.join("apps.new");
        let _ = private(&new, lines.join("\n").as_bytes()).and_then(|()| fs::rename(&new, dir.join("apps")));
    }

    /// The dock reads icons as 32×32 RGBA.
    fn write_icon(cache: &Path, dir: &Path, pkg: &str) -> bool {
        let to = dir.join(format!("{pkg}.rgba"));
        if to.exists() {
            return true;
        }
        let Ok(icon) = image::open(cache.join(format!("{pkg}.png"))) else { return false };
        private(&to, icon.resize_exact(32, 32, image::imageops::FilterType::Lanczos3).to_rgba8().as_raw()).is_ok()
    }

    /// Puts the icons of these apps in the dock; those not cached come from the phone.
    fn ask_icons(self: &Arc<Self>, id: u64, pkgs: Vec<String>) {
        let s = self.clone();
        std::thread::spawn(move || {
            let Some(asking) = lock(&s.state).desks.get(&id).map(|d| d.asking.clone()) else { return };
            let _one = lock(&asking);
            let (serial, dir, cache, dex, todo) = {
                let st = lock(&s.state);
                let Some(d) = st.desks.get(&id) else { return };
                let Some(dir) = d.dock.clone() else { return };
                let todo: Vec<String> = pkgs.into_iter().filter(|p| is_pkg(p) && !d.asked.contains(p) && !dir.join(format!("{p}.rgba")).exists()).collect();
                (d.serial().to_owned(), dir, st.setup.icons.clone(), st.setup.dex.clone(), todo)
            };
            let all = todo.len();
            let missing: Vec<String> = todo.into_iter().filter(|p| !Self::write_icon(&cache, &dir, p)).collect();
            if missing.len() < all {
                Self::write_dock(&lock(&s.state), id, false);
            }
            if missing.is_empty() {
                return;
            }
            if let Some(d) = lock(&s.state).desks.get_mut(&id) {
                d.asked.extend(missing.iter().cloned());
            }
            let args = [vec!["icons".into(), serial, cache.to_string_lossy().into_owned(), dex], missing].concat();
            let found = match op(&args) {
                Ok(v) => v,
                Err(e) => return eprintln!("desk: icons: {e:#}"),
            };
            let st = lock(&s.state);
            if st.desks.contains_key(&id) && found.as_object().into_iter().flatten().filter(|(p, _)| Self::write_icon(&cache, &dir, p)).count() > 0 {
                Self::write_dock(&st, id, false);
            }
        });
    }

    /// The phone's apps, for the dock and the app. Two who ask at once get one answer.
    fn apps(&self, serial: &str) -> Result<Value> {
        ensure!(is_serial(serial), "Unknown phone.");
        let asked = Instant::now();
        let turn = self.turn("apps", serial);
        let _one = lock(&turn);
        let answer = |l: &[App]| l.iter().map(|a| json!({ "pkg": a.pkg, "label": a.label })).collect::<Vec<_>>();
        let engine = {
            let s = lock(&self.state);
            if let Some((_, l)) = s.catalog.get(serial).filter(|(at, _)| *at > asked) {
                return Ok(json!(answer(l)));
            }
            s.setup.engine.clone()
        };
        let list = op(&["apps".into(), serial.into(), engine.unwrap_or_default()])?;
        let apps = list.as_array().into_iter().flatten().filter_map(|a| Some(App { pkg: text(a, "pkg")?.into(), label: a["label"].as_str()?.into() })).collect();
        let mut s = lock(&self.state);
        s.catalog.insert(serial.into(), (Instant::now(), apps));
        for (id, _) in s.desks.iter().filter(|(_, d)| d.serial() == serial) {
            Self::write_dock(&s, *id, false);
        }
        Ok(list)
    }

    // ---- windows --------------------------------------------------------------------------------

    fn launch(self: &Arc<Self>, opts: Value, replaces: Option<u64>) -> Result<u64> {
        let serial = opts["serial"].as_str().unwrap_or("").to_owned();
        lock(&self.state).opening.push(serial.clone());
        let r = self.start(opts, replaces);
        {
            let mut s = lock(&self.state);
            if let Some(i) = s.opening.iter().position(|o| *o == serial) {
                s.opening.remove(i);
            }
        }
        if r.is_err() {
            self.quiet_phones();
        }
        r
    }

    /// Opens a window. `replaces`: the one it takes over from: its sound passes on, and the app is moved
    /// over as it is instead of started afresh.
    fn start(self: &Arc<Self>, opts: Value, replaces: Option<u64>) -> Result<u64> {
        let serial = opts["serial"].as_str().unwrap_or("").to_owned();
        ensure!(is_serial(&serial), "Unknown phone.");
        let (mode, pkg) = (opts["mode"].as_str().unwrap_or("").to_owned(), text(&opts, "pkg").map(String::from));
        ensure!(pkg.as_deref().is_none_or(is_pkg), "Unknown app.");
        let kind = match &*mode {
            "group" => "group",
            "app" if pkg.is_some() => "app",
            "desktop" => "desktop",
            _ => "mirror",
        };
        let app_window = kind == "group" || kind == "app";
        let (bin, toolbar, audio, plain, dark) = {
            let s = lock(&self.state);
            if replaces.is_none() && (kind == "mirror" || (kind == "group" && pkg.is_none())) {
                if let Some((id, _)) = s.desks.iter().find(|(_, d)| d.kind == kind && d.serial() == serial) {
                    if kind == "mirror" {
                        let title = format!("Android Desk · {} · Mirror", text(&opts, "deviceLabel").unwrap_or(&serial));
                        std::thread::spawn(move || output("wmctrl", &["-a", &title], Duration::from_secs(5)));
                    }
                    return Ok(*id);
                }
            }
            // the toolbar comes with every window but the desktop one; a mirror gets the rail only
            let toolbar = s.setup.toolbar.is_some() && kind != "desktop";
            let bin = s.setup.toolbar.clone().or_else(|| s.setup.engine.clone()).context("Built-in mirroring engine (scrcpy) is not available.")?;
            // only the first window of a phone takes its sound (Android captures audio once)
            let taken = s.desks.iter().any(|(id, d)| Some(*id) != replaces && d.serial() == serial && d.audio);
            (bin, toolbar, opts["audio"] == true && !taken, s.setup.plain.clone(), s.dark)
        };
        let (args, _) = arguments(&opts, audio, toolbar, replaces.is_some());
        let orient = app_window.then(|| if sides(size_of(text(&opts, "appSize"), "1280x800/180")).is_some_and(|(w, h, _)| w < h) { "portrait" } else { "landscape" });
        // Android 12 and older: wake and unlock first, and keep the phone awake on battery too
        self.awake.before_launch(&serial, opts["stayAwake"] == true, opts["turnScreenOff"] == true, plain);

        let mut c = Command::new(&bin);
        c.args(&args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let id = {
            let mut s = lock(&self.state);
            s.last += 1;
            s.last
        };
        let dock = if toolbar && app_window {
            let dir = std::env::temp_dir().join(format!("meshdrop-desk-{}-{id}", std::process::id()));
            fs::DirBuilder::new().mode(0o700).create(&dir)?;
            c.env("MESHDROP_TOOLBAR_APPS", dir.join("apps"));
            Some(dir)
        } else {
            None
        };
        if toolbar {
            c.env("MESHDROP_TOOLBAR", if app_window { &*mode } else { "mirror" });
            c.env("MESHDROP_TOOLBAR_ORIENT", orient.unwrap_or("landscape"));
            c.env("MESHDROP_TOOLBAR_DEVICE", dock_label(text(&opts, "deviceLabel").unwrap_or(&serial), &serial));
            c.env("MESHDROP_TOOLBAR_THEME", if dark { "dark" } else { "light" });
        }
        // the windows go when this process does, however it ends
        unsafe {
            c.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }
        let clean = |dock: &Option<PathBuf>| {
            if let Some(d) = dock {
                let _ = fs::remove_dir_all(d);
            }
        };
        // the thread that starts it must live on, or PR_SET_PDEATHSIG fires with it: `keep` waits for the end
        let (tell, told) = std::sync::mpsc::channel::<Result<()>>();
        let s = self.clone();
        std::thread::spawn(move || {
            let mut child = match c.spawn() {
                Ok(c) => c,
                Err(e) => {
                    clean(&dock);
                    let _ = tell.send(Err(anyhow::anyhow!("{bin}: {e}")));
                    return;
                }
            };
            let pipes: [Box<dyn Read + Send>; 2] = [Box::new(child.stdout.take().expect("piped")), Box::new(child.stderr.take().expect("piped"))];
            let child = Arc::new(Mutex::new(child));
            let known = {
                let mut st = lock(&s.state);
                let label = if kind == "group" { "App Group".into() } else { label_of(&opts) };
                let apps: Vec<String> = if kind == "group" { pkg.iter().cloned().collect() } else { Vec::new() };
                let active = pkg.clone().filter(|_| kind == "group");
                st.desks.insert(id, Desk { child: child.clone(), opts, kind, label, audio, orient, display: None, apps: apps.clone(), active, moving: false, dock: dock.clone(), asked: HashSet::new(), asking: Arc::default() });
                Self::write_dock(&st, id, false);
                s.windows(&st);
                if dock.is_some() {
                    s.ask_icons(id, apps);
                }
                st.catalog.contains_key(&serial)
            };
            if dock.is_some() && kind == "group" && !known {
                let (s, serial) = (s.clone(), serial.clone());
                std::thread::spawn(move || s.apps(&serial).is_err().then(|| Self::write_dock(&lock(&s.state), id, true)));
            }
            let (log, open) = (Arc::new(Mutex::new(String::new())), Arc::new(AtomicUsize::new(2)));
            for (n, pipe) in pipes.into_iter().enumerate() {
                let (s, log, open) = (s.clone(), log.clone(), open.clone());
                std::thread::spawn(move || {
                    let mut r = BufReader::new(pipe);
                    let mut line = Vec::new();
                    while r.by_ref().take(64 * 1024).read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
                        s.heard(id, &String::from_utf8_lossy(&line), &log, toolbar && n == 0);
                        line.clear();
                    }
                    open.fetch_sub(1, Ordering::SeqCst);
                });
            }
            let started = Instant::now();
            let mut tell = Some(tell);
            let status = loop {
                if let Ok(Some(status)) = lock(&child).try_wait() {
                    break status;
                }
                if started.elapsed() >= Duration::from_millis(1200) {
                    if let Some(t) = tell.take() {
                        let _ = t.send(Ok(()));
                    }
                }
                std::thread::sleep(Duration::from_millis(50));
            };
            // what it said last; adb's server may keep the pipe open
            for _ in 0..30 {
                if open.load(Ordering::SeqCst) == 0 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            clean(&dock);
            {
                let mut st = lock(&s.state);
                if st.desks.remove(&id).is_some() {
                    s.windows(&st);
                }
            }
            s.quiet_phones();
            if let Some(t) = tell {
                let log = lock(&log);
                let said: Vec<&str> = log.lines().filter(|l| l.contains("ERROR") || l.contains("error")).collect();
                let _ = t.send(match status.code() {
                    Some(0) | None => Ok(()),
                    Some(code) if said.is_empty() => Err(anyhow::anyhow!("scrcpy exited ({code})")),
                    Some(_) => Err(anyhow::anyhow!("{}", said[said.len().saturating_sub(2)..].join(" ").trim())),
                });
            }
        });
        told.recv().context("The window did not start.")??;
        Ok(id)
    }

    /// A line scrcpy wrote: its display, or something the toolbar asks.
    fn heard(self: &Arc<Self>, id: u64, line: &str, log: &Mutex<String>, toolbar: bool) {
        {
            let mut l = lock(log);
            if l.len() < 8000 {
                l.push_str(line);
            }
        }
        if let Some(n) = display_from(line) {
            let mut s = lock(&self.state);
            if let Some(d) = s.desks.get_mut(&id).filter(|d| d.display.is_none()) {
                d.display = Some(n);
                self.windows(&s);
            }
        }
        let Some(ask) = line.trim().strip_prefix("MESHDROP_TOOLBAR ").filter(|_| toolbar) else { return };
        let mut words = ask.split(' ');
        let what = words.next().unwrap_or("").to_owned();
        if what == "icons" {
            return self.ask_icons(id, words.take(20).map(String::from).collect());
        }
        let app = words.next().map(String::from);
        let s = self.clone();
        std::thread::spawn(move || {
            if let Err(e) = s.toolbar(id, &what, app.as_deref()) {
                problem(&e);
            }
        });
    }

    fn display(&self, id: u64) -> Result<u32> {
        let until = Instant::now() + Duration::from_secs(6);
        let mut s = lock(&self.state);
        loop {
            let d = s.desks.get(&id).context("That Android Desk window closed while starting.")?;
            if let Some(n) = d.display {
                return Ok(n);
            }
            let left = until.saturating_duration_since(Instant::now());
            ensure!(!left.is_zero(), "The phone did not report the new display.");
            s = self.changed.wait_timeout(s, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// Waits for a new window's display; without one the window goes.
    fn settled(&self, id: u64) -> Result<()> {
        self.display(id).map(|_| ()).inspect_err(|_| self.close(id))
    }

    fn close(&self, id: u64) {
        let gone = {
            let mut s = lock(&self.state);
            let gone = s.desks.remove(&id);
            if gone.is_some() {
                self.windows(&s);
            }
            gone
        };
        if let Some(d) = gone {
            let mut child = lock(&d.child);
            if matches!(child.try_wait(), Ok(None)) {
                unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
            }
            drop(child);
            self.quiet_phones();
        }
    }

    /// Phones with no window left get their own screen timeout and lock delay back.
    fn quiet_phones(&self) {
        let open: HashSet<String> = {
            let s = lock(&self.state);
            s.desks.values().map(|d| d.serial().to_owned()).chain(s.opening.iter().cloned()).collect()
        };
        self.awake.after_close(&open);
    }

    // ---- App Groups -----------------------------------------------------------------------------

    /// Opens an app in the phone's one group, which is made when there is none.
    fn group_open(self: &Arc<Self>, mut opts: Value, replaces: Option<u64>) -> Result<u64> {
        let pkg = text(&opts, "pkg").filter(|p| is_pkg(p)).context("Unknown app.")?.to_owned();
        let serial = opts["serial"].as_str().unwrap_or("").to_owned();
        let turn = self.turn("group", &serial);
        let _one = lock(&turn);
        let group = lock(&self.state).desks.iter().find(|(_, d)| d.kind == "group" && d.serial() == serial).map(|(id, _)| *id);
        let Some(id) = group else {
            opts["mode"] = json!("group");
            return self.launch(opts, replaces);
        };
        let display = self.display(id)?;
        let component = op(&["launcher".into(), serial.clone(), pkg.clone()])?["component"].as_str().unwrap_or("").to_owned();
        op(&["open".into(), serial, display.to_string(), component])?;
        {
            let mut s = lock(&self.state);
            if let Some(d) = s.desks.get_mut(&id) {
                if !d.apps.contains(&pkg) {
                    d.apps.push(pkg.clone());
                }
                d.active = Some(pkg.clone());
            }
            Self::write_dock(&s, id, false);
            self.windows(&s);
        }
        self.ask_icons(id, vec![pkg]);
        Ok(id)
    }

    /// Closes one app of a group, or the window of a single app.
    fn group_close(self: &Arc<Self>, id: u64, pkg: &str) -> Result<()> {
        let stop = |serial: &str| op(&["stop".into(), serial.into(), pkg.into()]);
        let (serial, kind) = {
            let s = lock(&self.state);
            let Some(d) = s.desks.get(&id).filter(|_| is_pkg(pkg)) else { return Ok(()) };
            if !(if d.kind == "group" { d.apps.iter().any(|p| p == pkg) } else { d.kind == "app" && text(&d.opts, "pkg") == Some(pkg) }) {
                return Ok(());
            }
            (d.serial().to_owned(), d.kind)
        };
        stop(&serial)?;
        if kind == "app" {
            self.close(id);
            return Ok(());
        }
        let next = {
            let mut s = lock(&self.state);
            let Some(d) = s.desks.get_mut(&id) else { return Ok(()) };
            d.apps.retain(|p| p != pkg);
            let next = if d.active.as_deref() == Some(pkg) {
                d.active = None;
                d.apps.last().cloned()
            } else {
                None
            };
            Self::write_dock(&s, id, false);
            self.windows(&s);
            next
        };
        if let Some(next) = next {
            self.group_open(json!({ "serial": serial, "mode": "group", "pkg": next }), None)?;
        }
        Ok(())
    }

    /// Turns an app window. A virtual display keeps its size, so the app moves to a new window of the turned
    /// size (Android carries it over, as it is) and the old one closes.
    fn orient(self: &Arc<Self>, id: u64, orient: &str) -> Result<u64> {
        let (mut opts, apps) = {
            let s = lock(&self.state);
            let d = s.desks.get(&id).filter(|d| d.kind == "app" || d.kind == "group").context("That window is closed.")?;
            if d.orient == Some(orient) {
                return Ok(id);
            }
            let mut o = d.opts.clone();
            o["pkg"] = json!(d.app());
            (o, d.apps.clone())
        };
        opts["appSize"] = json!(turned(size_of(text(&opts, "appSize"), "1280x800/180"), orient));
        let next = self.launch(opts, Some(id))?;
        self.settled(next)?;
        {
            let mut s = lock(&self.state);
            if let Some(d) = s.desks.get_mut(&next).filter(|d| d.kind == "group") {
                d.apps = apps.clone();
            }
            Self::write_dock(&s, next, false);
            self.windows(&s);
        }
        self.ask_icons(next, apps);
        self.close(id);
        Ok(next)
    }

    fn toolbar(self: &Arc<Self>, id: u64, what: &str, asked: Option<&str>) -> Result<()> {
        let (serial, kind, pkg, opts, apps) = {
            let s = lock(&self.state);
            let Some(d) = s.desks.get(&id).filter(|d| !d.moving) else { return Ok(()) };
            (d.serial().to_owned(), d.kind, d.app(), d.opts.clone(), d.apps.clone())
        };
        if let Some(key) = match what {
            "back" => Some("4"),
            "home" => Some("3"),
            "recents" => Some("187"),
            _ => None,
        } {
            let mut args = vec!["key".to_owned(), serial, key.into()];
            // a mirror shows the phone's own screen; app windows have their own display
            if kind != "mirror" {
                args.push(self.display(id)?.to_string());
            }
            return op(&args).map(|_| ());
        }
        if what == "apps" {
            if kind == "group" {
                self.apps(&serial).inspect_err(|_| Self::write_dock(&lock(&self.state), id, true))?;
            }
            return Ok(());
        }
        let mark = |on: bool| lock(&self.state).desks.get_mut(&id).map(|d| std::mem::replace(&mut d.moving, on));
        if mark(true) != Some(false) {
            return Ok(());
        }
        let with = |pkg: &str, mode: &str| {
            let mut o = opts.clone();
            (o["pkg"], o["mode"]) = (json!(pkg), json!(mode));
            o
        };
        let done = (|| -> Result<()> {
            match (what, kind, pkg.as_deref()) {
                ("portrait" | "landscape", ..) => drop(self.orient(id, what)?),
                ("open", "group", _) => {
                    if let Some(p) = asked.filter(|p| is_pkg(p)) {
                        self.group_open(with(p, "group"), None)?;
                    }
                }
                ("close", "group", _) => return asked.map_or(Ok(()), |p| self.group_close(id, p)),
                ("close", "app", Some(p)) => return self.group_close(id, p),
                ("join", "app", Some(p)) => {
                    let next = self.group_open(with(p, "group"), Some(id))?;
                    self.settled(next)?;
                    self.close(id);
                }
                ("standalone", "group", Some(p)) if asked.is_none_or(|a| a == p) => {
                    let left: Vec<String> = apps.iter().filter(|a| *a != p).cloned().collect();
                    let mut o = with(p, "app");
                    let known = lock(&self.state).catalog.get(&serial).and_then(|(_, l)| l.iter().find(|a| a.pkg == p).map(|a| a.label.clone()));
                    o["label"] = json!(known.unwrap_or_else(|| pretty_pkg(p)));
                    o["audio"] = json!(left.is_empty() && opts["audio"] == true);
                    let next = self.launch(o, Some(id))?;
                    self.settled(next)?;
                    let Some(first) = left.first().cloned() else {
                        self.close(id);
                        return Ok(());
                    };
                    {
                        let mut s = lock(&self.state);
                        if let Some(d) = s.desks.get_mut(&id) {
                            (d.apps, d.active) = (left, Some(first.clone()));
                        }
                        Self::write_dock(&s, id, false);
                        self.windows(&s);
                    }
                    self.group_open(with(&first, "group"), None)?;
                }
                _ => {}
            }
            Ok(())
        })();
        mark(false);
        done
    }

    // ---- the phone's theme ----------------------------------------------------------------------

    /// Links a phone's theme to the PC's, or gives it back; without `enabled`: whether it is linked.
    fn theme(&self, serial: &str, enabled: Option<bool>) -> Result<bool> {
        ensure!(is_serial(serial), "Unknown phone.");
        let linked = || lock(&self.state).themes.get(serial).cloned();
        let Some(enabled) = enabled else { return Ok(linked().is_some()) };
        let turn = self.turn("theme", serial);
        let _one = lock(&turn);
        let session = linked();
        if !enabled {
            if let Some((before, set)) = &session {
                // changed on the phone meanwhile: that is what it wants
                if before != set && night(serial, None)? == *set {
                    night(serial, Some(before))?;
                }
            }
            lock(&self.state).themes.remove(serial);
            return Ok(false);
        }
        let mode = if lock(&self.state).dark { "yes" } else { "no" };
        if session.as_ref().is_some_and(|(_, set)| set == mode) {
            return Ok(true);
        }
        let before = match &session {
            Some((before, _)) => before.clone(),
            None => night(serial, None)?,
        };
        if session.is_some() || before != mode {
            night(serial, Some(mode))?;
        }
        lock(&self.state).themes.insert(serial.into(), (before, mode.into()));
        Ok(true)
    }

    fn dark(self: &Arc<Self>, dark: bool) {
        let linked: Vec<String> = {
            let mut s = lock(&self.state);
            s.dark = dark;
            for id in s.desks.keys() {
                Self::write_dock(&s, *id, false);
            }
            s.themes.keys().cloned().collect()
        };
        for serial in linked {
            let s = self.clone();
            std::thread::spawn(move || s.theme(&serial, Some(true)).inspect_err(problem));
        }
    }

    fn quit(self: &Arc<Self>) {
        let (open, linked): (Vec<u64>, Vec<String>) = {
            let s = lock(&self.state);
            (s.desks.keys().copied().collect(), s.themes.keys().cloned().collect())
        };
        for id in open {
            self.close(id);
        }
        std::thread::scope(|t| {
            for serial in &linked {
                t.spawn(move || self.theme(serial, Some(false)));
            }
            t.spawn(|| self.awake.release_all());
        });
    }

    fn answer(self: &Arc<Self>, r: &Value) -> Result<Value> {
        let window = || r["window"].as_u64().context("missing window");
        let serial = || r["serial"].as_str().context("missing serial");
        Ok(match r["op"].as_str().unwrap_or("") {
            "launch" => json!(self.launch(r["opts"].clone(), None)?),
            "group" => json!(self.group_open(r["opts"].clone(), None)?),
            "groupClose" => json!(self.group_close(window()?, r["pkg"].as_str().unwrap_or(""))?),
            "orient" => json!(self.orient(window()?, if r["orient"] == "portrait" { "portrait" } else { "landscape" })?),
            "close" => json!(self.close(window()?)),
            "closeAll" => {
                let open: Vec<u64> = lock(&self.state).desks.keys().copied().collect();
                json!(open.into_iter().for_each(|id| self.close(id)))
            }
            "apps" => self.apps(serial()?)?,
            "theme" => json!(self.theme(serial()?, r["enabled"].as_bool())?),
            "quit" => json!(self.quit()),
            other => bail!("unknown desk operation {other:?}"),
        })
    }
}

pub fn run() -> Result<()> {
    let mut session = None;
    for line in std::io::stdin().lock().lines() {
        let Ok(r) = serde_json::from_str::<Value>(&line?) else { continue };
        if r["op"] == "setup" {
            let path = |k: &str| text(&r, k).map(String::from);
            let setup = Setup { toolbar: path("toolbar"), engine: path("engine"), plain: path("plain"), dex: path("dex").unwrap_or_default(), icons: path("icons").context("missing icons")?.into() };
            let state = State { setup, dark: r["dark"] == true, ..State::default() };
            session = Some(Arc::new(Session { state: Mutex::new(state), changed: Condvar::new(), awake: Awake::new(path("hold").context("missing hold")?.into()) }));
            continue;
        }
        let s: &Arc<Session> = session.as_ref().context("setup comes first")?;
        if r["op"] == "dark" {
            s.dark(r["dark"] == true);
            continue;
        }
        let s = s.clone();
        std::thread::spawn(move || {
            say(&match s.answer(&r) {
                Ok(value) => json!({ "id": r["id"], "value": value }),
                Err(e) => json!({ "id": r["id"], "error": e.to_string() }),
            })
        });
    }
    if let Some(s) = session {
        s.quit();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_displays() {
        assert_eq!((sides("1280x800/180"), sides("1280x800")), (Some((1280, 800, "/180")), Some((1280, 800, ""))));
        assert!(["", "80x800", "1280x800/1", "1280x800/", "1280x800 --x", "12800x800", "1280x800/180/2"].iter().all(|s| sides(s).is_none()));
        assert_eq!((turned("1280x800/180", "portrait"), turned("800x1280", "landscape"), turned("?", "portrait")), ("800x1280/180".into(), "1280x800".into(), "?".into()));
        assert_eq!(display_from("INFO: Texture: 1280x800 on display 48 (flex)"), Some(48));
        assert_eq!(display_from("[server] INFO: New display: 1280x800/180 (id=7)"), Some(7));
        assert_eq!((display_from("Display ID: 12"), display_from("INFO: Renderer: opengl")), (Some(12), None));
    }

    #[test]
    fn labels() {
        assert_eq!(dock_label("Café  Zürich ☕ x", "a.b"), "Cafe Zurich x");
        assert_eq!(dock_label("日本語", "com.example.notes"), "Notes");
    }

    #[test]
    fn arguments_of_a_window() {
        let has = |o: Value, audio: bool, toolbar: bool, over: bool, want: &[&str], not: &[&str]| {
            let (args, _) = arguments(&o, audio, toolbar, over);
            for w in want {
                assert!(args.iter().any(|a| a == w), "{w} in {args:?}");
            }
            for n in not {
                assert!(!args.iter().any(|a| a.starts_with(n)), "{n} in {args:?}");
            }
        };
        has(json!({ "serial": "USB1", "mode": "desktop", "resolution": "2560x1440", "fps": 200, "bitrate": 50, "keepAppOnClose": true }), true, false, false,
            &["--new-display=2560x1440/160", "--no-vd-destroy-content", "--max-fps=60", "--video-bit-rate=12M", "--audio-bit-rate=128K", "--window-title=Android Desk · USB1 · Desktop"], &["--start-app", "--no-audio"]);
        has(json!({ "serial": "192.168.1.5:5555", "mode": "app", "pkg": "com.netflix.mediaclient", "deviceLabel": "Phone", "appSize": "800x1280/180", "fps": 60 }), false, true, false,
            &["--new-display=720x1280/160", "--start-app=+com.netflix.mediaclient", "--no-vd-system-decorations", "--no-audio", "--max-fps=30", "--video-bit-rate=4M", "--window-title=Android Desk · Phone · Netflix"], &["--no-vd-destroy"]);
        has(json!({ "serial": "10.42.0.7:5555", "mode": "group", "pkg": "com.whatsapp", "displayQuality": "1080p", "videoCodec": "h265" }), true, false, true,
            &["--new-display=1920x1080/160", "--start-app=com.whatsapp", "--audio-buffer=80", "--max-fps=60", "--video-bit-rate=8M", "--video-codec=h265", "--window-title=Android Desk · 10.42.0.7:5555 · App Group"], &["--no-vd-system"]);
        has(json!({ "serial": "USB1", "mode": "mirror", "resolution": "1600x900", "turnScreenOff": true, "stayAwake": true }), false, true, false,
            &["--max-size=1600", "--turn-screen-off", "--stay-awake"], &["--new-display", "--no-vd"]);
    }
}
