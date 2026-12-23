//! "Share to Xiaomi": sends to and receives from the share app on Xiaomi phones, in its plaintext mode.
//! Both sides speak newline-separated JSON over TCP; the receiver then pulls every file over HTTP from
//! the sender and reports back. The app joins or hosts the hotspot, shows the state and stores the files.
//!
//! Methods (`call`): qrSend and qrReceive start a job, qrWait answers its events, qrSaved answers a
//! "save" event, qrStop ends it. No event ever holds a hotspot password.

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine as _;
use http_body_util::{BodyExt, Empty};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use crate::os::FileExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::sync::{mpsc, watch, Notify};
use tokio::task::{block_in_place, JoinHandle, JoinSet};
use tokio::time::{sleep, timeout};

const NS: &str = "http://www.xiaomi.com/midrop";
/// The Xiaomi app version the protocol was learned from; the other side picks features by it.
const VERSION_CODE: u32 = 34805;
const PORT: u16 = 8181;
const MAX_LINE: usize = 5 * 1024 * 1024;
/// Larger batches use a multi-part list that has not been worked out.
const MAX_FILES: usize = 500;
const PING: Duration = Duration::from_secs(20);
/// How long the receiver may take to accept (it can ask its user first).
const ACCEPT: Duration = Duration::from_secs(120);
/// How long a running transfer may go without a byte served or a word from the receiver.
const STALL: Duration = Duration::from_secs(180);

// ---- small parts ----------------------------------------------------------------------------------

/// Like Android's Uri.encode.
fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"_-!.~'()*".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'%').then(|| b.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok())).flatten();
        out.push(hex.unwrap_or(b[i]));
        i += if hex.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn clip(s: &str) -> String {
    match s.char_indices().nth(400) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_owned(),
    }
}

/// A sender's file name, without folders or names the file system would refuse.
fn safe_name(n: &str) -> String {
    let s: String = n.chars().map(|c| if matches!(c, '/' | '\\' | '\0') { '_' } else { c }).collect();
    let s = s.trim();
    if matches!(s, "" | "." | "..") {
        return "file".into();
    }
    // the end holds the extension
    let skip = s.chars().count().saturating_sub(200);
    s.chars().skip(skip).collect()
}

fn b64(s: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(s)
}

fn random() -> u64 {
    let mut b = [0u8; 8];
    let _ = ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut b);
    u64::from_le_bytes(b)
}

fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

/// Sends this socket over one network of the phone (the joined hotspot), not the default one.
#[cfg(target_os = "android")]
fn use_network(s: &TcpSocket, network: u64) -> std::io::Result<()> {
    #[link(name = "android")]
    extern "C" {
        fn android_setsocknetwork(network: u64, fd: libc::c_int) -> libc::c_int;
    }
    // SAFETY: a plain call on a descriptor that is open for its whole length.
    match unsafe { android_setsocknetwork(network, std::os::fd::AsRawFd::as_raw_fd(s)) } {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    }
}

#[cfg(not(target_os = "android"))]
fn use_network(_: &TcpSocket, _: u64) -> std::io::Result<()> {
    Ok(())
}

// ---- jobs -----------------------------------------------------------------------------------------

struct Job {
    events: Mutex<Vec<Value>>,
    news: Notify,
    stop: watch::Sender<bool>,
    task: Mutex<Option<JoinHandle<()>>>,
    /// The app's answers to "save" events.
    saved: mpsc::UnboundedSender<Option<String>>,
    answers: tokio::sync::Mutex<mpsc::UnboundedReceiver<Option<String>>>,
}

impl Job {
    fn new() -> Arc<Job> {
        let (saved, answers) = mpsc::unbounded_channel();
        Arc::new(Job { events: Default::default(), news: Notify::new(), stop: watch::Sender::new(false), task: Default::default(), saved, answers: tokio::sync::Mutex::new(answers) })
    }

    fn tell(&self, v: Value) {
        let mut all = self.events.lock().unwrap();
        // only the newest progress matters to an app that was slow to ask
        if v["type"] == "progress" && all.last().is_some_and(|l| l["type"] == "progress") {
            all.pop();
        }
        all.push(v);
        drop(all);
        self.news.notify_one();
    }

    fn log(&self, line: impl Into<String>) {
        self.tell(json!({ "type": "log", "text": line.into() }));
    }

    fn status(&self, line: String) {
        self.tell(json!({ "type": "status", "text": line }));
    }

    async fn stopped(&self) {
        let _ = self.stop.subscribe().wait_for(|s| *s).await;
    }
}

fn jobs() -> &'static Mutex<HashMap<u64, Arc<Job>>> {
    static J: OnceLock<Mutex<HashMap<u64, Arc<Job>>>> = OnceLock::new();
    J.get_or_init(Default::default)
}

fn add(job: &Arc<Job>, run: impl std::future::Future<Output = ()> + Send + 'static) -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    jobs().lock().unwrap().insert(id, job.clone());
    *job.task.lock().unwrap() = Some(crate::runtime().spawn(run));
    id
}

fn job(a: &Value) -> Result<(u64, Arc<Job>)> {
    let id = a.get("id").and_then(Value::as_u64).context("missing id")?;
    Ok((id, jobs().lock().unwrap().get(&id).cloned().context("this share has ended")?))
}

