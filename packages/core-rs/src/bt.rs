//! Bluetooth links (M14), as `bt/mux.ts` and `bt/links.ts`.
//!
//! "btmux v1" (docs/protocol.md): many TCP-like streams over one RFCOMM byte stream. A link only
//! carries bytes: every stream it opens on the far side goes to that device's mTLS mesh port, so
//! identity and trust are still proven by the pinned TLS inside the stream. The HELLO id is an
//! unauthenticated claim, used only to tell which device a Bluetooth address belongs to.
//!
//! The platform (BlueZ helper on the PC, RFCOMM on Android) only hands over byte streams
//! ([`BtPlatform`]); [`BtLinks`] decides which trusted devices get a link and when to dial them.

use crate::sender::BoxFut;
use anyhow::Result;
use futures_util::future::{FutureExt, Shared};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch, Notify};
use tokio::task::AbortHandle;

pub mod ft {
    pub const HELLO: u8 = 0;
    pub const OPEN: u8 = 1;
    pub const DATA: u8 = 2;
    pub const END: u8 = 3;
    pub const CREDIT: u8 = 4;
    pub const PING: u8 = 5;
    pub const PONG: u8 = 6;
    pub const RESET: u8 = 7;
}

pub use crate::lanes::{bt_encode as encode_frame, BtFrame as Frame, BtReader as FrameReader, BT_MAX_PAYLOAD as MAX_PAYLOAD};

/// DATA frames carry at most this much, so live sound interleaves with a running file transfer.
const DATA_SLICE: usize = 4 * 1024;
/// Unacknowledged bytes a stream may have in flight before its sender pauses.
const STREAM_WINDOW: u64 = 256 * 1024;

fn frame(t: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    encode_frame(t, stream, payload).expect("payload within limit")
}

// ---- one link ----------------------------------------------------------------------------------

pub trait LinkIo: AsyncRead + AsyncWrite + Send + Unpin + 'static {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin + 'static> LinkIo for T {}
pub type BoxIo = Box<dyn LinkIo>;

#[derive(Clone)]
pub struct LinkOptions {
    /// This side dialled the RFCOMM link (it then uses odd stream ids, the other side even ones).
    pub dialer: bool,
    pub self_id: String,
    /// Keepalive period (default 15 s); the link closes after 3 periods of silence.
    pub ping: Duration,
    /// This device's mTLS mesh port: the only place a stream from the far side is connected to.
    pub mesh_port: Arc<dyn Fn() -> u16 + Send + Sync>,
    pub mesh_host: String,
    /// Android, where the phone is the Bluetooth central: the far side only gets send slots when the
    /// phone transmits, so a phone that only listens got 21-27% of real-time sound. While a stream has
    /// received DATA in the last 5 s, the writer sends a frame at least every 10 ms (an empty CREDIT on
    /// stream 0, which a peer ignores as a frame for an unknown stream).
    pub fill: bool,
}

const FILL_EVERY: Duration = Duration::from_millis(10);
const FILL_FOR: Duration = Duration::from_secs(5);

impl LinkOptions {
    pub fn new(dialer: bool, self_id: &str, mesh_port: Arc<dyn Fn() -> u16 + Send + Sync>) -> LinkOptions {
        LinkOptions { dialer, self_id: self_id.into(), ping: Duration::from_secs(15), mesh_port, mesh_host: "127.0.0.1".into(), fill: false }
    }
}

enum Out {
    Data(Vec<u8>),
    End,
}

struct OutStream {
    priority: bool,
    queue: VecDeque<Out>,
    forget: bool,
}

enum PipeMsg {
    Data(Vec<u8>),
    End,
}

/// One local TCP connection bridged to one mux stream, with credit-based flow control.
struct Pipe {
    in_flight: u64,
    local_ended: bool,
    remote_ended: bool,
    tx: mpsc::UnboundedSender<PipeMsg>,
    credit: Arc<Notify>,
    sock: Option<Arc<TcpStream>>,
    local_port: u16,
    peer_port: u16,
    tasks: Vec<AbortHandle>,
}

struct St {
    closed: bool,
    peer_id: Option<String>,
    next_id: u32,
    control: VecDeque<Vec<u8>>,
    streams: HashMap<u32, OutStream>,
    ring: VecDeque<u32>,
    pipes: HashMap<u32, Pipe>,
    ports: Option<(u16, u16)>,
    last_rx: Instant,
    last_active: Instant,
    last_data_in: Option<Instant>,
    last_tx: Instant,
    tasks: Vec<AbortHandle>,
    on_close: Vec<Box<dyn FnOnce() + Send>>,
}

impl St {
    fn control(&mut self, t: u8, id: u32, payload: &[u8]) {
        if !self.closed {
            self.control.push_back(frame(t, id, payload));
        }
    }

    fn ready(&mut self, id: u32) {
        if !self.ring.contains(&id) {
            self.ring.push_back(id);
        }
    }

    fn open(&mut self, priority: bool) -> u32 {
        let id = self.next_id;
        self.next_id += 2;
        self.streams.insert(id, OutStream { priority, queue: VecDeque::new(), forget: false });
        self.control(ft::OPEN, id, &[priority as u8]);
        id
    }

    fn write(&mut self, id: u32, data: &[u8]) {
        if self.closed {
            return;
        }
        let Some(s) = self.streams.get_mut(&id) else { return };
        for c in data.chunks(DATA_SLICE) {
            s.queue.push_back(Out::Data(c.to_vec()));
        }
        self.ready(id);
    }

