//! Google Drive over HTTPS for both apps: listing, folders, Trash, checksums, and uploads and downloads
//! that resume. A transfer runs here as a job; the app keeps the queue and follows a job with `driveWait`,
//! which answers when something changed (so the session address is saved and progress shows).
//!
//! Methods (`call`): driveStart, driveWait, driveStop, driveList, driveFolder, driveTrash, driveHash,
//! and those of drive_auth.rs (accounts and sign-in) and drive_sync.rs (Live Sync).

use anyhow::{anyhow, bail, Context, Result};
use bytes::Bytes;
use futures_util::StreamExt;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::client::conn::http1::SendRequest;
use hyper::{HeaderMap, Request};
use hyper_util::rt::TokioIo;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::fs::File;
use std::io::{ErrorKind, Read, Seek, Write};
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::task::{block_in_place, JoinHandle};
use tokio::time::{sleep, timeout};

const FOLDER_MIME: &str = "application/vnd.google-apps.folder";
/// Below this a file goes up in one request; Google advises a session only above it.
const SMALL: u64 = 5 * 1024 * 1024;
const TRIES: u32 = 6;
const FIELDS: &str = "id,md5Checksum,sha256Checksum";

/// Where Drive is; a test points it at a server on this computer.
pub(crate) fn base() -> &'static Mutex<String> {
    static B: OnceLock<Mutex<String>> = OnceLock::new();
    B.get_or_init(|| Mutex::new("https://www.googleapis.com".into()))
}

pub(crate) fn api(path: &str) -> String {
    format!("{}/drive/v3/{path}", base().lock().unwrap())
}

fn upload_api(path: &str) -> String {
    format!("{}/upload/drive/v3/{path}", base().lock().unwrap())
}

pub(crate) fn enc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

// ---- errors ---------------------------------------------------------------------------------------

/// Why a transfer ended: the app retries `network` by itself, waits for the disk on `file`, and so on.
#[derive(Debug)]
pub(crate) struct Fail {
    kind: &'static str,
    message: String,
    status: Option<u16>,
    code: Option<&'static str>,
}

impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for Fail {}

fn net(e: impl std::fmt::Display) -> Fail {
    Fail { kind: "network", message: format!("network: {e}"), status: None, code: None }
}

fn http(what: &str, status: u16) -> Fail {
    Fail { kind: "http", message: format!("{what} ({status})"), status: Some(status), code: None }
}

fn mismatch(message: String) -> Fail {
    Fail { kind: "mismatch", message, status: None, code: None }
}

impl From<std::io::Error> for Fail {
    fn from(e: std::io::Error) -> Fail {
        let code = match e.raw_os_error() {
            Some(libc::ENOENT) => Some("ENOENT"),
            Some(libc::ENOTDIR) => Some("ENOTDIR"),
            Some(libc::ENODEV) => Some("ENODEV"),
            Some(libc::ENXIO) => Some("ENXIO"),
            Some(libc::ESTALE) => Some("ESTALE"),
            Some(libc::EIO) => Some("EIO"),
            Some(libc::ENOSPC) => Some("ENOSPC"),
            Some(libc::EACCES) => Some("EACCES"),
            Some(libc::EPERM) => Some("EPERM"),
            _ => None,
        };
        Fail { kind: "file", message: e.to_string(), status: None, code }
    }
}

// ---- HTTPS ----------------------------------------------------------------------------------------

type Conn = SendRequest<Full<Bytes>>;

/// Connections kept for the next request, by origin: a folder of small files then needs one handshake.
fn idle() -> &'static Mutex<HashMap<String, Vec<(Conn, Instant)>>> {
    static I: OnceLock<Mutex<HashMap<String, Vec<(Conn, Instant)>>>> = OnceLock::new();
    I.get_or_init(Default::default)
}

pub(crate) struct Resp {
    pub(crate) status: u16,
    headers: HeaderMap,
    body: Incoming,
    back: Option<(String, Conn)>,
}

impl Resp {
    fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    fn header(&self, name: &str) -> Option<String> {
        Some(self.headers.get(name)?.to_str().ok()?.to_owned())
    }

    /// The next piece of the body; None at its end (the connection can then be used again).
    async fn next(&mut self) -> Result<Option<Bytes>, Fail> {
        loop {
            match timeout(Duration::from_secs(60), self.body.frame()).await.map_err(|_| net("the server stopped sending"))? {
                Some(f) => {
                    if let Ok(b) = f.map_err(net)?.into_data() {
                        return Ok(Some(b));
                    }
                }
                None => {
                    if let Some((origin, c)) = self.back.take() {
                        let mut all = idle().lock().unwrap();
                        let v = all.entry(origin).or_default();
                        if v.len() < 16 {
                            v.push((c, Instant::now()));
                        }
                    }
                    return Ok(None);
                }
            }
        }
    }