// ---- the JSON lines -------------------------------------------------------------------------------

struct Lines<R> {
    rd: BufReader<R>,
    buf: Vec<u8>,
}

impl<R: AsyncRead + Unpin> Lines<R> {
    fn new(r: R) -> Self {
        Lines { rd: BufReader::new(r), buf: Vec::new() }
    }

    /// The next line that is not empty; None at the end. Nothing is lost when this is dropped early.
    async fn next(&mut self) -> std::io::Result<Option<String>> {
        loop {
            let have = self.rd.fill_buf().await?;
            if have.is_empty() {
                return Ok(None);
            }
            let end = have.iter().position(|b| *b == b'\n');
            let n = end.unwrap_or(have.len());
            if self.buf.len() + n > MAX_LINE {
                return Err(std::io::Error::other("a line longer than 5 MiB"));
            }
            self.buf.extend_from_slice(&have[..n]);
            self.rd.consume(n + end.is_some() as usize);
            if end.is_some() {
                let line = String::from_utf8_lossy(&std::mem::take(&mut self.buf)).trim().to_owned();
                if !line.is_empty() {
                    return Ok(Some(line));
                }
            }
        }
    }
}

struct Writer<W> {
    out: tokio::sync::Mutex<W>,
    at: Mutex<Instant>,
    pings: AtomicU64,
    id: String,
    model: String,
}

impl<W: AsyncWrite + Unpin> Writer<W> {
    fn new(out: W, id: String, model: String) -> Self {
        Writer { out: tokio::sync::Mutex::new(out), at: Mutex::new(Instant::now()), pings: AtomicU64::new(0), id, model }
    }

    async fn write(&self, v: Value) -> std::io::Result<()> {
        let mut out = self.out.lock().await;
        timeout(Duration::from_secs(30), out.write_all(format!("{v}\n").as_bytes())).await.map_err(|_| std::io::Error::other("the other phone stopped reading"))??;
        *self.at.lock().unwrap() = Instant::now();
        Ok(())
    }

    async fn iq(&self, action: &str, param: &str) -> std::io::Result<()> {
        let iq = json!({ "type": "set", "id": self.id, "xmlns": NS, "action": action, "param": encode(param), "from": self.model, "profile": -1, "versionCode": VERSION_CODE });
        self.write(json!({ "iq": iq })).await
    }

    async fn message(&self, kind: &str, value: &str) -> std::io::Result<()> {
        self.write(json!({ "message": { "id": "0", "body": json!({ "status": kind, "value": value }).to_string() } })).await
    }

    /// A ping when nothing was written for a while.
    async fn keep(&self) -> std::io::Result<()> {
        if self.at.lock().unwrap().elapsed() < PING {
            return Ok(());
        }
        let n = self.pings.fetch_add(1, Ordering::Relaxed) + 1;
        self.write(json!({ "ping": { "type": "ping", "id": n.to_string() } })).await
    }

    /// Answers a ping; whether `v` was one (or an answer to ours).
    async fn pong(&self, v: &Value) -> std::io::Result<bool> {
        let Some(p) = v.get("ping").filter(|p| p.is_object()) else { return Ok(false) };
        if p["type"] == "ping" {
            self.write(json!({ "ping": { "type": "pong", "id": p.get("id").cloned().unwrap_or(json!("0")) } })).await?;
        }
        Ok(true)
    }
}

// ---- sending --------------------------------------------------------------------------------------

struct Item {
    file: File,
    name: String,
    size: u64,
    kind: &'static str,
}

/// The Xiaomi app's file kinds; APKs go as plain files since its ApkFile kind expects app details.
fn kind(mime: &str) -> &'static str {
    match mime.split('/').next() {
        Some("image") => "PhotoFile",
        Some("audio") => "MusicFile",
        Some("video") => "VideoFile",
        _ => "File",
    }
}

fn items(a: &Value) -> Result<Vec<Item>> {
    let list = a["files"].as_array().context("nothing to send")?;
    // the app gave up every descriptor: all are owned (and closed) from here on
    list.iter()
        .map(|f| {
            let file = match f.get("fd").and_then(Value::as_i64) {
                // SAFETY: the app detached this descriptor and gave it to us.
                Some(fd) => unsafe { crate::os::from_fd(fd) }?,
                None => File::open(text(f, "path")).with_context(|| format!("cannot open {}", text(f, "name")))?,
            };
            let size = f["size"].as_u64().unwrap_or(0);
            Ok(Item { file, name: text(f, "name").into(), size, kind: kind(text(f, "mime")) })
        })
        .collect::<Vec<Result<Item>>>()
        .into_iter()
        .collect()
}

/// The files of one send, as the receiver fetches them.
struct Shelf {
    items: Vec<(String, Item)>,
    served: Mutex<(Vec<u64>, Instant, Instant)>, // bytes per file, last activity, last progress told
    total: u64,
    job: Arc<Job>,
}

impl Shelf {
    fn sent(&self, i: usize, bytes: u64) {
        let mut s = self.served.lock().unwrap();
        s.0[i] = bytes;
        s.1 = Instant::now();
        if s.2.elapsed() >= Duration::from_millis(500) || bytes == self.items[i].1.size {
            s.2 = Instant::now();
            self.job.tell(json!({ "type": "progress", "done": s.0.iter().sum::<u64>(), "total": self.total }));
        }
    }