    fn end(&mut self, id: u32) {
        if self.closed {
            return;
        }
        let Some(s) = self.streams.get_mut(&id) else { return };
        s.queue.push_back(Out::End);
        self.ready(id);
    }

    fn reset(&mut self, id: u32) {
        if self.streams.remove(&id).is_some() {
            self.control(ft::RESET, id, &[]);
        }
    }

    fn credit(&mut self, id: u32, n: u64) {
        if n > 0 && self.streams.contains_key(&id) {
            self.control(ft::CREDIT, id, &(n as u32).to_be_bytes());
        }
    }

    /// Forgets a stream both sides have ended, once its queued frames (the END) have gone out.
    fn forget(&mut self, id: u32) {
        let Some(s) = self.streams.get_mut(&id) else { return };
        if s.queue.is_empty() {
            self.streams.remove(&id);
        } else {
            s.forget = true;
        }
    }

    fn maybe_done(&mut self, id: u32) {
        if self.pipes.get(&id).is_some_and(|p| p.local_ended && p.remote_ended) {
            self.pipes.remove(&id);
            self.forget(id);
        }
    }

    /// The fair writer: control frames first, then priority streams, then the rest round-robin.
    fn next(&mut self) -> Option<Vec<u8>> {
        if let Some(c) = self.control.pop_front() {
            return Some(c);
        }
        loop {
            if self.ring.is_empty() {
                return None;
            }
            let at = self.ring.iter().position(|id| self.streams.get(id).is_some_and(|s| s.priority)).unwrap_or(0);
            let id = self.ring.remove(at).expect("index in range");
            let Some(s) = self.streams.get_mut(&id) else { continue };
            let head = s.queue.pop_front();
            if !s.queue.is_empty() {
                self.ring.push_back(id);
            } else if s.forget {
                self.streams.remove(&id);
            }
            match head {
                None => continue,
                Some(Out::End) => return Some(frame(ft::END, id, &[])),
                Some(Out::Data(b)) => return Some(frame(ft::DATA, id, &b)),
            }
        }
    }
}

fn abort_sock(s: &TcpStream) {
    // An abort, not a half-close: the local end sees a reset, as it would on a dropped TCP connection.
    let _ = socket2::SockRef::from(s).set_linger(Some(Duration::ZERO));
}

/// A Bluetooth link to one device: btmux plus two local listeners on 127.0.0.1 (normal and
/// priority). A connection to either becomes a stream to the far side's mesh port; a stream the far
/// side opens is connected to this device's mesh port.
pub struct BtLink {
    o: LinkOptions,
    st: Mutex<St>,
    wake: Notify,
    ready: watch::Sender<Option<std::result::Result<String, String>>>,
    close_err: Mutex<Option<String>>,
    closed_tx: watch::Sender<bool>,
    pub created_at: Instant,
}

impl BtLink {
    /// Runs btmux on `io` (inside a tokio runtime); HELLO goes out at once.
    pub fn start<S: AsyncRead + AsyncWrite + Send + 'static>(io: S, o: LinkOptions) -> Arc<BtLink> {
        let now = Instant::now();
        let st = St {
            closed: false,
            peer_id: None,
            next_id: if o.dialer { 1 } else { 2 },
            control: VecDeque::new(),
            streams: HashMap::new(),
            ring: VecDeque::new(),
            pipes: HashMap::new(),
            ports: None,
            last_rx: now,
            last_active: now,
            last_data_in: None,
            last_tx: now,
            tasks: vec![],
            on_close: vec![],
        };
        let me = Arc::new(BtLink { o, st: Mutex::new(st), wake: Notify::new(), ready: watch::channel(None).0, close_err: Mutex::new(None), closed_tx: watch::channel(false).0, created_at: now });
        me.lock().control(ft::HELLO, 0, json!({ "v": 1, "id": me.o.self_id }).to_string().as_bytes());
        let (r, w) = tokio::io::split(io);
        let tasks = vec![
            tokio::spawn(me.clone().writer(w)).abort_handle(),
            tokio::spawn(me.clone().reader(r)).abort_handle(),
            tokio::spawn(me.clone().keepalive()).abort_handle(),
        ];
        me.lock().tasks.extend(tasks);
        me
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, St> {
        self.st.lock().unwrap()
    }

    /// Runs `f` on the state, then wakes the writer.
    fn with<R>(&self, f: impl FnOnce(&mut St) -> R) -> R {
        let r = f(&mut self.lock());
        self.wake.notify_one();
        r
    }

    pub fn dialer(&self) -> bool {
        self.o.dialer
    }

    pub fn peer_id(&self) -> Option<String> {
        self.lock().peer_id.clone()
    }

    pub fn closed(&self) -> bool {
        self.lock().closed
    }

    /// Why the link closed, if it closed on an error.
    pub fn close_error(&self) -> Option<String> {
        self.close_err.lock().unwrap().clone()
    }

    /// The local listeners (normal, priority), once the link is ready.
    pub fn ports(&self) -> Option<(u16, u16)> {
        self.lock().ports
    }

    /// Streams currently open (a link with none is idle).
    pub fn streams(&self) -> usize {
        self.lock().pipes.len()
    }

    pub fn last_active(&self) -> Instant {
        self.lock().last_active
    }

    /// Bytes sent on a stream that the far side has not credited yet. `port` is either end of the
    /// stream's local socket here: the port a local client dialled from (how Android's live sound asks)
    /// or this side's port toward the mesh server (how the TypeScript engine asks).
    pub fn backlog(&self, port: u16) -> Option<u64> {
        self.lock().pipes.values().find(|p| p.sock.is_some() && (p.local_port == port || p.peer_port == port)).map(|p| p.in_flight)
    }

