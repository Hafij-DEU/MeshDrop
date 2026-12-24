//! The `meshdrop` command line in Rust (CORE_RUST_PLAN.md Phase 7): the same commands, options,
//! output and exit codes as `packages/core/src/cli.ts`, run on the engine in this crate. Every
//! command takes --home (overrides $MESHDROP_HOME) so two instances can run side by side. `listen`
//! is the long-running receiver (and the only command that runs multicast discovery); `pair`,
//! `send`, `peers`, `resume` and `outbox` are one-shot client commands that never bind the mesh
//! port, so they work next to a running `listen` on the same home.

use meshdrop_core::engine::NamedError;
use meshdrop_core::{engine_api, identity, jsbridge, reach, runtime};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

const DEFAULT_MESH_PORT: u16 = 53318;
const DEFAULT_INGRESS_PORT: u16 = 53319;

const USAGE: &str = "usage: meshdrop <command> [options]

commands:
  id                                    print this device's id
  listen [--port N] [--inbox DIR]       receive until Ctrl-C
  peers                                 list trusted devices and whether they are reachable
  pair <host[:port]> <alias>            trust the device at host:port (both sides must pair)
  send <deviceId-prefix|all> <path...> [--text \"...\"]
                                        send files/folders (and/or text); exit 0 only if every target is done
  resume                                resume unfinished sends from the outbox
  outbox                                list unfinished sends (paused, failed or interrupted)
  outbox rm <sessionId-prefix>          drop an unfinished send (and tell its receiver to discard it)
  hub init [--url wss://...]...         make this device the hub of a new mesh
  hub status                            this device's role, list version, members and hub URLs
  hub revoke <deviceId-prefix>          remove a device from the mesh for good (hub only)
  hub relays [<id-prefix>=<wss://url>]...
                                        main hub: members that stand in as relay hubs while it is off
  hub reach [status|detect|off|tailscale|cloudflare <host>|port-forward <name> --token-file F [--manual]]
                                        how this hub is reached from the internet (applied by listen)
  hub recovery-export <file>            save the mesh root key + device list, passphrase-encrypted
  hub recovery-import <file>            restore a mesh on this (fresh) device; it becomes the hub
  invite                                print a single-use QR invite (valid 5 minutes)
  join <meshdrop://join?...> [--alias]  join a mesh with an invite
  members                               list the devices in this mesh
  link create <path>... [--days N] [--passphrase-file F] [--max-downloads N] [--allow-uploads]
                                        hub only: an encrypted internet link (key in the URL #fragment)
  link list / link revoke <id-prefix>   the hub's internet links
  guest [--share <path>]... [--accept-all]
                                        a guest QR link for a browser on this network: the guest sends
                                        to this device (you accept each send) and downloads --share files

options:
  --home DIR            config dir (default: $MESHDROP_HOME, $XDG_CONFIG_HOME/meshdrop, ~/.config/meshdrop)
  --port N              mesh port (default 53318)
  --inbox DIR           where received files go (default ~/Downloads/MeshDrop)
  --backup-dir DIR      where photo backups from phones go (default ~/Pictures/MeshDrop Backup)
  --alias NAME          name shown to peers (default: host name)
  --device-type T       desktop | mobile | headless (default desktop)
  --no-discovery        listen: no multicast announce/discovery
  --ingress-port N      hub / relay hub: loopback ingress port for a tunnel (default 53319)
  --url URL             hub init: public wss:// URL of the hub (repeatable)
  --passphrase-file F   hub recovery-*: read the passphrase from F instead of the terminal
  --share PATH          guest: a file the guest may download (repeatable)
  --accept-all          guest: accept every send without asking
  --minutes N           guest: how long the link works (5..1440, default 60)
  -h, --help            this help";

/// How a command failed: a usage error (exit 2, usage printed), an unknown device or outbox
/// entry (exit 2), or anything else (exit 1).
enum Fail {
    Usage(String),
    Lookup(String),
    Other(String),
}

type R<T> = Result<T, Fail>;

fn usage<T>(m: impl Into<String>) -> R<T> {
    Err(Fail::Usage(m.into()))
}

impl From<anyhow::Error> for Fail {
    fn from(e: anyhow::Error) -> Self {
        match e.downcast_ref::<NamedError>() {
            Some(n) if n.name == "UnknownDeviceError" || n.name == "UnknownOutboxEntryError" => Fail::Lookup(n.message.clone()),
            Some(n) => Fail::Other(n.message.clone()),
            None => Fail::Other(format!("{e:#}")),
        }
    }
}

impl From<std::io::Error> for Fail {
    fn from(e: std::io::Error) -> Self {
        Fail::Other(e.to_string())
    }
}

fn out(s: &str) {
    let mut o = std::io::stdout().lock();
    let _ = writeln!(o, "{s}");
    let _ = o.flush();
}

fn err(s: &str) {
    let mut o = std::io::stderr().lock();
    let _ = writeln!(o, "{s}");
}

/// Escapes characters that must never reach the terminal raw from network-sourced strings: C0
/// controls (incl. ESC), DEL, C1 controls, line/paragraph separators and the bidi controls.
/// \n, \r, \t as such, everything else as \u{XXXX}. One line out.
fn printable(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        let u = c as u32;
        let bad = u <= 0x1f || (0x7f..=0x9f).contains(&u) || u == 0x061c || u == 0x200e || u == 0x200f || u == 0x2028 || u == 0x2029 || (0x202a..=0x202e).contains(&u) || (0x2066..=0x2069).contains(&u);
        match c {
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            _ if bad => o.push_str(&format!("\\u{{{u:04X}}}")),
            _ => o.push(c),
        }
    }
    o
}

fn fmt_bytes(n: f64) -> String {
    let units = ["B", "KiB", "MiB", "GiB", "TiB"];
    let (mut v, mut i) = (n, 0);
    while v >= 1024.0 && i < units.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{} B", js_num(n))
    } else {
        format!("{v:.2} {}", units[i])
    }
}

/// A number as JavaScript prints it (integers without a fraction).
fn js_num(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e21 {
        format!("{}", n as i64)
    } else {
        format!("{n}")
    }
}

fn short(id: &str) -> &str {
    &id[..id.len().min(8)]
}

/// `padEnd`: pads to `w` UTF-16 units.
fn pad(s: &str, w: usize) -> String {
    let n: usize = s.encode_utf16().count();
    if n >= w {
        s.to_string()
    } else {
        format!("{s}{}", " ".repeat(w - n))
    }
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

fn n(v: &Value, k: &str) -> f64 {
    v.get(k).and_then(Value::as_f64).unwrap_or(0.0)
}

// ---- dates as `Date.prototype.toISOString` / `toLocaleString` (en-US) print them ----

fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn iso(ms: f64) -> String {
    let ms = ms as i64;
    let (secs, milli) = (ms.div_euclid(1000), ms.rem_euclid(1000));
    let (y, m, d) = civil(secs.div_euclid(86_400));
    let t = secs.rem_euclid(86_400);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{milli:03}Z", t / 3600, t / 60 % 60, t % 60)
}

/// Local wall-clock parts of a time in ms: (year, month, day, hour, minute, second).
#[cfg(windows)]
fn local(ms: f64) -> (i64, u32, u32, u32, u32, u32) {
    let (y, mo, d, h, mi, se) = meshdrop_core::os::local_parts(ms.max(0.0) as u64).unwrap_or((1970, 1, 1, 0, 0, 0));
    (y as i64, mo as u32, d as u32, h as u32, mi as u32, se as u32)
}

#[cfg(unix)]
fn local(ms: f64) -> (i64, u32, u32, u32, u32, u32) {
    let t = (ms / 1000.0).floor() as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: localtime_r writes only to `tm`.
    unsafe { libc::localtime_r(&t, &mut tm) };
    (tm.tm_year as i64 + 1900, tm.tm_mon as u32 + 1, tm.tm_mday as u32, tm.tm_hour as u32, tm.tm_min as u32, tm.tm_sec as u32)
}

fn local_time(ms: f64) -> String {
    let (_, _, _, h, mi, se) = local(ms);
    let h12 = if h % 12 == 0 { 12 } else { h % 12 };
    format!("{h12}:{mi:02}:{se:02} {}", if h < 12 { "AM" } else { "PM" })
}

fn local_date_time(ms: f64) -> String {
    let (y, m, d, ..) = local(ms);
    format!("{m}/{d}/{y}, {}", local_time(ms))
}

/// A QR code for the terminal (two rows per character line).
fn qr(text: &str) -> String {
    match qrcode::QrCode::new(text.as_bytes()) {
        Ok(c) => c.render::<qrcode::render::unicode::Dense1x2>().dark_color(qrcode::render::unicode::Dense1x2::Light).light_color(qrcode::render::unicode::Dense1x2::Dark).build(),
        Err(_) => String::new(),
    }
}

fn is_tty(fd: i32) -> bool {
    use std::io::IsTerminal;
    match fd {
        0 => std::io::stdin().is_terminal(),
        1 => std::io::stdout().is_terminal(),
        _ => std::io::stderr().is_terminal(),
    }
}

// ---- options, as node:util parseArgs (strict) reads them ----

#[derive(Default)]
struct Opts {
    strings: HashMap<&'static str, String>,
    multi: HashMap<&'static str, Vec<String>>,
    flags: HashMap<&'static str, bool>,
    positionals: Vec<String>,
}

const STRING_OPTS: [&str; 14] = ["home", "port", "inbox", "backup-dir", "alias", "device-type", "text", "passphrase-file", "minutes", "days", "max-downloads", "token-file", "ingress-port", "url"];
const MULTI_OPTS: [&str; 2] = ["url", "share"];
const BOOL_OPTS: [&str; 5] = ["no-discovery", "accept-all", "allow-uploads", "manual", "help"];

fn parse_args(argv: &[String]) -> R<Opts> {
    let mut o = Opts::default();
    let mut i = 0;
    while i < argv.len() {
        let a = &argv[i];
        i += 1;
        if a == "--" {
            o.positionals.extend(argv[i..].iter().cloned());
            break;
        }
        if a == "-h" {
            o.flags.insert("help", true);
            continue;
        }
        if let Some(body) = a.strip_prefix("--") {
            let (name, inline) = match body.split_once('=') {
                Some((k, v)) => (k, Some(v.to_string())),
                None => (body, None),
            };
            if let Some(k) = MULTI_OPTS.iter().find(|k| **k == name) {
                let v = match inline {
                    Some(v) => v,
                    None if i < argv.len() && !argv[i].starts_with('-') => {
                        i += 1;
                        argv[i - 1].clone()
                    }
                    None => return usage(format!("Option '--{name} <value>' argument missing")),
                };
                o.multi.entry(k).or_default().push(v);
            } else if let Some(k) = STRING_OPTS.iter().find(|k| **k == name) {
                let v = match inline {
                    Some(v) => v,
                    None if i < argv.len() && !argv[i].starts_with('-') => {
                        i += 1;
                        argv[i - 1].clone()
                    }
                    None => return usage(format!("Option '--{name} <value>' argument missing")),
                };
                o.strings.insert(k, v);
            } else if let Some(k) = BOOL_OPTS.iter().find(|k| **k == name) {
                if inline.is_some() {
                    return usage(format!("Option '--{name}' does not take an argument"));
                }
                o.flags.insert(k, true);
            } else {
                return usage(unknown_option(a));
            }
        } else if a.starts_with('-') && a.len() > 1 {
            return usage(unknown_option(a));
        } else {
            o.positionals.push(a.clone());
        }
    }
    Ok(o)
}

/// node:util parseArgs's message for an unknown option.
fn unknown_option(a: &str) -> String {
    format!("Unknown option '{a}'. To specify a positional argument starting with a '-', place it at the end of the command after '--', as in '-- \"{a}\"")
}

impl Opts {
    fn get(&self, k: &str) -> Option<&str> {
        self.strings.get(k).map(String::as_str)
    }
    fn flag(&self, k: &str) -> bool {
        self.flags.get(k).copied().unwrap_or(false)
    }
    fn list(&self, k: &str) -> Vec<String> {
        self.multi.get(k).cloned().unwrap_or_default()
    }
}

// ---- the engine, through the same JSON calls the app makes ----

#[derive(Clone)]
struct Eng {
    handle: u64,
    id: String,
    home: String,
    inbox: String,
    alias: String,
    port: Arc<Mutex<u16>>,
}

type Listener = Box<dyn Fn(&Value) + Send + Sync>;

struct Events {
    by_handle: Mutex<HashMap<u64, Vec<Arc<Listener>>>>,
}

fn events() -> &'static Events {
    static E: std::sync::OnceLock<Events> = std::sync::OnceLock::new();
    E.get_or_init(|| Events { by_handle: Mutex::new(HashMap::new()) })
}

/// Engine events go to the command's listeners, in order, on one thread; requests from the core
/// (only `flush` reaches a command line: it has no app or stream handlers) are answered there too.
fn install_sink() {
    let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
    engine_api::set_event_sink(Some(Arc::new(move |v: Value| {
        let _ = tx.send(v);
    })));
    std::thread::spawn(move || {
        while let Some(v) = rx.blocking_recv() {
            let h = v.get("handle").and_then(Value::as_u64).unwrap_or(0);
            if let Some(r) = v.get("request") {
                let id = r.get("id").cloned().unwrap_or(Value::Null);
                if r.get("op").and_then(Value::as_str) == Some("flush") {
                    jsbridge::reply(&json!({ "id": id, "value": null }));
                } else {
                    jsbridge::reply(&json!({ "id": id, "error": "not available in the command line" }));
                }
                continue;
            }
            if let Some(ev) = v.get("event") {
                let ls = events().by_handle.lock().unwrap().get(&h).cloned().unwrap_or_default();
                for l in ls {
                    l(ev);
                }
            }
        }
    });
}

impl Eng {
    fn create(opts: &Value) -> R<Eng> {
        let v = engine_api::create(&json!({ "opts": opts }))?;
        Ok(Eng {
            handle: v["handle"].as_u64().unwrap_or(0),
            id: s(&v, "deviceId").into(),
            home: s(&v, "home").into(),
            inbox: s(&v, "inboxDir").into(),
            alias: s(&v, "alias").into(),
            port: Arc::new(Mutex::new(v["port"].as_u64().unwrap_or(0) as u16)),
        })
    }

    async fn call(&self, method: &str, args: Value) -> R<Value> {
        Ok(engine_api::call(json!({ "handle": self.handle, "method": method, "args": args })).await?)
    }

    fn on(&self, f: impl Fn(&Value) + Send + Sync + 'static) {
        events().by_handle.lock().unwrap().entry(self.handle).or_default().push(Arc::new(Box::new(f)));
    }

    async fn start(&self) -> R<()> {
        let p = self.call("start", Value::Null).await?;
        *self.port.lock().unwrap() = p.as_u64().unwrap_or(0) as u16;
        Ok(())
    }

    async fn stop(&self) {
        let _ = self.call("stop", Value::Null).await;
    }

    fn port(&self) -> u16 {
        *self.port.lock().unwrap()
    }

    async fn trusted(&self) -> Vec<Value> {
        self.call("trustList", Value::Null).await.ok().and_then(|v| v.as_array().cloned()).unwrap_or_default()
    }

    async fn name_of(&self, device_id: &str) -> String {
        match self.call("trustGet", json!({ "deviceId": device_id })).await {
            Ok(t) if t.is_object() => format!("{} ({})", printable(s(&t, "alias")), short(device_id)),
            _ => short(device_id).to_string(),
        }
    }

    async fn hub_status(&self) -> Value {
        self.call("hubStatus", Value::Null).await.unwrap_or(Value::Null)
    }
}

/// A sync snapshot of trusted aliases, for printing from event listeners.
async fn alias_book(e: &Eng) -> Arc<Mutex<HashMap<String, String>>> {
    let m: HashMap<String, String> = e.trusted().await.iter().map(|t| (s(t, "deviceId").to_string(), s(t, "alias").to_string())).collect();
    Arc::new(Mutex::new(m))
}

fn name_in(book: &Mutex<HashMap<String, String>>, id: &str) -> String {
    match book.lock().unwrap().get(id) {
        Some(a) => format!("{} ({})", printable(a), short(id)),
        None => short(id).to_string(),
    }
}

// ---- signals: the first SIGINT/SIGTERM stops the engine, a second exits at once (130 / 143) ----

struct Signals {
    rx: tokio::sync::watch::Receiver<Option<&'static str>>,
    task: tokio::task::JoinHandle<()>,
}

impl Signals {
    fn install(e: &Eng) -> Signals {
        #[cfg(unix)]
        use tokio::signal::unix::{signal, SignalKind};
        #[cfg(windows)]
        use tokio::signal::windows::{ctrl_break, ctrl_c};
        let (tx, rx) = tokio::sync::watch::channel(None);
        let e = e.clone();
        let task = tokio::spawn(async move {
            #[cfg(unix)]
            let both = (signal(SignalKind::interrupt()), signal(SignalKind::terminate()));
            #[cfg(windows)]
            let both = (ctrl_c(), ctrl_break());
            let (Ok(mut int), Ok(mut term)) = both else { return };
            let mut first = true;
            loop {
                let name = tokio::select! {
                    _ = int.recv() => "SIGINT",
                    _ = term.recv() => "SIGTERM",
                };
                if !first {
                    std::process::exit(if name == "SIGINT" { 130 } else { 143 });
                }
                first = false;
                err("stopping... (press Ctrl-C again to quit immediately)");
                let _ = tx.send(Some(name));
                let e = e.clone();
                tokio::spawn(async move { e.stop().await });
            }
        });
        Signals { rx, task }
    }

    async fn wait(&mut self) -> &'static str {
        loop {
            if let Some(s) = *self.rx.borrow() {
                return s;
            }
            if self.rx.changed().await.is_err() {
                return "SIGTERM";
            }
        }
    }
}

impl Drop for Signals {
    fn drop(&mut self) {
        self.task.abort();
    }
}

// ---- the running `meshdrop listen` on a home ----

/// The `meshdrop listen` running on this home ({pid, port} in listen.pid, live process), or None.
fn listener(home: &str) -> Option<(i64, u16)> {
    let j: Value = serde_json::from_str(&std::fs::read_to_string(Path::new(home).join("listen.pid")).ok()?).ok()?;
    let pid = j.get("pid")?.as_i64().filter(|p| *p > 0)?;
    let port = j.get("port")?.as_u64()?;
    if !meshdrop_core::os::is_running(pid as u32) {
        return None;
    }
    Some((pid, port as u16))
}

fn listener_running(home: &str) -> bool {
    listener(home).is_some()
}

/// `listener` whose receiver answers with this device's certificate (the desktop app writes the
/// same file).
async fn live_listener(home: &str, device_id: &str) -> Option<(i64, u16)> {
    let (pid, port) = listener(home)?;
    if !(1..=65535).contains(&(port as u32)) {
        return None;
    }
    let cfg = meshdrop_core::tls::anonymous_client_config().ok()?;
    let conn = tokio_rustls::TlsConnector::from(cfg);
    let tcp = tokio::time::timeout(Duration::from_millis(1500), tokio::net::TcpStream::connect(("127.0.0.1", port))).await.ok()?.ok()?;
    let name = rustls::pki_types::ServerName::try_from("meshdrop").ok()?;
    let tls = tokio::time::timeout(Duration::from_millis(1500), conn.connect(name, tcp)).await.ok()?.ok()?;
    let cert = tls.get_ref().1.peer_certificates()?.first()?.as_ref().to_vec();
    (identity::device_id_of(&cert) == device_id).then_some((pid, port))
}

fn random_id() -> String {
    use base64::Engine as _;
    let mut b = [0u8; 9];
    let _ = ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut b);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

fn read_passphrase(file: Option<&str>, confirm: bool) -> R<String> {
    if let Some(f) = file {
        let t = std::fs::read_to_string(f)?;
        return Ok(t.strip_suffix("\r\n").or_else(|| t.strip_suffix('\n')).unwrap_or(&t).to_string());
    }
    if !is_tty(0) {
        return usage("no terminal to ask for the passphrase: use --passphrase-file");
    }
    let ask = |q: &str| -> String {
        eprint!("{q}");
        let shown = meshdrop_core::os::hide_typing();
        let mut line = String::new();
        let _ = std::io::stdin().lock().read_line(&mut line);
        drop(shown);
        eprintln!();
        line.trim_end_matches(['\n', '\r']).to_string()
    };
    let p = ask("passphrase: ");
    if confirm && ask("again:      ") != p {
        return usage("the passphrases do not match");
    }
    Ok(p)
}

// ---- commands ----

fn no_args(cmd: &str, args: &[String]) -> R<()> {
    match args.first() {
        Some(a) => usage(format!("{cmd}: unexpected argument \"{a}\"")),
        None => Ok(()),
    }
}

fn parse_host_port(s: &str) -> R<(String, u16)> {
    let (mut host, mut port_str): (String, Option<String>) = (s.to_string(), None);
    if let Some(rest) = s.strip_prefix('[') {
        if let Some((h, tail)) = rest.split_once(']') {
            if tail.is_empty() || (tail.starts_with(':') && tail[1..].bytes().all(|c| c.is_ascii_digit()) && tail.len() > 1) {
                host = h.to_string();
                port_str = tail.strip_prefix(':').map(String::from);
            }
        }
    } else if s.matches(':').count() == 1 {
        let (h, p) = s.split_once(':').unwrap();
        host = h.to_string();
        port_str = Some(p.to_string());
    }
    let port = match &port_str {
        None => Some(DEFAULT_MESH_PORT as u32),
        Some(p) if !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit()) => p.parse::<u32>().ok(),
        Some(_) => None,
    };
    match port {
        Some(p) if !host.is_empty() && (1..=65535).contains(&p) => Ok((host, p as u16)),
        _ => usage(format!("invalid address \"{s}\"")),
    }
}