    async fn serve(self: Arc<Self>, l: TcpListener) {
        // dropped with this task: a stopped send serves nothing more
        let mut open = JoinSet::new();
        loop {
            tokio::select! {
                c = l.accept() => match c {
                    Ok((s, _)) => {
                        let me = self.clone();
                        open.spawn(async move {
                            if let Err(e) = me.connection(s).await {
                                me.job.log(format!("http: {e}"));
                            }
                        });
                    }
                    Err(_) => sleep(Duration::from_millis(100)).await,
                },
                Some(_) = open.join_next() => {}
            }
        }
    }

    async fn connection(&self, s: TcpStream) -> std::io::Result<()> {
        let peer = s.peer_addr()?.ip();
        let (rd, mut out) = s.into_split();
        let mut rd = BufReader::new(rd);
        loop {
            let mut head = Vec::new();
            loop {
                let mut line = Vec::new();
                let n = match timeout(Duration::from_secs(60), tokio::io::AsyncReadExt::take(&mut rd, 16 * 1024).read_until(b'\n', &mut line)).await {
                    Ok(n) => n?,
                    Err(_) => return Ok(()), // the receiver went quiet
                };
                if n == 0 {
                    return Ok(());
                }
                let line = String::from_utf8_lossy(&line).trim_end().to_owned();
                if line.is_empty() {
                    break;
                }
                head.push(line);
                if head.len() > 100 {
                    return Err(std::io::Error::other("request head too large"));
                }
            }
            let Some(first) = head.first() else { continue };
            self.job.log(format!("http {peer}: {first}"));
            for h in &head[1..] {
                self.job.log(format!("  {h}"));
            }
            let header = |name: &str| head[1..].iter().find_map(|l| l.split_once(':').filter(|(k, _)| k.trim().eq_ignore_ascii_case(name)).map(|(_, v)| v.trim()));
            let mut req = first.split(' ');
            let (method, path) = (req.next().unwrap_or(""), req.next().unwrap_or(""));
            if req.next().is_none() || !matches!(method, "GET" | "HEAD") {
                return out.write_all(b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\n\r\n").await;
            }
            let path = path.split('?').next().unwrap_or("");
            let Some(i) = self.items.iter().position(|(p, _)| p == path || *p == decode(path)) else {
                out.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n").await?;
                continue;
            };
            let size = self.items[i].1.size;
            // the Xiaomi app always asks for "bytes=<have>-" and gets a 206, also from 0 (resume support)
            let asked = header("range").and_then(|r| r.strip_prefix("bytes=")?.split_once('-')?.0.trim().parse::<u64>().ok());
            let from = asked.unwrap_or(0);
            if if size > 0 { from >= size } else { from > 0 } {
                out.write_all(format!("HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{size}\r\nContent-Length: 0\r\n\r\n").as_bytes()).await?;
                continue;
            }
            let ranged = asked.is_some() && size > 0;
            let mut h = format!(
                "HTTP/1.1 {}\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nETag: \"{i:x}-{size:x}\"\r\n",
                if ranged { "206 Partial Content" } else { "200 OK" },
                size - from
            );
            if ranged {
                h.push_str(&format!("Content-Range: bytes {from}-{}/{size}\r\n", size - 1));
            }
            h.push_str("Connection: keep-alive\r\n\r\n");
            out.write_all(h.as_bytes()).await?;
            if method == "GET" {
                let mut buf = vec![0u8; 256 * 1024];
                let mut at = from;
                while at < size {
                    let want = buf.len().min((size - at) as usize);
                    let n = block_in_place(|| self.items[i].1.file.read_at(&mut buf[..want], at))?;
                    if n == 0 {
                        return Err(std::io::Error::other(format!("{} became shorter", self.items[i].1.name)));
                    }
                    out.write_all(&buf[..n]).await?;
                    at += n as u64;
                    self.sent(i, at);
                }
            }
            if header("connection").is_some_and(|v| v.eq_ignore_ascii_case("close")) {
                return Ok(());
            }
        }
    }
}

async fn reach(j: &Job, a: &Value, to: SocketAddr, own: Option<IpAddr>, name: &str) -> Result<TcpStream> {
    let mut last = String::new();
    for i in 1..=5 {
        let go = async {
            let s = TcpSocket::new_v4()?;
            if let Some(n) = a.get("network").and_then(Value::as_i64) {
                use_network(&s, n as u64)?;
            }
            // the receiver fetches the files from this connection's source address, which must be the
            // address the files are served on
            if let Some(ip) = own {
                s.bind(SocketAddr::new(ip, 0))?;
            }
            timeout(Duration::from_secs(10), s.connect(to)).await.map_err(|_| std::io::Error::other("no answer"))?
        };
        match go.await {
            Ok(s) => {
                let _ = s.set_nodelay(true);
                let _ = socket2::SockRef::from(&s).set_keepalive(true);
                j.log(format!("Connected to {to} from {}", s.local_addr()?.ip()));
                return Ok(s);
            }
            Err(e) => {
                last = e.to_string();
                j.log(format!("Connect try {i}: {last}"));
            }
        }
        if i < 5 {
            sleep(Duration::from_secs(1)).await;
        }
    }
    bail!("could not reach {name} at {to} ({last})")
}

async fn send(j: Arc<Job>, a: Value, items: Vec<Item>) -> Result<()> {
    let name = text(&a, "name").to_owned();
    let to: SocketAddr = format!("{}:{}", text(&a, "ip"), a["port"]).parse().map_err(|_| anyhow!("a wrong address in the code"))?;
    let own: Option<IpAddr> = text(&a, "self").parse().ok();
    let l = TcpListener::bind((own.unwrap_or(Ipv4Addr::UNSPECIFIED.into()), 0)).await?;
    let port = l.local_addr()?.port();
    let tag = random() as u32 >> 1;
    // the receiver splits the uri at its first slash, so the id must not contain one
    let items: Vec<(String, Item)> = items.into_iter().enumerate().map(|(i, it)| (format!("/{:x}-{:x}-{tag:x}", i + 1, it.size), it)).collect();
    let list: Vec<Value> = items
        .iter()
        .map(|(path, it)| json!({ "name": it.name, "type": it.kind, "sze": it.size, "uri": format!(":{port}{path}"), "preview": "", "file_path": format!("/storage/emulated/0/Download/{}", it.name) }))
        .collect();
    let count = items.len();
    let total = items.iter().map(|i| i.1.size).sum();
    let shelf = Arc::new(Shelf { served: Mutex::new((vec![0; count], Instant::now(), Instant::now())), items, total, job: j.clone() });
    let mut serving = JoinSet::new();
    serving.spawn(shelf.clone().serve(l));
    let sock = tokio::select! {
        s = reach(&j, &a, to, own, &name) => s?,
        _ = j.stopped() => bail!("stopped"),
    };
    let (rd, wr) = sock.into_split();
    let mut lines = Lines::new(rd);
    let w = Writer::new(wr, format!("{:08x}", random() as u32), text(&a, "model").into());
    w.iq("send_files2", &json!({ "list": list }).to_string()).await?;
    j.log(format!("> iq send_files2 ({count} files)"));
    j.status(format!("Waiting for {name} to accept…"));
    let mut accepted = false;
    // the receiver has nothing more to be told
    let mut over = false;
    let r = watch_receiver(&j, &shelf, &w, &mut lines, &name, &mut accepted, &mut over).await;
    if accepted && !over {
        let _ = w.iq("cancel_sending", "").await;
    }
    r
}

async fn watch_receiver(j: &Job, shelf: &Shelf, w: &Writer<OwnedWriteHalf>, lines: &mut Lines<OwnedReadHalf>, name: &str, accepted: &mut bool, over: &mut bool) -> Result<()> {
    let count = shelf.items.len();
    let began = Instant::now();
    shelf.served.lock().unwrap().1 = began;
    let mut done = 0;
    loop {
        let line = tokio::select! {
            l = lines.next() => l,
            _ = j.stopped() => bail!("stopped"),
            _ = sleep(Duration::from_secs(1)) => {
                w.keep().await?;
                if !*accepted && began.elapsed() > ACCEPT {
                    bail!("{name} did not accept in time");
                }
                if *accepted && shelf.served.lock().unwrap().1.elapsed() > STALL {
                    bail!("the transfer stalled");
                }
                continue;
            }
        };
        let text_line = match line {
            Ok(Some(l)) => l,
            // some versions hang up instead of saying that everything arrived
            _ if done >= count => {
                *over = true;
                return Ok(());
            }
            Ok(None) => {
                *over = true;
                bail!("{name} closed the connection");
            }
            Err(e) => {
                *over = true;
                bail!("{name} closed the connection ({e})");
            }
        };
        let Ok(v) = serde_json::from_str::<Value>(&text_line) else {
            j.log(format!("< {} (not understood)", clip(&text_line)));
            continue;
        };
        if w.pong(&v).await? {
            continue;
        }
        shelf.served.lock().unwrap().1 = Instant::now();
        if v["iq"].is_object() {
            j.log(format!("< iq {} {}", text(&v["iq"], "action"), clip(&decode(text(&v["iq"], "param")))));
            continue;
        }
        j.log(format!("< {}", clip(&text_line)));
        let body: Value = serde_json::from_str(text(&v["message"], "body")).unwrap_or(Value::Null);
        let end = |over: &mut bool, why: String| {
            *over = true;
            Err(anyhow!(why))
        };
        match (text(&body, "status"), text(&body, "value")) {
            ("ReceptionStatus", "Accept") | ("DownloadStatus", "Downloading") => {
                if !*accepted {
                    *accepted = true;
                    j.tell(json!({ "type": "accepted" }));
                    j.status(format!("Sending to {name}…"));
                }
            }
            ("ReceptionStatus", "Reject") => return end(over, format!("{name} declined")),
            ("ReceptionStatus", "RejectKickOff") => return end(over, format!("{name} is already receiving from another phone")),
            ("ReceptionStatus", "InsufficientStorage") => return end(over, format!("{name} does not have enough free space")),
            ("DownloadStatus", "DownloadPerFileFinished") => {
                done += 1;
                j.log(format!("Xiaomi phone: {done} of {count} received"));
            }
            ("DownloadStatus", "DownloadFinished") => {
                *over = true;
                return Ok(());
            }
            ("DownloadStatus", "DownloadFailed") => return end(over, format!("{name} could not download the files")),
            ("DownloadStatus", "DownloadCancelled") => return end(over, format!("cancelled on {name}")),
            _ => {}
        }
    }
}

// ---- receiving ------------------------------------------------------------------------------------

/// Waits until the flag is set.
async fn on(flag: &mut watch::Receiver<bool>) {
    let _ = flag.wait_for(|f| *f).await;
}

struct Receiver {
    job: Arc<Job>,
    id: String,
    model: String,
    tmp: PathBuf,
}

/// One sender's control connection.
struct Peer {
    addr: IpAddr,
    w: Writer<OwnedWriteHalf>,
    /// Its batch has ended, or it is gone: another phone may send.
    over: AtomicBool,
    gone: watch::Sender<bool>,
    cancel: watch::Sender<bool>,
    busy: AtomicBool,
    from: Mutex<String>,
}

struct Offer {
    name: String,
    uri: String,
    size: u64,
}

impl Receiver {
    async fn serve(self: Arc<Self>, l: TcpListener) {
        let mut current: Option<Arc<Peer>> = None;
        let mut open = JoinSet::new();
        loop {
            let (s, addr) = tokio::select! {
                c = l.accept() => match c {
                    Ok(c) => c,
                    Err(e) => {
                        self.job.log(format!("accept: {e}"));
                        sleep(Duration::from_millis(200)).await;
                        continue;
                    }
                },
                Some(_) = open.join_next() => continue,
            };
            let _ = s.set_nodelay(true);
            let _ = socket2::SockRef::from(&s).set_keepalive(true);
            let (rd, wr) = s.into_split();
            let peer = Arc::new(Peer {
                addr: addr.ip(),
                w: Writer::new(wr, self.id.clone(), self.model.clone()),
                over: AtomicBool::new(false),
                gone: watch::Sender::new(false),
                cancel: watch::Sender::new(false),
                busy: AtomicBool::new(false),
                from: Mutex::new("Xiaomi phone".into()),
            });
            if let Some(p) = &current {
                if !p.over.load(Ordering::SeqCst) && p.addr != addr.ip() {
                    self.job.log(format!("Turned away {} (already receiving)", addr.ip()));
                    let _ = peer.w.message("ReceptionStatus", "RejectKickOff").await;
                    continue;
                }
                p.gone.send_replace(true);
            }
            current = Some(peer.clone());
            let me = self.clone();
            open.spawn(async move { me.talk(peer, Lines::new(rd)).await });
        }
    }