    /// Resolves once the link has closed.
    pub async fn wait_closed(&self) {
        let mut rx = self.closed_tx.subscribe();
        let _ = rx.wait_for(|c| *c).await;
    }

    /// The peer's id once HELLO arrived and the listeners are up; an error if the link closed first.
    pub async fn ready(&self) -> Result<String> {
        let mut rx = self.ready.subscribe();
        let v = rx.wait_for(Option::is_some).await.map_err(|_| anyhow::anyhow!("btmux: link closed"))?.clone();
        v.expect("set").map_err(anyhow::Error::msg)
    }

    /// `f` runs once when the link closes (at once if it has).
    pub fn on_close(&self, f: impl FnOnce() + Send + 'static) {
        let mut st = self.lock();
        if st.closed {
            drop(st);
            f();
        } else {
            st.on_close.push(Box::new(f));
        }
    }

    /// Opens a stream from this side (the frame layer alone; tests and the phone's sound use it).
    pub fn open_raw(&self, priority: bool) -> u32 {
        self.with(|s| s.open(priority))
    }

    pub fn credit_raw(&self, id: u32, n: u64) {
        self.with(|s| s.credit(id, n))
    }

    pub fn close(&self) {
        self.close_with(None)
    }

    fn close_with(&self, err: Option<String>) {
        let (pipes, tasks, cbs) = {
            let mut st = self.lock();
            if st.closed {
                return;
            }
            st.closed = true;
            st.streams.clear();
            st.control.clear();
            st.ring.clear();
            (std::mem::take(&mut st.pipes), std::mem::take(&mut st.tasks), std::mem::take(&mut st.on_close))
        };
        *self.close_err.lock().unwrap() = err.clone();
        self.closed_tx.send_replace(true);
        for p in pipes.values() {
            if let Some(s) = &p.sock {
                abort_sock(s);
            }
            for t in &p.tasks {
                t.abort();
            }
        }
        self.ready.send_if_modified(|v| {
            if v.is_none() {
                *v = Some(Err(err.unwrap_or_else(|| "btmux: link closed".into())));
                true
            } else {
                false
            }
        });
        self.wake.notify_one();
        for t in tasks {
            t.abort();
        }
        for cb in cbs {
            cb();
        }
    }

    async fn writer(self: Arc<Self>, mut w: impl AsyncWrite + Unpin) {
        loop {
            let f = {
                let mut st = self.lock();
                if st.closed {
                    return;
                }
                st.next()
            };
            match f {
                Some(b) => {
                    if w.write_all(&b).await.is_err() {
                        self.close_with(Some("btmux: link write failed".into()));
                        return;
                    }
                    self.lock().last_tx = Instant::now();
                }
                None => {
                    if w.flush().await.is_err() {
                        self.close_with(Some("btmux: link write failed".into()));
                        return;
                    }
                    let due = if self.o.fill {
                        let st = self.lock();
                        st.last_data_in.filter(|t| t.elapsed() < FILL_FOR).map(|_| FILL_EVERY.saturating_sub(st.last_tx.elapsed()))
                    } else {
                        None
                    };
                    match due {
                        None => self.wake.notified().await,
                        Some(d) if d.is_zero() => {
                            if w.write_all(&frame(ft::CREDIT, 0, &[0; 4])).await.is_err() {
                                self.close_with(Some("btmux: link write failed".into()));
                                return;
                            }
                            self.lock().last_tx = Instant::now();
                        }
                        Some(d) => {
                            let _ = tokio::time::timeout(d, self.wake.notified()).await;
                        }
                    }
                }
            }
        }
    }

    async fn reader(self: Arc<Self>, mut r: impl AsyncRead + Unpin) {
        let mut buf = vec![0u8; 64 * 1024];
        let mut fr = FrameReader::default();
        loop {
            let n = match r.read(&mut buf).await {
                Ok(0) | Err(_) => return self.close(),
                Ok(n) => n,
            };
            self.lock().last_rx = Instant::now();
            let frames = match fr.push(&buf[..n]) {
                Ok(f) => f,
                Err(e) => return self.close_with(Some(e.to_string())),
            };
            for f in frames {
                if let Err(e) = self.on_frame(f) {
                    return self.close_with(Some(e));
                }
            }
            if self.closed() {
                return;
            }
        }
    }

    async fn keepalive(self: Arc<Self>) {
        let every = self.o.ping;
        let mut t = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
        loop {
            t.tick().await;
            if self.lock().last_rx.elapsed() > every * 3 {
                return self.close_with(Some("btmux: link silent".into()));
            }
            self.with(|s| s.control(ft::PING, 0, &[]));
        }
    }