    pub(crate) async fn text(&mut self) -> Result<Vec<u8>, Fail> {
        let mut out = Vec::new();
        while let Some(b) = self.next().await? {
            if out.len() + b.len() > 64 << 20 {
                return Err(net("the answer is too long"));
            }
            out.extend_from_slice(&b);
        }
        Ok(out)
    }

    async fn json(&mut self) -> Result<Value, Fail> {
        let t = self.text().await?;
        serde_json::from_slice(&t).map_err(net)
    }
}

async fn connect(u: &url::Url) -> Result<Conn, Fail> {
    let host = u.host_str().ok_or_else(|| net("no host"))?.to_owned();
    let port = u.port_or_known_default().unwrap_or(443);
    let mut addrs: Vec<_> = timeout(Duration::from_secs(15), tokio::net::lookup_host((host.as_str(), port))).await.map_err(|_| net("name lookup timed out"))?.map_err(net)?.collect();
    // a network whose IPv6 goes nowhere must not hold up every request
    addrs.sort_by_key(|a| a.is_ipv6());
    let mut last = net("no address");
    for a in addrs {
        let tcp = match timeout(Duration::from_secs(10), TcpStream::connect(a)).await {
            Ok(Ok(t)) => t,
            Ok(Err(e)) => {
                last = net(e);
                continue;
            }
            Err(_) => {
                last = net("connecting timed out");
                continue;
            }
        };
        let _ = tcp.set_nodelay(true);
        if u.scheme() == "http" {
            // only a test server on this computer
            if !a.ip().is_loopback() {
                return Err(net("not an HTTPS address"));
            }
            return handshake(tcp).await;
        }
        static TLS: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
        let cfg = match TLS.get() {
            Some(c) => c.clone(),
            None => TLS.get_or_init(|| crate::tls::web_client_config().expect("TLS client")).clone(),
        };
        let name = rustls::pki_types::ServerName::try_from(host.clone()).map_err(net)?;
        let tls = timeout(Duration::from_secs(20), tokio_rustls::TlsConnector::from(cfg).connect(name, tcp)).await.map_err(|_| net("TLS timed out"))?.map_err(net)?;
        return handshake(tls).await;
    }
    Err(last)
}

async fn handshake<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static>(s: S) -> Result<Conn, Fail> {
    let (c, driver) = hyper::client::conn::http1::handshake(TokioIo::new(s)).await.map_err(net)?;
    tokio::spawn(async move {
        let _ = driver.await;
    });
    Ok(c)
}

pub(crate) async fn send(method: &str, url: &str, headers: &[(&str, &str)], body: Bytes) -> Result<Resp, Fail> {
    let u = url::Url::parse(url).map_err(net)?;
    let origin = u.origin().ascii_serialization();
    let target = &u[url::Position::BeforePath..url::Position::AfterQuery];
    let host = &u[url::Position::BeforeHost..url::Position::AfterPort];
    let mut b = Request::builder().method(method).uri(target).header("host", host);
    if method != "GET" {
        b = b.header("content-length", body.len());
    }
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    // a slow line still gets a chunk through: 5 minutes, and more for a big one (20 kB/s)
    let limit = Duration::from_secs(300 + body.len() as u64 / 20_000);
    let mut req = b.body(Full::new(body)).map_err(net)?;
    loop {
        let kept = loop {
            let c = idle().lock().unwrap().get_mut(&origin).and_then(Vec::pop);
            match c {
                Some((mut c, since)) => {
                    if since.elapsed() < Duration::from_secs(50) && matches!(timeout(Duration::from_secs(1), c.ready()).await, Ok(Ok(()))) {
                        break Some(c);
                    }
                }
                None => break None,
            }
        };
        let was_kept = kept.is_some();
        let mut c = match kept {
            Some(c) => c,
            None => connect(&u).await?,
        };
        match timeout(limit, c.try_send_request(req)).await.map_err(|_| net("the server did not answer"))? {
            Ok(r) => {
                let (h, body) = r.into_parts();
                return Ok(Resp { status: h.status.as_u16(), headers: h.headers, body, back: Some((origin, c)) });
            }
            // the kept connection was closed before any of this was sent: once more on a new one
            Err(mut e) => match e.take_message() {
                Some(m) if was_kept => req = m,
                _ => return Err(net(e.into_error())),
            },
        }
    }
}

// ---- jobs -----------------------------------------------------------------------------------------

#[derive(Clone, Default)]
struct State {
    version: u64,
    done: u64,
    total: Option<u64>,
    session: Option<String>,
    speed: u64,
    /// "starting", "sending", then "checking" (with `algo`)
    step: &'static str,
    algo: &'static str,
    end: Option<Value>,
}