    async fn talk(self: Arc<Self>, p: Arc<Peer>, mut lines: Lines<OwnedReadHalf>) {
        self.job.log(format!("Connected: {}", p.addr));
        let mut gone = p.gone.subscribe();
        // ends with this connection
        let mut pull = JoinSet::new();
        let why = loop {
            let r = tokio::select! {
                l = lines.next() => match l {
                    Ok(Some(l)) => self.line(&p, &l, &mut pull).await,
                    Ok(None) => break String::new(),
                    Err(e) => break e.to_string(),
                },
                _ = on(&mut gone) => break String::new(),
                _ = sleep(Duration::from_secs(5)) => p.w.keep().await,
                Some(_) = pull.join_next() => Ok(()),
            };
            if let Err(e) = r {
                break e.to_string();
            }
        };
        self.job.log(format!("Disconnected: {}{}", p.addr, if why.is_empty() { String::new() } else { format!(" ({why})") }));
        p.cancel.send_replace(true);
        while pull.join_next().await.is_some() {}
        p.over.store(true, Ordering::SeqCst);
    }

    async fn line(self: &Arc<Self>, p: &Arc<Peer>, line: &str, pull: &mut JoinSet<()>) -> std::io::Result<()> {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            self.job.log(format!("< (not JSON, {} characters)", line.len()));
            return Ok(());
        };
        if p.w.pong(&v).await? {
            return Ok(());
        }
        if let Some(m) = v.get("message") {
            self.job.log(format!("< message {}", clip(text(m, "body"))));
            return Ok(());
        }
        let Some(iq) = v.get("iq") else {
            self.job.log(format!("< {}", clip(line)));
            return Ok(());
        };
        let (action, param) = (text(iq, "action"), decode(text(iq, "param")));
        if !text(iq, "from").is_empty() {
            *p.from.lock().unwrap() = text(iq, "from").into();
        }
        self.job.log(format!("< iq {action} {}", clip(&param)));
        match action {
            "send_files2" | "send_files" => {
                if p.busy.load(Ordering::SeqCst) {
                    self.job.log("A second list while one is downloading; ignored");
                    return Ok(());
                }
                let list: Option<Vec<Offer>> = serde_json::from_str::<Value>(&param).ok().and_then(|v| {
                    let one = |f: &Value| Offer {
                        name: safe_name(f.get("name").and_then(Value::as_str).unwrap_or("file")),
                        uri: text(f, "uri").into(),
                        size: f["sze"].as_u64().or_else(|| f["sze"].as_str()?.parse().ok()).unwrap_or(0),
                    };
                    Some(v.get("list")?.as_array()?.iter().map(one).collect())
                });
                let Some(list) = list else {
                    p.w.message("ReceptionStatus", "Reject").await?;
                    self.job.tell(json!({ "type": "finished", "ok": false, "why": "could not read the file list" }));
                    return Ok(());
                };
                if list.is_empty() {
                    return Ok(());
                }
                p.w.message("ReceptionStatus", "Accept").await?;
                p.w.message("DownloadStatus", "Downloading").await?;
                let from = p.from.lock().unwrap().clone();
                self.job.tell(json!({ "type": "offered", "from": from, "files": list.iter().map(|f| json!({ "name": f.name, "size": f.size })).collect::<Vec<_>>() }));
                self.job.status(format!("Receiving from {from}…"));
                p.busy.store(true, Ordering::SeqCst);
                p.cancel.send_replace(false);
                let (me, p) = (self.clone(), p.clone());
                pull.spawn(async move { me.batch(p, list).await });
                Ok(())
            }
            "cancel_sending" => {
                p.cancel.send_replace(true);
                Ok(())
            }
            // the Xiaomi app offering its own APK, or echoing progress: nothing to do
            "send_apk_list" | "downloaded_per_file" => Ok(()),
            _ => p.w.iq("unknown_action_ack", action).await,
        }
    }

