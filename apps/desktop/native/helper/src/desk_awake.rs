//! Android Desk on Android 12 and older phones (was legacyawake.ts).
//!
//! Android 13 gave scrcpy's virtual displays their own display group and made them always unlocked. Before
//! it, a virtual display sleeps and locks together with the phone, and scrcpy's `--stay-awake` works only
//! while the phone charges. So while such a phone has a window open:
//! - it is woken and its lock screen dismissed before each launch;
//! - its screen timeout is held at the maximum and its lock delay at 30 minutes (its own values are saved in
//!   a file, and put back when its last window closes, or at the next chance after a crash);
//! - every 2 s, if it fell asleep anyway, it is woken before it locks, and only its panel is turned off
//!   again, with a scrcpy without a window.

use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::android_desk::output;

/// The highest API level whose virtual displays share the phone's own display group (Android 12L).
const LAST_SDK: u32 = 32;
const HOLD: [(&str, &str, &str); 2] = [("system", "screen_off_timeout", "2147483647"), ("secure", "lock_screen_lock_after_timeout", "1800000")];

#[derive(Default)]
struct Held {
    /// Which watch it belongs to: a phone let go and held again has a new one.
    watch: u64,
    panel_off: bool,
    engine: Option<String>,
    helper: Option<Child>,
}

impl Held {
    fn stop_helper(&mut self) {
        if let Some(mut c) = self.helper.take() {
            unsafe { libc::kill(c.id() as i32, libc::SIGTERM) };
            std::thread::spawn(move || c.wait());
        }
    }
}

#[derive(Clone)]
pub struct Awake {
    dir: PathBuf,
    sdk: Arc<Mutex<HashMap<String, u32>>>,
    held: Arc<Mutex<HashMap<String, Held>>>,
    /// One at a time: a launch and a close of the same phone must not cross.
    turn: Arc<Mutex<()>>,
}

fn sh(serial: &str, args: &[&str]) -> Result<String> {
    Ok(output("adb", &[&["-s", serial, "shell"], args].concat(), Duration::from_secs(5))?.0.trim().to_owned())
}

fn wake(serial: &str) {
    let _ = sh(serial, &["input", "keyevent", "KEYCODE_WAKEUP"]);
    let _ = sh(serial, &["wm", "dismiss-keyguard"]);
}

fn asleep(serial: &str) -> bool {
    let out = sh(serial, &["dumpsys", "power"]).unwrap_or_default();
    let state = out.split_once("mWakefulness=").map(|(_, r)| r.split(|c: char| !c.is_ascii_alphanumeric()).next().unwrap_or(""));
    state.is_some_and(|s| !s.is_empty() && s != "Awake")
}

fn restore(file: &Path) -> Result<()> {
    let v: Value = serde_json::from_slice(&fs::read(file)?)?;
    let serial = v["serial"].as_str().context("serial")?;
    for s in v["saved"].as_array().into_iter().flatten() {
        let (Some(ns), Some(key), value) = (s[0].as_str(), s[1].as_str(), s[2].as_str().unwrap_or("")) else { continue };
        if value.is_empty() || value == "null" {
            sh(serial, &["settings", "delete", ns, key])?;
        } else {
            sh(serial, &["settings", "put", ns, key, value])?;
        }
    }
    Ok(fs::remove_file(file)?)
}

impl Awake {
    pub fn new(dir: PathBuf) -> Awake {
        Awake { dir, sdk: Arc::default(), held: Arc::default(), turn: Arc::default() }
    }

    fn file(&self, serial: &str) -> PathBuf {
        let name: String = serial.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' }).collect();
        self.dir.join(format!("{name}.json"))
    }

    fn old(&self, serial: &str) -> bool {
        if let Some(sdk) = self.sdk.lock().unwrap().get(serial) {
            return *sdk <= LAST_SDK;
        }
        let Some(sdk) = sh(serial, &["getprop", "ro.build.version.sdk"]).ok().and_then(|s| s.parse().ok()).filter(|s| *s > 0) else { return false };
        self.sdk.lock().unwrap().insert(serial.into(), sdk);
        sdk <= LAST_SDK
    }

    /// Saves the phone's own values once (a crash never loses them), then sets the held ones.
    fn hold(&self, serial: &str) -> Result<()> {
        let file = self.file(serial);
        if !file.exists() {
            let mut saved = Vec::new();
            for (ns, key, _) in HOLD {
                saved.push(json!([ns, key, sh(serial, &["settings", "get", ns, key])?]));
            }
            fs::create_dir_all(&self.dir)?;
            fs::write(&file, json!({ "serial": serial, "saved": saved }).to_string())?;
        }
        for (ns, key, value) in HOLD {
            sh(serial, &["settings", "put", ns, key, value])?;
        }
        Ok(())
    }

    /// Before a window opens on `serial`. Does nothing on Android 13 and newer.
    pub fn before_launch(&self, serial: &str, stay_awake: bool, screen_off: bool, engine: Option<String>) {
        if !self.old(serial) {
            return;
        }
        let _one = self.turn.lock().unwrap();
        wake(serial);
        if let Some(h) = self.held.lock().unwrap().get_mut(serial) {
            h.panel_off |= screen_off;
            h.engine = h.engine.take().or(engine);
            return;
        }
        if !stay_awake || self.hold(serial).is_err() {
            return;
        }
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let watch = NEXT.fetch_add(1, Ordering::SeqCst);
        self.held.lock().unwrap().insert(serial.into(), Held { watch, panel_off: screen_off, engine, helper: None });
        let (me, serial) = (self.clone(), serial.to_owned());
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(2));
            if me.held.lock().unwrap().get(&serial).is_none_or(|h| h.watch != watch) {
                return;
            }
            if !asleep(&serial) {
                continue;
            }
            wake(&serial);
            let mut held = me.held.lock().unwrap();
            let Some(h) = held.get_mut(&serial).filter(|h| h.watch == watch) else { return };
            if let (true, Some(bin)) = (h.panel_off, h.engine.clone()) {
                h.stop_helper();
                h.helper = Command::new(bin)
                    .args(["-s", &serial, "--no-window", "--no-video", "--no-audio", "--turn-screen-off"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .ok();
            }
        });
    }

    fn release(&self, serial: &str) {
        if let Some(mut h) = self.held.lock().unwrap().remove(serial) {
            h.stop_helper();
        }
        let file = self.file(serial);
        if file.exists() {
            let _ = restore(&file).inspect_err(|e| eprintln!("desk: {serial}: {e:#}"));
        }
    }

    /// Phones that are not in `open` have no window left: they get their own settings back.
    pub fn after_close(&self, open: &HashSet<String>) {
        let _one = self.turn.lock().unwrap();
        let done: Vec<String> = self.held.lock().unwrap().keys().filter(|s| !open.contains(*s)).cloned().collect();
        for serial in done {
            self.release(&serial);
        }
    }

    /// The app quits: every phone gets its settings back, also one left over from a crash.
    pub fn release_all(&self) {
        self.after_close(&HashSet::new());
        let files = fs::read_dir(&self.dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "json"));
        for f in files {
            let _ = restore(&f);
        }
    }
}
