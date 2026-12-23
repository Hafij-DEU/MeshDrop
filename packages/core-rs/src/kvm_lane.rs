//! The driving side of a shared keyboard and mouse (KVM) lane, moved from packages/core/src/kvm/lane.ts:
//! the pointer and input events to a phone over encrypted UDP. Moves are sent at once and again after
//! 8 and 24 ms, so the pointer lands where it stopped; events are numbered and sent again every 25 ms
//! until the phone acknowledges them. A ping goes out every second; with nothing heard for 3.5 s the
//! lane is dead and the caller falls back to app messages. Packets: [`crate::lanes::lane_seal`].

use crate::lanes::{lane_open, lane_seal};
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

pub const T_MOVE: u8 = 1;
pub const T_EVENTS: u8 = 2;
pub const T_PING: u8 = 3;
pub const T_BYE: u8 = 4;
pub const T_ACK: u8 = 0x81;
pub const T_INFO: u8 = 0x82;
pub const DIR_DRIVE: u8 = 1;
pub const DIR_BACK: u8 = 2;

/// Events in one EVENTS packet at most (older unacknowledged ones go first).
const MAX_EVENTS_PER_PACKET: usize = 24;
/// An unacknowledged event is sent again this often.
const RESEND: Duration = Duration::from_millis(25);
/// The last move is sent again after these delays.
const MOVE_REPEAT: [Duration; 2] = [Duration::from_millis(8), Duration::from_millis(24)];
const PING: Duration = Duration::from_secs(1);
/// No packet from the phone for this long: the lane is dead (UDP blocked, phone gone).
const DEAD: Duration = Duration::from_millis(3500);

/// What the lane tells its owner: the phone's screen info, or that it died (with the events the
/// phone never acknowledged, for the fallback path).
pub enum LaneNews {
    Info(Value),
    Dead(Vec<Value>),
}

enum Cmd {
    Move(f32, f32),
    Event(Value),
    Close,
}

/// A running lane. Dropping it closes it.
pub struct Lane {
    tx: mpsc::UnboundedSender<Cmd>,
    unacked: Arc<Mutex<VecDeque<(u64, Value)>>>,
}

impl Lane {
    /// Opens a lane to `host:port` with the 32-byte `key` the phone got in `kvm-start`. Must run
    /// inside the tokio runtime.
    pub fn open(host: &str, port: u16, key: Vec<u8>, news: impl Fn(LaneNews) + Send + 'static) -> Result<Lane> {
        let addr: SocketAddr = (host, port).to_socket_addrs()?.next().context("no address for the phone")?;
        let bind: SocketAddr = if addr.is_ipv6() { "[::]:0".parse()? } else { "0.0.0.0:0".parse()? };
        let std_sock = std::net::UdpSocket::bind(bind)?;
        std_sock.set_nonblocking(true)?;
        let sock = UdpSocket::from_std(std_sock)?;
        let (tx, rx) = mpsc::unbounded_channel();
        let unacked = Arc::new(Mutex::new(VecDeque::new()));
        let run = Runner { sock, addr, key, seq: 0, last_in: 0, next_event: 1, unacked: unacked.clone(), resend_at: None, repeats: vec![], heard: Instant::now() };
        tokio::spawn(run.go(rx, news));
        Ok(Lane { tx, unacked })
    }

    /// The pointer is at (x, y) in the phone's pixels.
    pub fn move_to(&self, x: f32, y: f32) {
        let _ = self.tx.send(Cmd::Move(x, y));
    }

    /// Queues an event: sent now and again until acknowledged.
    pub fn event(&self, e: Value) {
        let _ = self.tx.send(Cmd::Event(e));
    }

    /// Events not acknowledged yet.
    pub fn pending(&self) -> Vec<Value> {
        self.unacked.lock().unwrap().iter().map(|(_, e)| e.clone()).collect()
    }
}

impl Drop for Lane {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Close);
    }
}

struct Runner {
    sock: UdpSocket,
    addr: SocketAddr,
    key: Vec<u8>,
    seq: u64,
    last_in: u64,
    next_event: u64,
    unacked: Arc<Mutex<VecDeque<(u64, Value)>>>,
    resend_at: Option<Instant>,
    repeats: Vec<(Instant, Vec<u8>)>,
    heard: Instant,
}