    async fn batch(&self, p: Arc<Peer>, list: Vec<Offer>) {
        let mut cancel = p.cancel.subscribe();
        let r = tokio::select! {
            r = self.pull_all(&p, &list) => r,
            _ = on(&mut cancel) => Err(anyhow!("cancelled")),
        };
        for i in 0..list.len() {
            let _ = std::fs::remove_file(self.part(i));
        }
        let stop = *p.cancel.borrow();
        let value = if r.is_ok() { "DownloadFinished" } else if stop { "DownloadCancelled" } else { "DownloadFailed" };
        let _ = p.w.message("DownloadStatus", value).await;
        p.over.store(true, Ordering::SeqCst);
        p.busy.store(false, Ordering::SeqCst);
        self.job.tell(json!({ "type": "finished", "ok": r.is_ok(), "why": r.err().map(|e| e.to_string()).unwrap_or_default() }));
    }

    fn part(&self, i: usize) -> PathBuf {
        self.tmp.join(format!("part-{}-{i}", self.id))
    }

    async fn pull_all(&self, p: &Peer, list: &[Offer]) -> Result<()> {
        std::fs::create_dir_all(&self.tmp).with_context(|| format!("cannot prepare {}", self.tmp.display()))?;
        let total: u64 = list.iter().map(|f| f.size).sum();
        let mut before = 0;
        for (i, f) in list.iter().enumerate() {
            let part = self.part(i);
            let (port, path) = target(&f.uri)?;
            self.pull(p, port, &path, &part, f.size, before, total).await?;
            {
                let mut answers = self.job.answers.lock().await;
                while answers.try_recv().is_ok() {}
                self.job.tell(json!({ "type": "save", "index": i, "name": f.name, "path": part.to_string_lossy() }));
                match timeout(Duration::from_secs(600), answers.recv()).await {
                    Ok(Some(None)) => {}
                    Ok(Some(Some(e))) => bail!(e),
                    _ => bail!("the file could not be saved"),
                }
            }
            before += f.size;
            self.job.tell(json!({ "type": "progress", "done": before, "total": total }));
            p.w.message("DownloadStatus", "DownloadPerFileFinished").await?;
            let id = f.uri.rsplit('/').next().unwrap_or("");
            p.w.iq("downloaded_per_file", &json!({ "file_id": id }).to_string()).await?;
        }
        Ok(())
    }