struct Job {
    state: watch::Sender<State>,
    /// The access token and chunk size to use from now on (`driveWait` renews them).
    live: Mutex<(String, u64)>,
    task: Mutex<Option<JoinHandle<()>>>,
    /// The bytes that were there when this run began, and when: for the speed.
    from: Mutex<(u64, Instant)>,
}

impl Job {
    fn set(&self, f: impl FnOnce(&mut State)) {
        self.state.send_modify(|s| {
            f(s);
            s.version += 1;
        });
    }

    fn auth(&self) -> String {
        format!("Bearer {}", self.live.lock().unwrap().0)
    }

    fn start_at(&self, done: u64) {
        *self.from.lock().unwrap() = (done, Instant::now());
        self.set(|s| {
            s.done = done;
            s.step = "sending";
        });
    }

    fn progress(&self, done: u64) {
        let (from, at) = *self.from.lock().unwrap();
        let speed = done.saturating_sub(from) as f64 / at.elapsed().as_secs_f64().max(0.2);
        self.set(|s| {
            s.done = done;
            s.speed = speed as u64;
        });
    }
}

fn jobs() -> &'static Mutex<HashMap<u64, Arc<Job>>> {
    static J: OnceLock<Mutex<HashMap<u64, Arc<Job>>>> = OnceLock::new();
    J.get_or_init(Default::default)
}

pub(crate) fn text<'a>(a: &'a Value, k: &str) -> Option<&'a str> {
    a.get(k).and_then(Value::as_str).filter(|s| !s.is_empty())
}

pub(crate) fn need<'a>(a: &'a Value, k: &str) -> Result<&'a str> {
    text(a, k).with_context(|| format!("missing {k}"))
}

fn start(a: Value) -> Result<Value> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let up = match need(&a, "direction")? {
        "upload" => true,
        "download" => false,
        o => bail!("unknown direction {o}"),
    };
    let chunk = a.get("chunk").and_then(Value::as_u64).unwrap_or(8 << 20);
    let job = Arc::new(Job {
        state: watch::Sender::new(State { step: "starting", session: text(&a, "session").map(Into::into), ..Default::default() }),
        live: Mutex::new((need(&a, "token")?.into(), chunk)),
        task: Mutex::new(None),
        from: Mutex::new((0, Instant::now())),
    });
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    jobs().lock().unwrap().insert(id, job.clone());
    let j = job.clone();
    let run = async move {
        let r = if up { upload(&j, &a).await } else { download(&j, &a).await };
        r.unwrap_or_else(|e| json!({ "ok": false, "kind": e.kind, "error": e.message, "status": e.status, "code": e.code }))
    };
    let j = job.clone();
    let task = crate::runtime().spawn(async move {
        let end = futures_util::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(run)).await;
        j.set(|s| s.end = Some(end.unwrap_or_else(|_| json!({ "ok": false, "kind": "bug", "error": "MeshDrop core stopped unexpectedly." }))));
    });
    *job.task.lock().unwrap() = Some(task);
    Ok(json!(id))
}

fn job(a: &Value) -> Result<(u64, Arc<Job>)> {
    let id = a.get("id").and_then(Value::as_u64).context("missing id")?;
    Ok((id, jobs().lock().unwrap().get(&id).cloned().context("no such Drive transfer")?))
}

/// Answers once the job is past version `seen`, or after `ms`. The answer with `end` is the last one.
async fn wait(a: &Value) -> Result<Value> {
    let (id, j) = job(a)?;
    {
        let mut live = j.live.lock().unwrap();
        if let Some(t) = text(a, "token") {
            live.0 = t.into();
        }
        if let Some(c) = a.get("chunk").and_then(Value::as_u64) {
            live.1 = c;
        }
    }
    let seen = a.get("seen").and_then(Value::as_u64).unwrap_or(0);
    let mut rx = j.state.subscribe();
    let ms = a.get("ms").and_then(Value::as_u64).unwrap_or(30_000);
    let _ = timeout(Duration::from_millis(ms), rx.wait_for(|s| s.version > seen || s.end.is_some())).await;
    let s = rx.borrow().clone();
    if s.end.is_some() {
        jobs().lock().unwrap().remove(&id);
    }
    Ok(json!({ "version": s.version, "done": s.done, "total": s.total, "session": s.session, "speed": s.speed, "step": s.step, "algo": s.algo, "end": s.end }))
}

/// Ends the job; nothing of it runs any more when this answers.
async fn stop(a: &Value) -> Result<Value> {
    let Ok((id, j)) = job(a) else { return Ok(Value::Null) };
    let task = j.task.lock().unwrap().take();
    if let Some(t) = task {
        t.abort();
        let _ = t.await;
    }
    j.set(|s| {
        s.end.get_or_insert(json!({ "ok": false, "kind": "stopped", "error": "stopped" }));
    });
    jobs().lock().unwrap().remove(&id);
    Ok(Value::Null)
}

