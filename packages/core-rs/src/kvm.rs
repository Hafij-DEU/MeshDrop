//! Shared keyboard and mouse (KVM) on the PC, moved from apps/desktop/src/main/kvm.ts: push the pointer off a
//! screen edge and this PC's mouse, touchpad and keyboard drive the phone placed on that side, until the
//! pointer comes back over the phone's far edge (or Scroll Lock, or the shortcut).
//!
//! - capture: `meshdrop-helper kvm-capture`, a process that reads /dev/input and says what happens, a line each;
//! - lane: [`crate::kvm_lane`], encrypted UDP; app messages (`kvm`) when UDP does not get through;
//! - phone: "a11y": its Accessibility service taps, swipes and types; "adb": KvmInjector, run by adb as the
//!   shell user, is a real mouse and keyboard.
//!
//! The PC keeps the pointer's position on the phone, so it knows when it reaches the far edge, and every click
//! carries its position. One task per [`Kvm`] owns all of it; everything else reaches it as an [`In`].
//!
//! The app calls `kvm {do, id, ...}` and hears events `{kvm: id, ...}`: `view` whenever it changed, `done` for a
//! numbered request, and `ask` for what the engine does (an app message to a phone, a phone's LAN address).

use crate::kvm_lane::{Lane, LaneNews};
use anyhow::{anyhow, bail, ensure, Context, Result};
use base64::{engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD}, Engine as _};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};

const PACKAGE: &str = "io.github.hafijbge.meshdrop";
const RULE: &str = "/etc/udev/rules.d/70-meshdrop-input.rules";
/// A session stays up this long after the pointer came home, so the next crossing is instant.
const WARM: Duration = Duration::from_secs(600);
/// The pointer goes to the phone at most this often (a 1000 Hz mouse would flood it).
const MOVE: Duration = Duration::from_millis(8);
const WHEEL: Duration = Duration::from_millis(16);
const RESTART: Duration = Duration::from_secs(5);
/// Touchpad scroll pixels per wheel step.
const SMOOTH_PX_PER_STEP: f64 = 40.0;
const KEY_SCROLL_LOCK: u32 = 70;
const KEY_CAPS: u32 = 58;
const KEY_BACK: u32 = 158;

const NO_ACCESS: &str = "Reefora Drop may not read this PC's mouse and keyboard yet. Press Set up once (it asks for your password one time; apps you run can then read the keyboard too).";
const NOT_ALLOWED: &str = "Allow this PC on the phone first: Reefora Drop on the phone › Remote › \"A PC's mouse and keyboard\".";
const NO_ADB: &str = "No USB cable or wireless debugging to this phone. Plug it in, turn on Wireless debugging, or turn on \"Reefora Drop: PC mouse and keyboard\" in its Accessibility settings.";
const A11Y_STOPPED: &str = "Android on the phone stopped \"Reefora Drop: PC mouse and keyboard\" although it is switched on. On the phone, turn it off and on again in Accessibility; on Xiaomi, also allow Autostart for Reefora Drop.";
const A11Y_OFF: &str = "Turn on \"Reefora Drop: PC mouse and keyboard\" in the phone's Accessibility settings, or use Wireless debugging.";

// ---- where the pointer is ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Debug)]
enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

impl Side {
    /// "off" and anything unknown: none.
    fn of(name: &str) -> Option<Side> {
        Some(match name {
            "left" | "1" => Side::Left,
            "right" | "2" => Side::Right,
            "top" | "3" => Side::Top,
            "bottom" | "4" => Side::Bottom,
            _ => return None,
        })
    }
}

/// The PC's screens together.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Desk {
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
}

fn clamp(v: f64, low: f64, high: f64) -> f64 {
    v.min(high).max(low)
}

/// Where the pointer lands on a phone of `w`×`h` when it crosses this PC's `side` edge at (x, y).
fn entry_point(side: Side, d: &Desk, x: f64, y: f64, w: f64, h: f64) -> (f64, f64) {
    let fy = clamp((y - d.top) / (d.bottom - d.top).max(1.0) * h, 0.0, h - 1.0);
    let fx = clamp((x - d.left) / (d.right - d.left).max(1.0) * w, 0.0, w - 1.0);
    match side {
        Side::Right => (0.0, fy),
        Side::Left => (w - 1.0, fy),
        Side::Top => (fx, h - 1.0),
        Side::Bottom => (fx, 0.0),
    }
}

#[derive(PartialEq, Debug)]
enum Step {
    To(f64, f64),
    /// Past the edge that faces the PC: go on at this point of the PC.
    Home(f64, f64),
}

fn step(side: Side, d: &Desk, (x, y): (f64, f64), (dx, dy): (f64, f64), w: f64, h: f64) -> Step {
    let (nx, ny) = (x + dx, y + dy);
    let py = d.top + clamp(ny / h, 0.0, 1.0) * (d.bottom - d.top - 1.0);
    let px = d.left + clamp(nx / w, 0.0, 1.0) * (d.right - d.left - 1.0);
    match side {
        Side::Right if nx < 0.0 => Step::Home(d.right - 2.0, py),
        Side::Left if nx > w - 1.0 => Step::Home(d.left + 1.0, py),
        Side::Top if ny > h - 1.0 => Step::Home(px, d.top + 1.0),
        Side::Bottom if ny < 0.0 => Step::Home(px, d.bottom - 2.0),
        _ => Step::To(clamp(nx, 0.0, w - 1.0), clamp(ny, 0.0, h - 1.0)),
    }
}

/// The helper hands over raw motion, so slow touchpad strokes would crawl on a phone. This puts a desktop-like
/// curve back: slow moves stay precise, quick ones go further. `ms`: the time since the last motion.
fn accel_gain(level: &str, dx: f64, dy: f64, ms: f64) -> f64 {
    let (gain, cap) = match level {
        "off" => (0.0, 1.0),
        "low" => (2.0, 2.5),
        "high" => (7.0, 7.0),
        _ => (4.0, 4.0),
    };
    let v = dx.hypot(dy) / clamp(ms, 4.0, 50.0);
    (1.0 + gain * (v - 0.05).max(0.0)).min(cap)
}

fn zones(spec: &str) -> Option<Desk> {
    let zones: Vec<[f64; 4]> = spec.split(';').filter_map(|z| z.split(' ').map(|n| n.parse().ok()).collect::<Option<Vec<f64>>>()?.try_into().ok()).collect();
    let edge = |of: fn(&[f64; 4]) -> f64, pick: fn(f64, f64) -> f64| zones.iter().map(of).reduce(pick);
    Some(Desk { left: edge(|z| z[2], f64::min)?, top: edge(|z| z[3], f64::min)?, right: edge(|z| z[2] + z[0], f64::max)?, bottom: edge(|z| z[3] + z[1], f64::max)? })
}

/// Whole numbers without ".0", as JavaScript writes them.
fn num(v: f64) -> Value {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        json!(v as i64)
    } else {
        json!(v)
    }
}

// ---- adb --------------------------------------------------------------------------------------------