    /// Downloads into `part`, resuming with a Range request after a dropped connection.
    async fn pull(&self, p: &Peer, port: u16, path: &str, part: &PathBuf, size: u64, before: u64, total: u64) -> Result<()> {
        let mut last = anyhow!("download failed");
        for attempt in 1..=4 {
            let have = std::fs::metadata(part).map_or(0, |m| m.len());
            if size > 0 && have >= size {
                return Ok(());
            }
            match self.pull_once(p, port, path, part, have, before, total).await {
                Ok(got) if size == 0 || got >= size => return Ok(()),
                Ok(_) => last = anyhow!("the download stopped early"),
                Err(e) => {
                    self.job.log(format!("http try {attempt}: {e}"));
                    last = e;
                }
            }
        }
        Err(last)
    }

    async fn pull_once(&self, p: &Peer, port: u16, path: &str, part: &PathBuf, mut have: u64, before: u64, total: u64) -> Result<u64> {
        const QUIET: Duration = Duration::from_secs(30);
        let s = timeout(QUIET, TcpStream::connect((p.addr, port))).await.context("no answer")??;
        // as the phones' own app writes them: a simple server may compare header names exactly
        let (mut c, driver) = hyper::client::conn::http1::Builder::new()
            .title_case_headers(true)
            .ignore_invalid_headers_in_responses(true)
            .handshake::<_, Empty<bytes::Bytes>>(hyper_util::rt::TokioIo::new(s))
            .await?;
        let mut driving = JoinSet::new();
        driving.spawn(driver);
        let req = hyper::Request::get(path)
            .header("host", format!("{}:{port}", p.addr))
            .header("range", format!("bytes={have}-"))
            .header("accept-encoding", "identity")
            .header("connection", "close")
            .body(Empty::new())?;
        let r = timeout(QUIET, c.send_request(req)).await.context("no answer")??;
        let code = r.status().as_u16();
        if code != 200 && code != 206 {
            bail!("the sender answered HTTP {code}");
        }
        if code == 200 {
            have = 0; // the whole file again
        }
        let mut f = crate::os::part_file(part, have)?;
        let mut body = r.into_body();
        let mut told = Instant::now();
        while let Some(frame) = timeout(QUIET, body.frame()).await.context("the sender went quiet")? {
            if let Ok(b) = frame?.into_data() {
                block_in_place(|| f.write_all(&b))?;
                have += b.len() as u64;
                if told.elapsed() >= Duration::from_millis(300) {
                    told = Instant::now();
                    self.job.tell(json!({ "type": "progress", "done": before + have, "total": total }));
                }
            }
        }
        Ok(have)
    }
}