fn with(base: &Value, extra: Value) -> Value {
    let mut o = base.as_object().cloned().unwrap_or_default();
    for (k, v) in extra.as_object().cloned().unwrap_or_default() {
        o.insert(k, v);
    }
    Value::Object(o)
}

async fn cmd_id(base: &Value, args: &[String]) -> R<i32> {
    no_args("id", args)?;
    let e = Eng::create(base)?;
    out(&format!("device id: {}", e.id));
    out(&format!("short id:  {}", short(&e.id)));
    out(&format!("alias:     {}", printable(&e.alias)));
    out(&format!("home:      {}", printable(&e.home)));
    out(&format!("trusted:   {} device(s)", e.trusted().await.len()));
    Ok(0)
}

async fn cmd_listen(base: &Value, args: &[String]) -> R<i32> {
    no_args("listen", args)?;
    let e = Eng::create(&with(base, json!({ "serve": true })))?;
    // The desktop app (or another listen) already receives for this device: two would fight over
    // the hub link. Exit 0 so a systemd unit does not restart-loop.
    if let Some((pid, port)) = live_listener(&e.home, &e.id).await {
        if pid != std::process::id() as i64 {
            out(&format!("Reefora Drop is already receiving on this home (pid {pid}, port {port}); not starting another listener"));
            return Ok(0);
        }
    }
    let book = alias_book(&e).await;
    let sizes: Arc<Mutex<HashMap<String, f64>>> = Default::default();
    let last_pct: Arc<Mutex<HashMap<String, i64>>> = Default::default();
    // A multi-homed host announces from every interface, so its host alternates; print a peer once
    // per alias/port, not on every host flip.
    let shown: Arc<Mutex<HashMap<String, String>>> = Default::default();
    {
        let book = book.clone();
        e.on(move |ev| {
            let ty = s(ev, "type");
            match s(ev, "source") {
                "discovery" => {
                    let p = &ev["peer"];
                    let id = s(p, "deviceId");
                    if ty == "lost" {
                        shown.lock().unwrap().remove(id);
                        out(&format!("lost   {} ({})", printable(s(p, "alias")), short(id)));
                    } else {
                        let key = format!("{}:{}", s(p, "alias"), js_num(n(p, "port")));
                        if shown.lock().unwrap().get(id) != Some(&key) {
                            shown.lock().unwrap().insert(id.to_string(), key);
                            let tag = if book.lock().unwrap().contains_key(id) { "trusted" } else { "untrusted" };
                            out(&format!("peer   {} ({}) at {}:{} [{tag}]", printable(s(p, "alias")), short(id), printable(s(p, "host")), js_num(n(p, "port"))));
                        }
                    }
                }
                "mesh" => {
                    let ver = ev.get("version").and_then(Value::as_f64).map(js_num).unwrap_or_else(|| "?".into());
                    let to = || name_in(&book, s(ev, "to"));
                    match ty {
                        "online" => out("hub    linked"),
                        "offline" => out("hub    link lost (reconnecting)"),
                        "membership" => out(&format!("mesh   device list v{ver}")),
                        "joined" => out(&format!("mesh   joined (list v{ver})")),
                        "revoked" => out("mesh   this device was removed from the mesh"),
                        "relays" => out("mesh   relay hubs updated"),
                        "held-delivered" => out(&format!("held   delivered to {} [{}]", to(), printable(s(ev, "sessionId")))),
                        "held-failed" => out(&format!("held   delivery to {} failed: {} [{}]", to(), printable(s(ev, "error")), printable(s(ev, "sessionId")))),
                        _ => {}
                    }
                }
                "receiver" => {
                    let who = name_in(&book, s(ev, "from"));
                    let sid = s(ev, "sessionId");
                    match ty {
                        "offer" => {
                            let files = ev["manifest"]["files"].as_array().cloned().unwrap_or_default();
                            let total: f64 = files.iter().map(|f| n(f, "size")).sum();
                            sizes.lock().unwrap().insert(sid.to_string(), total);
                            let text = if ev["manifest"].get("text").is_some_and(|t| !t.is_null()) { ", text" } else { "" };
                            out(&format!("offer  from {who}: {} file(s), {}{text} [{sid}]", files.len(), fmt_bytes(total)));
                        }
                        "progress" => {
                            let key = format!("{sid}/{}", js_num(n(ev, "fileId")));
                            let pct = ((n(ev, "chunks") / n(ev, "total")) * 10.0).floor() as i64 * 10;
                            let mut lp = last_pct.lock().unwrap();
                            if pct > *lp.get(&key).unwrap_or(&-1) {
                                lp.insert(key, pct);
                                out(&format!("recv   {who} file {}: {pct}% ({}/{} chunks)", js_num(n(ev, "fileId")), js_num(n(ev, "chunks")), js_num(n(ev, "total"))));
                            }
                        }
                        "file" => out(&format!("saved  {}", printable(s(ev, "path")))),
                        "received" => {
                            let files = ev["files"].as_array().map_or(0, Vec::len);
                            let size = sizes.lock().unwrap().get(sid).map(|t| format!(", {}", fmt_bytes(*t))).unwrap_or_default();
                            out(&format!("done   from {who}: {files} file(s){size}"));
                            if let Some(t) = ev.get("text").and_then(Value::as_str) {
                                out(&format!("text   {}", printable(t)));
                            }
                        }
                        "error" => {
                            let from = if s(ev, "from").is_empty() { "?".to_string() } else { who };
                            err(&format!("error  {} (session {}, from {from})", printable(s(ev, "code")), if sid.is_empty() { "?" } else { sid }));
                        }
                        "cancelled" => out(&format!("cancel {who} cancelled session {sid}")),
                        _ => {}
                    }
                }
                _ => {}
            }
        });
    }
    let mut sig = Signals::install(&e);
    e.start().await?;
    *book.lock().unwrap() = alias_book(&e).await.lock().unwrap().clone();
    out(&format!("listening on port {} as {} ({}), inbox {}", e.port(), printable(&e.alias), short(&e.id), printable(&e.inbox)));
    out(&format!("device id {}", e.id));
    let st = e.hub_status().await;
    if s(&st, "role") == "hub" {
        let ingress = e.call("hubIngressPort", Value::Null).await.unwrap_or(Value::Null);
        out(&format!("hub    serving the mesh (list v{}, {} device(s)), tunnel ingress 127.0.0.1:{}", js_num(n(&st, "version")), js_num(n(&st, "members")), ingress));
    }
    // trust changes (another command pairing) show up in the names printed
    {
        let (e2, book2) = (e.clone(), book.clone());
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(2)).await;
                let fresh = alias_book(&e2).await.lock().unwrap().clone();
                *book2.lock().unwrap() = fresh;
            }
        });
    }
    let pid_file = Path::new(&e.home).join("listen.pid");
    write_private(&pid_file, json!({ "pid": std::process::id(), "port": e.port() }).to_string().as_bytes())?;
    let name = sig.wait().await;
    let _ = std::fs::remove_file(&pid_file);
    e.stop().await;
    out(&format!("stopped ({name})"));
    Ok(0)
}