// ---- upload ---------------------------------------------------------------------------------------

/// What is sent: a path, or on Android an open file of a content provider (which can be a pipe).
struct Source {
    file: File,
    seekable: bool,
    size: Option<u64>,
    /// For a pipe: the bytes in hand and where they start.
    held: Vec<u8>,
    held_at: u64,
}

impl Source {
    fn open(a: &Value) -> Result<Source, Fail> {
        let mut file = match a.get("fd").and_then(Value::as_i64) {
            // SAFETY: the app detached this descriptor and gave it to us.
            Some(fd) => unsafe { <File as std::os::fd::FromRawFd>::from_raw_fd(fd as i32) },
            None => File::open(text(a, "path").unwrap_or(""))?,
        };
        let seekable = file.stream_position().is_ok();
        let m = file.metadata()?;
        let size = if m.is_file() && seekable { Some(m.len()) } else { a.get("total").and_then(Value::as_u64).filter(|n| *n > 0) };
        Ok(Source { file, seekable, size, held: Vec::new(), held_at: 0 })
    }

    fn fill(mut read: impl FnMut(&mut [u8], u64) -> std::io::Result<usize>, buf: &mut Vec<u8>, want: usize) -> std::io::Result<()> {
        let mut n = buf.len();
        buf.resize(want.max(n), 0);
        while n < want {
            match read(&mut buf[n..want], n as u64) {
                Ok(0) => break,
                Ok(k) => n += k,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => {
                    buf.truncate(n);
                    return Err(e);
                }
            }
        }
        buf.truncate(n);
        Ok(())
    }

    /// Up to `want` bytes from `at`; fewer only at the end.
    fn read(&mut self, at: u64, want: usize) -> Result<Vec<u8>, Fail> {
        block_in_place(|| {
            if self.seekable {
                let mut buf = Vec::new();
                Self::fill(|b, n| self.file.read_at(b, at + n), &mut buf, want)?;
                return Ok(buf);
            }
            if at < self.held_at {
                return Err(Fail { kind: "file", message: "This file cannot be read again from an earlier place.".into(), status: None, code: None });
            }
            while self.held_at < at {
                if self.held.is_empty() {
                    Self::fill(|b, _| self.file.read(b), &mut self.held, 256 << 10)?;
                    if self.held.is_empty() {
                        break;
                    }
                }
                let drop = (self.held.len() as u64).min(at - self.held_at);
                self.held.drain(..drop as usize);
                self.held_at += drop;
            }
            Self::fill(|b, _| self.file.read(b), &mut self.held, want)?;
            Ok(self.held[..self.held.len().min(want)].to_vec())
        })
    }
}

/// Where an upload session stands.
enum Probe {
    At(u64),
    Done(Value),
    Gone,
}

fn received(r: &Resp) -> Option<u64> {
    r.header("range")?.rsplit('-').next()?.trim().parse::<u64>().ok().map(|n| n + 1)
}

async fn probe(session: &str, total: Option<u64>) -> Result<Probe, Fail> {
    let range = format!("bytes */{}", total.map_or("*".into(), |t| t.to_string()));
    let mut r = send("PUT", session, &[("content-range", &range)], Bytes::new()).await?;
    let at = received(&r);
    if r.ok() {
        return Ok(Probe::Done(r.json().await?));
    }
    let _ = r.text().await;
    match r.status {
        308 => Ok(Probe::At(at.unwrap_or(0))),
        s if s == 429 || s >= 500 => Err(http("Upload status check failed", s)),
        _ => Ok(Probe::Gone),
    }
}

fn metadata(a: &Value) -> Value {
    match text(a, "updateId") {
        Some(_) => json!({ "name": text(a, "name") }),
        None => json!({ "name": text(a, "name"), "parents": [text(a, "driveId").unwrap_or("root")] }),
    }
}

/// The request that creates (or replaces, with `updateId`) the file.
fn target(a: &Value, kind: &str) -> (&'static str, String) {
    match text(a, "updateId") {
        Some(id) => ("PATCH", upload_api(&format!("files/{}?uploadType={kind}&supportsAllDrives=true&fields={FIELDS}", enc(id)))),
        None => ("POST", upload_api(&format!("files?uploadType={kind}&supportsAllDrives=true&fields={FIELDS}"))),
    }
}