/// The file's port and path on the sender: its uri is ":port/id" (or a path or a full URL). Only the
/// sender's own address is ever fetched, whatever host a URL names.
fn target(uri: &str) -> Result<(u16, String)> {
    let wrong = || anyhow!("unknown file address {}", clip(uri));
    let (port, path) = if let Some(rest) = uri.strip_prefix("http://") {
        let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
        (host.rsplit_once(':').map_or("80", |h| h.1), path)
    } else if let Some(rest) = uri.strip_prefix(':') {
        rest.split_at(rest.find('/').unwrap_or(rest.len()))
    } else if uri.starts_with('/') {
        ("80", uri)
    } else {
        return Err(wrong());
    };
    let port = port.parse::<u16>().ok().filter(|p| *p > 0).ok_or_else(wrong)?;
    if path.contains(|c: char| c.is_whitespace() || c.is_control()) {
        return Err(wrong());
    }
    Ok((port, if path.is_empty() { "/".into() } else { path.into() }))
}

async fn receive(a: &Value) -> Result<Value> {
    let ip: IpAddr = text(a, "ip").parse().context("no address")?;
    let bind = |port| {
        let s = TcpSocket::new_v4()?;
        #[cfg(unix)] // on Windows this would share the port with another program
        s.set_reuseaddr(true)?;
        s.bind(SocketAddr::new(ip, port))?;
        s.listen(4)
    };
    let l: TcpListener = bind(PORT).or_else(|_: std::io::Error| bind(0))?;
    let id = (random() % 900_000_000 + 100_000_000).to_string();
    // what the Xiaomi app's scanner reads. It holds the hotspot password, so it goes only into the QR picture
    let ap = json!({ "ss": text(a, "ssid"), "pd": text(a, "psk"), "ip": text(a, "ip"), "pt": l.local_addr()?.port() });
    let qr = json!({ "nm": text(a, "name"), "id": id, "ic": 1, "ap": b64(&ap.to_string()), "sa": 0, "rq": 0, "vs": VERSION_CODE });
    let job = Job::new();
    let r = Arc::new(Receiver { job: job.clone(), id, model: text(a, "model").into(), tmp: text(a, "tmp").into() });
    let n = add(&job, async move {
        let j = r.job.clone();
        tokio::select! {
            _ = r.serve(l) => {}
            _ = j.stopped() => {}
        }
    });
    Ok(json!({ "id": n, "qr": b64(&qr.to_string()) }))
}

fn start_send(a: Value) -> Result<Value> {
    let files = items(&a)?;
    if files.is_empty() {
        bail!("nothing to send");
    }
    if files.len() > MAX_FILES {
        bail!("Xiaomi phones take at most {MAX_FILES} files at once");
    }
    let job = Job::new();
    let j = job.clone();
    Ok(json!(add(&job, async move {
        let r = send(j.clone(), a, files).await;
        j.tell(json!({ "type": "finished", "ok": r.is_ok(), "why": r.err().map(|e| e.to_string()).unwrap_or_default() }));
    })))
}