async fn adb(bin: &str, args: &[&str], secs: u64) -> Result<String> {
    let run = Command::new(bin).args(args).stdin(Stdio::null()).kill_on_drop(true).output();
    let out = tokio::time::timeout(Duration::from_secs(secs), run).await.context("adb took too long")??;
    let text = |b: &[u8]| String::from_utf8_lossy(b).trim().to_owned();
    if !out.status.success() {
        let (err, said) = (text(&out.stderr), text(&out.stdout));
        bail!("{}", if !err.is_empty() { err } else if !said.is_empty() { said } else { "adb failed".into() });
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn wireless(serial: &str) -> bool {
    serial.contains(':') || serial.contains("_adb-tls-connect")
}

/// `adb devices -l`; ready ones first, and a cable before Wi-Fi.
fn parse_devices(out: &str) -> Vec<Value> {
    let mut list: Vec<(bool, bool, Value)> = Vec::new();
    for line in out.lines().skip(1) {
        let mut words = line.split_whitespace();
        let (Some(serial), Some(state)) = (words.next(), words.next()) else { continue };
        if !["device", "unauthorized", "offline", "authorizing", "connecting"].contains(&state) {
            continue;
        }
        let mut d = json!({ "serial": serial, "state": state });
        if let Some(model) = words.find_map(|w| w.strip_prefix("model:")) {
            d["model"] = json!(model.replace('_', " "));
        }
        list.push((state != "device", wireless(serial), d));
    }
    list.sort_by_key(|d| (d.0, d.1));
    list.into_iter().map(|d| d.2).collect()
}

/// The services of one kind ("connect" or "pairing") in `adb mdns services`: name, IPv4 address, port.
fn parse_mdns(out: &str, kind: &str) -> Vec<(String, String, u16)> {
    let service = format!("_adb-tls-{kind}._tcp");
    let found = |line: &str| {
        let mut words = line.split_whitespace();
        let name = words.next()?;
        let same = words.next()?.trim_end_matches('.') == service;
        let (ip, port) = words.next()?.split_once(':')?;
        (same && ip.parse::<std::net::Ipv4Addr>().is_ok()).then_some((name.into(), ip.into(), port.parse().ok()?))
    };
    out.lines().filter_map(found).collect()
}

async fn devices(bin: &str) -> Result<Vec<Value>> {
    Ok(parse_devices(&adb(bin, &["devices", "-l"], 15).await?))
}

/// adb, and the command that finds phones on the network when adb itself cannot (Linux distributions build
/// it without mDNS): it takes the kind and a name's beginning, and answers like `adb mdns services`.
#[derive(Clone)]
struct Adb {
    bin: String,
    find: Vec<String>,
}

/// The phones announcing "connect" or "pairing" whose name starts with `name`.
async fn announced(a: &Adb, kind: &str, name: &str) -> Vec<(String, String, u16)> {
    let of = |out: String| -> Vec<_> { parse_mdns(&out, kind).into_iter().filter(|s| s.0.starts_with(name)).collect() };
    let list = of(adb(&a.bin, &["mdns", "services"], 8).await.unwrap_or_default());
    let Some((find, args)) = a.find.split_first().filter(|_| list.is_empty()) else { return list };
    let args: Vec<&str> = args.iter().map(String::as_str).chain([kind]).chain((!name.is_empty()).then_some(name)).collect();
    of(adb(find, &args, 12).await.unwrap_or_default())
}

/// The phone at this LAN address, on a cable (its Wi-Fi address tells which it is) or by wireless debugging,
/// which is connected when needed: its serial.
async fn connect(a: &Adb, ip: &str) -> Option<String> {
    let bin = a.bin.as_str();
    let have = devices(bin).await.unwrap_or_default();
    let ready: Vec<&str> = have.iter().filter(|d| d["state"] == "device").filter_map(|d| d["serial"].as_str()).collect();
    for serial in ready.iter().filter(|s| !wireless(s)) {
        if adb(bin, &["-s", serial, "shell", "ip -o -4 addr"], 4).await.is_ok_and(|o| o.contains(&format!(" {ip}/"))) {
            return Some(serial.to_string());
        }
    }
    if let Some(serial) = ready.iter().find(|s| s.starts_with(&format!("{ip}:"))) {
        return Some(serial.to_string());
    }
    let (_, ip, port) = announced(a, "connect", "").await.into_iter().find(|s| s.1 == ip)?;
    let to = format!("{ip}:{port}");
    adb(bin, &["connect", &to], 10).await.is_ok_and(|o| o.to_lowercase().contains("connected to")).then_some(to)
}

/// Pairs with the phone's pairing code or QR code (Android 11+), and connects.
async fn pair(a: &Adb, to: &str, code: &str) -> Result<()> {
    let word = |s: &str, more: &str, len: std::ops::RangeInclusive<usize>| len.contains(&s.len()) && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || more.contains(c));
    ensure!(word(to, ".:[]-", 3..=80) && word(code, "-", 6..=32) && !to.starts_with('-') && !code.starts_with('-'), "Enter the IP address and port, and the 6-digit code the phone shows.");
    let out = adb(&a.bin, &["pair", to, code], 20).await?;
    if !out.to_lowercase().contains("successfully paired") {
        bail!("{}", if out.trim().is_empty() { "Pairing failed." } else { out.trim() });
    }
    let ip = to.rsplit_once(':').map_or(to, |(ip, _)| ip);
    if connect(a, ip).await.is_none() {
        // Android 12 and older announce the port only as wireless debugging is switched on: look for it on this phone
        for port in open_ports(ip, 32_768..=60_999).await.into_iter().take(6) {
            let done = adb(&a.bin, &["connect", &format!("{ip}:{port}")], 6).await;
            if done.is_ok_and(|o| o.to_lowercase().contains("connected to")) {
                break;
            }
        }
    }
    Ok(())
}

/// The ports that accept a connection, of the range the system picks free ports from.
async fn open_ports(ip: &str, ports: std::ops::RangeInclusive<u16>) -> Vec<u16> {
    use futures_util::StreamExt;
    let Ok(ip) = ip.parse::<std::net::Ipv4Addr>() else { return Vec::new() };
    let mut open: Vec<u16> = futures_util::stream::iter(ports)
        .map(|port| async move {
            let to = tokio::net::TcpStream::connect((ip, port));
            tokio::time::timeout(Duration::from_millis(800), to).await.is_ok_and(|r| r.is_ok()).then_some(port)
        })
        .buffer_unordered(200)
        .filter_map(|p| async move { p })
        .collect()
        .await;
    open.sort_unstable();
    open
}

// ---- a process that is written lines to -------------------------------------------------------------

/// Dropping it lets the process end by itself for a moment, then kills it.
struct Proc {
    lines: mpsc::UnboundedSender<String>,
    dead: Arc<AtomicBool>,
    _stop: oneshot::Sender<()>,
}

impl Proc {
    /// `line`: called with each line it says; `end`: once, with the last line it wrote on stderr.
    fn start(cmd: &[String], line: impl Fn(String) + Send + 'static, end: impl FnOnce(Option<String>) + Send + 'static) -> Result<Proc> {
        let (bin, args) = cmd.split_first().context("no command")?;
        let mut child = Command::new(bin).args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn()?;
        let (mut stdin, stdout, mut stderr) = (child.stdin.take().context("stdin")?, child.stdout.take().context("stdout")?, child.stderr.take().context("stderr")?);
        let (lines, mut todo) = mpsc::unbounded_channel::<String>();
        let (_stop, stopped) = oneshot::channel::<()>();
        let dead = Arc::new(AtomicBool::new(false));
        tokio::spawn(async move {
            while let Some(mut text) = todo.recv().await {
                while let Ok(more) = todo.try_recv() {
                    text.push_str(&more);
                }
                if stdin.write_all(text.as_bytes()).await.is_err() {
                    return;
                }
            }
        });
        let said = tokio::spawn(async move {
            let mut r = BufReader::new(stdout);
            let mut buf = Vec::new();
            while r.read_until(b'\n', &mut buf).await.is_ok_and(|n| n > 0) {
                line(String::from_utf8_lossy(&buf).trim_end_matches(['\r', '\n']).to_owned());
                buf.clear();
            }
        });
        let complained = tokio::spawn(async move {
            // the end of it is enough
            let (mut tail, mut buf) = (Vec::new(), [0u8; 1024]);
            while let Ok(n @ 1..) = stderr.read(&mut buf).await {
                tail.extend_from_slice(&buf[..n]);
                let extra = tail.len().saturating_sub(4096);
                tail.drain(..extra);
            }
            String::from_utf8_lossy(&tail).trim().lines().last().map(String::from)
        });
        let gone = dead.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = child.wait() => {}
                _ = stopped => {
                    let _ = tokio::time::timeout(Duration::from_secs(1), child.wait()).await;
                    let _ = child.kill().await;
                }
            }
            gone.store(true, Ordering::SeqCst);
            // what it said last; something it started may keep the pipes open
            let _ = tokio::time::timeout(Duration::from_millis(300), said).await;
            end(tokio::time::timeout(Duration::from_millis(300), complained).await.ok().and_then(Result::ok).flatten());
        });
        Ok(Proc { lines, dead, _stop })
    }

    fn write(&self, line: String) {
        let _ = self.lines.send(line + "\n");
    }

    fn dead(&self) -> bool {
        self.dead.load(Ordering::SeqCst)
    }
}