async fn upload_small(j: &Job, a: &Value, data: Vec<u8>) -> Result<Value, Fail> {
    let mut rnd = [0u8; 16];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut rnd).map_err(net)?;
    let boundary = format!("meshdrop_{}", hex(&rnd));
    let mut body = format!("--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{}\r\n--{boundary}\r\nContent-Type: application/octet-stream\r\n\r\n", metadata(a)).into_bytes();
    body.extend_from_slice(&data);
    body.extend_from_slice(format!("\r\n--{boundary}--").as_bytes());
    let body = Bytes::from(body);
    let (method, url) = target(a, "multipart");
    let ctype = format!("multipart/related; boundary={boundary}");
    j.start_at(0);
    for attempt in 1.. {
        let mut r = send(method, &url, &[("authorization", &j.auth()), ("content-type", &ctype)], body.clone()).await?;
        if r.ok() {
            return r.json().await;
        }
        let _ = r.text().await;
        if !(r.status == 429 || r.status == 403 || r.status >= 500) || attempt >= 5 {
            return Err(http("Multipart upload failed", r.status));
        }
        sleep(Duration::from_millis(400 << attempt)).await;
    }
    unreachable!()
}

async fn open_session(j: &Job, a: &Value, total: Option<u64>) -> Result<String, Fail> {
    let (method, url) = target(a, "resumable");
    let len = total.map(|t| t.to_string()).unwrap_or_default();
    let auth = j.auth();
    let mut h = vec![("authorization", auth.as_str()), ("content-type", "application/json; charset=UTF-8"), ("x-upload-content-type", "application/octet-stream")];
    if total.is_some() {
        h.push(("x-upload-content-length", len.as_str()));
    }
    let mut r = send(method, &url, &h, metadata(a).to_string().into()).await?;
    let _ = r.text().await;
    match r.header("location") {
        Some(l) if r.ok() => Ok(l),
        _ => Err(http("Failed to start resumable session", r.status)),
    }
}

async fn upload_session(j: &Job, a: &Value, src: &mut Source) -> Result<Value, Fail> {
    let mut session = text(a, "session").map(str::to_owned);
    let mut offset = 0u64;
    // whether `offset` is what the server has
    let mut known = false;
    let mut first = true;
    let (mut tries, mut restarts) = (0u32, 0u32);
    loop {
        if session.is_none() {
            if restarts > 2 {
                return Err(http("Upload chunk failed", 404));
            }
            restarts += 1;
            let s = open_session(j, a, src.size).await?;
            j.set(|st| st.session = Some(s.clone()));
            session = Some(s);
            (offset, known) = (0, true);
            j.start_at(0);
        }
        let to = session.clone().unwrap_or_default();
        if !known {
            match probe(&to, src.size).await {
                Ok(Probe::At(n)) => {
                    (offset, known) = (n, true);
                    if first {
                        j.start_at(n);
                    }
                }
                Ok(Probe::Done(v)) => return Ok(v),
                Ok(Probe::Gone) => {
                    session = None;
                    continue;
                }
                // the session stays: the app tries again later from the same byte
                Err(e) if first => return Err(e),
                Err(e) => {
                    tries += 1;
                    if tries >= TRIES {
                        return Err(e);
                    }
                    sleep(Duration::from_millis(800 * tries as u64)).await;
                    continue;
                }
            }
        }
        first = false;
        // Google takes multiples of 256 KiB, except at the end
        let step = (j.live.lock().unwrap().1.max(256 << 10) >> 18) << 18;
        let want = src.size.map_or(step, |t| t.saturating_sub(offset).min(step));
        let data = src.read(offset, want as usize)?;
        let got = data.len() as u64;
        match src.size {
            Some(t) if got < want || (got == 0 && offset < t) => {
                return Err(Fail { kind: "changed", message: "Source file changed during upload — retrying automatically".into(), status: None, code: None });
            }
            None if got < want => src.size = Some(offset + got),
            _ => {}
        }
        if got == 0 {
            // everything is there already: asking with the full size ends the session
            tries += 1;
            if tries >= TRIES {
                return Err(net("Upload chunk retries exhausted"));
            }
            known = false;
            sleep(Duration::from_millis(300)).await;
            continue;
        }
        let range = format!("bytes {offset}-{}/{}", offset + got - 1, src.size.map_or("*".into(), |t| t.to_string()));
        let failed = match send("PUT", &to, &[("content-range", &range)], data.into()).await {
            Ok(mut r) if r.ok() => match r.json().await {
                Ok(v) => return Ok(v),
                Err(e) => e,
            },
            Ok(mut r) => {
                let has = received(&r);
                let _ = r.text().await;
                match r.status {
                    308 => match has {
                        Some(n) if n > offset => {
                            offset = n;
                            tries = 0;
                            j.progress(offset);
                            continue;
                        }
                        _ => http("Upload chunk failed", 308),
                    },
                    404 | 410 => {
                        session = None;
                        continue;
                    }
                    s if s == 429 || s >= 500 => http("Upload chunk failed", s),
                    s => return Err(http("Upload chunk failed", s)),
                }
            }
            Err(e) => e,
        };
        tries += 1;
        if tries >= TRIES {
            return Err(failed);
        }
        known = false;
        sleep(Duration::from_millis(if failed.kind == "http" { 600 << tries } else { 800 * tries as u64 })).await;
    }
}