    fn on_frame(self: &Arc<Self>, f: Frame) -> std::result::Result<(), String> {
        let mut st = self.lock();
        if st.closed {
            return Ok(());
        }
        if st.peer_id.is_none() && f.ty != ft::HELLO {
            return Err("btmux: frame before HELLO".into());
        }
        match f.ty {
            ft::HELLO => {
                let id = serde_json::from_slice::<Value>(&f.payload).ok().filter(|h| h["v"] == 1).and_then(|h| h["id"].as_str().map(String::from));
                let Some(id) = id.filter(|i| i.len() == 64 && i.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))).filter(|_| st.peer_id.is_none()) else {
                    return Err("btmux: bad HELLO".into());
                };
                st.peer_id = Some(id.clone());
                drop(st);
                let me = self.clone();
                let h = tokio::spawn(async move { me.listen(id).await });
                self.lock().tasks.push(h.abort_handle());
            }
            ft::OPEN => {
                // The far side's ids have the other parity; anything else is a protocol error.
                if (f.stream % 2 == 1) == self.o.dialer || f.stream == 0 || st.streams.contains_key(&f.stream) {
                    return Err("btmux: bad OPEN".into());
                }
                let priority = f.payload.first().is_some_and(|b| b & 1 == 1);
                st.streams.insert(f.stream, OutStream { priority, queue: VecDeque::new(), forget: false });
                drop(st);
                self.start_pipe(f.stream, None);
            }
            ft::DATA => {
                if st.streams.contains_key(&f.stream) {
                    st.last_data_in = Some(Instant::now());
                    st.last_active = Instant::now();
                    if let Some(p) = st.pipes.get(&f.stream) {
                        let _ = p.tx.send(PipeMsg::Data(f.payload));
                    }
                }
            }
            ft::END => {
                if st.streams.contains_key(&f.stream) {
                    if let Some(p) = st.pipes.get(&f.stream) {
                        let _ = p.tx.send(PipeMsg::End);
                    }
                }
            }
            ft::RESET => {
                if st.streams.remove(&f.stream).is_some() {
                    drop(st);
                    self.drop_pipe(f.stream, true);
                }
            }
            ft::CREDIT => {
                if f.payload.len() == 4 && st.streams.contains_key(&f.stream) {
                    let n = u32::from_be_bytes([f.payload[0], f.payload[1], f.payload[2], f.payload[3]]) as u64;
                    if let Some(p) = st.pipes.get_mut(&f.stream) {
                        p.in_flight = p.in_flight.saturating_sub(n);
                        if p.in_flight < STREAM_WINDOW {
                            p.credit.notify_one();
                        }
                    }
                }
            }
            ft::PING => {
                st.control(ft::PONG, 0, &[]);
                drop(st);
                self.wake.notify_one();
            }
            _ => {}
        }
        Ok(())
    }

    async fn listen(self: Arc<Self>, peer: String) {
        let bind = || TcpListener::bind(("127.0.0.1", 0));
        let (normal, priority) = match (bind().await, bind().await) {
            (Ok(a), Ok(b)) => (a, b),
            _ => return self.close_with(Some("btmux: cannot listen".into())),
        };
        let ports = (normal.local_addr().map(|a| a.port()).unwrap_or(0), priority.local_addr().map(|a| a.port()).unwrap_or(0));
        let mut hs = vec![];
        for (l, prio) in [(normal, false), (priority, true)] {
            let me = self.clone();
            hs.push(
                tokio::spawn(async move {
                    loop {
                        let (sock, _) = crate::os::accept(&l).await;
                        me.local(sock, prio);
                    }
                })
                .abort_handle(),
            );
        }
        {
            let mut st = self.lock();
            if st.closed {
                drop(st);
                hs.iter().for_each(AbortHandle::abort);
                return;
            }
            st.ports = Some(ports);
            st.tasks.extend(hs);
        }
        self.ready.send_replace(Some(Ok(peer)));
    }

    fn local(self: &Arc<Self>, sock: TcpStream, priority: bool) {
        if self.closed() {
            return abort_sock(&sock);
        }
        let _ = sock.set_nodelay(true);
        let id = self.with(|s| s.open(priority));
        self.start_pipe(id, Some(sock));
    }

    fn start_pipe(self: &Arc<Self>, id: u32, sock: Option<TcpStream>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let credit = Arc::new(Notify::new());
        {
            let mut st = self.lock();
            st.last_active = Instant::now();
            st.pipes.insert(id, Pipe { in_flight: 0, local_ended: false, remote_ended: false, tx, credit: credit.clone(), sock: None, local_port: 0, peer_port: 0, tasks: vec![] });
        }
        let me = self.clone();
        let h = tokio::spawn(async move {
            let sock = match sock {
                Some(s) => s,
                None => match TcpStream::connect((me.o.mesh_host.as_str(), (me.o.mesh_port)())).await {
                    Ok(s) => {
                        let _ = s.set_nodelay(true);
                        s
                    }
                    Err(_) => return me.drop_pipe(id, false),
                },
            };
            let sock = Arc::new(sock);
            let port = sock.local_addr().map(|a| a.port()).unwrap_or(0);
            let peer = sock.peer_addr().map(|a| a.port()).unwrap_or(0);
            let w = tokio::spawn(me.clone().pipe_writer(id, sock.clone(), rx));
            {
                let mut st = me.lock();
                let Some(p) = st.pipes.get_mut(&id) else {
                    w.abort();
                    abort_sock(&sock);
                    return;
                };
                p.sock = Some(sock.clone());
                p.local_port = port;
                p.peer_port = peer;
                p.tasks.push(w.abort_handle());
            }
            me.pipe_reader(id, sock, credit).await
        });
        if let Some(p) = self.lock().pipes.get_mut(&id) {
            p.tasks.push(h.abort_handle());
        }
    }

    async fn pipe_reader(self: Arc<Self>, id: u32, sock: Arc<TcpStream>, credit: Arc<Notify>) {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            loop {
                let wait = match self.lock().pipes.get(&id) {
                    None => return,
                    Some(p) => p.in_flight >= STREAM_WINDOW,
                };
                if !wait {
                    break;
                }
                credit.notified().await;
            }
            if sock.readable().await.is_err() {
                return self.drop_pipe(id, false);
            }
            match sock.try_read(&mut buf) {
                Ok(0) => {
                    self.with(|st| {
                        if let Some(p) = st.pipes.get_mut(&id) {
                            p.local_ended = true;
                            st.end(id);
                            st.maybe_done(id);
                        }
                    });
                    return;
                }
                Ok(n) => self.with(|st| {
                    st.last_active = Instant::now();
                    if let Some(p) = st.pipes.get_mut(&id) {
                        p.in_flight += n as u64;
                        st.write(id, &buf[..n]);
                    }
                }),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
                Err(_) => return self.drop_pipe(id, false),
            }
        }
    }

    async fn pipe_writer(self: Arc<Self>, id: u32, sock: Arc<TcpStream>, mut rx: mpsc::UnboundedReceiver<PipeMsg>) {
        while let Some(m) = rx.recv().await {
            match m {
                PipeMsg::Data(b) => {
                    let mut at = 0;
                    while at < b.len() {
                        if sock.writable().await.is_err() {
                            return self.drop_pipe(id, false);
                        }
                        match sock.try_write(&b[at..]) {
                            Ok(n) => at += n,
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
                            Err(_) => return self.drop_pipe(id, false),
                        }
                    }
                    self.with(|st| {
                        st.last_active = Instant::now();
                        st.credit(id, b.len() as u64);
                    });
                }
                PipeMsg::End => {
                    let _ = socket2::SockRef::from(&*sock).shutdown(std::net::Shutdown::Write);
                    self.with(|st| {
                        if let Some(p) = st.pipes.get_mut(&id) {
                            p.remote_ended = true;
                            st.maybe_done(id);
                        }
                    });
                    return;
                }
            }
        }
    }

    /// Aborts a stream: `remote` when the far side reset it (no RESET goes back).
    fn drop_pipe(&self, id: u32, remote: bool) {
        let p = self.with(|st| {
            let p = st.pipes.remove(&id);
            if p.is_some() && !remote {
                st.reset(id);
            }
            p
        });
        let Some(p) = p else { return };
        if let Some(s) = &p.sock {
            abort_sock(s);
        }
        for t in p.tasks {
            t.abort();
        }
    }
}