/// Starts KvmInjector on the phone as the shell user: it takes one command per line.
async fn injector(bin: &str, serial: &str) -> Result<Proc> {
    let run = format!("CLASSPATH=$(pm path {PACKAGE} | head -n1 | cut -d: -f2) exec app_process / {PACKAGE}.KvmInjector");
    let cmd = [bin, "-s", serial, "shell", &run].map(String::from);
    let (tell, mut told) = mpsc::unbounded_channel::<std::result::Result<(), Option<String>>>();
    let ready = tell.clone();
    let last = Arc::new(Mutex::new(None));
    let said = last.clone();
    let p = Proc::start(
        &cmd,
        move |l| {
            if l.contains("ready") {
                let _ = ready.send(Ok(()));
            } else if !l.trim().is_empty() {
                *said.lock().unwrap() = Some(l);
            }
        },
        move |e| drop(tell.send(Err(e))),
    )?;
    match tokio::time::timeout(Duration::from_secs(10), told.recv()).await {
        Ok(Some(Ok(()))) => Ok(p),
        Ok(Some(Err(e))) => Err(anyhow!(e.or_else(|| last.lock().unwrap().take()).unwrap_or_else(|| "Wireless debugging ended.".into()))),
        _ => bail!("The phone did not start Reefora Drop over wireless debugging."),
    }
}

// ---- the session with a phone -----------------------------------------------------------------------

struct Session {
    /// Tells it from an earlier session with the same phone.
    no: u64,
    /// The real mouse and keyboard (adb), or none: the phone's Accessibility service.
    injector: Option<Proc>,
    /// The mode the user picked; Accessibility stands in for adb when that is not there.
    asked_adb: bool,
    opened: Instant,
    last_used: Instant,
    lane: Option<Lane>,
    w: f64,
    h: f64,
    density: f64,
    /// Without a lane: the events not sent yet, whether the pointer moved, and whether a message is on its way.
    events: Vec<Value>,
    moved: bool,
    busy: bool,
    /// When the pointer last went out, and whether the latest one waits for its turn.
    moved_at: Option<Instant>,
    waiting: bool,
}

impl Session {
    /// `Info` from the phone, or its answer to `kvm-start` or `kvm`.
    fn screen(&mut self, v: &Value) {
        for (key, to) in [("w", &mut self.w), ("h", &mut self.h), ("density", &mut self.density)] {
            if let Some(n) = v[key].as_f64().filter(|n| *n > 0.0) {
                *to = n;
            }
        }
    }

    /// Whether it is as good as a new one.
    fn good(&self, driving: bool) -> bool {
        if !self.asked_adb {
            return true;
        }
        match &self.injector {
            Some(i) => !i.dead(),
            // adb is tried again after a while
            None => driving || self.opened.elapsed() < Duration::from_secs(60),
        }
    }
}

/// A session, and how to open its lane.
struct Opened {
    session: Session,
    lane: Option<(String, u16, Vec<u8>)>,
}

/// Asks the app for something the engine does.
#[derive(Clone)]
struct Asker {
    id: u64,
    waiting: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>>,
}

impl Asker {
    fn emit(&self, mut v: Value) {
        v["kvm"] = json!(self.id);
        if let Some(sink) = crate::engine_api::event_sink() {
            sink(v);
        }
    }

    async fn ask(&self, mut v: Value) -> Result<Value> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.waiting.lock().unwrap().insert(n, tx);
        v["ask"] = json!(n);
        self.emit(v);
        rx.await.unwrap_or_else(|_| Err(anyhow!("Reefora Drop is closing.")))
    }

    /// An app message to a phone: `{status, body}`.
    async fn send(&self, device: &str, msg: Value) -> Result<Value> {
        self.ask(json!({ "device": device, "msg": msg })).await
    }

    async fn lan_host(&self, device: &str) -> Option<String> {
        self.ask(json!({ "device": device })).await.ok()?.as_str().map(String::from)
    }
}