pub async fn call(m: &str, a: &Value) -> Result<Value> {
    match m {
        "qrSend" => start_send(a.clone()),
        "qrReceive" => receive(a).await,
        // the events since the last call, after `ms` at the latest
        "qrWait" => {
            let (_, j) = job(a)?;
            if j.events.lock().unwrap().is_empty() {
                let _ = timeout(Duration::from_millis(a.get("ms").and_then(Value::as_u64).unwrap_or(1000)), j.news.notified()).await;
            }
            let all = std::mem::take(&mut *j.events.lock().unwrap());
            Ok(Value::Array(all))
        }
        "qrSaved" => {
            let _ = job(a)?.1.saved.send(a.get("error").and_then(Value::as_str).map(Into::into));
            Ok(Value::Null)
        }
        "qrStop" => {
            let Ok((id, j)) = job(a) else { return Ok(Value::Null) };
            jobs().lock().unwrap().remove(&id);
            j.stop.send_replace(true);
            let task = j.task.lock().unwrap().take();
            if let Some(mut t) = task {
                // a send still tells the receiver that it was cancelled
                if timeout(Duration::from_secs(2), &mut t).await.is_err() {
                    t.abort();
                }
            }
            Ok(Value::Null)
        }
        _ => bail!("unknown share method {m}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_parts() {
        assert_eq!(encode("a b/ü'(1)"), "a%20b%2F%C3%BC'(1)");
        assert_eq!(decode("a%20b%2F%C3%BC%zz%"), "a b/ü%zz%");
        assert_eq!(safe_name("../a\\b"), ".._a_b");
        assert_eq!(safe_name(" .. "), "file");
        assert_eq!(target(":4000/1-2").unwrap(), (4000, "/1-2".into()));
        assert_eq!(target("http://10.0.0.9:81/x").unwrap(), (81, "/x".into()));
        assert_eq!(target("http://evil/x").unwrap(), (80, "/x".into()));
        assert!(target("ftp://x").is_err() && target(":0/x").is_err() && target(":80/a b").is_err());
    }

    async fn events(id: &Value, all: &mut Vec<Value>, dir: Option<&std::path::Path>) -> bool {
        for e in call("qrWait", &json!({ "id": id, "ms": 200 })).await.unwrap().as_array().unwrap() {
            if e["type"] == "save" {
                let to = dir.unwrap().join(format!("got-{}", e["name"].as_str().unwrap()));
                std::fs::rename(e["path"].as_str().unwrap(), to).unwrap();
                call("qrSaved", &json!({ "id": id })).await.unwrap();
            }
            all.push(e.clone());
        }
        all.iter().any(|e| e["type"] == "finished")
    }

    #[test]
    fn both_sides() {
        crate::runtime().block_on(async {
            crate::runtime().spawn(run_both()).await.unwrap();
        });
    }

    async fn run_both() {
        let dir = std::env::temp_dir().join(format!("mdrop-qr-{:x}", random()));
        std::fs::create_dir_all(&dir).unwrap();
        let big: Vec<u8> = (0..3_000_000u32).map(|i| (i * 7 % 251) as u8).collect();
        std::fs::write(dir.join("a"), &big).unwrap();
        std::fs::write(dir.join("b"), b"").unwrap();
        let r = call("qrReceive", &json!({ "name": "PC", "ssid": "net", "psk": "pw/1", "ip": "127.0.0.1", "tmp": dir.join("tmp"), "model": "M" })).await.unwrap();
        let un = |s: &str| serde_json::from_slice::<Value>(&base64::engine::general_purpose::STANDARD.decode(s).unwrap()).unwrap();
        let qr = un(r["qr"].as_str().unwrap());
        let ap = un(qr["ap"].as_str().unwrap());
        assert_eq!((ap["ss"].as_str(), ap["pd"].as_str(), qr["vs"].as_u64()), (Some("net"), Some("pw/1"), Some(34805)));
        let send = |files: Value| json!({ "ip": "127.0.0.1", "port": ap["pt"], "name": "Mi", "self": "127.0.0.1", "model": "N", "files": files });
        // twice: the code still works for another send
        for _ in 0..2 {
            let files = json!([{ "name": "ü 1.jpg", "size": big.len(), "mime": "image/jpeg", "path": dir.join("a") }, { "name": "b", "size": 0, "mime": "text/plain", "path": dir.join("b") }]);
            let s = call("qrSend", &send(files)).await.unwrap();
            let (mut se, mut re) = (vec![], vec![]);
            let (mut sd, mut rd) = (false, false);
            let t = Instant::now();
            while !(sd && rd) && t.elapsed() < Duration::from_secs(20) {
                rd = events(&r["id"], &mut re, Some(&dir)).await;
                sd = events(&s, &mut se, None).await;
            }
            let last = |l: &[Value]| l.iter().rfind(|e| e["type"] == "finished").cloned();
            assert_eq!(last(&se), Some(json!({ "type": "finished", "ok": true, "why": "" })), "{se:?}");
            assert_eq!(last(&re), Some(json!({ "type": "finished", "ok": true, "why": "" })), "{re:?}");
            assert!(re.iter().any(|e| e["type"] == "offered" && e["from"] == "N" && e["files"][0]["name"] == "ü 1.jpg"));
            assert_eq!(std::fs::read(dir.join("got-ü 1.jpg")).unwrap(), big);
            assert_eq!(std::fs::read(dir.join("got-b")).unwrap(), b"");
            call("qrStop", &json!({ "id": s })).await.unwrap();
        }
        // a file that cannot be saved fails on both sides
        let s = call("qrSend", &send(json!([{ "name": "b", "size": 9, "mime": "", "path": dir.join("a") }]))).await.unwrap();
        let mut se = vec![];
        let t = Instant::now();
        while !events(&s, &mut se, None).await && t.elapsed() < Duration::from_secs(20) {
            for e in call("qrWait", &json!({ "id": r["id"], "ms": 50 })).await.unwrap().as_array().unwrap() {
                if e["type"] == "save" {
                    call("qrSaved", &json!({ "id": r["id"], "error": "disk full" })).await.unwrap();
                }
            }
        }
        assert_eq!(se.last().unwrap()["why"], "Mi could not download the files");
        call("qrStop", &json!({ "id": r["id"] })).await.unwrap();
        assert!(call("qrWait", &json!({ "id": r["id"] })).await.is_err());
        assert!(std::fs::read_dir(dir.join("tmp")).unwrap().next().is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