async fn upload(j: &Job, a: &Value) -> Result<Value, Fail> {
    let mut src = Source::open(a)?;
    j.set(|s| s.total = src.size);
    let v = match src.size {
        Some(n) if n < SMALL => {
            let data = src.read(0, n as usize)?;
            upload_small(j, a, data).await?
        }
        _ => upload_session(j, a, &mut src).await?,
    };
    let total = src.size.unwrap_or(0);
    j.set(|s| {
        s.done = total;
        s.total = Some(total);
    });
    let id = text(&v, "id").unwrap_or("").to_owned();
    let sums = if text(&v, "sha256Checksum").or(text(&v, "md5Checksum")).is_none() && !id.is_empty() { sums(j, &id).await } else { v };
    let checked = match expected(&sums) {
        // a pipe cannot be read a second time
        Some((algo, want)) if src.seekable => {
            j.set(|s| (s.step, s.algo) = ("checking", algo));
            let h = digest(&src.file, algo).await?;
            if !h.eq_ignore_ascii_case(want) {
                return Err(mismatch(format!("{} mismatch — upload did not match local file; kept local copy safe", label(algo))));
            }
            Some((algo, h))
        }
        _ => None,
    };
    Ok(json!({ "ok": true, "id": id, "bytes": total, "verified": checked.as_ref().map(|c| c.0), "hash": checked.map(|c| c.1) }))
}

// ---- checksums ------------------------------------------------------------------------------------

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

fn label(algo: &str) -> &'static str {
    if algo == "sha256" { "SHA-256" } else { "MD5" }
}

fn expected(v: &Value) -> Option<(&'static str, &str)> {
    text(v, "sha256Checksum").map(|h| ("sha256", h)).or_else(|| text(v, "md5Checksum").map(|h| ("md5", h)))
}

/// What Drive says the file's checksums are; Null when it cannot be asked now.
async fn sums(j: &Job, id: &str) -> Value {
    let url = api(&format!("files/{}?fields=sha256Checksum,md5Checksum&supportsAllDrives=true", enc(id)));
    match send("GET", &url, &[("authorization", &j.auth())], Bytes::new()).await {
        Ok(mut r) => {
            let ok = r.ok();
            r.json().await.ok().filter(|_| ok).unwrap_or(Value::Null)
        }
        Err(_) => Value::Null,
    }
}

pub(crate) async fn digest(f: &File, algo: &str) -> Result<String, Fail> {
    use md5::Digest;
    let mut sha = ring::digest::Context::new(&ring::digest::SHA256);
    let mut md = md5::Md5::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut at = 0u64;
    loop {
        let n = block_in_place(|| -> std::io::Result<usize> {
            let n = f.read_at(&mut buf, at)?;
            if algo == "sha256" {
                sha.update(&buf[..n]);
            } else {
                md.update(&buf[..n]);
            }
            Ok(n)
        })?;
        if n == 0 {
            break;
        }
        at += n as u64;
        // where a stopped job ends
        tokio::task::yield_now().await;
    }
    Ok(if algo == "sha256" { hex(sha.finish().as_ref()) } else { hex(&md.finalize()) })
}

// ---- download -------------------------------------------------------------------------------------