impl Runner {
    async fn send(&mut self, ty: u8, body: &[u8]) {
        self.seq += 1;
        if let Ok(p) = lane_seal(&self.key, DIR_DRIVE, ty, self.seq, body) {
            let _ = self.sock.send_to(&p, self.addr).await;
        }
    }

    async fn flush(&mut self) {
        let batch: Vec<(u64, Value)> = self.unacked.lock().unwrap().iter().take(MAX_EVENTS_PER_PACKET).cloned().collect();
        let Some(first) = batch.first().map(|b| b.0) else {
            self.resend_at = None;
            return;
        };
        let body = json!({ "n": first, "e": batch.into_iter().map(|b| b.1).collect::<Vec<_>>() }).to_string();
        self.send(T_EVENTS, body.as_bytes()).await;
        self.resend_at = Some(Instant::now() + RESEND);
    }

    fn heard(&mut self, pkt: &[u8], news: &impl Fn(LaneNews)) {
        let Some((ty, seq, body)) = lane_open(&self.key, DIR_BACK, pkt) else { return };
        if seq <= self.last_in {
            return;
        }
        self.last_in = seq;
        self.heard = Instant::now();
        if ty == T_ACK && body.len() >= 8 {
            let n = u64::from_be_bytes(body[..8].try_into().unwrap());
            let mut u = self.unacked.lock().unwrap();
            u.retain(|(k, _)| *k > n);
            if u.is_empty() {
                self.resend_at = None;
            }
        } else if ty == T_INFO {
            if let Ok(info) = serde_json::from_slice::<Value>(&body) {
                if info.get("w").is_some_and(Value::is_number) && info.get("h").is_some_and(Value::is_number) {
                    news(LaneNews::Info(info));
                }
            }
        }
    }

    async fn go(mut self, mut rx: mpsc::UnboundedReceiver<Cmd>, news: impl Fn(LaneNews) + Send + 'static) {
        let mut buf = vec![0u8; 2048];
        let mut ping_at = Instant::now();
        loop {
            let mut next = ping_at;
            if let Some(r) = self.resend_at {
                next = next.min(r);
            }
            for (t, _) in &self.repeats {
                next = next.min(*t);
            }
            tokio::select! {
                c = rx.recv() => match c {
                    Some(Cmd::Move(x, y)) => {
                        let mut body = Vec::with_capacity(8);
                        body.extend_from_slice(&x.to_be_bytes());
                        body.extend_from_slice(&y.to_be_bytes());
                        self.send(T_MOVE, &body).await;
                        let now = Instant::now();
                        self.repeats = MOVE_REPEAT.iter().map(|d| (now + *d, body.clone())).collect();
                    }
                    Some(Cmd::Event(e)) => {
                        let n = self.next_event;
                        self.next_event += 1;
                        self.unacked.lock().unwrap().push_back((n, e));
                        self.flush().await;
                    }
                    Some(Cmd::Close) | None => {
                        self.send(T_BYE, &[]).await;
                        return;
                    }
                },
                r = self.sock.recv_from(&mut buf) => match r {
                    Ok((n, from)) if from.ip() == self.addr.ip() => {
                        let pkt = buf[..n].to_vec();
                        self.heard(&pkt, &news);
                    }
                    Ok(_) => {}
                    // Windows tells it here when nobody listens at the other end yet; PING decides that
                    Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {}
                    Err(_) => break,
                },
                _ = tokio::time::sleep_until(next.into()) => {
                    let now = Instant::now();
                    if now >= ping_at {
                        if now - self.heard > DEAD {
                            break;
                        }
                        self.send(T_PING, &[]).await;
                        ping_at = now + PING;
                    }
                    if self.resend_at.is_some_and(|r| now >= r) {
                        self.flush().await;
                    }
                    let due: Vec<Vec<u8>> = self.repeats.iter().filter(|(t, _)| now >= *t).map(|(_, b)| b.clone()).collect();
                    self.repeats.retain(|(t, _)| now < *t);
                    for b in due {
                        self.send(T_MOVE, &b).await;
                    }
                }
            }
        }
        let left = self.unacked.lock().unwrap().drain(..).map(|(_, e)| e).collect();
        news(LaneNews::Dead(left));
    }
}