async fn open_session(asker: Asker, a: Adb, target: Value, no: u64) -> Result<Opened> {
    let device = target["deviceId"].as_str().context("no phone")?;
    let asked_adb = target["mode"] == "adb";
    // adb: its cable or wireless debugging first; without either, Accessibility stands in when it is on
    let serial = if asked_adb {
        match (target["serial"].as_str().filter(|s| !s.is_empty()), asker.lan_host(device).await) {
            (Some(s), _) => Some(s.to_owned()),
            (None, Some(host)) => connect(&a, &host).await,
            _ => None,
        }
    } else {
        None
    };
    let bin = a.bin;
    let mut key = vec![0u8; 32];
    SystemRandom::new().fill(&mut key).map_err(|_| anyhow!("no random numbers"))?;
    let r = asker.send(device, json!({ "kind": "kvm-start", "key": STANDARD.encode(&key), "mode": if serial.is_some() { "adb" } else { "a11y" } })).await?;
    let b = &r["body"];
    ensure!(r["status"] != 403, NOT_ALLOWED);
    let port = b["port"].as_u64().and_then(|p| u16::try_from(p).ok()).filter(|_| r["status"] == 200).context("The phone did not answer. Update Reefora Drop on the phone.")?;
    if serial.is_none() && b["inject"] != true {
        if asked_adb {
            let (asker, device) = (asker.clone(), device.to_owned());
            tokio::spawn(async move { asker.send(&device, json!({ "kind": "kvm-stop" })).await });
            bail!(NO_ADB);
        }
        bail!(if b["a11yStopped"] == true { A11Y_STOPPED } else { A11Y_OFF });
    }
    let injector = match serial {
        Some(s) => Some(injector(&bin, &s).await?),
        None => None,
    };
    let lane = asker.lan_host(device).await.map(|host| (host, port, key));
    let now = Instant::now();
    let mut session = Session { no, injector, asked_adb, opened: now, last_used: now, lane: None, w: 1080.0, h: 2400.0, density: 2.75, events: Vec::new(), moved: false, busy: false, moved_at: None, waiting: false };
    session.screen(b);
    Ok(Opened { session, lane })
}

// ---- the task ---------------------------------------------------------------------------------------

enum In {
    /// From the app: `{do, ...}`.
    App(Value),
    Quit(oneshot::Sender<Vec<String>>),
    /// The capture helper with this number said a line, or ended.
    Line(u64, String),
    HelperEnd(u64),
    HelperStart(u64),
    Opened(String, u64, Result<Box<Opened>>),
    Lane(String, u64, LaneNews),
    /// The phone's answer to a `kvm` message.
    Sent(String, u64, Option<Value>),
    MoveDue(String, u64),
    WheelDue,
    CoolDown,
    RecordEnd(u64),
    Qr(u64, Option<Result<String>>),
    Devices(Vec<Value>, Option<u64>, Option<String>),
}

struct Qr {
    no: u64,
    view: Value,
    poll: tokio::task::JoinHandle<()>,
}

struct Kvm {
    ask: Asker,
    tx: mpsc::UnboundedSender<In>,
    /// How the capture helper is started, and adb.
    helper_cmd: Vec<String>,
    adb: Adb,
    /// Look whether this user may read the devices (tests do not).
    check: bool,
    set: Value,
    /// Numbers helpers, sessions, recordings and QR codes.
    last: u64,
    helper: Option<(u64, Proc)>,
    /// The helper to start next, in a moment.
    restart: Option<u64>,
    running: bool,
    ready: bool,
    sides_sent: String,
    access: (bool, bool),
    desk: Desk,
    sessions: HashMap<String, Session>,
    opening: HashMap<String, (u64, Value)>,
    /// The pointer crossed towards this phone, whose session is being opened.
    crossing: Option<(String, Side, f64, f64)>,
    driving: Option<(String, Side)>,
    x: f64,
    y: f64,
    motion_at: Option<Instant>,
    mods: u32,
    caps: bool,
    /// The keys the phone holds down now.
    down: Vec<u32>,
    wheel: (f64, f64, bool),
    warmed: Instant,
    armed: bool,
    recording: Option<u64>,
    devices: Vec<Value>,
    qr: Option<Qr>,
    error: Option<String>,
    shown: Value,
}

impl Kvm {
    fn number(&mut self) -> u64 {
        self.last += 1;
        self.last
    }