async fn download(j: &Job, a: &Value) -> Result<Value, Fail> {
    let path = text(a, "path").unwrap_or("").to_owned();
    let id = text(a, "driveId").unwrap_or("").to_owned();
    let part = format!("{path}.part");
    if a.get("mkdir") == Some(&json!(true)) {
        if let Some(d) = std::path::Path::new(&path).parent() {
            std::fs::create_dir_all(d)?;
        }
    }
    let mut have = match std::fs::metadata(&part) {
        Ok(m) => m.len(),
        Err(e) if e.kind() == ErrorKind::NotFound => 0,
        Err(e) => return Err(e.into()),
    };
    let url = api(&format!("files/{}?alt=media&supportsAllDrives=true", enc(&id)));
    let mut r = loop {
        let auth = j.auth();
        let range = format!("bytes={have}-");
        let mut h = vec![("authorization", auth.as_str())];
        if have > 0 {
            h.push(("range", &range));
        }
        let mut r = send("GET", &url, &h, Bytes::new()).await?;
        if r.status == 416 && have > 0 {
            let _ = r.text().await;
            // all of it is here, or more than there is
            let size = r.header("content-range").and_then(|v| v.rsplit('/').next()?.parse::<u64>().ok());
            if size == Some(have) {
                break None;
            }
            std::fs::remove_file(&part)?;
            have = 0;
            continue;
        }
        if !r.ok() {
            let _ = r.text().await;
            return Err(http("Download failed", r.status));
        }
        break Some(r);
    };
    if let Some(r) = &mut r {
        if r.status != 206 {
            have = 0; // the whole file comes again
        }
        let total = r.header("content-length").and_then(|v| v.parse::<u64>().ok()).map(|n| have + n);
        let mut f = File::options().create(true).append(true).open(&part)?;
        if have == 0 {
            f.set_len(0)?;
        }
        j.set(|s| s.total = total);
        j.start_at(have);
        let mut told = Instant::now();
        while let Some(b) = r.next().await? {
            block_in_place(|| f.write_all(&b))?;
            have += b.len() as u64;
            if told.elapsed() >= Duration::from_millis(500) {
                told = Instant::now();
                j.progress(have);
            }
        }
    }
    j.progress(have);
    let v = sums(j, &id).await;
    let mut checked = None;
    if let Some((algo, want)) = expected(&v) {
        j.set(|s| (s.step, s.algo) = ("checking", algo));
        let h = digest(&File::open(&part)?, algo).await?;
        if !h.eq_ignore_ascii_case(want) {
            let _ = std::fs::remove_file(&part);
            return Err(mismatch(format!("Download {} mismatch — corrupted partial file discarded; click Resume to retry", label(algo))));
        }
        checked = Some((algo, h));
    }
    std::fs::rename(&part, &path)?;
    Ok(json!({ "ok": true, "id": id, "bytes": have, "verified": checked.as_ref().map(|c| c.0), "hash": checked.map(|c| c.1) }))
}

// ---- files and folders ----------------------------------------------------------------------------

/// `text` inside the quotes of a Drive search.
fn quoted(text: &str) -> String {
    text.replace('\\', "\\\\").replace('\'', "\\'")
}

/// A request without a job, tried again while Drive is busy.
pub(crate) async fn ask(method: &str, url: &str, token: &str, body: Option<Value>, what: &str) -> Result<Value, Fail> {
    ask_times(4, method, url, token, body, what).await
}

pub(crate) async fn ask_times(times: u32, method: &str, url: &str, token: &str, body: Option<Value>, what: &str) -> Result<Value, Fail> {
    let auth = format!("Bearer {token}");
    let mut h = vec![("authorization", auth.as_str())];
    if body.is_some() {
        h.push(("content-type", "application/json; charset=UTF-8"));
    }
    let body = Bytes::from(body.map(|b| b.to_string()).unwrap_or_default());
    let mut attempt = 0;
    loop {
        let mut r = send(method, url, &h, body.clone()).await?;
        let t = r.text().await?;
        if r.ok() {
            return Ok(serde_json::from_slice(&t).unwrap_or(Value::Null));
        }
        attempt += 1;
        if !(r.status == 429 || r.status >= 500) || attempt >= times {
            let mut e = http(what, r.status);
            if let Some(m) = serde_json::from_slice::<Value>(&t).ok().as_ref().and_then(|v| v["error"]["message"].as_str()) {
                e.message = format!("{}: {m}", e.message);
            }
            return Err(e);
        }
        sleep(Duration::from_millis(400 << attempt)).await;
    }
}

/// `{token, parentId, search?, foldersOnly?, shared?, natural?}`: every match, folders first.
pub(crate) async fn list(a: &Value) -> Result<Value> {
    let token = need(a, "token")?;
    let mut q = match text(a, "search").map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => format!("trashed = false and name contains '{}'", quoted(s)),
        None => format!("'{}' in parents and trashed = false", quoted(text(a, "parentId").unwrap_or("root"))),
    };
    if a.get("foldersOnly") == Some(&json!(true)) {
        q.push_str(&format!(" and mimeType = '{FOLDER_MIME}'"));
    }
    let order = if a.get("natural") == Some(&json!(true)) { "folder,name_natural" } else { "folder,name" };
    let shared = if a.get("shared") == Some(&json!(true)) { "&supportsAllDrives=true&includeItemsFromAllDrives=true" } else { "" };
    let fields = "nextPageToken,files(id,name,mimeType,size,modifiedTime,md5Checksum,sha256Checksum)";
    let url = api(&format!("files?q={}&pageSize=1000&orderBy={}&fields={}{shared}", enc(&q), enc(order), enc(fields)));
    let mut out = Vec::new();
    let mut page = String::new();
    loop {
        let mut v = ask("GET", &format!("{url}{page}"), token, None, "Drive list failed").await?;
        for mut f in v["files"].as_array_mut().map(std::mem::take).unwrap_or_default() {
            f["isFolder"] = json!(f["mimeType"] == FOLDER_MIME);
            f["size"] = json!(f["size"].as_str().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0));
            out.push(f);
        }
        match text(&v, "nextPageToken") {
            Some(t) => page = format!("&pageToken={}", enc(t)),
            None => return Ok(Value::Array(out)),
        }
    }
}

