//! Requests from the core to the app (Phase 6 session 3): the engine asks the embedding app (JS in
//! Electron) something and awaits the answer, and moves live bytes both ways over loopback sockets.
//!
//! - `ask`: the request goes out on the engine's event stream as `{ handle, request: { id, … } }`;
//!   the app answers with `reply(id, …)` (the `engineReply` op). Never awaited on a path the app may
//!   be blocked on (a synchronous engine call), or both would wait for each other.
//! - `expect` / `port`: a byte pipe. The core picks a token and sends it with a request; the app
//!   connects to `127.0.0.1:<port>`, writes the token and a newline, and the socket is the pipe
//!   (a live stream's body, a Bluetooth socket).

use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::sync::oneshot;

/// How an engine sends a request to the app.
pub type Emit = Arc<dyn Fn(Value) + Send + Sync>;

struct Bridge {
    port: u16,
    /// Pipes the app opened for its own call (`open_pipe`), waiting for that call.
    opened: Mutex<HashMap<String, oneshot::Receiver<TcpStream>>>,
    conns: Mutex<HashMap<String, oneshot::Sender<TcpStream>>>,
    asks: Mutex<HashMap<u64, oneshot::Sender<std::result::Result<Value, String>>>>,
    next: AtomicU64,
}

fn bridge() -> &'static Bridge {
    static B: OnceLock<Bridge> = OnceLock::new();
    B.get_or_init(|| {
        let std = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("loopback bridge");
        let _ = std.set_nonblocking(true);
        let port = std.local_addr().map(|a| a.port()).unwrap_or(0);
        crate::runtime().spawn(async move {
            let Ok(l) = tokio::net::TcpListener::from_std(std) else { return };
            loop {
                let (mut s, _) = crate::os::accept(&l).await;
                tokio::spawn(async move {
                    let _ = s.set_nodelay(true);
                    // the token line, read byte by byte so nothing after it is consumed
                    let mut tok = Vec::new();
                    let read = async {
                        let mut b = [0u8; 1];
                        while tok.len() < 64 {
                            if s.read_exact(&mut b).await.is_err() {
                                return false;
                            }
                            if b[0] == b'\n' {
                                return true;
                            }
                            tok.push(b[0]);
                        }
                        false
                    };
                    if !matches!(tokio::time::timeout(Duration::from_secs(5), read).await, Ok(true)) {
                        return;
                    }
                    let tok = String::from_utf8_lossy(&tok).into_owned();
                    let tx = bridge().conns.lock().unwrap().remove(&tok);
                    if let Some(tx) = tx {
                        let _ = tx.send(s);
                    }
                });
            }
        });
        Bridge { port, opened: Mutex::new(HashMap::new()), conns: Mutex::new(HashMap::new()), asks: Mutex::new(HashMap::new()), next: AtomicU64::new(1) }
    })
}

/// The loopback port the app connects pipes to.
pub fn port() -> u16 {
    bridge().port
}

/// A fresh pipe token and the socket the app will connect with it.
pub fn expect() -> (String, oneshot::Receiver<TcpStream>) {
    let mut b = [0u8; 16];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut b).expect("random");
    let tok: String = b.iter().map(|x| format!("{x:02x}")).collect();
    let (tx, rx) = oneshot::channel();
    bridge().conns.lock().unwrap().insert(tok.clone(), tx);
    (tok, rx)
}

/// Drops a pipe nobody connected.
pub fn forget(token: &str) {
    bridge().conns.lock().unwrap().remove(token);
}

/// The pipe for `token`, once the app connects (or an error after `timeout`).
pub async fn connected(token: &str, rx: oneshot::Receiver<TcpStream>, timeout: Duration) -> Result<TcpStream> {
    match tokio::time::timeout(timeout, rx).await {
        Ok(Ok(s)) => Ok(s),
        _ => {
            forget(token);
            Err(anyhow!("the app did not open the stream"))
        }
    }
}

/// Keeps little of what is written to `s` waiting in the kernel. Loopback sockets hold megabytes, which
/// hides a slow far end: a file already in there would go out before live sound.
pub fn small_send_buffer(s: &TcpStream, bytes: usize) {
    let _ = socket2::SockRef::from(s).set_send_buffer_size(bytes);
}

/// Asks the app `req` (an object with `op`) and awaits its answer.
pub async fn ask(emit: &Emit, mut req: Value, timeout: Duration) -> Result<Value> {
    let b = bridge();
    let id = b.next.fetch_add(1, Ordering::SeqCst);
    let (tx, rx) = oneshot::channel();
    b.asks.lock().unwrap().insert(id, tx);
    req["id"] = json!(id);
    req["bridgePort"] = json!(b.port);
    emit(req);
    match tokio::time::timeout(timeout, rx).await {
        Ok(Ok(Ok(v))) => Ok(v),
        Ok(Ok(Err(e))) => Err(anyhow!(e)),
        _ => {
            b.asks.lock().unwrap().remove(&id);
            Err(anyhow!("the app did not answer"))
        }
    }
}

/// The app's answer to request `id`: `{ id, value }` or `{ id, error }`.
pub fn reply(v: &Value) {
    let Some(id) = v.get("id").and_then(Value::as_u64) else { return };
    let tx = bridge().asks.lock().unwrap().remove(&id);
    if let Some(tx) = tx {
        let _ = tx.send(match v.get("error").and_then(Value::as_str) {
            Some(e) => Err(e.to_string()),
            None => Ok(v.get("value").cloned().unwrap_or(Value::Null)),
        });
    }
}

/// A pipe the app connects and then names in a call (a live body it sends): `(token, port)`.
pub fn open_pipe() -> (String, u16) {
    let (tok, rx) = expect();
    let b = bridge();
    let mut o = b.opened.lock().unwrap();
    o.insert(tok.clone(), rx);
    (tok, b.port)
}

/// The pipe `open_pipe` made, for the call that names it.
pub fn take_pipe(token: &str) -> Option<oneshot::Receiver<TcpStream>> {
    bridge().opened.lock().unwrap().remove(token)
}