    fn later(&self, after: Duration, what: In) {
        let tx = self.tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(after).await;
            let _ = tx.send(what);
        });
    }

    fn targets(&self) -> impl Iterator<Item = (&str, Side, &Value)> {
        self.set["targets"].as_array().into_iter().flatten().filter_map(|t| Some((t["deviceId"].as_str()?, Side::of(t["side"].as_str()?)?, t)))
    }

    fn on(&self) -> bool {
        self.set["on"] == true
    }

    /// Tells the app what changed, if anything.
    fn show(&mut self) {
        let mut v = json!({ "running": self.running, "adb": self.devices, "direct": self.access.0, "directRule": self.access.1 });
        if let Some(e) = &self.error {
            v["error"] = json!(e);
        }
        if let Some((device, _)) = &self.driving {
            v["driving"] = json!(device);
        }
        if self.armed {
            v["armed"] = json!(true);
        }
        if let Some(q) = &self.qr {
            v["qrPair"] = q.view.clone();
        }
        if v != self.shown {
            self.ask.emit(json!({ "view": v }));
            self.shown = v;
        }
    }

    fn done(&self, call: u64, r: Result<Value, String>) {
        self.ask.emit(match r {
            Ok(v) => json!({ "done": call, "value": v }),
            Err(e) => json!({ "done": call, "error": e }),
        });
    }

    /// One thing that happened; false: the end.
    fn take(&mut self, i: In) -> bool {
        match i {
            In::App(v) => self.app(v),
            In::Quit(tell) => {
                self.qr = self.qr.take().and_then(|q| { q.poll.abort(); None });
                self.stop_helper();
                let open: Vec<String> = self.sessions.drain().map(|(id, _)| id).chain(self.opening.drain().map(|(id, _)| id)).collect();
                self.ask.waiting.lock().unwrap().clear();
                let _ = tell.send(open);
                return false;
            }
            In::Line(no, l) => {
                if self.helper.as_ref().is_some_and(|h| h.0 == no) {
                    self.line(&l);
                }
            }
            In::HelperEnd(no) => self.helper_end(no),
            In::HelperStart(no) => {
                if self.restart == Some(no) {
                    self.start_helper();
                }
            }
            In::Opened(device, no, r) => self.opened(device, no, r),
            In::Lane(device, no, news) => self.lane(&device, no, news),
            In::Sent(device, no, body) => {
                if let Some(s) = self.sessions.get_mut(&device).filter(|s| s.no == no) {
                    s.busy = false;
                    if let Some(b) = body {
                        s.screen(&json!({ "w": b["w"], "h": b["h"] }));
                    }
                    if s.moved || !s.events.is_empty() {
                        self.flush(&device);
                    }
                }
            }
            In::MoveDue(device, no) => {
                if let Some(s) = self.sessions.get_mut(&device).filter(|s| s.no == no) {
                    s.waiting = false;
                    if self.driving.as_ref().is_some_and(|d| d.0 == device) {
                        self.move_now(&device);
                    }
                }
            }
            In::WheelDue => self.wheel_now(),
            In::CoolDown => {
                self.cool_down();
                self.later(Duration::from_secs(15), In::CoolDown);
            }
            In::RecordEnd(call) => {
                if self.recording == Some(call) {
                    self.recorded(None);
                }
            }
            In::Qr(no, r) => {
                if let Some(q) = self.qr.as_mut().filter(|q| q.no == no) {
                    match r {
                        Some(Ok(ip)) => q.view = json!({ "state": "paired", "message": ip }),
                        Some(Err(e)) => q.view = json!({ "state": "error", "message": e.to_string() }),
                        None => self.qr = None,
                    }
                }
            }
            In::Devices(list, call, error) => {
                self.devices = list;
                if let Some(call) = call {
                    self.show();
                    self.done(call, error.map_or(Ok(Value::Null), Err));
                }
            }
        }
        self.show();
        true
    }

    fn app(&mut self, v: Value) {
        let call = v["call"].as_u64();
        match v["do"].as_str().unwrap_or("") {
            "set" => {
                self.set = v["settings"].clone();
                self.apply();
            }
            "restart" => {
                self.stop_helper();
                self.error = None;
                self.access = self.access_now();
                self.apply();
            }
            "release" => self.go_home(None),
            "record" => self.record(call.unwrap_or(0)),
            "devices" | "pair" => {
                let (tx, a) = (self.tx.clone(), self.adb.clone());
                tokio::spawn(async move {
                    let error = match (v["to"].as_str(), v["code"].as_str()) {
                        (Some(to), Some(code)) => pair(&a, to, code).await.err().map(|e| e.to_string()),
                        _ => None,
                    };
                    let _ = tx.send(In::Devices(devices(&a.bin).await.unwrap_or_default(), call, error));
                });
            }
            "qrStart" => {
                let r = self.start_qr();
                self.show();
                self.done(call.unwrap_or(0), r.map(|()| Value::Null).map_err(|e| e.to_string()));
            }
            "qrStop" => {
                if let Some(q) = self.qr.take() {
                    q.poll.abort();
                }
            }
            _ => {}
        }
    }

    /// The settings changed: start, stop or re-aim the capture.
    fn apply(&mut self) {
        let wanted: HashMap<String, Value> = if self.on() { self.targets().map(|(id, _, t)| (id.to_owned(), t.clone())).collect() } else { HashMap::new() };
        if wanted.is_empty() {
            self.stop_helper();
            self.error = None;
        } else if self.helper.is_none() {
            self.start_helper();
        } else {
            self.send_sides();
        }
        let old: Vec<String> = self.sessions.iter().filter(|(id, s)| wanted.get(*id).is_none_or(|t| (t["mode"] == "adb") != s.asked_adb)).map(|(id, _)| id.clone()).collect();
        for id in old {
            self.end_session(&id);
        }
        // one being opened for something else is not taken when it is there
        let key = |t: &Value| (t["mode"].clone(), t["serial"].clone());
        self.opening.retain(|id, (_, t)| wanted.get(id).is_some_and(|w| key(w) == key(t)));
        if let Some((device, _, x, y)) = self.crossing.take_if(|c| !self.opening.contains_key(&c.0)) {
            self.tell_helper(format!("release {x} {y}"));
            drop(device);
        }
        if self.running {
            self.prewarm();
        }
    }

    // ---- the capture helper ----

    fn access_now(&self) -> (bool, bool) {
        if !self.check {
            return (true, false);
        }
        let ok = |path: &std::path::Path, how: i32| {
            use std::os::unix::ffi::OsStrExt;
            std::ffi::CString::new(path.as_os_str().as_bytes()).is_ok_and(|p| unsafe { libc::access(p.as_ptr(), how) } == 0)
        };
        let events = std::fs::read_dir("/dev/input").into_iter().flatten().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("event"));
        (ok("/dev/uinput".as_ref(), libc::W_OK) && events.map(|e| e.path()).any(|p| ok(&p, libc::R_OK)), std::path::Path::new(RULE).exists())
    }

    fn start_helper(&mut self) {
        self.restart = None;
        self.access = self.access_now();
        if !self.access.0 {
            self.error = Some(NO_ACCESS.into());
            return;
        }
        let no = self.number();
        let (tx, end) = (self.tx.clone(), self.tx.clone());
        (self.ready, self.error) = (false, None);
        self.sides_sent.clear();
        match Proc::start(&self.helper_cmd, move |l| drop(tx.send(In::Line(no, l))), move |_| drop(end.send(In::HelperEnd(no)))) {
            Ok(p) => self.helper = Some((no, p)),
            Err(e) => self.error = Some(e.to_string()),
        }
    }

    fn stop_helper(&mut self) {
        self.restart = None;
        self.tell_helper("q".into());
        self.helper = None;
        self.gone();
    }

    /// Nothing reads the mouse and keyboard now.
    fn gone(&mut self) {
        (self.running, self.armed) = (false, false);
        self.crossing = None;
        self.leave();
        self.recorded(None);
    }

    fn helper_end(&mut self, no: u64) {
        if self.helper.as_ref().is_none_or(|h| h.0 != no) {
            return;
        }
        self.helper = None;
        self.gone();
        if !self.on() {
            return;
        }
        // back by itself after a crash; one that never got going would only fail again
        if self.ready {
            let next = self.number();
            self.restart = Some(next);
            self.later(RESTART, In::HelperStart(next));
        } else if self.error.is_none() {
            self.error = Some("The mouse and keyboard reader stopped.".into());
        }
    }

    fn tell_helper(&self, line: String) {
        if let Some((_, p)) = &self.helper {
            p.write(line);
        }
    }

    fn send_sides(&mut self) {
        let mut seen = HashSet::new();
        let sides: Vec<&str> = self.targets().filter_map(|(_, _, t)| t["side"].as_str()).filter(|s| seen.insert(*s)).collect();
        // the edges only after the shortcut, unless asked for always: the PC's pointer is followed from its
        // motion, which can drift
        let edges = if self.set["edges"] == true { "always" } else { "armed" };
        let lines = format!("barriers {}\nedges {edges}\nhotkey {}", sides.join(","), self.set["hotkey"].as_str().unwrap_or("superz").replace('\n', ""));
        if self.helper.is_some() && lines != self.sides_sent {
            self.tell_helper(lines.clone());
            self.sides_sent = lines;
        }
    }

    fn line(&mut self, line: &str) {
        let (what, rest) = line.split_once(' ').unwrap_or((line, ""));
        let mut a = rest.split(' ');
        let first = a.next().unwrap_or("");
        let second = a.next().unwrap_or("");
        let n = |s: &str| s.parse::<f64>().ok().filter(|n| n.is_finite()).unwrap_or(0.0);
        let code = first.parse::<u32>().unwrap_or(0);
        match what {
            "m" => self.motion(n(first), n(second)),
            "b" => self.button(code, second == "1"),
            "k" => self.on_key(code, second == "1"),
            // touchpad scroll, in pixels; and the wheel, 120 per notch
            "s" => self.scroll(n(first) / SMOOTH_PX_PER_STEP, n(second) / SMOOTH_PX_PER_STEP),
            "d" => self.scroll(n(first) / 120.0, n(second) / 120.0),
            "a" => self.crossed(Side::of(first), n(second), n(a.next().unwrap_or(""))),
            // the shortcut while a phone has the pointer
            "h" => self.go_home(None),
            "c" => self.recorded(Some(first).filter(|c| !c.is_empty() && *c != "-")),
            "w" => self.armed = first == "1",
            "x" => {
                self.armed = false;
                self.leave();
            }
            "z" => self.desk = zones(rest).unwrap_or(self.desk),
            "r" => {
                (self.running, self.ready, self.error) = (true, true, None);
                self.send_sides();
                self.prewarm();
            }
            "e" => self.error = Some(rest.into()),
            _ => {}
        }
    }

    /// Waits for the next keys pressed together on this PC.
    fn record(&mut self, call: u64) {
        if self.helper.is_none() || !self.running {
            return self.done(call, Err("Turn sharing on first.".into()));
        }
        self.recorded(None);
        self.recording = Some(call);
        self.later(Duration::from_secs(15), In::RecordEnd(call));
        self.tell_helper("record".into());
    }

    fn recorded(&mut self, combo: Option<&str>) {
        if let Some(call) = self.recording.take() {
            self.done(call, combo.map(|c| json!(c)).ok_or_else(|| "Press two or three keys together, then let them go.".into()));
        }
    }

    // ---- crossing ----

    fn crossed(&mut self, side: Option<Side>, x: f64, y: f64) {
        let device = self.targets().find(|t| Some(t.1) == side).map(|t| t.0.to_owned());
        let (Some(device), Some(side), None) = (device, side, &self.crossing) else { return self.tell_helper(format!("release {x} {y}")) };
        self.crossing = Some((device.clone(), side, x, y));
        if self.session(&device) {
            self.arrive();
        }
    }

    /// Whether the phone's session is there; if not, it is being opened.
    fn session(&mut self, device: &str) -> bool {
        if self.opening.contains_key(device) {
            return false;
        }
        if let Some(s) = self.sessions.get(device) {
            if s.good(self.driving.as_ref().is_some_and(|d| d.0 == device)) {
                return true;
            }
            self.end_session(device);
        }
        let Some(target) = self.targets().find(|t| t.0 == device).map(|t| t.2.clone()) else { return false };
        let no = self.number();
        self.opening.insert(device.into(), (no, target.clone()));
        let (tx, device, open) = (self.tx.clone(), device.to_owned(), open_session(self.ask.clone(), self.adb.clone(), target, no));
        tokio::spawn(async move {
            let r = open.await.map(Box::new);
            let _ = tx.send(In::Opened(device, no, r));
        });
        false
    }

    fn opened(&mut self, device: String, no: u64, r: Result<Box<Opened>>) {
        if self.opening.get(&device).is_none_or(|o| o.0 != no) {
            // not wanted any more
            if r.is_ok() && !self.opening.contains_key(&device) {
                self.say_stop(&device);
            }
            return;
        }
        self.opening.remove(&device);
        let waiting = self.crossing.as_ref().is_some_and(|c| c.0 == device);
        match r {
            Ok(o) => {
                let mut s = o.session;
                if let Some((host, port, key)) = o.lane {
                    let (tx, to) = (self.tx.clone(), device.clone());
                    s.lane = Lane::open(&host, port, key, move |news| drop(tx.send(In::Lane(to.clone(), no, news)))).ok();
                }
                self.sessions.insert(device, s);
                if waiting {
                    self.arrive();
                }
            }
            Err(e) => {
                if waiting {
                    self.error = Some(e.to_string());
                    if let Some((_, _, x, y)) = self.crossing.take() {
                        self.tell_helper(format!("release {x} {y}"));
                    }
                }
            }
        }
    }

    /// The pointer is on the phone it crossed to.
    fn arrive(&mut self) {
        let Some((device, side, x, y)) = self.crossing.take() else { return };
        let Some(s) = self.sessions.get_mut(&device) else { return };
        s.last_used = Instant::now();
        (self.x, self.y) = entry_point(side, &self.desk, x, y, s.w, s.h);
        self.driving = Some((device.clone(), side));
        (self.mods, self.error) = (0, None);
        self.event(&device, json!({ "t": "show", "on": true }));
        self.moved(&device);
    }

    /// Opens each phone's session ahead, so the first crossing does not wait for it.
    fn prewarm(&mut self) {
        self.warmed = Instant::now();
        let all: Vec<String> = self.targets().map(|t| t.0.to_owned()).collect();
        for device in all {
            self.session(&device);
        }
    }

    fn end_session(&mut self, device: &str) {
        self.driving.take_if(|d| d.0 == device);
        if let Some(s) = self.sessions.remove(device) {
            if let Some(i) = &s.injector {
                i.write("q".into());
            }
            self.say_stop(device);
        }
    }

    fn say_stop(&self, device: &str) {
        let (ask, device) = (self.ask.clone(), device.to_owned());
        tokio::spawn(async move { ask.send(&device, json!({ "kind": "kvm-stop" })).await });
    }

    /// Phones still in use keep their session ready; others close when idle for long.
    fn cool_down(&mut self) {
        let live: HashSet<String> = self.targets().map(|t| t.0.to_owned()).collect();
        let driving = self.driving.as_ref().map(|d| d.0.clone());
        let idle: Vec<String> = self.sessions.iter().filter(|(id, s)| Some(*id) != driving.as_ref() && !live.contains(*id) && s.last_used.elapsed() > WARM).map(|(id, _)| id.clone()).collect();
        for device in idle {
            self.end_session(&device);
        }
        if self.running && self.warmed.elapsed() > Duration::from_secs(60) {
            self.prewarm();
        }
    }

    /// Gives the pointer back to the PC, at this point or where the helper last had it.
    fn go_home(&mut self, at: Option<(f64, f64)>) {
        if self.driving.is_some() {
            self.tell_helper(at.map_or("release".into(), |(x, y)| format!("release {x:.1} {y:.1}")));
            self.leave();
        }
    }

    fn leave(&mut self) {
        let Some((device, _)) = self.driving.take() else { return };
        // let go of anything still held on the phone
        for code in std::mem::take(&mut self.down) {
            self.key(&device, code, false);
        }
        self.mods = 0;
        for b in 1..=3 {
            self.inject(&device, format!("b {b} 0 {:.1} {:.1}", self.x, self.y));
        }
        self.event(&device, json!({ "t": "show", "on": false }));
        if let Some(s) = self.sessions.get_mut(&device) {
            s.last_used = Instant::now();
        }
    }

    // ---- input while driving ----

    fn phone(&self) -> Option<String> {
        self.driving.as_ref().map(|d| d.0.clone())
    }

    /// A line for the phone's injector; false: the phone has none.
    fn inject(&self, device: &str, line: String) -> bool {
        let i = self.sessions.get(device).and_then(|s| s.injector.as_ref());
        i.inspect(|i| i.write(line)).is_some()
    }

    fn event(&mut self, device: &str, e: Value) {
        let Some(s) = self.sessions.get_mut(device) else { return };
        if let Some(l) = &s.lane {
            l.event(e);
        } else {
            s.events.push(e);
            self.flush(device);
        }
    }

    fn motion(&mut self, dx: f64, dy: f64) {
        let Some((device, side)) = self.driving.clone() else { return };
        let Some(s) = self.sessions.get(&device) else { return };
        let now = Instant::now();
        let ms = self.motion_at.replace(now).map_or(16.0, |at| (now - at).as_secs_f64() * 1000.0);
        if s.injector.as_ref().is_some_and(Proc::dead) {
            // adb went away (cable out, adb restarted): come home instead of typing into nothing
            self.error = Some("Wireless debugging ended.".into());
            return self.go_home(None);
        }
        let k = self.set["speed"].as_f64().unwrap_or(1.0) * s.density * accel_gain(self.set["accel"].as_str().unwrap_or("medium"), dx, dy, ms);
        match step(side, &self.desk, (self.x, self.y), (dx * k, dy * k), s.w, s.h) {
            Step::Home(x, y) => self.go_home(Some((x, y))),
            Step::To(x, y) => {
                (self.x, self.y) = (x, y);
                self.moved(&device);
            }
        }
    }

    /// Sends the pointer now, or `MOVE` after the last time (always the latest position).
    fn moved(&mut self, device: &str) {
        let Some(s) = self.sessions.get_mut(device) else { return };
        if s.waiting {
            return;
        }
        let wait = s.moved_at.map_or(Duration::ZERO, |at| MOVE.saturating_sub(at.elapsed()));
        if wait.is_zero() {
            return self.move_now(device);
        }
        s.waiting = true;
        let due = In::MoveDue(device.into(), s.no);
        self.later(wait, due);
    }

    fn move_now(&mut self, device: &str) {
        let (x, y) = (self.x, self.y);
        let Some(s) = self.sessions.get_mut(device) else { return };
        s.moved_at = Some(Instant::now());
        if let Some(l) = &s.lane {
            l.move_to(x as f32, y as f32);
        } else {
            s.moved = true;
            self.flush(device);
        }
        self.inject(device, format!("m {x:.1} {y:.1}"));
    }

    fn button(&mut self, code: u32, down: bool) {
        let Some(device) = self.phone() else { return };
        let b = match code {
            // the side button
            275 => return self.key(&device, KEY_BACK, down),
            272 => 1,
            273 => 3,
            274 => 2,
            _ => return,
        };
        let real = self.sessions.get(&device).is_some_and(|s| s.injector.is_some());
        if real && b == 3 && self.set["rightClick"] == "back" {
            return self.key(&device, KEY_BACK, down);
        }
        if !self.inject(&device, format!("b {b} {} {:.1} {:.1}", u8::from(down), self.x, self.y)) {
            self.event(&device, json!({ "t": "btn", "b": b, "d": down, "x": num(self.x), "y": num(self.y) }));
        }
    }

    fn scroll(&mut self, dx: f64, dy: f64) {
        if self.driving.is_none() {
            return;
        }
        self.wheel.0 += dx;
        self.wheel.1 += dy;
        if !std::mem::replace(&mut self.wheel.2, true) {
            self.later(WHEEL, In::WheelDue);
        }
    }

    fn wheel_now(&mut self) {
        let (dx, dy, _) = std::mem::take(&mut self.wheel);
        let Some(device) = self.phone().filter(|_| dx != 0.0 || dy != 0.0) else { return };
        if !self.inject(&device, format!("w {dx:.3} {dy:.3} {:.1} {:.1}", self.x, self.y)) {
            self.event(&device, json!({ "t": "wheel", "dx": num(dx), "dy": num(dy), "x": num(self.x), "y": num(self.y) }));
        }
    }

    fn on_key(&mut self, code: u32, down: bool) {
        let Some(device) = self.phone() else { return };
        if code == KEY_SCROLL_LOCK {
            if down {
                self.go_home(None);
            }
            return;
        }
        let bit = match code {
            42 | 54 => 1,
            29 | 97 => 2,
            56 | 100 => 4,
            125 | 126 => 8,
            _ => 0,
        };
        self.mods = if down { self.mods | bit } else { self.mods & !bit };
        self.caps ^= code == KEY_CAPS && down;
        self.key(&device, code, down);
    }

    fn key(&mut self, device: &str, code: u32, down: bool) {
        self.down.retain(|k| *k != code);
        if down {
            self.down.push(code);
        }
        let m = self.mods | if self.caps { 16 } else { 0 };
        if !self.inject(device, format!("k {code} {} {m}", u8::from(down))) {
            self.event(device, json!({ "t": "key", "k": code, "d": down, "m": m }));
        }
    }

    // ---- without UDP ----

    fn lane(&mut self, device: &str, no: u64, news: LaneNews) {
        let driving = self.driving.as_ref().is_some_and(|d| d.0 == device);
        let Some(s) = self.sessions.get_mut(device).filter(|s| s.no == no) else { return };
        match news {
            LaneNews::Info(i) => s.screen(&i),
            // not in use: start afresh at the next crossing (the phone may be back by then)
            LaneNews::Dead(_) if !driving => self.end_session(device),
            // UDP blocked or the phone left the Wi-Fi: the rest goes as app messages
            LaneNews::Dead(left) => {
                s.lane = None;
                s.events.splice(0..0, left);
                self.flush(device);
            }
        }
    }

    /// One `kvm` app message at a time, with the latest position and every event since.
    fn flush(&mut self, device: &str) {
        let (x, y) = (num(self.x), num(self.y));
        let Some(s) = self.sessions.get_mut(device).filter(|s| !s.busy && s.lane.is_none()) else { return };
        (s.busy, s.moved) = (true, false);
        let events: Vec<Value> = s.events.drain(..s.events.len().min(200)).collect();
        let (ask, tx, no, device) = (self.ask.clone(), self.tx.clone(), s.no, device.to_owned());
        tokio::spawn(async move {
            let r = ask.send(&device, json!({ "kind": "kvm", "x": x, "y": y, "events": events })).await;
            let _ = tx.send(In::Sent(device, no, r.ok().map(|r| r["body"].clone())));
        });
    }

    // ---- pairing by QR code ----

    /// Makes a wireless debugging QR code and looks for the phone that scanned it, for two minutes.
    fn start_qr(&mut self) -> Result<()> {
        if let Some(q) = self.qr.take() {
            q.poll.abort();
        }
        let mut r = [0u8; 11];
        SystemRandom::new().fill(&mut r).map_err(|_| anyhow!("no random numbers"))?;
        let service = format!("studio-{}", r[..5].iter().map(|b| format!("{b:02x}")).collect::<String>());
        let password = format!("{}", URL_SAFE_NO_PAD.encode(&r[5..])).replace('-', "_");
        let no = self.number();
        let view = json!({ "state": "waiting", "payload": format!("WIFI:T:ADB;S:{service};P:{password};;") });
        let (tx, a) = (self.tx.clone(), self.adb.clone());
        let poll = tokio::spawn(async move {
            let until = Instant::now() + Duration::from_secs(120);
            while Instant::now() < until {
                tokio::time::sleep(Duration::from_millis(1500)).await;
                let Some((_, ip, port)) = announced(&a, "pairing", &service).await.into_iter().next() else { continue };
                let paired = pair(&a, &format!("{ip}:{port}"), &password).await;
                if paired.is_ok() {
                    let _ = tx.send(In::Devices(devices(&a.bin).await.unwrap_or_default(), None, None));
                }
                let _ = tx.send(In::Qr(no, Some(paired.map(|()| ip))));
                return;
            }
            let _ = tx.send(In::Qr(no, None));
        });
        self.qr = Some(Qr { no, view, poll });
        Ok(())
    }
}