// ---- the link manager --------------------------------------------------------------------------

/// A paired device that offers the MeshDrop service.
#[derive(Debug, Clone)]
pub struct BtBonded {
    pub address: String,
    pub name: String,
}

pub type OnConn = Arc<dyn Fn(BoxIo, String) + Send + Sync>;

/// What a platform gives the link manager: paired devices, outgoing and incoming RFCOMM streams.
pub trait BtPlatform: Send + Sync {
    fn bonded(&self) -> BoxFut<'static, Result<Vec<BtBonded>>>;
    /// Errors when the device is away or does not answer.
    fn dial(&self, address: &str) -> BoxFut<'static, Result<BoxIo>>;
    /// Starts accepting; `on_conn` gets every authenticated incoming connection.
    fn listen(&self, on_conn: OnConn) -> BoxFut<'static, Result<()>>;
    fn stop(&self);
    /// True while this device plays sound to Bluetooth headphones (see bt/links.ts): background
    /// dials wait meanwhile; a dial the user asks for still runs.
    fn quiet(&self) -> bool {
        false
    }
    /// `cb` hears every paired MeshDrop device that connects to this one over Bluetooth.
    fn on_connected(&self, _cb: Arc<dyn Fn(String) + Send + Sync>) {}
}

/// Per device: Auto (LAN, else Bluetooth, else hub), Wi-Fi only, or Bluetooth only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkMode {
    Auto,
    Wifi,
    Bt,
}

impl LinkMode {
    pub fn as_str(self) -> &'static str {
        match self {
            LinkMode::Auto => "auto",
            LinkMode::Wifi => "wifi",
            LinkMode::Bt => "bt",
        }
    }
}

#[derive(Debug, Clone)]
pub struct LinkPolicy {
    /// Master switch (default on). Off: no Bluetooth at all.
    pub bluetooth: bool,
    /// Every device as Bt.
    pub all_bluetooth: bool,
    pub device_links: HashMap<String, LinkMode>,
}

impl Default for LinkPolicy {
    fn default() -> LinkPolicy {
        LinkPolicy { bluetooth: true, all_bluetooth: false, device_links: HashMap::new() }
    }
}

impl LinkPolicy {
    pub fn from_json(v: &Value) -> LinkPolicy {
        let mode = |s: &str| match s {
            "wifi" => Some(LinkMode::Wifi),
            "bt" => Some(LinkMode::Bt),
            "auto" => Some(LinkMode::Auto),
            _ => None,
        };
        LinkPolicy {
            bluetooth: v["bluetooth"].as_bool().unwrap_or(true),
            all_bluetooth: v["allBluetooth"].as_bool().unwrap_or(false),
            device_links: v["deviceLinks"].as_object().map(|o| o.iter().filter_map(|(k, m)| m.as_str().and_then(mode).map(|m| (k.clone(), m))).collect()).unwrap_or_default(),
        }
    }

    /// The policy's mode for one device (Wifi whenever Bluetooth is off).
    pub fn mode(&self, device_id: &str) -> LinkMode {
        if !self.bluetooth {
            LinkMode::Wifi
        } else if self.all_bluetooth {
            LinkMode::Bt
        } else {
            self.device_links.get(device_id).copied().unwrap_or(LinkMode::Auto)
        }
    }
}

/// 10 s doubling to 15 min (see BtLinksOptions::backoff).
pub const DEFAULT_BACKOFF: (Duration, Duration) = (Duration::from_secs(10), Duration::from_secs(15 * 60));