/// `{token, name, parentId, find?}`: makes the folder; with `find`, only when there is none of that name.
pub(crate) async fn folder(a: &Value) -> Result<Value> {
    if a.get("find") == Some(&json!(true)) {
        let q = format!("mimeType = '{FOLDER_MIME}' and name = '{}' and '{}' in parents and trashed = false", quoted(need(a, "name")?), quoted(text(a, "parentId").unwrap_or("root")));
        let v = ask("GET", &api(&format!("files?q={}&fields={}&pageSize=1", enc(&q), enc("files(id,name)"))), need(a, "token")?, None, "Drive list failed").await?;
        if !v["files"][0]["id"].is_null() {
            return Ok(v["files"][0].clone());
        }
    }
    let body = json!({ "name": need(a, "name")?, "mimeType": FOLDER_MIME, "parents": [text(a, "parentId").unwrap_or("root")] });
    Ok(ask("POST", &api("files?fields=id,name&supportsAllDrives=true"), need(a, "token")?, Some(body), "Create folder failed").await?)
}

pub(crate) async fn trash_one(token: &str, id: &str) -> Result<(), Fail> {
    ask("PATCH", &api(&format!("files/{}?supportsAllDrives=true", enc(id))), token, Some(json!({ "trashed": true })), "Trash failed").await.map(|_| ())
}

/// `{token, ids}`: moves them to Trash, eight at a time.
pub(crate) async fn trash(a: &Value) -> Result<Value> {
    let token = need(a, "token")?.to_owned();
    let ids: Vec<String> = a["ids"].as_array().map(|l| l.iter().filter_map(|v| v.as_str().map(Into::into)).collect()).unwrap_or_default();
    let all = ids.len();
    let ok = futures_util::stream::iter(ids.into_iter().map(|id| {
        let token = token.clone();
        async move { trash_one(&token, &id).await.is_ok() }
    }))
    .buffer_unordered(8)
    .filter(|ok| std::future::ready(*ok))
    .count()
    .await;
    Ok(json!({ "trashed": ok, "failed": all - ok }))
}

/// `{paths, md5?}`: the hex digest of each file that can be read.
async fn hashes(a: &Value) -> Result<Value> {
    let algo = if a.get("md5") == Some(&json!(true)) { "md5" } else { "sha256" };
    let paths: Vec<String> = a["paths"].as_array().map(|l| l.iter().filter_map(|v| v.as_str().map(Into::into)).collect()).unwrap_or_default();
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get()).clamp(1, 4);
    let out: Vec<(String, Option<String>)> = futures_util::stream::iter(paths.into_iter().map(|p| {
        crate::runtime().spawn(async move {
            let h = match File::open(&p) {
                Ok(f) => digest(&f, algo).await.ok(),
                Err(_) => None,
            };
            (p, h)
        })
    }))
    .buffer_unordered(cores)
    .filter_map(|r| std::future::ready(r.ok()))
    .collect()
    .await;
    Ok(Value::Object(out.into_iter().filter_map(|(p, h)| Some((p, json!(h?)))).collect::<Map<_, _>>()))
}

pub async fn call(m: &str, a: &Value) -> Result<Value> {
    if let Some(r) = crate::drive_auth::call(m, a).await {
        return r;
    }
    if let Some(r) = crate::drive_sync::call(m, a).await {
        return r;
    }
    if let Some(r) = crate::drive_folder::call(m, a) {
        return r;
    }
    if let Some(r) = crate::drive_mount::call(m, a).await {
        return r;
    }
    if let Some(r) = crate::drive_clock::call(m, a).await {
        return r;
    }
    match m {
        "driveStart" => start(a.clone()),
        "driveWait" => wait(a).await,
        "driveStop" => stop(a).await,
        "driveList" => list(a).await,
        "driveFolder" => folder(a).await,
        "driveTrash" => trash(a).await,
        "driveHash" => hashes(a).await,
        "driveBase" => {
            let b = need(a, "base")?;
            let u = url::Url::parse(b)?;
            if !matches!(u.host_str(), Some("127.0.0.1" | "localhost")) {
                return Err(anyhow!("only a server on this computer"));
            }
            *base().lock().unwrap() = b.trim_end_matches('/').into();
            Ok(Value::Null)
        }
        _ => bail!("unknown Drive method {m}"),
    }
}