fn write_private(p: &Path, data: &[u8]) -> std::io::Result<()> {
    use meshdrop_core::os::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(p)?;
    f.write_all(data)
}

async fn start_client(base: &Value) -> R<Eng> {
    let e = Eng::create(&with(base, json!({ "serve": false })))?;
    e.start().await?;
    Ok(e)
}

/// The engine for `send` / `resume`. Next to a running `listen` it is client-only (LAN only: the
/// listener owns this device's single hub link). Without a listener, a device in a mesh runs a
/// short-lived engine with its own hub link (ephemeral ports, no multicast), so it can relay or
/// leave files on the hub.
async fn start_sender(base: &Value) -> R<Eng> {
    let probe = Eng::create(&with(base, json!({ "serve": false })))?;
    let role = s(&probe.hub_status().await, "role").to_string();
    let _ = probe.call("dispose", Value::Null).await;
    if role == "none" || listener_running(s(base, "home")) {
        return start_client(base).await;
    }
    let e = Eng::create(&with(base, json!({ "serve": true, "port": 0, "discovery": false, "hub": { "ingressPort": 0 } })))?;
    e.start().await?;
    for _ in 0..50 {
        if e.hub_status().await.get("online") == Some(&json!(true)) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(e)
}

async fn cmd_peers(base: &Value, args: &[String]) -> R<i32> {
    no_args("peers", args)?;
    let e = start_client(base).await?;
    let trusted = e.trusted().await;
    let peers = e.call("peers", Value::Null).await?.as_array().cloned().unwrap_or_default();
    if trusted.is_empty() {
        out("no trusted devices (pair one with `meshdrop pair <host[:port]> <alias>`)");
    }
    for p in &peers {
        let tag = if p.get("trusted") == Some(&json!(true)) { "trusted  " } else { "untrusted" };
        let manual = if p.get("manual") == Some(&json!(true)) { " manual" } else { "" };
        out(&format!("{tag} {} {} {}:{} {}{manual}", pad(&printable(s(p, "alias")), 20), short(s(p, "deviceId")), printable(s(p, "host")), js_num(n(p, "port")), printable(s(p, "deviceType"))));
    }
    let seen: Vec<&str> = peers.iter().map(|p| s(p, "deviceId")).collect();
    for t in trusted.iter().filter(|t| !seen.contains(&s(t, "deviceId"))) {
        out(&format!("offline   {} {}", pad(&printable(s(t, "alias")), 20), short(s(t, "deviceId"))));
    }
    e.stop().await;
    Ok(0)
}

async fn cmd_pair(base: &Value, args: &[String]) -> R<i32> {
    if args.len() != 2 {
        return usage("pair: expected <host[:port]> <alias>");
    }
    let (host, port) = parse_host_port(&args[0])?;
    let e = start_client(base).await?;
    let r = e.call("pairManual", json!({ "host": host, "port": port, "alias": args[1] })).await;
    e.stop().await;
    let d = r?;
    let their = s(&d, "deviceId");
    out(&format!("paired {} ({}) at {}:{port}", printable(s(&d, "alias")), short(their), printable(&host)));
    out(&format!("their device id: {their}"));
    out(&format!("this device id:  {}", e.id));
    // First contact is unauthenticated (trust on first use): only an out-of-band comparison of the
    // ids detects an active man-in-the-middle during pairing.
    out(&format!("Verify: run `meshdrop id` on the other device and check it shows {their}"));
    out(&format!("The other device must pair back (meshdrop pair <this-host>:{} <alias>) and should see {}", base["port"].as_u64().unwrap_or(DEFAULT_MESH_PORT as u64), e.id));
    Ok(0)
}

#[derive(Default)]
struct Stat {
    bytes: HashMap<i64, f64>,
    started: Option<Instant>,
    ended: Option<Instant>,
}

type Stats = Arc<Mutex<HashMap<String, Stat>>>;

/// Collects per-device bytes and timing from sender events; prints a line every 10% per file.
async fn track_sends(e: &Eng, started: Instant) -> Stats {
    let stats: Stats = Default::default();
    let last_pct: Arc<Mutex<HashMap<String, i64>>> = Default::default();
    let book = alias_book(e).await;
    let st = stats.clone();
    e.on(move |ev| {
        if s(ev, "source") != "sender" {
            return;
        }
        let dev = s(ev, "deviceId").to_string();
        let mut all = st.lock().unwrap();
        let s1 = all.entry(dev.clone()).or_insert_with(|| Stat { started: Some(started), ..Default::default() });
        if s(ev, "type") == "progress" {
            let (file, total, sent) = (n(ev, "fileId") as i64, n(ev, "total"), n(ev, "sent"));
            s1.bytes.insert(file, total);
            let key = format!("{dev}/{file}");
            let pct = if total == 0.0 { 100 } else { ((sent / total) * 10.0).floor() as i64 * 10 };
            let mut lp = last_pct.lock().unwrap();
            if pct > *lp.get(&key).unwrap_or(&-1) {
                lp.insert(key, pct);
                out(&format!("sending   {} file {file}: {pct}% of {}", name_in(&book, &dev), fmt_bytes(total)));
            }
        } else {
            s1.ended = Some(Instant::now());
        }
    });
    stats
}

async fn print_results(e: &Eng, results: &[Value], stats: &Stats) {
    for r in results {
        let dev = s(r, "deviceId");
        let (bytes, secs) = {
            let all = stats.lock().unwrap();
            match all.get(dev) {
                Some(st) => (st.bytes.values().sum::<f64>(), match (st.started, st.ended) {
                    (Some(a), Some(b)) => b.duration_since(a).as_secs_f64(),
                    _ => 0.0,
                }),
                None => (0.0, 0.0),
            }
        };
        let rate = if secs > 0.0 && bytes > 0.0 { format!(" in {secs:.1} s ({}/s)", fmt_bytes(bytes / secs)) } else { String::new() };
        let status = s(r, "status");
        let detail = match status {
            "done" => format!("{}{rate}", fmt_bytes(bytes)),
            "held" => "left on the hub until the device connects".to_string(),
            _ => printable(s(r, "error")),
        };
        let sid = s(r, "sessionId");
        let tail = if sid.is_empty() { String::new() } else { format!("  [{sid}]") };
        out(format!("{} {}  {detail}{tail}", pad(status, 9), e.name_of(dev).await).trim_end());
    }
}

fn all_ok(results: &[Value]) -> bool {
    results.iter().all(|r| matches!(s(r, "status"), "done" | "held"))
}

async fn cmd_send(base: &Value, args: &[String], text: Option<&str>) -> R<i32> {
    let Some(target) = args.first() else { return usage("send: expected <deviceId-prefix|all> <path...> [--text \"...\"]") };
    let paths = &args[1..];
    if paths.is_empty() && text.is_none() {
        return usage("send: expected <deviceId-prefix|all> <path...> [--text \"...\"]");
    }
    let mut items = Vec::new();
    for p in paths {
        let Ok(m) = std::fs::metadata(p) else { return usage(format!("send: no such file or directory: {p}")) };
        items.push(json!({ "kind": if m.is_dir() { "dir" } else { "file" }, "srcPath": p }));
    }
    if let Some(t) = text {
        items.push(json!({ "kind": "text", "text": t }));
    }
    let e = start_sender(base).await?;
    let _sig = Signals::install(&e);
    let r = async {
        let ids = if target == "all" {
            json!("all")
        } else {
            let mut v = Vec::new();
            for q in target.split(',') {
                v.push(e.call("resolveDeviceId", json!({ "query": q })).await?);
            }
            Value::Array(v)
        };
        let stats = track_sends(&e, Instant::now()).await;
        out(&format!("preparing {} item(s)...", items.len()));
        let results = e.call("send", json!({ "ids": ids, "items": items })).await?.as_array().cloned().unwrap_or_default();
        if results.is_empty() {
            err("meshdrop: no trusted device is present (pair one with `meshdrop pair`, or check that it is running)");
            return Ok(1);
        }
        print_results(&e, &results, &stats).await;
        Ok(if all_ok(&results) { 0 } else { 1 })
    }
    .await;
    e.stop().await;
    r
}

async fn cmd_resume(base: &Value, args: &[String]) -> R<i32> {
    no_args("resume", args)?;
    let e = start_sender(base).await?;
    let _sig = Signals::install(&e);
    let r = async {
        let stats = track_sends(&e, Instant::now()).await;
        let results = e.call("resumePending", Value::Null).await?.as_array().cloned().unwrap_or_default();
        if results.is_empty() {
            out("nothing to resume");
            return Ok(0);
        }
        print_results(&e, &results, &stats).await;
        Ok(if all_ok(&results) { 0 } else { 1 })
    }
    .await;
    e.stop().await;
    r
}

async fn cmd_outbox(base: &Value, args: &[String]) -> R<i32> {
    let sub = args.first().map(String::as_str);
    let rest = if args.is_empty() { &args[..] } else { &args[1..] };
    match sub {
        None | Some("list") | Some("ls") => {
            no_args("outbox", rest)?;
            let e = Eng::create(&with(base, json!({ "serve": false })))?;
            let items = e.call("listOutbox", Value::Null).await?.as_array().cloned().unwrap_or_default();
            if items.is_empty() {
                out("outbox is empty");
            }
            for it in &items {
                let dev = s(it, "deviceId");
                let to = match it.get("alias").and_then(Value::as_str) {
                    Some(a) => format!("{} ({})", printable(a), short(dev)),
                    None => format!("{} (no longer trusted)", short(dev)),
                };
                let text = if it.get("text") == Some(&json!(true)) { ", text" } else { "" };
                out(&format!("{}  to {to}  {} file(s), {}{text}  created {}", s(it, "sessionId"), js_num(n(it, "files")), fmt_bytes(n(it, "bytes")), iso(n(it, "createdAt"))));
            }
            Ok(0)
        }
        Some("rm") | Some("remove") => {
            if rest.len() != 1 {
                return usage("outbox rm: expected <sessionId-prefix>");
            }
            let e = start_client(base).await?; // re-probes manual peers so the receiver can be told
            let r = e.call("removeOutbox", json!({ "sessionId": rest[0] })).await;
            let r = match r {
                Ok(v) => v,
                Err(x) => {
                    e.stop().await;
                    return Err(x);
                }
            };
            let removed = &r["removed"];
            let note = if r.get("cancelled") == Some(&json!(true)) { "receiver notified" } else { "receiver not reachable, it discards the partial data after 30 days" };
            out(&format!("removed {} (to {}); {note}", s(removed, "sessionId"), e.name_of(s(removed, "deviceId")).await));
            e.stop().await;
            Ok(0)
        }
        Some(x) => usage(format!("outbox: unknown subcommand \"{x}\"")),
    }
}

/// Hands a request to the running hub (`hub/requests/<id>.json`) and waits for its answer.
async fn ask_listener(home: &str, req: Value, what: &str) -> R<Value> {
    let id = random_id();
    let dir = Path::new(home).join("hub").join("requests");
    meshdrop_core::trust::write_file_atomic(&dir.join(format!("{id}.json")), req.to_string().as_bytes(), false)?;
    let done = dir.join(format!("{id}.done.json"));
    for _ in 0..100 {
        if done.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let Ok(text) = std::fs::read_to_string(&done) else { return Err(Fail::Other(format!("{what}: the running listener did not answer"))) };
    let _ = std::fs::remove_file(&done);
    let r: Value = serde_json::from_str(&text).map_err(|e| Fail::Other(e.to_string()))?;
    if r.get("ok") != Some(&json!(true)) {
        return Err(Fail::Other(format!("{what}: {}", r.get("error").and_then(Value::as_str).unwrap_or("failed"))));
    }
    Ok(r)
}

async fn cmd_hub(base: &Value, args: &[String], o: &Opts) -> R<i32> {
    let sub = args.first().map(String::as_str).unwrap_or("");
    let rest = if args.is_empty() { &args[..] } else { &args[1..] };
    let home = s(base, "home").to_string();
    let pass_file = o.get("passphrase-file");
    match sub {
        "init" => {
            no_args("hub init", rest)?;
            if listener_running(&home) {
                return usage("hub init: stop `meshdrop listen` on this device first");
            }
            let e = Eng::create(base)?;
            let st = e.call("hubInit", json!({ "urls": o.list("url") })).await?;
            out(&format!("mesh created: {}", s(&st["list"], "mesh")));
            out(&format!("this device is the hub ({}); run `meshdrop listen`, then `meshdrop invite` to add devices", short(&e.id)));
            Ok(0)
        }
        "status" => {
            no_args("hub status", rest)?;
            let e = Eng::create(base)?;
            let st = e.hub_status().await;
            out(&format!("role:     {}", s(&st, "role")));
            if s(&st, "role") == "none" {
                return Ok(0);
            }
            out(&format!("list:     v{}, {} device(s)", js_num(n(&st, "version")), js_num(n(&st, "members"))));
            let hub = st.get("hubId").and_then(Value::as_str).map(|h| short(h).to_string()).unwrap_or_else(|| "?".into());
            out(&format!("hub:      {hub}"));
            let urls: Vec<String> = st["urls"].as_array().cloned().unwrap_or_default().iter().filter_map(Value::as_str).map(printable).collect();
            out(&format!("urls:     {}", if urls.is_empty() { "(none: LAN only)".to_string() } else { urls.join(" ") }));
            out(&format!("listener: {}", if listener_running(&home) { "running" } else { "not running" }));
            Ok(0)
        }
        "relays" => {
            // meshdrop hub relays <id-prefix>=<wss-url>...   (none: no relay hubs)
            let mut relays = Vec::new();
            for a in rest {
                match a.find('=') {
                    Some(i) if i >= 1 => relays.push(json!({ "prefix": &a[..i], "url": &a[i + 1..] })),
                    _ => return usage("hub relays: expected <deviceId-prefix>=<wss://url>"),
                }
            }
            if listener_running(&home) {
                let r = ask_listener(&home, json!({ "op": "relays", "relays": relays }), "hub relays").await?;
                out(&format!("relay hubs: {}", r.get("relays").cloned().unwrap_or(Value::Null)));
                return Ok(0);
            }
            let e = Eng::create(&with(base, json!({ "serve": true, "port": 0, "discovery": false, "hub": { "ingressPort": 0 } })))?;
            e.start().await?;
            let r = async {
                let resolved = e.call("resolveRelays", json!({ "raw": relays })).await?;
                let set = e.call("relaysSet", json!({ "relays": resolved })).await?;
                out(&format!("relay hubs: {} (devices get the list when they next reach the hub)", set.as_array().map_or(0, Vec::len)));
                Ok(0)
            }
            .await;
            e.stop().await;
            r
        }
        "revoke" => {
            if rest.len() != 1 {
                return usage("hub revoke: expected <deviceId-prefix>");
            }
            let prefix = &rest[0];
            if listener_running(&home) {
                // The running hub owns the list: hand it the request and wait for its answer.
                let r = ask_listener(&home, json!({ "op": "revoke", "prefix": prefix }), "hub revoke").await?;
                out(&format!("revoked; device list is now v{}", r.get("version").cloned().unwrap_or(Value::Null)));
                return Ok(0);
            }
            let e = Eng::create(&with(base, json!({ "serve": true, "port": 0, "discovery": false, "hub": { "ingressPort": 0 } })))?;
            e.start().await?;
            let r = e.call("revoke", json!({ "prefix": prefix })).await;
            e.stop().await;
            let st = r?;
            out(&format!("revoked; device list is now v{} (devices get it when they next reach the hub)", js_num(n(&st["list"], "version"))));
            Ok(0)
        }
        "recovery-export" => {
            if rest.len() != 1 {
                return usage("hub recovery-export: expected <file>");
            }
            let e = Eng::create(base)?;
            let pass = read_passphrase(pass_file, true)?;
            let text = e.call("exportRecovery", json!({ "passphrase": pass })).await?;
            use meshdrop_core::os::OpenOptionsExt;
            let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&rest[0])?;
            f.write_all(text.as_str().unwrap_or_default().as_bytes())?;
            out(&format!("saved {}; keep it and the passphrase safe: together they control the mesh", printable(&rest[0])));
            Ok(0)
        }
        "recovery-import" => {
            if rest.len() != 1 {
                return usage("hub recovery-import: expected <file>");
            }
            if listener_running(&home) {
                return usage("hub recovery-import: stop `meshdrop listen` on this device first");
            }
            let e = Eng::create(base)?;
            let text = std::fs::read_to_string(&rest[0])?;
            let pass = read_passphrase(pass_file, false)?;
            let st = e.call("importRecovery", json!({ "text": text, "passphrase": pass })).await?;
            out(&format!("restored mesh {}; this device is the hub now (list v{}). Run `meshdrop listen`.", s(&st["list"], "mesh"), js_num(n(&st["list"], "version"))));
            Ok(0)
        }
        _ => usage(format!("hub: unknown subcommand \"{sub}\"")),
    }
}

async fn cmd_invite(base: &Value) -> R<i32> {
    // The invite carries the address of this device's receiver: the running listener's port.
    let l = listener(s(base, "home"));
    let e = Eng::create(&match l {
        Some((_, port)) => with(base, json!({ "port": port })),
        None => base.clone(),
    })?;
    let inv = e.call("createInvite", Value::Null).await?;
    let uri = s(&inv, "uri");
    out(uri);
    out(&qr(uri));
    out(if l.is_some() { "valid for 5 minutes, once" } else { "note: start `meshdrop listen` on this device so the invite can be redeemed" });
    Ok(0)
}

async fn cmd_join(base: &Value, uri: &str) -> R<i32> {
    let e = Eng::create(base)?;
    let status = e.call("join", json!({ "uri": uri })).await?;
    if status == json!("member") {
        out(&format!("joined: this device is in the mesh (list v{})", js_num(n(&e.hub_status().await, "version"))));
    } else {
        out("joined provisionally: the inviting device will have the hub sign this device in; keep `meshdrop listen` running");
    }
    Ok(0)
}

async fn cmd_members(base: &Value) -> R<i32> {
    let e = Eng::create(base)?;
    let ms = e.call("members", Value::Null).await?.as_array().cloned().unwrap_or_default();
    if ms.is_empty() {
        out("not in a mesh (run `meshdrop hub init`, or `meshdrop join <invite>`)");
        return Ok(0);
    }
    for m in &ms {
        let me = if s(m, "deviceId") == e.id { " (this device)" } else { "" };
        out(&format!("{} {} {}{me}", pad(&printable(s(m, "alias")), 20), pad(s(m, "role"), 6), short(s(m, "deviceId"))));
    }
    Ok(0)
}

// ---- internet reach (M5c) ----

fn reach_manager(home: &str) -> Arc<reach::ReachManager> {
    reach::ReachManager::new(reach::ReachEnv {
        home: PathBuf::from(home),
        ingress_port: Arc::new(|| DEFAULT_INGRESS_PORT),
        attach_public: Arc::new(|_req| Box::pin(async { meshdrop_core::guest::json_resp(404, &json!({ "error": "not-found" })) })),
        publish: Arc::new(|_, _| Box::pin(async { Ok(()) })),
        runner: Arc::new(reach::ExecRunner::default()),
        acme_directory: None,
        duckdns_url: None,
        detect: reach::DetectOptions::default(),
        propagation_ms: None,
    })
}

async fn cmd_reach(base: &Value, args: &[String], o: &Opts) -> R<i32> {
    let home = s(base, "home").to_string();
    let m = reach_manager(&home);
    let sub = args.first().map(String::as_str).unwrap_or("status");
    let rest = if args.is_empty() { &args[..] } else { &args[1..] };
    let applied = || out(if listener_running(&home) { "saved; restart `meshdrop listen` (or the Reefora Drop app) to apply it" } else { "saved; `meshdrop listen` applies it" });
    match sub {
        "status" => {
            let c = m.config();
            let cf = c.get("cloudflareHost").and_then(Value::as_str).filter(|h| !h.is_empty()).map(|h| format!(" ({})", printable(h))).unwrap_or_default();
            let dd = c.get("duckdnsDomain").and_then(Value::as_str).filter(|h| !h.is_empty()).map(|h| format!(" ({}.duckdns.org)", printable(h))).unwrap_or_default();
            out(&format!("mode:  {}{cf}{dd}", s(&c, "mode")));
            out(&format!("token: {}", if m.status().get("tokenSet") == Some(&json!(true)) { "set" } else { "not set" }));
            Ok(0)
        }
        "detect" => {
            let d = m.detect().await;
            let via = if d.get("upnp") == Some(&json!(true)) { " (UPnP)" } else if d.get("natpmp") == Some(&json!(true)) { " (NAT-PMP)" } else { "" };
            let or_unknown = |k: &str| d.get(k).and_then(Value::as_str).unwrap_or("unknown").to_string();
            out(&format!("router WAN address: {}{via}", or_unknown("wanIp")));
            out(&format!("public address:     {}", or_unknown("publicIp")));
            out(&format!("suggestion:         {}", s(&d, "suggestion")));
            out(s(&d, "reason"));
            Ok(0)
        }
        "off" | "tailscale" => {
            m.save(&json!({ "mode": sub }), None)?;
            applied();
            Ok(0)
        }
        "cloudflare" => {
            if rest.len() != 1 {
                return usage("hub reach cloudflare: expected <hostname on your Cloudflare domain>");
            }
            m.save(&json!({ "mode": "cloudflare", "cloudflareHost": rest[0] }), None)?;
            applied();
            Ok(0)
        }
        "port-forward" => {
            if rest.len() != 1 {
                return usage("hub reach port-forward: expected <duckdns name> --token-file F");
            }
            let token = match o.get("token-file") {
                Some(f) => Some(std::fs::read_to_string(f)?.trim().to_string()),
                None => None,
            };
            if token.is_none() && m.status().get("tokenSet") != Some(&json!(true)) {
                return usage("hub reach port-forward: --token-file F (your DuckDNS token) is needed once");
            }
            let mapping = if o.flag("manual") { "manual" } else { "auto" };
            m.save(&json!({ "mode": "port-forward", "duckdnsDomain": rest[0], "mapping": mapping }), token.as_deref())?;
            applied();
            Ok(0)
        }
        _ => usage(format!("hub reach: unknown subcommand \"{sub}\"")),
    }
}

// ---- internet guest links (M5b) ----

fn absolute(p: &str) -> String {
    let path = Path::new(p);
    let abs = if path.is_absolute() { path.to_path_buf() } else { std::env::current_dir().map(|d| d.join(path)).unwrap_or_else(|_| path.to_path_buf()) };
    // like path.resolve: `.` and `..` are folded without touching the disk
    let mut outp = PathBuf::new();
    for c in abs.components() {
        match c {
            std::path::Component::ParentDir => {
                outp.pop();
            }
            std::path::Component::CurDir => {}
            c => outp.push(c),
        }
    }
    outp.to_string_lossy().into_owned()
}

async fn cmd_link(base: &Value, args: &[String], o: &Opts) -> R<i32> {
    let sub = args.first().map(String::as_str).unwrap_or("");
    let rest = if args.is_empty() { &args[..] } else { &args[1..] };
    let e = Eng::create(base)?;
    match sub {
        "create" => {
            let text = o.get("text");
            if rest.is_empty() && text.is_none() {
                return usage("link create: expected <path>... (or --text)");
            }
            let days = match o.get("days") {
                None => 7.0,
                Some(d) => d.trim().parse::<f64>().unwrap_or(f64::NAN),
            };
            if !days.is_finite() || days < 1.0 / 24.0 || days > 30.0 {
                return usage(format!("invalid --days \"{}\" (1/24..30)", o.get("days").unwrap_or("")));
            }
            let max = match o.get("max-downloads") {
                None => None,
                Some(m) => match m.trim().parse::<f64>() {
                    Ok(v) if v.fract() == 0.0 && (1.0..=1000.0).contains(&v) => Some(v as u64),
                    _ => return usage(format!("invalid --max-downloads \"{m}\" (1..1000)")),
                },
            };
            let mut a = Map::new();
            a.insert("files".into(), json!(rest.iter().map(|p| absolute(p)).collect::<Vec<_>>()));
            a.insert("days".into(), json!(days));
            a.insert("allowUploads".into(), json!(o.flag("allow-uploads")));
            if let Some(t) = text {
                a.insert("text".into(), json!(t));
            }
            if let Some(f) = o.get("passphrase-file") {
                let t = std::fs::read_to_string(f)?;
                let p = t.strip_suffix("\r\n").or_else(|| t.strip_suffix('\n')).unwrap_or(&t).to_string();
                if !p.is_empty() {
                    a.insert("password".into(), json!(p));
                }
            }
            if let Some(m) = max {
                a.insert("maxDownloads".into(), json!(m));
            }
            let l = e.call("linkCreate", Value::Object(a)).await?;
            out(s(&l, "url"));
            out(&qr(s(&l, "url")));
            out(&format!("expires {}; anyone with the whole link can download (keep the part after #)", local_date_time(n(&l, "expiresAt"))));
            Ok(0)
        }
        "list" => {
            no_args("link list", rest)?;
            let ls = e.call("linkList", Value::Null).await?.as_array().cloned().unwrap_or_default();
            if ls.is_empty() {
                out("no internet links");
            }
            for l in &ls {
                let max = l.get("maxDownloads").and_then(Value::as_f64).filter(|m| *m != 0.0).map(|m| format!("/{}", js_num(m))).unwrap_or_default();
                let pw = if l.get("hasPassword") == Some(&json!(true)) { "  password" } else { "" };
                let up = if l.get("allowUploads") == Some(&json!(true)) { "  uploads" } else { "" };
                let id = s(l, "id");
                out(&format!("{}  {} until {}  downloads {}{max}{pw}{up}", &id[..id.len().min(8)], pad(&printable(s(l, "label")), 24), local_date_time(n(l, "expiresAt")), js_num(n(l, "downloads"))));
                if let Some(u) = l.get("url").and_then(Value::as_str).filter(|u| !u.is_empty()) {
                    out(&format!("          {u}"));
                }
            }
            Ok(0)
        }
        "revoke" => {
            if rest.len() != 1 {
                return usage("link revoke: expected <id-prefix>");
            }
            let ls = e.call("linkList", Value::Null).await?.as_array().cloned().unwrap_or_default();
            let hits: Vec<&Value> = ls.iter().filter(|l| s(l, "id").starts_with(rest[0].as_str())).collect();
            if hits.len() != 1 {
                return usage(if hits.is_empty() { format!("no link matches \"{}\"", rest[0]) } else { format!("\"{}\" matches {} links", rest[0], hits.len()) });
            }
            let id = s(hits[0], "id").to_string();
            e.call("linkRevoke", json!({ "id": id })).await?;
            out(&format!("revoked {}", &id[..id.len().min(8)]));
            Ok(0)
        }
        _ => usage(format!("link: unknown subcommand \"{sub}\"")),
    }
}

// ---- LAN guests (M5a) ----

async fn cmd_guest(base: &Value, share: Vec<String>, accept_all: bool, minutes_arg: Option<&str>) -> R<i32> {
    let minutes = match minutes_arg {
        None => None,
        Some(m) => match m.trim().parse::<f64>() {
            Ok(v) if v.fract() == 0.0 && (5.0..=1440.0).contains(&v) => Some(v),
            _ => return usage(format!("invalid --minutes \"{m}\" (5..1440)")),
        },
    };
    // Its own short-lived receiver (ephemeral port, no multicast) next to whatever else runs on this home.
    let e = Eng::create(&with(base, json!({ "serve": true, "port": 0, "discovery": false })))?;
    e.start().await?;
    let mut sig = Signals::install(&e);
    let r = async {
        let g = e.call("guestStart", match minutes { Some(m) => json!({ "minutes": m }), None => json!({}) }).await?;
        if !share.is_empty() {
            e.call("guestShare", json!({ "paths": share.iter().map(|p| absolute(p)).collect::<Vec<_>>() })).await?;
        }
        out(s(&g, "url"));
        out(&qr(s(&g, "url")));
        out(&format!("one browser, until {}; Ctrl-C ends the session", local_time(n(&g, "expiresAt"))));
        let ask = is_tty(0) && !accept_all;
        // offers are answered one at a time, in order, on their own task
        let (tx, mut rx) = mpsc::unbounded_channel::<(String, String)>();
        e.on(move |ev| {
            if s(ev, "source") != "guest" {
                return;
            }
            match s(ev, "type") {
                "offer" => {
                    let mut what: Vec<String> = ev["files"].as_array().cloned().unwrap_or_default().iter().map(|f| format!("{} ({} B)", printable(s(f, "name")), js_num(n(f, "size")))).collect();
                    if ev.get("text").is_some_and(|t| !t.is_null()) {
                        what.push("a message".into());
                    }
                    let _ = tx.send((s(ev, "id").to_string(), what.join(", ")));
                }
                "received" => {
                    for f in ev["files"].as_array().cloned().unwrap_or_default() {
                        out(&format!("file   {}", printable(f.as_str().unwrap_or(""))));
                    }
                    if let Some(t) = ev.get("text").and_then(Value::as_str) {
                        out(&format!("text   {}", printable(t)));
                    }
                }
                _ => {}
            }
        });
        let e2 = e.clone();
        let answering = tokio::spawn(async move {
            while let Some((id, what)) = rx.recv().await {
                out(&format!("guest  wants to send: {what}"));
                let yes = if ask {
                    tokio::task::spawn_blocking(|| {
                        eprint!("accept? [y/N] ");
                        let mut line = String::new();
                        let _ = std::io::stdin().lock().read_line(&mut line);
                        let l = line.trim().to_ascii_lowercase();
                        l == "y" || l == "yes"
                    })
                    .await
                    .unwrap_or(false)
                } else {
                    accept_all
                };
                let _ = e2.call(if yes { "guestAccept" } else { "guestReject" }, json!({ "id": id })).await;
                out(if yes { "guest  accepted" } else { "guest  declined" });
            }
        });
        sig.wait().await;
        answering.abort();
        let _ = e.call("guestEnd", Value::Null).await;
        Ok(0)
    }
    .await;
    e.stop().await;
    r
}

async fn run(argv: Vec<String>) -> R<i32> {
    let o = parse_args(&argv)?;
    let cmd = o.positionals.first().cloned();
    let args: Vec<String> = o.positionals.iter().skip(1).cloned().collect();
    let Some(cmd) = cmd.filter(|_| !o.flag("help")) else {
        out(USAGE);
        return Ok(if o.positionals.is_empty() && !o.flag("help") { 2 } else { 0 });
    };

    let port = match o.get("port") {
        None => Some(DEFAULT_MESH_PORT as f64),
        Some(p) => p.trim().parse::<f64>().ok().filter(|v| !p.trim().is_empty() && v.fract() == 0.0 && (0.0..=65535.0).contains(v)),
    };
    let Some(port) = port else { return usage(format!("invalid --port \"{}\"", o.get("port").unwrap_or(""))) };
    let device_type = o.get("device-type").unwrap_or("desktop");
    if !["desktop", "mobile", "headless"].contains(&device_type) {
        return usage(format!("invalid --device-type \"{device_type}\""));
    }
    let home = o.get("home").map(String::from).unwrap_or_else(|| identity::config_dir().to_string_lossy().into_owned());
    let mut base = Map::new();
    base.insert("home".into(), json!(home));
    base.insert("port".into(), json!(port as u16));
    base.insert("deviceType".into(), json!(device_type));
    if let Some(v) = o.get("inbox") {
        base.insert("inbox".into(), json!(v));
    }
    if let Some(v) = o.get("backup-dir") {
        base.insert("backupDir".into(), json!(v));
    }
    if let Some(v) = o.get("alias") {
        base.insert("alias".into(), json!(v));
    }
    if o.flag("no-discovery") {
        base.insert("discovery".into(), json!(false));
    }
    // Tests only: hub and relay addresses on ws://127.0.0.1 (a real hub is reached over wss://).
    if std::env::var("MESHDROP_ALLOW_LOOPBACK_HUB_URLS").as_deref() == Ok("1") {
        base.insert("allowLoopbackHubUrls".into(), json!(true));
    }
    if let Some(ip) = o.get("ingress-port") {
        match ip.trim().parse::<f64>() {
            Ok(v) if !ip.trim().is_empty() && v.fract() == 0.0 && (0.0..=65535.0).contains(&v) => {
                base.insert("hub".into(), json!({ "ingressPort": v as u16 }));
            }
            _ => return usage(format!("invalid --ingress-port \"{ip}\"")),
        }
    }
    let base = Value::Object(base);

    match cmd.as_str() {
        "id" => cmd_id(&base, &args).await,
        "listen" => cmd_listen(&base, &args).await,
        "peers" => cmd_peers(&base, &args).await,
        "pair" => cmd_pair(&base, &args).await,
        "send" => cmd_send(&base, &args, o.get("text")).await,
        "resume" => cmd_resume(&base, &args).await,
        "outbox" => cmd_outbox(&base, &args).await,
        "hub" if args.first().map(String::as_str) == Some("reach") => cmd_reach(&base, &args[1..], &o).await,
        "hub" => cmd_hub(&base, &args, &o).await,
        "invite" => {
            no_args("invite", &args)?;
            cmd_invite(&base).await
        }
        "join" => {
            if args.len() != 1 {
                return usage("join: expected <meshdrop://join?...>");
            }
            cmd_join(&base, &args[0]).await
        }
        "members" => {
            no_args("members", &args)?;
            cmd_members(&base).await
        }
        "link" => cmd_link(&base, &args, &o).await,
        "guest" => {
            no_args("guest", &args)?;
            cmd_guest(&base, o.list("share"), o.flag("accept-all"), o.get("minutes")).await
        }
        _ => usage(format!("unknown command \"{cmd}\"")),
    }
}

fn main() {
    install_sink();
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let code = runtime().block_on(async move {
        match run(argv).await {
            Ok(c) => c,
            Err(Fail::Usage(m)) => {
                err(&format!("meshdrop: {}", printable(&m)));
                err(USAGE);
                2
            }
            Err(Fail::Lookup(m)) => {
                err(&format!("meshdrop: {}", printable(&m)));
                2
            }
            Err(Fail::Other(m)) => {
                err(&format!("meshdrop: {}", printable(&m)));
                1
            }
        }
    });
    let _ = std::io::stdout().flush();
    std::process::exit(code);
}