pub struct BtLinksOptions {
    pub platform: Arc<dyn BtPlatform>,
    pub self_id: String,
    pub mesh_port: Arc<dyn Fn() -> u16 + Send + Sync>,
    pub is_trusted: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    /// Trusted devices the manager may keep links to.
    pub trusted_ids: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
    /// Whether discovery sees the device on the LAN now.
    pub on_lan: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    /// bt-peers.json (address -> deviceId), or None to keep the map in memory only.
    pub file: Option<PathBuf>,
    /// Dial backoff per device; the upper bound is also how often an unmapped paired device is probed.
    pub backoff: (Duration, Duration),
    /// Wait after `on_connected` before dialling, so a link the other side is opening can land first.
    pub connected_delay: Duration,
    /// An idle link to a device back on the LAN closes after this long.
    pub idle: Duration,
    /// Background policy pass interval; None: only on tick().
    pub tick: Option<Duration>,
    pub ping: Duration,
    /// See `LinkOptions::fill`.
    pub fill: bool,
    /// up {deviceId}, down {deviceId}.
    pub on_event: Arc<dyn Fn(Value) + Send + Sync>,
}

type DialFut = Shared<BoxFut<'static, Option<Arc<BtLink>>>>;

#[derive(Default)]
struct DialState {
    failures: u32,
    last_fail: Option<Instant>,
    inflight: Option<DialFut>,
}

#[derive(Default)]
struct LinksSt {
    policy: LinkPolicy,
    links: HashMap<String, Arc<BtLink>>,
    /// address -> deviceId, learned from HELLO.
    addrs: HashMap<String, String>,
    dials: HashMap<String, DialState>,
    /// Bonded addresses not mapped yet: when we last tried to learn who they are.
    probed: HashMap<String, Instant>,
    /// When the device was last seen back on the LAN while it had a Bluetooth link.
    lan_since: HashMap<String, Instant>,
    /// Dials in flight per address: a second dial joins the first.
    dialing: HashMap<String, DialFut>,
    timer: Option<AbortHandle>,
    stopped: bool,
}

/// Keeps Bluetooth links to trusted devices per the policy.
pub struct BtLinks {
    o: BtLinksOptions,
    st: Mutex<LinksSt>,
}

