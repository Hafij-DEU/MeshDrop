//! Shared keyboard and mouse (KVM) capture: reads the mice, touchpads and keyboards from
//! /dev/input and places the pointer through /dev/uinput. Replaces meshdrop-evdev.py and speaks
//! the same lines:
//!   out: r, z W H X Y;.., a SIDE X Y, x, m DX DY, b CODE 0|1, s DX DY, d DX DY, k CODE 0|1,
//!        e MESSAGE, h, w 0|1, c K+K
//!   in:  barriers SIDES, edges always|armed, hotkey superz|ctrlshift|shifts|ctrl2|combo:K+K[+K],
//!        record, release [X Y], go SIDE, q
//! Wayland never says where the pointer is, so the user's moves are dead-reckoned with an
//! approximation of GNOME's pointer acceleration and clamped to the monitors; our own moves (an
//! absolute virtual pointer) are exact. While a phone has the pointer the devices are grabbed.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::os::fd::{FromRawFd, IntoRawFd, RawFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Instant, SystemTime};

const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const EV_REL: u16 = 2;
const EV_ABS: u16 = 3;
const SYN_REPORT: u16 = 0;
const SYN_DROPPED: u16 = 3;
const REL_X: u16 = 0;
const REL_Y: u16 = 1;
const REL_HWHEEL: u16 = 6;
const REL_WHEEL: u16 = 8;
const REL_WHEEL_HI_RES: u16 = 11;
const REL_HWHEEL_HI_RES: u16 = 12;
const ABS_X: u16 = 0;
const ABS_Y: u16 = 1;
const BTN_LEFT: u16 = 0x110;
const BTN_RIGHT: u16 = 0x111;
const BTN_MIDDLE: u16 = 0x112;
const BTN_TOOL_FINGER: u16 = 0x145;
const BTN_TOUCH: u16 = 0x14A;
const BTN_TOOL_DOUBLETAP: u16 = 0x14D;
const BTN_TOOL_TRIPLETAP: u16 = 0x14E;
const BTN_TOOL_QUADTAP: u16 = 0x14F;
const KEY_ESC: u16 = 1;
const KEY_A: u16 = 30;
const KEY_Z: u16 = 44;
const KEY_LCTRL: u16 = 29;
const KEY_RCTRL: u16 = 97;
const KEY_LALT: u16 = 56;
const KEY_RALT: u16 = 100;
const KEY_LSHIFT: u16 = 42;
const KEY_RSHIFT: u16 = 54;
const INPUT_PROP_DIRECT: usize = 1;
const EVSZ: usize = 24;
const VIRTUAL_NAME: &[u8] = b"MeshDrop virtual pointer";
const ABS_MAXV: i32 = 65535;

const PUSH_PX: f64 = 28.0;
const PUSH_IDLE_S: f64 = 0.5;
const TP_PX_PER_MM: f64 = 8.0;
const TAP_S: f64 = 0.22;
const TAP_MM: f64 = 1.5;
const CTRL_TAP_S: f64 = 0.35;
const CTRL_TWICE_S: f64 = 0.45;
const ARM_S: f64 = 15.0;
const ARM_PUSH_PX: f64 = 200.0;

const fn ioc(dir: u64, nr: u64, size: u64, kind: u64) -> libc::c_ulong {
    ((dir << 30) | (size << 16) | (kind << 8) | nr) as libc::c_ulong
}
const fn eviocgbit(ev: u16, n: u64) -> libc::c_ulong {
    ioc(2, 0x20 + ev as u64, n, 0x45)
}
const fn eviocgabs(a: u16) -> libc::c_ulong {
    ioc(2, 0x40 + a as u64, 24, 0x45)
}
const EVIOCGNAME: libc::c_ulong = ioc(2, 0x06, 256, 0x45);
const EVIOCGPROP: libc::c_ulong = ioc(2, 0x09, 8, 0x45);
const EVIOCGKEY: libc::c_ulong = ioc(2, 0x18, 96, 0x45);
const EVIOCGRAB: libc::c_ulong = ioc(1, 0x90, 4, 0x45);
const UI_SET_EVBIT: libc::c_ulong = ioc(1, 100, 4, 0x55);
const UI_SET_KEYBIT: libc::c_ulong = ioc(1, 101, 4, 0x55);
const UI_SET_ABSBIT: libc::c_ulong = ioc(1, 103, 4, 0x55);
const UI_DEV_SETUP: libc::c_ulong = ioc(1, 3, 92, 0x55);
const UI_ABS_SETUP: libc::c_ulong = ioc(1, 4, 28, 0x55);
const UI_DEV_CREATE: libc::c_ulong = ioc(0, 1, 0, 0x55);
const UI_DEV_DESTROY: libc::c_ulong = ioc(0, 2, 0, 0x55);

const SIDES: [(&str, u8); 4] = [("left", 1), ("right", 2), ("top", 3), ("bottom", 4)];

fn side_code(side: &str) -> Option<u8> {
    SIDES.iter().find(|(s, _)| *s == side).map(|(_, c)| *c)
}

fn bits(fd: RawFd, req: libc::c_ulong, n: usize) -> HashSet<usize> {
    let mut buf = vec![0u8; n];
    if unsafe { libc::ioctl(fd, req, buf.as_mut_ptr()) } < 0 {
        return HashSet::new();
    }
    (0..n * 8).filter(|i| buf[i >> 3] >> (i & 7) & 1 == 1).collect()
}

fn event(kind: u16, code: u16, value: i32) -> [u8; EVSZ] {
    let mut e = [0u8; EVSZ];
    e[16..18].copy_from_slice(&kind.to_ne_bytes());
    e[18..20].copy_from_slice(&code.to_ne_bytes());
    e[20..24].copy_from_slice(&value.to_ne_bytes());
    e
}

fn write_events(fd: RawFd, events: &[(u16, u16, i32)]) -> bool {
    let bytes: Vec<u8> = events.iter().flat_map(|&(t, c, v)| event(t, c, v)).collect();
    unsafe { libc::write(fd, bytes.as_ptr().cast(), bytes.len()) == bytes.len() as isize }
}

// ---- GNOME settings, through gsettings ----