// ---- the app's calls --------------------------------------------------------------------------------

type Open = (mpsc::UnboundedSender<In>, Asker);

fn all() -> &'static Mutex<HashMap<u64, Open>> {
    static K: OnceLock<Mutex<HashMap<u64, Open>>> = OnceLock::new();
    K.get_or_init(Default::default)
}

/// `{do: "start", helper: [command...], adb, find: [command...], check, settings}`: a number, for the rest as `id`. Then `set
/// {settings}`, `restart`, `release`, `record {call}`, `devices {call}`, `pair {call, to, code}`, `qrStart
/// {call}`, `qrStop`, `answer {ask, value | error}`, and `quit`: the phones to tell that it is over.
pub fn call(req: &Value) -> Result<Value> {
    let what = req["do"].as_str().context("missing do")?;
    if what == "start" {
        return start(req);
    }
    let id = req["id"].as_u64().context("missing id")?;
    if what == "quit" {
        let Some((tx, _)) = all().lock().unwrap().remove(&id) else { return Ok(json!([])) };
        let (tell, told) = oneshot::channel();
        let _ = tx.send(In::Quit(tell));
        return Ok(json!(crate::runtime().block_on(told).unwrap_or_default()));
    }
    let (tx, asker) = all().lock().unwrap().get(&id).cloned().context("sharing has ended")?;
    if what == "answer" {
        let waiting = req["ask"].as_u64().and_then(|n| asker.waiting.lock().unwrap().remove(&n));
        if let Some(w) = waiting {
            let _ = w.send(req["error"].as_str().map_or_else(|| Ok(req["value"].clone()), |e| Err(anyhow!(e.to_owned()))));
        }
    } else {
        let _ = tx.send(In::App(req.clone()));
    }
    Ok(Value::Null)
}