fn is_device_id(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

impl BtLinks {
    pub fn new(o: BtLinksOptions) -> Arc<BtLinks> {
        let mut st = LinksSt::default();
        if let Some(f) = &o.file {
            if let Ok(Value::Object(m)) = std::fs::read(f).map_err(anyhow::Error::from).and_then(|b| Ok(serde_json::from_slice(&b)?)) {
                for (a, id) in m {
                    if let Some(id) = id.as_str().filter(|i| is_device_id(i)) {
                        st.addrs.insert(a, id.into());
                    }
                }
            }
        }
        Arc::new(BtLinks { o, st: Mutex::new(st) })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, LinksSt> {
        self.st.lock().unwrap()
    }

    pub async fn start(self: &Arc<Self>) -> Result<()> {
        let me = self.clone();
        self.o
            .platform
            .listen(Arc::new(move |conn, address| {
                let me = me.clone();
                tokio::spawn(async move { me.adopt(conn, address, false).await });
            }))
            .await?;
        let me = self.clone();
        let delay = self.o.connected_delay;
        self.o.platform.on_connected(Arc::new(move |address| {
            let me = me.clone();
            tokio::spawn(async move {
                tokio::time::sleep(delay).await;
                me.connected(address).await
            });
        }));
        if let Some(every) = self.o.tick {
            let me = self.clone();
            let h = tokio::spawn(async move {
                let mut t = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
                loop {
                    t.tick().await;
                    me.tick().await;
                }
            });
            self.lock().timer = Some(h.abort_handle());
        }
        let me = self.clone();
        tokio::spawn(async move { me.tick().await });
        Ok(())
    }

    pub fn stop(&self) {
        let links: Vec<Arc<BtLink>> = {
            let mut st = self.lock();
            st.stopped = true;
            if let Some(t) = st.timer.take() {
                t.abort();
            }
            st.links.drain().map(|x| x.1).collect()
        };
        self.o.platform.stop();
        for l in links {
            l.close();
        }
    }

    pub fn set_policy(self: &Arc<Self>, p: LinkPolicy) {
        let close: Vec<Arc<BtLink>> = {
            let mut st = self.lock();
            st.policy = p;
            st.links.iter().filter(|(id, _)| st.policy.mode(id) == LinkMode::Wifi).map(|x| x.1.clone()).collect()
        };
        for l in close {
            l.close();
        }
        let me = self.clone();
        tokio::spawn(async move { me.tick().await });
    }

    pub fn policy(&self) -> LinkPolicy {
        self.lock().policy.clone()
    }

    pub fn mode(&self, device_id: &str) -> LinkMode {
        self.lock().policy.mode(device_id)
    }

    fn ready_link(l: &Arc<BtLink>) -> bool {
        !l.closed() && l.ports().is_some()
    }

    /// The ready link to a device, if there is one.
    pub fn link(&self, device_id: &str) -> Option<Arc<BtLink>> {
        self.lock().links.get(device_id).filter(|l| Self::ready_link(l)).cloned()
    }

    /// Devices with a ready link now.
    pub fn linked(&self) -> Vec<String> {
        self.lock().links.iter().filter(|(_, l)| Self::ready_link(l)).map(|x| x.0.clone()).collect()
    }

    /// Bluetooth address last used for a device.
    pub fn address_of(&self, device_id: &str) -> Option<String> {
        self.lock().addrs.iter().find(|(_, id)| *id == device_id).map(|x| x.0.clone())
    }

    /// The device last seen at a Bluetooth address (any case).
    pub fn device_of(&self, address: &str) -> Option<String> {
        self.lock().addrs.get(&address.to_uppercase()).cloned()
    }

    fn backoff(&self, failures: u32) -> Duration {
        let (lo, hi) = self.o.backoff;
        hi.min(lo.saturating_mul(1u32 << failures.saturating_sub(1).min(20)))
    }

    /// A ready link to the device, dialling it now if needed (within `timeout`). None when the
    /// device is in Wi-Fi mode, has no known address, or does not answer.
    pub async fn ensure(self: &Arc<Self>, device_id: &str, timeout: Duration) -> Option<Arc<BtLink>> {
        if self.lock().stopped || self.mode(device_id) == LinkMode::Wifi || !(self.o.is_trusted)(device_id) {
            return None;
        }
        if let Some(l) = self.link(device_id) {
            return Some(l);
        }
        {
            // A user action may dial again sooner than the background backoff, but not in a tight loop.
            let st = self.lock();
            if let Some(d) = st.dials.get(device_id) {
                if d.inflight.is_none() && d.failures > 0 && d.last_fail.is_some_and(|t| t.elapsed() < self.backoff(1)) {
                    return None;
                }
            }
        }
        tokio::time::timeout(timeout, self.dial(device_id)).await.ok().flatten()
    }

    /// Whether the policy wants a link to the device that is not up.
    fn wants(&self, id: &str) -> bool {
        let m = self.mode(id);
        self.link(id).is_none() && (m == LinkMode::Bt || (m == LinkMode::Auto && !(self.o.on_lan)(id)))
    }

    /// One policy pass: dial what should be up, close idle links to devices back on the LAN.
    pub async fn tick(self: &Arc<Self>) {
        {
            let st = self.lock();
            if st.stopped || !st.policy.bluetooth {
                return;
            }
        }
        let now = Instant::now();
        let close: Vec<Arc<BtLink>> = {
            let mut st = self.lock();
            let mut out = vec![];
            let links: Vec<(String, Arc<BtLink>)> = st.links.iter().map(|(a, b)| (a.clone(), b.clone())).collect();
            for (id, l) in links {
                if st.policy.mode(&id) != LinkMode::Auto || !(self.o.on_lan)(&id) {
                    st.lan_since.remove(&id);
                    continue;
                }
                let since = *st.lan_since.entry(id.clone()).or_insert(now);
                if l.streams() == 0 && now - since >= self.o.idle && l.last_active().elapsed() >= self.o.idle {
                    out.push(l);
                }
            }
            out
        };
        for l in close {
            l.close();
        }
        // Sound to Bluetooth headphones: no paging now. Backoff state stays as it is.
        if self.o.platform.quiet() {
            return;
        }
        let want: Vec<String> = (self.o.trusted_ids)().into_iter().filter(|id| self.wants(id)).collect();
        if want.is_empty() {
            return;
        }
        let mut jobs: Vec<BoxFut<'static, ()>> = vec![];
        for id in &want {
            let skip = {
                let st = self.lock();
                st.dials.get(id).is_some_and(|d| d.inflight.is_some() || (d.failures > 0 && d.last_fail.is_some_and(|t| t.elapsed() < self.backoff(d.failures))))
            };
            if skip {
                continue;
            }
            if self.address_of(id).is_some() {
                let f = self.dial(id);
                jobs.push(Box::pin(async move {
                    f.await;
                }));
            }
        }
        // Paired devices we have not linked yet: dial each once in a while to learn which device it is.
        if want.iter().any(|id| self.address_of(id).is_none()) {
            let me = self.clone();
            jobs.push(Box::pin(async move { me.learn().await }));
        }
        futures_util::future::join_all(jobs).await;
    }

    /// A paired device connected to this one: dial it now (no paging needed), backoff or not.
    async fn connected(self: &Arc<Self>, address: String) {
        {
            let st = self.lock();
            if st.stopped || !st.policy.bluetooth {
                return;
            }
        }
        let a = address.to_uppercase();
        let Some(id) = self.device_of(&a) else {
            // not mapped yet: learn who it is now instead of at the next probe
            self.lock().probed.remove(&a);
            self.dial_address(&a).await;
            return;
        };
        if !(self.o.is_trusted)(&id) || !self.wants(&id) {
            return;
        }
        if let Some(d) = self.lock().dials.get_mut(&id) {
            if d.inflight.is_none() {
                d.failures = 0;
            }
        }
        self.dial(&id).await;
    }

    async fn learn(self: &Arc<Self>) {
        let Ok(bonded) = self.o.platform.bonded().await else { return };
        let every = self.o.backoff.1;
        for b in bonded {
            let go = {
                let mut st = self.lock();
                let fresh = st.probed.get(&b.address).is_none_or(|t| t.elapsed() >= every);
                if st.addrs.contains_key(&b.address) || !fresh {
                    false
                } else {
                    st.probed.insert(b.address.clone(), Instant::now());
                    true
                }
            };
            if go {
                self.dial_address(&b.address).await;
            }
        }
    }

    /// Dials an address and runs btmux on it; joins a dial of the same address already in flight, so
    /// one radio link never carries two btmux links.
    fn dial_address(self: &Arc<Self>, address: &str) -> DialFut {
        let mut st = self.lock();
        if let Some(f) = st.dialing.get(address) {
            return f.clone();
        }
        let (me, a) = (self.clone(), address.to_string());
        let fut: BoxFut<'static, Option<Arc<BtLink>>> = Box::pin(async move {
            let r = match me.o.platform.dial(&a).await {
                Ok(conn) => me.adopt(conn, a.clone(), true).await,
                Err(_) => None, // away, or not a Reefora Drop device
            };
            me.lock().dialing.remove(&a);
            r
        });
        let f = fut.shared();
        st.dialing.insert(address.to_string(), f.clone());
        drop(st);
        // The dial runs even when nobody awaits it (a joined dial must not stall).
        let g = f.clone();
        tokio::spawn(async move {
            g.await;
        });
        f
    }

    fn dial(self: &Arc<Self>, device_id: &str) -> DialFut {
        let mut st = self.lock();
        let d = st.dials.entry(device_id.to_string()).or_default();
        if let Some(f) = &d.inflight {
            return f.clone();
        }
        let (me, id) = (self.clone(), device_id.to_string());
        let fut: BoxFut<'static, Option<Arc<BtLink>>> = Box::pin(async move {
            let known = me.address_of(&id);
            let mut candidates: Vec<String> = known.iter().cloned().collect();
            if known.is_none() {
                if let Ok(b) = me.o.platform.bonded().await {
                    let st = me.lock();
                    candidates.extend(b.into_iter().map(|b| b.address).filter(|a| !st.addrs.contains_key(a)));
                }
            }
            let mut tried = std::collections::HashSet::new();
            let mut out = None;
            for a in candidates {
                if !tried.insert(a.clone()) {
                    continue;
                }
                let l = me.dial_address(&a).await;
                if let Some(l) = l.filter(|l| l.peer_id().as_deref() == Some(id.as_str())) {
                    out = Some(l);
                    break;
                }
                if let Some(l) = me.link(&id) {
                    out = Some(l);
                    break;
                }
            }
            let out = out.or_else(|| me.link(&id));
            let mut st = me.lock();
            if let Some(d) = st.dials.get_mut(&id) {
                d.inflight = None;
                if out.is_some() {
                    d.failures = 0;
                } else {
                    d.failures += 1;
                    d.last_fail = Some(Instant::now());
                }
            }
            out
        });
        let f = fut.shared();
        d.inflight = Some(f.clone());
        drop(st);
        let g = f.clone();
        tokio::spawn(async move {
            g.await;
        });
        f
    }

    /// Runs a btmux link on a fresh connection; resolves once HELLO named a trusted device.
    pub async fn adopt(self: &Arc<Self>, conn: BoxIo, address: String, dialer: bool) -> Option<Arc<BtLink>> {
        if self.lock().stopped {
            return None;
        }
        let mut lo = LinkOptions::new(dialer, &self.o.self_id, self.o.mesh_port.clone());
        lo.fill = self.o.fill;
        lo.ping = self.o.ping;
        let l = BtLink::start(conn, lo);
        let peer = match tokio::time::timeout(Duration::from_secs(15), l.ready()).await {
            Ok(Ok(p)) => p,
            _ => {
                l.close();
                return None;
            }
        };
        // The HELLO id is a claim: the TLS inside the tunnel proves it. It only maps the address.
        if peer == self.o.self_id || !(self.o.is_trusted)(&peer) || self.mode(&peer) == LinkMode::Wifi {
            l.close();
            return None;
        }
        let save = {
            let mut st = self.lock();
            if st.addrs.get(&address) != Some(&peer) {
                st.addrs.retain(|_, id| *id != peer);
                st.addrs.insert(address.clone(), peer.clone());
                Some(json!(st.addrs.iter().map(|(a, i)| (a.clone(), json!(i))).collect::<serde_json::Map<String, Value>>()))
            } else {
                None
            }
        };
        if let (Some(v), Some(f)) = (save, &self.o.file) {
            let _ = crate::trust::write_file_atomic(f, v.to_string().as_bytes(), false); // relearnt on the next link otherwise
        }
        let replaced = {
            let mut st = self.lock();
            let cur = st.links.get(&peer).filter(|c| Self::ready_link(c) && !Arc::ptr_eq(c, &l)).cloned();
            if let Some(cur) = cur {
                // Both sides dialled at once: keep the link dialled by the device with the lower id, so
                // both sides drop the same one. The same dialler twice: the older link is stale.
                let dialer_of = |x: &BtLink| if x.dialer() { self.o.self_id.clone() } else { peer.clone() };
                let (dn, dc) = (dialer_of(&l), dialer_of(&cur));
                if !(dn == dc || dn < dc) {
                    drop(st);
                    l.close();
                    return Some(cur);
                }
                st.links.remove(&peer);
                Some(cur)
            } else {
                None
            }
        };
        if let Some(c) = replaced {
            c.close();
        }
        self.lock().links.insert(peer.clone(), l.clone());
        let (me, lw, p) = (Arc::downgrade(self), Arc::downgrade(&l), peer.clone());
        l.on_close(move || {
            let (Some(me), Some(l)) = (me.upgrade(), lw.upgrade()) else { return };
            {
                let mut st = me.lock();
                if !st.links.get(&p).is_some_and(|x| Arc::ptr_eq(x, &l)) {
                    return;
                }
                st.links.remove(&p);
                st.lan_since.remove(&p);
            }
            (me.o.on_event)(json!({ "type": "down", "deviceId": p }));
        });
        (self.o.on_event)(json!({ "type": "up", "deviceId": peer }));
        Some(l)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes() {
        let p = LinkPolicy { bluetooth: true, all_bluetooth: false, device_links: [("x".to_string(), LinkMode::Bt)].into() };
        assert_eq!((p.mode("x"), p.mode("y")), (LinkMode::Bt, LinkMode::Auto));
    }
}