fn gsettings_get(schema: &str, key: &str) -> Option<String> {
    let out = std::process::Command::new("gsettings").args(["get", schema, key]).stderr(std::process::Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn gsettings_set(schema: &str, key: &str, value: &str) {
    let _ = std::process::Command::new("gsettings").args(["set", schema, key, value]).stderr(std::process::Stdio::null()).status();
}

#[derive(Default)]
struct Prefs {
    mouse_speed: f64,
    mouse_flat: bool,
    mouse_natural: bool,
    tp_speed: f64,
    tp_natural: bool,
}

fn read_prefs(p: &mut Prefs) {
    let m = "org.gnome.desktop.peripherals.mouse";
    let t = "org.gnome.desktop.peripherals.touchpad";
    if let Some(v) = gsettings_get(m, "speed").and_then(|v| v.parse().ok()) {
        p.mouse_speed = v;
    }
    if let Some(v) = gsettings_get(m, "natural-scroll") {
        p.mouse_natural = v == "true";
    }
    if let Some(v) = gsettings_get(m, "accel-profile") {
        p.mouse_flat = v == "'flat'";
    }
    if let Some(v) = gsettings_get(t, "speed").and_then(|v| v.parse().ok()) {
        p.tp_speed = v;
    }
    if let Some(v) = gsettings_get(t, "natural-scroll") {
        p.tp_natural = v == "true";
    }
}

/// When the user's GNOME settings last changed (their dconf database).
fn dconf_stamp() -> Option<SystemTime> {
    let home = std::env::var_os("HOME")?;
    std::fs::metadata(std::path::Path::new(&home).join(".config/dconf/user")).and_then(|m| m.modified()).ok()
}

// ---- monitors, from Mutter's DisplayConfig ----

type Zone = (i64, i64, i64, i64); // w h x y

fn read_zones(bus: Option<&zbus::blocking::Connection>) -> Vec<Zone> {
    use zbus::zvariant::{OwnedValue, Value};
    type Spec = (String, String, String, String);
    type Mode = (String, i32, i32, f64, f64, Vec<f64>, HashMap<String, OwnedValue>);
    type Monitor = (Spec, Vec<Mode>, HashMap<String, OwnedValue>);
    type Logical = (i32, i32, f64, u32, bool, Vec<Spec>, HashMap<String, OwnedValue>);
    type State = (u32, Vec<Monitor>, Vec<Logical>, HashMap<String, OwnedValue>);
    let Some(bus) = bus else { return vec![] };
    let state: zbus::Result<State> = zbus::blocking::Proxy::new(bus, "org.gnome.Mutter.DisplayConfig", "/org/gnome/Mutter/DisplayConfig", "org.gnome.Mutter.DisplayConfig")
        .and_then(|p| p.call("GetCurrentState", &()));
    let Ok((_serial, monitors, logical, props)) = state else { return vec![] };
    let logical_px = !matches!(props.get("layout-mode").map(|v| &**v), Some(Value::U32(m)) if *m != 1);
    let mut size = HashMap::new();
    for (spec, modes, _) in &monitors {
        for mode in modes {
            if matches!(mode.6.get("is-current").map(|v| &**v), Some(Value::Bool(true))) {
                size.insert(spec.clone(), (mode.1 as f64, mode.2 as f64));
            }
        }
    }
    let mut zones = vec![];
    for (x, y, scale, transform, _primary, specs, _) in logical {
        let Some(first) = specs.first() else { continue };
        let (mut w, mut h) = size.get(first).copied().unwrap_or((0.0, 0.0));
        if transform % 2 == 1 {
            std::mem::swap(&mut w, &mut h);
        }
        if logical_px && scale != 0.0 {
            w = (w / scale).round();
            h = (h / scale).round();
        }
        if w != 0.0 && h != 0.0 {
            zones.push((w as i64, h as i64, x as i64, y as i64));
        }
    }
    zones
}

// ---- devices ----

struct Pad {
    ux: f64,
    uy: f64,
    x: Option<i32>,
    y: Option<i32>,
    lx: Option<i32>,
    ly: Option<i32>,
    fingers: u8,
    tools: HashMap<u16, i32>,
    touch_at: f64,
    moved: f64,
    maxf: u8,
    clicked: bool,
    click_code: HashMap<u16, u16>,
}

struct Dev {
    fd: RawFd,
    name: Vec<u8>,
    mouse: bool,
    kbd: bool,
    pad: Option<Pad>,
    hires_v: bool,
    hires_h: bool,
    grabbed: bool,
    rx: i32,
    ry: i32,
    wheel: [i32; 2],
    last_t: Option<f64>,
}

impl Dev {
    fn open(fd: RawFd) -> Dev {
        let mut name = vec![0u8; 256];
        if unsafe { libc::ioctl(fd, EVIOCGNAME, name.as_mut_ptr()) } < 0 {
            name.clear();
        }
        name.truncate(name.iter().position(|&b| b == 0).unwrap_or(name.len()));
        let types = bits(fd, eviocgbit(0, 4), 4);
        let keys = if types.contains(&(EV_KEY as usize)) { bits(fd, eviocgbit(EV_KEY, 96), 96) } else { HashSet::new() };
        let rels = if types.contains(&(EV_REL as usize)) { bits(fd, eviocgbit(EV_REL, 4), 4) } else { HashSet::new() };
        let abss = if types.contains(&(EV_ABS as usize)) { bits(fd, eviocgbit(EV_ABS, 8), 8) } else { HashSet::new() };
        let direct = bits(fd, EVIOCGPROP, 8).contains(&INPUT_PROP_DIRECT);
        let has = |s: &HashSet<usize>, v: u16| s.contains(&(v as usize));
        let is_pad = has(&abss, ABS_X) && has(&keys, BTN_TOOL_FINGER) && !direct;
        let pad = is_pad.then(|| {
            let abs = |a: u16| {
                let mut info = [0i32; 6];
                unsafe { libc::ioctl(fd, eviocgabs(a), info.as_mut_ptr()) };
                info
            };
            let (ax, ay) = (abs(ABS_X), abs(ABS_Y));
            // units per millimetre (resolution), else guess a 100 mm wide pad
            let ux = if ax[5] != 0 { ax[5] as f64 } else { ((ax[2] - ax[1]) as f64 / 100.0).max(1.0) };
            let uy = if ay[5] != 0 { ay[5] as f64 } else { ux };
            Pad { ux, uy, x: None, y: None, lx: None, ly: None, fingers: 0, tools: HashMap::new(), touch_at: 0.0, moved: 0.0, maxf: 0, clicked: false, click_code: HashMap::new() }
        });
        Dev {
            fd,
            name,
            mouse: has(&rels, REL_X) && has(&keys, BTN_LEFT),
            kbd: has(&keys, KEY_A) && has(&keys, KEY_Z),
            pad,
            hires_v: has(&rels, REL_WHEEL_HI_RES),
            hires_h: has(&rels, REL_HWHEEL_HI_RES),
            grabbed: false,
            rx: 0,
            ry: 0,
            wheel: [0, 0],
            last_t: None,
        }
    }

    fn wanted(&self) -> bool {
        (self.mouse || self.pad.is_some() || self.kbd) && !self.name.starts_with(VIRTUAL_NAME)
    }

    fn grab(&mut self, on: bool) -> bool {
        if self.grabbed == on {
            return true;
        }
        if unsafe { libc::ioctl(self.fd, EVIOCGRAB, libc::c_int::from(on)) } < 0 {
            return false;
        }
        self.grabbed = on;
        true
    }

    fn keys_down(&self) -> bool {
        !bits(self.fd, EVIOCGKEY, 96).is_empty()
    }
}

// ---- the capture state ----

struct Locate {
    was: Option<bool>,
    until: f64,
    tap_at: f64,
}

struct Capture {
    start: Instant,
    motion: [f64; 2],
    zones: Vec<Zone>,
    desk: [i64; 4],
    pos: [f64; 2],
    sides: HashSet<String>,
    push_side: Option<String>,
    push_px: f64,
    push_at: f64,
    grabbed: bool,
    /// what the devices should be, once this batch of events is read (None: as they are)
    want_grab: Option<bool>,
    buttons: HashSet<(RawFd, u16)>,
    held: HashSet<u16>,
    hotkey_ctrl2: bool,
    always: bool,
    armed_until: f64,
    arm_d: [f64; 2],
    ctrl_down: f64,
    ctrl_clean: bool,
    ctrl_last: f64,
    chords: Option<Vec<HashSet<u16>>>,
    chord_ok: bool,
    chord_at: f64,
    record_on: bool,
    record_keys: HashSet<u16>,
    record_down: HashSet<u16>,
    prefs: Prefs,
    locate: Locate,
    locate_schema: bool,
    uinput: Option<RawFd>,
    last_abs: Option<(i32, i32)>,
}

fn mods(name: &str) -> Option<HashSet<u16>> {
    Some(match name {
        "ctrl" => HashSet::from([KEY_LCTRL, KEY_RCTRL]),
        "shift" => HashSet::from([KEY_LSHIFT, KEY_RSHIFT]),
        "alt" => HashSet::from([KEY_LALT, KEY_RALT]),
        "super" => HashSet::from([125, 126]),
        _ => return None,
    })
}

fn preset(name: &str) -> Option<String> {
    Some(match name {
        "superz" => format!("super+{KEY_Z}"),
        "ctrlshift" => "ctrl+shift".into(),
        "shifts" => format!("{KEY_LSHIFT}+{KEY_RSHIFT}"),
        _ => return None,
    })
}

/// ctrl+44 -> [{29, 97}, {44}] (each group: one of its keys must be down); None if not valid.
pub(crate) fn parse_combo(spec: &str) -> Option<Vec<HashSet<u16>>> {
    let mut groups = vec![];
    for part in spec.split('+') {
        if let Some(m) = mods(part) {
            groups.push(m);
        } else if !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()) {
            let code: u32 = part.parse().ok()?;
            if !(1..0x100).contains(&code) {
                return None;
            }
            groups.push(HashSet::from([code as u16]));
        } else {
            return None;
        }
    }
    (2..=3).contains(&groups.len()).then_some(groups)
}

pub(crate) fn combo_name(keys: &HashSet<u16>) -> String {
    let mut parts = vec![];
    let mut seen = HashSet::new();
    for name in ["ctrl", "shift", "alt", "super"] {
        let m = mods(name).unwrap();
        if !keys.is_disjoint(&m) {
            parts.push(name.to_string());
            seen.extend(m);
        }
    }
    let mut rest: Vec<u16> = keys.difference(&seen).copied().collect();
    rest.sort_unstable();
    parts.extend(rest.iter().map(u16::to_string));
    parts.join("+")
}

pub(crate) fn accel(v: f64, speed: f64, flat: bool, lo: f64, k: f64, hi: f64) -> f64 {
    if flat {
        return (1.0 + speed).max(0.1);
    }
    (1.0 + 0.6 * speed) * (lo + k * v).clamp(lo, hi)
}

fn write_line(line: &str) {
    let bytes = format!("{line}\n");
    if unsafe { libc::write(1, bytes.as_ptr().cast(), bytes.len()) } < 0 {
        std::process::exit(0);
    }
}

impl Capture {
    fn now(&self) -> f64 {
        self.start.elapsed().as_secs_f64()
    }

    fn out(&mut self, line: &str) {
        if self.motion != [0.0, 0.0] {
            let m = format!("m {:.2} {:.2}\n{line}", self.motion[0], self.motion[1]);
            self.motion = [0.0, 0.0];
            write_line(&m);
        } else {
            write_line(line);
        }
    }

    fn flush_motion(&mut self) {
        if self.motion != [0.0, 0.0] {
            let m = format!("m {:.2} {:.2}", self.motion[0], self.motion[1]);
            self.motion = [0.0, 0.0];
            write_line(&m);
        }
    }

    fn set_zones(&mut self, zones: Vec<Zone>) {
        self.zones = if zones.is_empty() { vec![(1920, 1080, 0, 0)] } else { zones };
        let z = &self.zones;
        self.desk = [
            z.iter().map(|a| a.2).min().unwrap(),
            z.iter().map(|a| a.3).min().unwrap(),
            z.iter().map(|a| a.2 + a.0).max().unwrap(),
            z.iter().map(|a| a.3 + a.1).max().unwrap(),
        ];
        let line = format!("z {}", self.zones.iter().map(|a| format!("{} {} {} {}", a.0, a.1, a.2, a.3)).collect::<Vec<_>>().join(";"));
        self.out(&line);
    }

    fn zone_at(&self, x: f64, y: f64) -> Option<Zone> {
        self.zones.iter().copied().find(|z| z.2 as f64 <= x && x < (z.2 + z.0) as f64 && z.3 as f64 <= y && y < (z.3 + z.1) as f64)
    }

    /// Puts the real pointer at x y (logical pixels) through the absolute virtual pointer.
    fn warp(&mut self, x: f64, y: f64) {
        self.pos = [x, y];
        let Some(fd) = self.uinput else { return };
        let w = (self.desk[2] - self.desk[0] - 1).max(1) as f64;
        let h = (self.desk[3] - self.desk[1] - 1).max(1) as f64;
        let ax = ((x - self.desk[0] as f64) / w * ABS_MAXV as f64).round().clamp(0.0, ABS_MAXV as f64) as i32;
        let ay = ((y - self.desk[1] as f64) / h * ABS_MAXV as f64).round().clamp(0.0, ABS_MAXV as f64) as i32;
        let mut events = vec![];
        // the kernel drops a value equal to the last one: nudge it so the move always arrives
        if self.last_abs == Some((ax, ay)) {
            events.extend([(EV_ABS, ABS_X, ax + if ax < ABS_MAXV { 1 } else { -1 }), (EV_SYN, SYN_REPORT, 0)]);
        }
        events.extend([(EV_ABS, ABS_X, ax), (EV_ABS, ABS_Y, ay), (EV_SYN, SYN_REPORT, 0)]);
        if write_events(fd, &events) {
            self.last_abs = Some((ax, ay));
        }
    }

    fn arm_locate(&mut self) {
        if !self.locate_schema || self.locate.was.is_some() {
            return;
        }
        if gsettings_get("org.gnome.desktop.interface", "locate-pointer").as_deref() == Some("false") {
            gsettings_set("org.gnome.desktop.interface", "locate-pointer", "true");
            self.locate.was = Some(false);
        }
    }

    fn show_return(&mut self) {
        self.arm_locate();
        self.locate.tap_at = self.now() + 0.15;
    }

    /// A lone Ctrl tap on the virtual device: GNOME draws the ripple around the pointer.
    fn tap_ctrl(&mut self) {
        let Some(fd) = self.uinput.filter(|_| self.locate_schema) else { return };
        write_events(fd, &[(EV_KEY, KEY_LCTRL, 1), (EV_SYN, SYN_REPORT, 0), (EV_KEY, KEY_LCTRL, 0), (EV_SYN, SYN_REPORT, 0)]);
        self.locate.until = self.now() + 1.5;
    }

    fn restore_locate(&mut self) {
        if let Some(was) = self.locate.was.take() {
            gsettings_set("org.gnome.desktop.interface", "locate-pointer", if was { "true" } else { "false" });
        }
    }

    fn set_armed(&mut self, on: bool, now: f64) {
        let was = self.armed_until > 0.0;
        self.armed_until = if on { now + ARM_S } else { 0.0 };
        self.arm_d = [0.0, 0.0];
        if on != was {
            self.out(if on { "w 1" } else { "w 0" });
        }
    }

    fn activate(&mut self, side: &str) {
        self.grabbed = true;
        self.want_grab = Some(true);
        self.held.clear();
        self.arm_locate();
        self.set_armed(false, 0.0);
        let line = format!("a {} {:.1} {:.1}", side_code(side).unwrap_or(0), self.pos[0], self.pos[1]);
        self.out(&line);
    }

    fn release(&mut self, at: Option<(f64, f64)>) {
        if !self.grabbed {
            return;
        }
        self.motion = [0.0, 0.0];
        self.grabbed = false;
        self.want_grab = Some(false);
        let (x, y) = at.unwrap_or((self.pos[0], self.pos[1]));
        let z = self.zone_at(x, y).unwrap_or(self.zones[0]);
        let cx = x.clamp(z.2 as f64, (z.2 + z.0 - 1) as f64);
        let cy = y.clamp(z.3 as f64, (z.3 + z.1 - 1) as f64);
        self.warp(cx, cy);
        self.show_return();
        self.out("x");
    }

    fn shortcut(&mut self, now: f64) {
        if self.grabbed {
            self.out("h");
        } else if self.armed_until > now {
            self.set_armed(false, now);
        } else {
            self.set_armed(true, now);
            self.push_side = None;
            self.show_return();
        }
    }

    /// After the shortcut the way the pointer moves picks the phone, wherever it is.
    fn armed_motion(&mut self, dx: f64, dy: f64, now: f64) -> bool {
        if now >= self.armed_until || !self.buttons.is_empty() {
            return false;
        }
        self.arm_d[0] += dx;
        self.arm_d[1] += dy;
        let (ax, ay) = (self.arm_d[0].abs(), self.arm_d[1].abs());
        if ax.max(ay) < ARM_PUSH_PX {
            return false;
        }
        let side = if ax >= ay * 2.0 {
            Some(if self.arm_d[0] > 0.0 { "right" } else { "left" })
        } else if ay >= ax * 2.0 {
            Some(if self.arm_d[1] > 0.0 { "bottom" } else { "top" })
        } else {
            None
        };
        match side.filter(|s| self.sides.contains(*s)) {
            Some(side) => {
                self.activate(side);
                true
            }
            None => {
                self.arm_d = [0.0, 0.0];
                false
            }
        }
    }

    /// The user moved this PC's pointer by dx dy pixels: follow it and watch the edges.
    fn home_motion(&mut self, dx: f64, dy: f64, now: f64) {
        if self.armed_motion(dx, dy, now) {
            return;
        }
        let old = self.zone_at(self.pos[0], self.pos[1]).unwrap_or(self.zones[0]);
        let (nx, ny) = (self.pos[0] + dx, self.pos[1] + dy);
        if self.zone_at(nx, ny).is_some() {
            self.pos = [nx, ny];
            self.push_side = None;
            return;
        }
        let cx = nx.clamp(old.2 as f64, (old.2 + old.0 - 1) as f64);
        let cy = ny.clamp(old.3 as f64, (old.3 + old.1 - 1) as f64);
        let (ox, oy) = (nx - cx, ny - cy);
        self.pos = [cx, cy];
        let mut side: Option<&str> = None;
        let mut over = 0.0;
        if ox < 0.0 && old.2 == self.desk[0] {
            (side, over) = (Some("left"), -ox);
        } else if ox > 0.0 && old.2 + old.0 == self.desk[2] {
            (side, over) = (Some("right"), ox);
        }
        if oy < 0.0 && old.3 == self.desk[1] && (side.is_none() || -oy > over) {
            (side, over) = (Some("top"), -oy);
        } else if oy > 0.0 && old.3 + old.1 == self.desk[3] && (side.is_none() || oy > over) {
            (side, over) = (Some("bottom"), oy);
        }
        let Some(side) = side.filter(|s| self.sides.contains(*s) && self.buttons.is_empty() && self.always) else {
            self.push_side = None;
            return;
        };
        if self.push_side.as_deref() != Some(side) || now - self.push_at > PUSH_IDLE_S {
            self.push_side = Some(side.to_string());
            self.push_px = 0.0;
        }
        self.push_px += over;
        self.push_at = now;
        if self.push_px >= PUSH_PX {
            self.push_side = None;
            self.activate(side);
        }
    }

    /// Recording a new shortcut: true while it takes the keys.
    fn watch_record(&mut self, code: u16, value: i32) -> bool {
        if !self.record_on || value == 2 {
            return self.record_on;
        }
        if value == 1 {
            self.record_keys.insert(code);
            self.record_down.insert(code);
        } else {
            self.record_down.remove(&code);
            if self.record_down.is_empty() && !self.record_keys.is_empty() {
                let name = combo_name(&self.record_keys);
                self.record_on = false;
                let line = format!("c {}", if parse_combo(&name).is_some() { name.as_str() } else { "-" });
                self.out(&line);
            }
        }
        true
    }

    /// The keys of the shortcut down together, nothing else, then all let go: the shortcut.
    fn watch_chord(&mut self, code: u16, value: i32, now: f64) {
        let Some(chords) = &self.chords else { return };
        if value == 2 {
            return;
        }
        let mut after = self.held.clone();
        if value != 0 {
            after.insert(code);
        } else {
            after.remove(&code);
        }
        let keys: HashSet<u16> = chords.iter().flatten().copied().collect();
        if value == 1 {
            if keys.contains(&code) && chords.iter().all(|g| !after.is_disjoint(g)) && after.is_subset(&keys) {
                self.chord_ok = true;
                self.chord_at = now;
            } else if !keys.contains(&code) {
                self.chord_ok = false;
            }
        } else if self.chord_ok && after.is_disjoint(&keys) {
            self.chord_ok = false;
            if now - self.chord_at < 0.8 {
                self.shortcut(now);
            }
        }
    }

    /// Ctrl pressed twice quickly, alone (the ctrl2 shortcut).
    fn watch_ctrl(&mut self, code: u16, value: i32, now: f64) {
        if code == KEY_LCTRL || code == KEY_RCTRL {
            if value == 1 {
                self.ctrl_down = now;
                self.ctrl_clean = self.held.iter().all(|k| *k == KEY_LCTRL || *k == KEY_RCTRL);
            } else if value == 0 && self.ctrl_clean && now - self.ctrl_down < CTRL_TAP_S {
                self.ctrl_clean = false;
                if now - self.ctrl_last < CTRL_TWICE_S {
                    self.ctrl_last = 0.0;
                    if self.hotkey_ctrl2 {
                        self.shortcut(now);
                    }
                } else {
                    self.ctrl_last = now;
                }
            }
            return;
        }
        if value == 1 {
            self.ctrl_clean = false;
            self.ctrl_last = 0.0;
        }
    }

    fn on_key(&mut self, d: &mut Dev, mut code: u16, value: i32, now: f64) {
        if value == 2 {
            return; // autorepeat: the phone repeats on its own
        }
        if d.kbd && code < 0x100 && !self.watch_record(code, value) {
            self.watch_ctrl(code, value, now);
            self.watch_chord(code, value, now);
        }
        if code == BTN_LEFT || code == BTN_RIGHT || code == BTN_MIDDLE || (0x113..=0x117).contains(&code) {
            if let (Some(pad), BTN_LEFT) = (d.pad.as_mut(), code) {
                // a clickpad press with two fingers down is a right click, with three a middle one
                if value != 0 {
                    let c = match pad.fingers {
                        2 => BTN_RIGHT,
                        n if n >= 3 => BTN_MIDDLE,
                        _ => BTN_LEFT,
                    };
                    pad.click_code.insert(code, c);
                    pad.clicked = true;
                    code = c;
                } else {
                    code = pad.click_code.remove(&code).unwrap_or(BTN_LEFT);
                }
            }
            if self.grabbed {
                self.out(&format!("b {code} {value}"));
            } else if value != 0 {
                self.buttons.insert((d.fd, code));
            } else {
                self.buttons.remove(&(d.fd, code));
            }
            return;
        }
        if let Some(pad) = d.pad.as_mut() {
            if [BTN_TOOL_FINGER, BTN_TOOL_DOUBLETAP, BTN_TOOL_TRIPLETAP, BTN_TOOL_QUADTAP].contains(&code) {
                pad.tools.insert(code, value);
                return;
            }
            if code == BTN_TOUCH {
                return;
            }
        }
        if !d.kbd {
            return;
        }
        if value != 0 {
            self.held.insert(code);
        } else {
            self.held.remove(&code);
        }
        if !self.grabbed {
            return;
        }
        if !d.grabbed {
            if !d.keys_down() {
                d.grab(true);
            }
            return;
        }
        let ctrl = self.held.contains(&KEY_LCTRL) || self.held.contains(&KEY_RCTRL);
        let alt = self.held.contains(&KEY_LALT) || self.held.contains(&KEY_RALT);
        if value != 0 && code == KEY_ESC && ctrl && alt {
            self.held.clear();
            self.release(None);
            return;
        }
        self.out(&format!("k {code} {value}"));
    }

    fn pad_frame(&mut self, d: &mut Dev, now: f64) {
        let grabbed = self.grabbed;
        let Some(pad) = d.pad.as_mut() else { return };
        let tool = |c: u16| pad.tools.get(&c).copied().unwrap_or(0) != 0;
        let n = if tool(BTN_TOOL_QUADTAP) {
            4
        } else if tool(BTN_TOOL_TRIPLETAP) {
            3
        } else if tool(BTN_TOOL_DOUBLETAP) {
            2
        } else {
            u8::from(tool(BTN_TOOL_FINGER))
        };
        let mut tap = None;
        if n != pad.fingers {
            if pad.fingers == 0 && n != 0 {
                (pad.touch_at, pad.moved, pad.maxf, pad.clicked) = (now, 0.0, n, false);
            }
            if n == 0 && grabbed && !pad.clicked && now - pad.touch_at < TAP_S && pad.moved < TAP_MM {
                tap = Some(match pad.maxf {
                    2 => BTN_RIGHT,
                    m if m >= 3 => BTN_MIDDLE,
                    _ => BTN_LEFT,
                });
            }
            pad.maxf = pad.maxf.max(n);
            pad.fingers = n;
            pad.lx = None; // a finger more or less: no jump
            pad.ly = None;
        }
        if let Some(code) = tap {
            self.out(&format!("b {code} 1"));
            self.out(&format!("b {code} 0"));
        }
        let (Some(x), Some(y)) = (pad.x, pad.y) else { return };
        if n == 0 {
            return;
        }
        let (Some(lx), Some(ly)) = (pad.lx, pad.ly) else {
            (pad.lx, pad.ly) = (Some(x), Some(y));
            return;
        };
        let (mx, my) = ((x - lx) as f64 / pad.ux, (y - ly) as f64 / pad.uy);
        (pad.lx, pad.ly) = (Some(x), Some(y));
        if mx == 0.0 && my == 0.0 {
            return;
        }
        pad.moved += mx.hypot(my);
        let dt = ((now - d.last_t.unwrap_or(now - 0.01)) * 1000.0).max(4.0);
        d.last_t = Some(now);
        if n == 1 {
            if self.grabbed {
                self.motion[0] += mx * TP_PX_PER_MM;
                self.motion[1] += my * TP_PX_PER_MM;
            } else {
                let f = accel(mx.hypot(my) / dt, self.prefs.tp_speed, false, 0.8, 2.5, 4.0);
                self.home_motion(mx * TP_PX_PER_MM * f, my * TP_PX_PER_MM * f, now);
            }
        } else if n == 2 && self.grabbed {
            let sign = if self.prefs.tp_natural { -1.0 } else { 1.0 };
            self.out(&format!("s {:.2} {:.2}", sign * mx * TP_PX_PER_MM, sign * my * TP_PX_PER_MM));
        }
    }

    fn mouse_frame(&mut self, d: &mut Dev, now: f64) {
        if d.rx != 0 || d.ry != 0 {
            let (dx, dy) = (d.rx as f64, d.ry as f64);
            (d.rx, d.ry) = (0, 0);
            if self.grabbed {
                self.motion[0] += dx;
                self.motion[1] += dy;
            } else {
                let dt = ((now - d.last_t.unwrap_or(now - 0.01)) * 1000.0).max(4.0);
                d.last_t = Some(now);
                let f = accel(dx.hypot(dy) / dt, self.prefs.mouse_speed, self.prefs.mouse_flat, 0.6, 1.2, 3.5);
                self.home_motion(dx * f, dy * f, now);
            }
        }
        if d.wheel != [0, 0] {
            let [wx, wy] = d.wheel;
            d.wheel = [0, 0];
            if self.grabbed {
                let sign = if self.prefs.mouse_natural { -1 } else { 1 };
                self.out(&format!("d {} {}", sign * wx, sign * -wy));
            }
        }
    }

    /// Reads one device; false when it is gone.
    fn read_dev(&mut self, d: &mut Dev, now: f64) -> bool {
        let mut buf = [0u8; EVSZ * 64];
        let n = unsafe { libc::read(d.fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n < 0 {
            let e = std::io::Error::last_os_error().raw_os_error();
            return !(e == Some(libc::ENODEV) || e == Some(libc::EIO));
        }
        for e in buf[..n as usize].chunks_exact(EVSZ) {
            let t = u16::from_ne_bytes([e[16], e[17]]);
            let c = u16::from_ne_bytes([e[18], e[19]]);
            let v = i32::from_ne_bytes([e[20], e[21], e[22], e[23]]);
            match t {
                EV_SYN if c == SYN_DROPPED => {
                    (d.rx, d.ry) = (0, 0);
                    if let Some(pad) = d.pad.as_mut() {
                        (pad.lx, pad.ly) = (None, None);
                    }
                }
                EV_SYN if c == SYN_REPORT => {
                    if d.pad.is_some() {
                        self.pad_frame(d, now);
                    }
                    if d.mouse {
                        self.mouse_frame(d, now);
                    }
                }
                EV_KEY => self.on_key(d, c, v, now),
                EV_REL if d.mouse => match c {
                    REL_X => d.rx += v,
                    REL_Y => d.ry += v,
                    REL_WHEEL_HI_RES => d.wheel[1] += v,
                    REL_WHEEL if !d.hires_v => d.wheel[1] += v * 120,
                    REL_HWHEEL_HI_RES => d.wheel[0] += v,
                    REL_HWHEEL if !d.hires_h => d.wheel[0] += v * 120,
                    _ => {}
                },
                EV_ABS => {
                    if let Some(pad) = d.pad.as_mut() {
                        match c {
                            ABS_X => pad.x = Some(v),
                            ABS_Y => pad.y = Some(v),
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        true
    }

    fn on_command(&mut self, line: &str) -> bool {
        let a: Vec<&str> = line.split_whitespace().collect();
        let arg = a.get(1).copied().unwrap_or("");
        match a.first().copied() {
            Some("q") => return false,
            Some("go") => {
                if side_code(arg).is_some() && !self.grabbed {
                    self.activate(arg);
                }
            }
            Some("edges") => self.always = arg == "always",
            Some("hotkey") => {
                if arg == "ctrl2" {
                    self.hotkey_ctrl2 = true;
                    self.chords = None;
                } else {
                    let spec = preset(arg).unwrap_or_else(|| arg.strip_prefix("combo:").unwrap_or("").to_string());
                    if let Some(chords) = parse_combo(&spec) {
                        self.hotkey_ctrl2 = false;
                        self.chords = Some(chords);
                    }
                }
            }
            Some("record") => {
                if !self.grabbed {
                    self.record_on = true;
                    self.record_keys.clear();
                    self.record_down.clear();
                }
            }
            Some("barriers") => {
                self.sides = arg.split(',').filter(|s| side_code(s).is_some()).map(String::from).collect();
            }
            Some("release") => {
                let at = match (a.get(1).and_then(|v| v.parse().ok()), a.get(2).and_then(|v| v.parse().ok())) {
                    (Some(x), Some(y)) => Some((x, y)),
                    _ => None,
                };
                self.release(at);
            }
            _ => {}
        }
        true
    }
}

fn open_uinput() -> Option<RawFd> {
    let fd = match std::env::var("MESHDROP_UINPUT_FD").ok().and_then(|v| v.parse::<RawFd>().ok()).filter(|v| *v >= 0) {
        Some(fd) => fd,
        None => std::fs::OpenOptions::new().write(true).custom_flags_nonblock().open("/dev/uinput").ok()?.into_raw_fd(),
    };
    unsafe {
        let mut ok = libc::ioctl(fd, UI_SET_EVBIT, libc::c_int::from(EV_KEY)) == 0;
        for b in [BTN_LEFT, BTN_RIGHT, BTN_MIDDLE, KEY_LCTRL] {
            ok &= libc::ioctl(fd, UI_SET_KEYBIT, libc::c_int::from(b)) == 0;
        }
        ok &= libc::ioctl(fd, UI_SET_EVBIT, libc::c_int::from(EV_ABS)) == 0;
        for a in [ABS_X, ABS_Y] {
            ok &= libc::ioctl(fd, UI_SET_ABSBIT, libc::c_int::from(a)) == 0;
            // struct uinput_abs_setup: code, padding, then absinfo (value, min, max, fuzz, flat, resolution)
            let mut abs = [0u8; 28];
            abs[0..2].copy_from_slice(&a.to_ne_bytes());
            abs[12..16].copy_from_slice(&ABS_MAXV.to_ne_bytes());
            ok &= libc::ioctl(fd, UI_ABS_SETUP, abs.as_ptr()) == 0;
        }
        // struct uinput_setup: id (bustype, vendor, product, version), name[80], ff_effects_max
        let mut setup = [0u8; 92];
        for (i, v) in [0x06u16, 0x1209, 0x4D44, 1].iter().enumerate() {
            setup[i * 2..i * 2 + 2].copy_from_slice(&v.to_ne_bytes());
        }
        setup[8..8 + VIRTUAL_NAME.len()].copy_from_slice(VIRTUAL_NAME);
        ok &= libc::ioctl(fd, UI_DEV_SETUP, setup.as_ptr()) == 0;
        ok &= libc::ioctl(fd, UI_DEV_CREATE) == 0;
        if ok {
            Some(fd)
        } else {
            libc::close(fd);
            None
        }
    }
}

trait NonBlock {
    fn custom_flags_nonblock(&mut self) -> &mut Self;
}

impl NonBlock for std::fs::OpenOptions {
    fn custom_flags_nonblock(&mut self) -> &mut Self {
        use std::os::unix::fs::OpenOptionsExt;
        self.custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
    }
}

fn open_event(path: &std::path::Path) -> Option<RawFd> {
    let file = std::fs::OpenOptions::new().read(true).custom_flags_nonblock().open(path).ok()?;
    Some(file.into_raw_fd())
}

fn event_nodes() -> HashSet<std::path::PathBuf> {
    std::fs::read_dir("/dev/input")
        .map(|dir| dir.flatten().map(|e| e.path()).filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("event"))).collect())
        .unwrap_or_default()
}

fn add_device(devs: &mut HashMap<RawFd, Dev>, fd: RawFd) {
    let d = Dev::open(fd);
    if d.wanted() {
        devs.insert(fd, d);
    } else {
        drop(unsafe { File::from_raw_fd(fd) });
    }
}

pub fn run() -> anyhow::Result<()> {
    let mut devs: HashMap<RawFd, Dev> = HashMap::new();
    match std::env::var("MESHDROP_EVDEV_FDS") {
        Ok(given) => given.split(',').filter_map(|s| s.trim().parse().ok()).for_each(|fd| add_device(&mut devs, fd)),
        Err(_) => {
            let mut nodes: Vec<_> = event_nodes().into_iter().collect();
            nodes.sort();
            for p in nodes {
                if let Some(fd) = open_event(&p) {
                    add_device(&mut devs, fd);
                }
            }
        }
    }
    let mut c = Capture {
        start: Instant::now(),
        motion: [0.0; 2],
        zones: vec![(1920, 1080, 0, 0)],
        desk: [0, 0, 1, 1],
        pos: [0.0; 2],
        sides: HashSet::new(),
        push_side: None,
        push_px: 0.0,
        push_at: 0.0,
        grabbed: false,
        want_grab: None,
        buttons: HashSet::new(),
        held: HashSet::new(),
        hotkey_ctrl2: false,
        always: false,
        armed_until: 0.0,
        arm_d: [0.0; 2],
        ctrl_down: 0.0,
        ctrl_clean: false,
        ctrl_last: 0.0,
        chords: parse_combo(&preset("superz").unwrap()),
        chord_ok: false,
        chord_at: 0.0,
        record_on: false,
        record_keys: HashSet::new(),
        record_down: HashSet::new(),
        prefs: Prefs { tp_natural: true, ..Default::default() },
        locate: Locate { was: None, until: 0.0, tap_at: 0.0 },
        locate_schema: gsettings_get("org.gnome.desktop.interface", "locate-pointer").is_some(),
        uinput: None,
        last_abs: None,
    };
    let cleanup = |c: &mut Capture, devs: &mut HashMap<RawFd, Dev>| {
        c.restore_locate();
        for d in devs.values_mut() {
            d.grab(false);
        }
        if let Some(fd) = c.uinput {
            unsafe { libc::ioctl(fd, UI_DEV_DESTROY) };
        }
    };
    if !devs.values().any(|d| d.mouse || d.pad.is_some()) {
        c.out("e no mouse or touchpad can be read (input access is not set up)");
        cleanup(&mut c, &mut devs);
        std::process::exit(1);
    }
    c.uinput = open_uinput();
    read_prefs(&mut c.prefs);
    let mut prefs_stamp = dconf_stamp();
    let bus = zbus::blocking::Connection::session().ok();
    // monitors are read again only when Mutter says they changed
    let zones_dirty = Arc::new(AtomicBool::new(false));
    if let Some(bus) = &bus {
        let rule = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface("org.gnome.Mutter.DisplayConfig")
            .and_then(|b| b.member("MonitorsChanged"))
            .map(|b| b.build());
        if let Ok(signals) = rule.and_then(|r| zbus::blocking::MessageIterator::for_match_rule(r, bus, Some(8))) {
            let dirty = Arc::clone(&zones_dirty);
            std::thread::spawn(move || signals.flatten().for_each(|_| dirty.store(true, Ordering::SeqCst)));
        }
    }
    c.set_zones(read_zones(bus.as_ref()));
    let start = std::env::var("MESHDROP_EVDEV_POS").ok().and_then(|s| {
        let (x, y) = s.split_once(',')?;
        Some((x.parse().ok()?, y.parse().ok()?))
    });
    let (x, y) = start.unwrap_or_else(|| {
        let z = c.zones[0];
        (z.2 as f64 + z.0 as f64 / 2.0, z.3 as f64 + z.1 as f64 / 2.0)
    });
    c.warp(x, y);
    c.out("r");
    let mut known = event_nodes();
    let mut checked = c.now();
    let mut inbuf: Vec<u8> = vec![];
    loop {
        let mut fds: Vec<libc::pollfd> = std::iter::once(0).chain(devs.keys().copied()).map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 }).collect();
        let timeout = if c.locate.tap_at != 0.0 { 100 } else { 500 };
        unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
        let now = c.now();
        for p in fds.iter().filter(|p| p.revents != 0) {
            if p.fd == 0 {
                let mut chunk = [0u8; 4096];
                let n = unsafe { libc::read(0, chunk.as_mut_ptr().cast(), chunk.len()) };
                if n <= 0 {
                    cleanup(&mut c, &mut devs);
                    std::process::exit(0);
                }
                inbuf.extend_from_slice(&chunk[..n as usize]);
                while let Some(i) = inbuf.iter().position(|&b| b == b'\n') {
                    let line: Vec<u8> = inbuf.drain(..=i).collect();
                    if !c.on_command(&String::from_utf8_lossy(&line)) {
                        cleanup(&mut c, &mut devs);
                        std::process::exit(0);
                    }
                }
            } else if let Some(mut d) = devs.remove(&p.fd) {
                if c.read_dev(&mut d, now) {
                    devs.insert(p.fd, d);
                } else {
                    drop(unsafe { File::from_raw_fd(d.fd) });
                }
            }
            if let Some(on) = c.want_grab.take() {
                for d in devs.values_mut() {
                    if !on {
                        d.grab(false);
                        if let Some(pad) = d.pad.as_mut() {
                            (pad.lx, pad.ly) = (None, None);
                        }
                    } else if d.mouse || d.pad.is_some() || !d.keys_down() {
                        // a keyboard with a key still down waits, or this PC would keep that key pressed
                        d.grab(true);
                    }
                }
            }
        }
        c.flush_motion();
        if c.locate.tap_at != 0.0 && now >= c.locate.tap_at {
            c.locate.tap_at = 0.0;
            c.tap_ctrl();
        }
        if 0.0 < c.armed_until && c.armed_until <= now {
            c.set_armed(false, now);
        }
        if c.grabbed {
            continue;
        }
        if c.locate.until != 0.0 && now > c.locate.until {
            c.locate.until = 0.0;
            c.restore_locate();
        }
        if now - checked > 2.0 {
            checked = now;
            let stamp = dconf_stamp();
            if stamp != prefs_stamp {
                prefs_stamp = stamp;
                read_prefs(&mut c.prefs);
            }
            // new input devices (a Bluetooth mouse woke up): take them in
            let nodes = event_nodes();
            let mut added: Vec<_> = nodes.difference(&known).cloned().collect();
            added.sort();
            for p in added {
                if let Some(fd) = open_event(&p) {
                    add_device(&mut devs, fd);
                }
            }
            known = nodes;
            if zones_dirty.swap(false, Ordering::SeqCst) {
                let z = read_zones(bus.as_ref());
                if !z.is_empty() && z != c.zones {
                    c.set_zones(z);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combos_match_python_helper() {
        assert_eq!(parse_combo("super+44").map(|g| g.len()), Some(2));
        assert!(parse_combo("ctrl").is_none());
        assert!(parse_combo("ctrl+shift+alt+super").is_none());
        assert!(parse_combo("ctrl+256").is_none());
        assert!(parse_combo("ctrl+x").is_none());
        assert_eq!(combo_name(&HashSet::from([KEY_RCTRL, KEY_LSHIFT, 44])), "ctrl+shift+44");
        assert_eq!(combo_name(&HashSet::from([54, 42])), "shift");
    }

    #[test]
    fn ioctl_numbers_match_the_kernel() {
        assert_eq!(EVIOCGRAB, 0x4004_4590);
        assert_eq!(EVIOCGNAME, 0x8100_4506);
        assert_eq!(UI_DEV_SETUP, 0x405c_5503);
        assert_eq!(UI_DEV_CREATE, 0x5501);
        assert_eq!(eviocgbit(EV_KEY, 96), 0x8060_4521);
    }

    #[test]
    fn acceleration() {
        assert_eq!(accel(1.0, 0.0, true, 0.6, 1.2, 3.5), 1.0);
        assert!((accel(0.0, 0.0, false, 0.6, 1.2, 3.5) - 0.6).abs() < 1e-9);
        assert!((accel(10.0, 0.0, false, 0.6, 1.2, 3.5) - 3.5).abs() < 1e-9);
    }
}