fn start(req: &Value) -> Result<Value> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let id = NEXT.fetch_add(1, Ordering::SeqCst);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let ask = Asker { id, waiting: Arc::default() };
    all().lock().unwrap().insert(id, (tx.clone(), ask.clone()));
    let words = |key: &str| req[key].as_array().into_iter().flatten().filter_map(|a| a.as_str().map(String::from)).collect::<Vec<_>>();
    let mut k = Kvm {
        ask,
        tx,
        helper_cmd: words("helper"),
        adb: Adb { bin: req["adb"].as_str().unwrap_or("adb").into(), find: words("find") },
        check: req["check"] == true,
        set: req["settings"].clone(),
        last: 0,
        helper: None,
        restart: None,
        running: false,
        ready: false,
        sides_sent: String::new(),
        access: (true, false),
        desk: Desk { left: 0.0, top: 0.0, right: 1920.0, bottom: 1080.0 },
        sessions: HashMap::new(),
        opening: HashMap::new(),
        crossing: None,
        driving: None,
        x: 0.0,
        y: 0.0,
        motion_at: None,
        mods: 0,
        caps: false,
        down: Vec::new(),
        wheel: (0.0, 0.0, false),
        warmed: Instant::now(),
        armed: false,
        recording: None,
        devices: Vec::new(),
        qr: None,
        error: None,
        shown: Value::Object(Map::new()),
    };
    crate::runtime().spawn(async move {
        k.access = k.access_now();
        k.apply();
        k.show();
        k.later(Duration::from_secs(15), In::CoolDown);
        while let Some(i) = rx.recv().await {
            if !k.take(i) {
                break;
            }
        }
    });
    Ok(json!(id))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DESK: Desk = Desk { left: 0.0, top: 0.0, right: 1920.0, bottom: 1080.0 };

    #[test]
    fn crossing_and_coming_home() {
        let enter = |side, x, y| entry_point(side, &DESK, x, y, 1080.0, 2400.0);
        assert_eq!((enter(Side::Right, 1919.0, 540.0), enter(Side::Left, 0.0, 0.0)), ((0.0, 1200.0), (1079.0, 0.0)));
        assert_eq!((enter(Side::Top, 960.0, 0.0), enter(Side::Bottom, 0.0, 1079.0)), ((540.0, 2399.0), (0.0, 0.0)));
        let go = |side, at, by| step(side, &DESK, at, by, 1080.0, 2400.0);
        assert_eq!(go(Side::Right, (10.0, 1200.0), (-20.0, 0.0)), Step::Home(1918.0, 539.5));
        assert_eq!(go(Side::Right, (1070.0, 1200.0), (50.0, 0.0)), Step::To(1079.0, 1200.0));
        assert_eq!(go(Side::Left, (1070.0, 0.0), (50.0, -5.0)), Step::Home(1.0, 0.0));
        assert_eq!(go(Side::Top, (540.0, 2390.0), (0.0, 20.0)), Step::Home(959.5, 1.0));
        assert_eq!(go(Side::Bottom, (0.0, 5.0), (3.0, -10.0)), Step::Home(3.0 / 1080.0 * 1919.0, 1078.0));
        assert_eq!(zones("1920 1080 0 0;1280 1024 -1280 100"), Some(Desk { left: -1280.0, top: 0.0, right: 1920.0, bottom: 1124.0 }));
        assert_eq!((zones(""), zones("1 2 3")), (None, None));
    }

    #[test]
    fn acceleration() {
        assert_eq!(accel_gain("medium", 0.2, 0.0, 16.0), 1.0);
        let quick = accel_gain("medium", 12.0, 0.0, 16.0);
        assert!(quick > 2.0 && quick <= 4.0 && accel_gain("low", 12.0, 0.0, 16.0) < quick);
        assert_eq!((accel_gain("off", 40.0, 0.0, 8.0), accel_gain("high", 40.0, 0.0, 8.0)), (1.0, 7.0));
    }

    #[tokio::test]
    async fn finds_open_ports() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        assert!(open_ports("127.0.0.1", port.saturating_sub(300)..=port).await.contains(&port));
        assert!(open_ports("not-an-address", 1..=2).await.is_empty());
    }

    #[test]
    fn adb_lists() {
        let out = "List of devices attached\n192.168.1.9:41235 device product:x model:Redmi_Note_12 device:y\nR5CT unauthorized usb:1\nUSB2 device usb:2\n\n";
        assert_eq!(json!(parse_devices(out)), json!([{ "serial": "USB2", "state": "device" }, { "serial": "192.168.1.9:41235", "state": "device", "model": "Redmi Note 12" }, { "serial": "R5CT", "state": "unauthorized" }]));
        let out = "List of discovered mdns services\nadb-R5CT-abc\t_adb-tls-connect._tcp\t192.168.1.9:41235\nstudio-1\t_adb-tls-pairing._tcp.\t192.168.1.9:37000\n";
        assert_eq!(parse_mdns(out, "connect"), [("adb-R5CT-abc".into(), "192.168.1.9".into(), 41235)]);
        assert_eq!(parse_mdns(out, "pairing"), [("studio-1".into(), "192.168.1.9".into(), 37000)]);
    }
}
