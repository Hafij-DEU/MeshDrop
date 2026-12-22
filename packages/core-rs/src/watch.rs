//! Watch party (M12), a port of `packages/core/src/watch/{rooms,server}.ts`.
//!
//! Rooms where everyone watches the same video in step. A room lives on the PC that made it (the hub,
//! or a PC on the LAN); people join with its 6-character code or link, in the app or any browser. The
//! server holds the one playback state (source, position at a server time, playing, rate); every client
//! follows it and corrects its own player when it drifts.
//!
//! Routes, on the LAN guest server and the hub's internet ingress:
//!   GET  /w/, /w/<CODE>                  the page (join box, or the room)
//!   GET  /w/app.js, /w/app.css           its assets
//!   GET  /w/api/time                     {now}: clients measure their offset from the server clock
//!   GET  /w/api/<CODE>                   {code, name} or 404 (the app checks a code before opening it)
//!   GET  /w/api/<CODE>/events?m=&n=&h=   Server-Sent Events: hello, state, members, chat, room, ended
//!   POST /w/api/<CODE>/cmd               {m, h?, type, ...} (X-Watch: 1)  -> {state}
//!   POST /w/api/<CODE>/upload?m=&h=&name=  a video from the host's device (host only, X-Watch: 1)
//!   GET  /w/media/<CODE>/<id>            a room video (Range); drive-<ID>: a public Google Drive file, relayed
//! A custom header on writes keeps other sites' pages from posting (it needs a CORS preflight, never granted).

use crate::guest::{file_body, full, js_slice, js_trim, now_ms, Body, Page, Req, Resp};
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use base64::Engine as _;
use bytes::Bytes;
use http_body_util::{BodyExt, StreamBody};
use hyper::body::Frame;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;

/// No 0/O, 1/I/L: a code read aloud or from a screen is typed right.
const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";
const MAX_ROOMS: usize = 20;
pub const MAX_MEMBERS: usize = 50;
const MAX_CHAT: usize = 200;
const ROOM_IDLE_MS: u64 = 6 * 3_600_000;
const MEMBER_GONE_MS: u64 = 45_000;
const MAX_UPLOAD: u64 = 8 * 1024 * 1024 * 1024;
const MISS_WINDOW_MS: u64 = 60_000;
const MAX_MISSES: usize = 20;

pub fn code_ok(c: &str) -> bool {
    c.len() == 6 && c.bytes().all(|b| CODE_ALPHABET.contains(&b))
}

fn random(n: usize) -> Vec<u8> {
    let mut b = vec![0u8; n];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut b).expect("system random");
    b
}

pub fn new_code() -> String {
    random(6).iter().map(|x| CODE_ALPHABET[*x as usize % CODE_ALPHABET.len()] as char).collect()
}

/// A number as JSON.stringify writes it (whole numbers without ".0").
pub fn js_num(n: f64) -> Value {
    if n.is_finite() && n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
        json!(n as i64)
    } else if n.is_finite() {
        json!(n)
    } else {
        Value::Null
    }
}

/// Control characters (and DEL) become spaces, then trimmed and cut to `n` (UTF-16 units).
fn clean_text(s: Option<&Value>, n: usize) -> String {
    let Some(s) = s.and_then(Value::as_str) else { return String::new() };
    let r: String = s.chars().map(|c| if (c as u32) < 0x20 || c as u32 == 0x7f { ' ' } else { c }).collect();
    js_slice(js_trim(&r), n)
}

#[derive(Debug, Clone)]
pub struct WatchError {
    pub status: u16,
    pub code: String,
}

impl WatchError {
    pub fn new(status: u16, code: &str) -> WatchError {
        WatchError { status, code: code.into() }
    }
}

impl std::fmt::Display for WatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.code)
    }
}

impl std::error::Error for WatchError {}

#[derive(Clone, Debug)]
pub struct WatchState {
    /// {kind: "youtube", id, title} or {kind: "video", url, title}.
    pub source: Option<Value>,
    pub playing: bool,
    /// Seconds into the video at `updated_at`.
    pub position: f64,
    pub rate: f64,
    /// Server time (ms) of the last change: where the video is now follows from it.
    pub updated_at: u64,
    /// Who made the last change (a member id), for the "X paused" line.
    pub by: String,
    pub seq: u64,
}

impl WatchState {
    pub fn to_json(&self) -> Value {
        json!({
            "source": self.source.clone().unwrap_or(Value::Null),
            "playing": self.playing,
            "position": js_num(self.position),
            "rate": js_num(self.rate),
            "updatedAt": self.updated_at,
            "by": self.by,
            "seq": self.seq,
        })
    }

    /// Where the video is at server time `now` (seconds).
    pub fn position_at(&self, now: u64) -> f64 {
        if self.playing {
            self.position + ((now as f64 - self.updated_at as f64) / 1000.0) * self.rate
        } else {
            self.position
        }
    }
}

/// `t=` / `start=`: 90, 90s, 1m30s, 1h2m3s… (0 when absent or not one of these).
fn start_of(t: &str) -> f64 {
    let b = t.as_bytes();
    let (mut i, mut stage) = (0, 0);
    let mut total = 0.0;
    if t.is_empty() {
        return 0.0;
    }
    while i < b.len() {
        let d0 = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == d0 {
            return 0.0;
        }
        let n: f64 = t[d0..i].parse().unwrap_or(0.0);
        match b.get(i) {
            Some(b'h') if stage == 0 => {
                total += n * 3600.0;
                stage = 1;
                i += 1;
            }
            Some(b'm') if stage <= 1 => {
                total += n * 60.0;
                stage = 2;
                i += 1;
            }
            Some(b's') if i + 1 == b.len() => return total + n,
            None => return total + n,
            _ => return 0.0,
        }
    }
    total
}

fn yt_id(s: Option<&str>) -> Option<String> {
    s.filter(|id| id.len() == 11 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')).map(str::to_string)
}

fn param(u: &url::Url, k: &str) -> Option<String> {
    u.query_pairs().find(|(n, _)| n == k).map(|(_, v)| v.into_owned())
}

/// What a pasted link plays: YouTube (watch, youtu.be, shorts, live, embed; t= becomes the start),
/// Dropbox (made a direct link), Google Drive (streamed through this server: its links are not direct),
/// or any other http(s) link as a direct video. None: not something we can play.
pub fn parse_source(raw: &str, code: &str) -> Result<Option<(Value, f64)>, WatchError> {
    let Ok(mut u) = url::Url::parse(js_trim(raw)) else { return Ok(None) };
    if u.scheme() != "https" && u.scheme() != "http" {
        return Ok(None);
    }
    let hostname = u.host_str().unwrap_or("").to_string();
    let host = ["www.", "m.", "music."].iter().find_map(|p| hostname.strip_prefix(p)).unwrap_or(&hostname).to_string();
    let start = start_of(&param(&u, "t").or_else(|| param(&u, "start")).unwrap_or_default());
    let path = u.path().to_string();
    let seg: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if host == "youtube.com" || host == "youtube-nocookie.com" || host == "youtu.be" {
        let id = if host == "youtu.be" {
            yt_id(seg.first().copied())
        } else if path == "/watch" {
            yt_id(param(&u, "v").as_deref())
        } else if ["shorts", "live", "embed", "v"].contains(&seg.first().copied().unwrap_or("")) {
            yt_id(seg.get(1).copied())
        } else {
            None
        };
        return Ok(id.map(|id| (json!({ "kind": "youtube", "id": id, "title": "YouTube video" }), start)));
    }
    let last = seg.last().copied().unwrap_or("");
    let name = crate::mesh::decode_uri_component(last).map_err(|_| WatchError::new(500, "internal"))?; // decodeURIComponent throws
    let name = if name.is_empty() { hostname.clone() } else { name };
    if host == "dropbox.com" || host == "dl.dropboxusercontent.com" {
        if host == "dropbox.com" {
            // the file itself, not Dropbox's page: searchParams.delete('dl'); searchParams.set('raw', '1')
            let mut pairs: Vec<(String, String)> = u.query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned())).filter(|(k, _)| k != "dl").collect();
            match pairs.iter().position(|(k, _)| k == "raw") {
                Some(i) => {
                    pairs[i].1 = "1".into();
                    let mut seen = false;
                    pairs.retain(|(k, _)| k != "raw" || !std::mem::replace(&mut seen, true));
                }
                None => pairs.push(("raw".into(), "1".into())),
            }
            u.query_pairs_mut().clear().extend_pairs(pairs);
        }
        return Ok(Some((json!({ "kind": "video", "url": u.as_str(), "title": name }), 0.0)));
    }
    if host == "drive.google.com" || host == "docs.google.com" {
        let id_chars = |s: &str| s.len() >= 10 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        let from_path = path.find("/file/d/").and_then(|i| {
            let rest = &path[i + 8..];
            let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-')).unwrap_or(rest.len());
            Some(&rest[..end]).filter(|s| s.len() >= 10).map(str::to_string)
        });
        let id = from_path.or_else(|| param(&u, "id"));
        let Some(id) = id.filter(|i| id_chars(i)) else { return Ok(None) };
        return Ok(Some((json!({ "kind": "video", "url": format!("/w/media/{code}/drive-{id}"), "title": "Google Drive video" }), 0.0)));
    }
    Ok(Some((json!({ "kind": "video", "url": u.as_str(), "title": name }), 0.0)))
}

struct Member {
    id: String,
    name: String,
    host: bool,
    online: bool,
    last_seen: u64,
    streams: Vec<(u64, mpsc::UnboundedSender<Bytes>)>,
}

#[derive(Clone)]
pub struct Media {
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    pub owned: bool,
}

struct RoomState {
    host_only: bool,
    state: WatchState,
    members: Vec<Member>,
    chat: Vec<Value>,
    media: HashMap<String, Media>,
    last_active: u64,
    chat_id: u64,
    stream_id: u64,
}

/// One room.
pub struct WatchRoom {
    pub code: String,
    pub name: String,
    pub host_token: String,
    pub created_at: u64,
    st: Mutex<RoomState>,
}

fn sse(event: &str, data: &Value) -> Bytes {
    Bytes::from(format!("event: {event}\ndata: {data}\n\n"))
}

impl RoomState {
    fn members_view(&self) -> Value {
        Value::Array(self.members.iter().filter(|m| m.online).map(|m| json!({ "id": m.id, "name": m.name, "host": m.host, "online": m.online })).collect())
    }

    fn broadcast(&self, event: &str, data: &Value) {
        let b = sse(event, data);
        for m in &self.members {
            for (_, s) in &m.streams {
                let _ = s.send(b.clone());
            }
        }
    }
}

impl WatchRoom {
    fn new(code: String, name: String) -> WatchRoom {
        let now = now_ms();
        WatchRoom {
            code,
            name,
            host_token: B64URL.encode(random(18)),
            created_at: now,
            st: Mutex::new(RoomState {
                host_only: false,
                state: WatchState { source: None, playing: false, position: 0.0, rate: 1.0, updated_at: now, by: String::new(), seq: 0 },
                members: vec![],
                chat: vec![],
                media: HashMap::new(),
                last_active: now,
                chat_id: 0,
                stream_id: 0,
            }),
        }
    }

    pub fn is_host(&self, token: Option<&str>) -> bool {
        token == Some(self.host_token.as_str())
    }

    pub fn state(&self) -> WatchState {
        self.st.lock().unwrap().state.clone()
    }

    fn view_of(&self, st: &RoomState) -> Map<String, Value> {
        let mut o = Map::new();
        o.insert("code".into(), json!(self.code));
        o.insert("name".into(), json!(self.name));
        o.insert("hostOnly".into(), json!(st.host_only));
        o.insert("state".into(), st.state.to_json());
        o.insert("members".into(), st.members_view());
        o.insert("chat".into(), Value::Array(st.chat[st.chat.len().saturating_sub(50)..].to_vec()));
        o
    }

    /// {code, name, hostOnly, state, members, chat}
    pub fn view(&self) -> Value {
        Value::Object(self.view_of(&self.st.lock().unwrap()))
    }

    pub fn media(&self, id: &str) -> Option<Media> {
        self.st.lock().unwrap().media.get(id).cloned()
    }

    pub fn add_media(&self, id: &str, m: Media) {
        self.st.lock().unwrap().media.insert(id.into(), m);
    }

    /// A member's event stream opened (Server-Sent Events); the stream's bytes come out of the receiver.
    pub fn attach(self: &Arc<Self>, id: &str, name: &str, host: bool) -> Result<mpsc::UnboundedReceiver<Bytes>, WatchError> {
        let (tx, rx) = mpsc::unbounded_channel();
        let now = now_ms();
        let mut st = self.st.lock().unwrap();
        if !st.members.iter().any(|m| m.id == id) {
            if st.members.iter().filter(|m| m.online).count() >= MAX_MEMBERS {
                return Err(WatchError::new(409, "room-full"));
            }
            st.members.push(Member { id: id.into(), name: name.into(), host, online: true, last_seen: now, streams: vec![] });
        }
        st.stream_id += 1;
        let sid = st.stream_id;
        let m = st.members.iter_mut().find(|m| m.id == id).expect("added");
        if !name.is_empty() {
            m.name = name.into();
        }
        m.host = m.host || host;
        m.online = true;
        m.last_seen = now;
        m.streams.push((sid, tx.clone()));
        let is_host = m.host;
        st.last_active = now;
        let mut hello = Map::new();
        hello.insert("now".into(), json!(now));
        hello.insert("you".into(), json!(id));
        hello.insert("host".into(), json!(is_host));
        hello.extend(self.view_of(&st));
        let _ = tx.send(sse("hello", &Value::Object(hello)));
        st.broadcast("members", &st.members_view());
        drop(st);
        let me = self.clone();
        let member = id.to_string();
        tokio::spawn(async move {
            tx.closed().await;
            let mut st = me.st.lock().unwrap();
            if let Some(m) = st.members.iter_mut().find(|m| m.id == member) {
                m.streams.retain(|(s, _)| *s != sid);
                m.last_seen = now_ms();
            }
        });
        Ok(rx)
    }

    /// Members whose streams closed a while ago leave; heartbeats keep streams alive.
    pub fn tick(&self) {
        let now = now_ms();
        let mut st = self.st.lock().unwrap();
        let mut changed = false;
        for m in st.members.iter_mut() {
            m.streams.retain(|(_, s)| !s.is_closed());
            if m.online && m.streams.is_empty() && now.saturating_sub(m.last_seen) > MEMBER_GONE_MS {
                m.online = false;
                changed = true;
            }
            for (_, s) in &m.streams {
                let _ = s.send(Bytes::from(format!(": {now}\n\n")));
            }
        }
        if changed {
            st.broadcast("members", &st.members_view());
        }
    }

    pub fn active(&self) -> bool {
        let st = self.st.lock().unwrap();
        st.members.iter().any(|m| m.streams.iter().any(|(_, s)| !s.is_closed())) || now_ms().saturating_sub(st.last_active) < ROOM_IDLE_MS
    }

    /// A command from a member: playback, source, chat, or (host) control lock.
    pub fn command(&self, member: &str, host_token: Option<&str>, c: &Value) -> Result<WatchState, WatchError> {
        let mut st = self.st.lock().unwrap();
        let Some(mi) = st.members.iter().position(|m| m.id == member) else { return Err(WatchError::new(403, "not-in-room")) };
        let host = st.members[mi].host || self.is_host(host_token);
        let now = now_ms();
        st.last_active = now;
        let num = |v: Option<&Value>, lo: f64, hi: f64| v.and_then(Value::as_f64).filter(|n| n.is_finite()).map(|n| n.max(lo).min(hi));
        let ty = c.get("type").and_then(Value::as_str).unwrap_or("");
        if ty == "chat" {
            let text = clean_text(c.get("text"), 500);
            if text.is_empty() {
                return Err(WatchError::new(400, "empty"));
            }
            st.chat_id += 1;
            let line = json!({ "id": st.chat_id, "from": st.members[mi].id, "name": st.members[mi].name, "text": text, "at": now });
            st.chat.push(line.clone());
            if st.chat.len() > MAX_CHAT {
                st.chat.remove(0);
            }
            st.broadcast("chat", &line);
            return Ok(st.state.clone());
        }
        if ty == "hostOnly" {
            if !host {
                return Err(WatchError::new(403, "host-only"));
            }
            st.host_only = c.get("on") == Some(&Value::Bool(true));
            st.broadcast("room", &json!({ "hostOnly": st.host_only }));
            return Ok(st.state.clone());
        }
        if st.host_only && !host {
            return Err(WatchError::new(403, "host-only"));
        }
        let mut s = st.state.clone();
        s.position = st.state.position_at(now);
        s.updated_at = now;
        s.by = st.members[mi].id.clone();
        s.seq += 1;
        match ty {
            "play" | "pause" => {
                s.playing = ty == "play";
                if let Some(p) = num(c.get("position"), 0.0, 1e7) {
                    s.position = p;
                }
            }
            "seek" => s.position = num(c.get("position"), 0.0, 1e7).ok_or_else(|| WatchError::new(400, "bad-position"))?,
            "rate" => s.rate = num(c.get("rate"), 0.25, 4.0).ok_or_else(|| WatchError::new(400, "bad-rate"))?,
            "source" => {
                let p = match c.get("url").and_then(Value::as_str) {
                    Some(u) => parse_source(u, &self.code)?,
                    None => None,
                };
                let Some((mut source, start)) = p else { return Err(WatchError::new(400, "bad-link")) };
                if let Some(t) = c.get("title").and_then(Value::as_str).filter(|t| !js_trim(t).is_empty()) {
                    source["title"] = json!(clean_text(Some(&json!(t)), 120));
                }
                s.source = Some(source);
                s.position = start;
                s.playing = false;
                s.rate = 1.0;
            }
            _ => return Err(WatchError::new(400, "bad-command")),
        }
        st.state = s.clone();
        st.broadcast("state", &s.to_json());
        Ok(s)
    }

    /// Plays one of the room's own videos (an upload or a file on this PC).
    pub fn play_media(&self, id: &str, by: &str) -> Result<WatchState, WatchError> {
        let mut st = self.st.lock().unwrap();
        let Some(f) = st.media.get(id).cloned() else { return Err(WatchError::new(404, "not-found")) };
        let now = now_ms();
        st.state = WatchState {
            source: Some(json!({ "kind": "video", "url": format!("/w/media/{}/{id}", self.code), "title": f.name })),
            playing: false,
            position: 0.0,
            rate: 1.0,
            updated_at: now,
            by: by.into(),
            seq: st.state.seq + 1,
        };
        st.last_active = now;
        st.broadcast("state", &st.state.to_json());
        Ok(st.state.clone())
    }

    fn close(&self) {
        let mut st = self.st.lock().unwrap();
        st.broadcast("ended", &json!({}));
        st.members.clear(); // dropping the senders ends the streams
    }
}

/// All rooms on this device. Uploaded videos live in `<dir>/<code>/` and go with the room.
pub struct WatchRooms {
    rooms: Mutex<Vec<Arc<WatchRoom>>>,
    dir: PathBuf,
    timer: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl WatchRooms {
    pub fn new(dir: PathBuf) -> Arc<WatchRooms> {
        Arc::new(WatchRooms { rooms: Mutex::new(vec![]), dir, timer: Mutex::new(None) })
    }

    /// Sweeps every 15 s: heartbeats, members who left, idle rooms.
    pub fn start(self: &Arc<Self>) {
        let mut t = self.timer.lock().unwrap();
        if t.is_some() {
            return;
        }
        let me = Arc::downgrade(self);
        *t = Some(tokio::spawn(async move {
            let mut every = tokio::time::interval(std::time::Duration::from_secs(15));
            every.tick().await;
            loop {
                every.tick().await;
                let Some(me) = me.upgrade() else { return };
                for r in me.list() {
                    r.tick();
                    if !r.active() {
                        me.end(&r.code).await;
                    }
                }
            }
        }));
    }

    pub async fn stop(&self) {
        if let Some(t) = self.timer.lock().unwrap().take() {
            t.abort();
        }
        for r in self.list() {
            self.end(&r.code).await;
        }
    }

    pub fn create(&self, name: &str) -> Result<Arc<WatchRoom>, WatchError> {
        let mut rooms = self.rooms.lock().unwrap();
        if rooms.len() >= MAX_ROOMS {
            return Err(WatchError::new(507, "too-many-rooms"));
        }
        let mut code = new_code();
        while rooms.iter().any(|r| r.code == code) {
            code = new_code();
        }
        let name = clean_text(Some(&json!(name)), 60);
        let room = Arc::new(WatchRoom::new(code, if name.is_empty() { "Watch party".into() } else { name }));
        rooms.push(room.clone());
        Ok(room)
    }

    pub fn get(&self, code: &str) -> Option<Arc<WatchRoom>> {
        let c = code.to_uppercase();
        self.rooms.lock().unwrap().iter().find(|r| r.code == c).cloned()
    }

    pub fn list(&self) -> Vec<Arc<WatchRoom>> {
        self.rooms.lock().unwrap().clone()
    }

    pub fn media_dir(&self, code: &str) -> PathBuf {
        self.dir.join(code)
    }

    pub async fn end(&self, code: &str) {
        let r = {
            let mut rooms = self.rooms.lock().unwrap();
            let Some(i) = rooms.iter().position(|r| r.code == code) else { return };
            rooms.remove(i)
        };
        r.close();
        let _ = tokio::fs::remove_dir_all(self.media_dir(code)).await;
    }
}

// ---- routes ---------------------------------------------------------------------------------------

const HEADERS: [(&str, &str); 3] = [
    ("cache-control", "no-store"),
    ("x-content-type-options", "nosniff"),
    ("referrer-policy", "strict-origin-when-cross-origin"), // YouTube embeds need to know the page they play on
];

/// The page's own rules: our scripts, plus YouTube's player (script and frame).
const PAGE_CSP: &str = "default-src 'self'; script-src 'self' https://www.youtube.com https://s.ytimg.com; frame-src https://www.youtube.com https://www.youtube-nocookie.com; img-src 'self' data: https://i.ytimg.com; media-src 'self' https: http: blob:; style-src 'self'; connect-src 'self'; frame-ancestors 'self'";

fn builder(status: u16) -> hyper::http::response::Builder {
    HEADERS.iter().fold(hyper::Response::builder().status(status), |b, (k, v)| b.header(*k, *v))
}

fn send(status: u16, body: impl Into<Bytes>, ctype: &str, extra: &[(&str, &str)]) -> Resp {
    let b: Bytes = body.into();
    let r = builder(status).header("content-type", ctype).header("content-length", b.len());
    extra.iter().fold(r, |r, (k, v)| r.header(*k, *v)).body(full(b)).unwrap()
}

fn json_resp(status: u16, v: &Value, extra: &[(&str, &str)]) -> Resp {
    send(status, v.to_string(), "application/json; charset=utf-8", extra)
}

fn err(status: u16, code: &str) -> Resp {
    json_resp(status, &json!({ "error": code }), &[])
}

fn content_type(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).filter(|e| !e.is_empty() && e.bytes().all(|b| b.is_ascii_alphanumeric()));
    match ext.as_deref() {
        Some("mp4" | "m4v") => "video/mp4",
        Some("webm") => "video/webm",
        Some("mkv") => "video/x-matroska",
        Some("mov") => "video/quicktime",
        Some("ogv") => "video/ogg",
        Some("mp3") => "audio/mpeg",
        Some("m4a") => "audio/mp4",
        _ => "application/octet-stream",
    }
}

/// `bytes=a-b` with digits only (JavaScript's /^bytes=(\d*)-(\d*)$/).
fn range_of(h: &str) -> Option<(String, String)> {
    let r = h.strip_prefix("bytes=")?;
    let (a, b) = r.split_once('-')?;
    (a.bytes().all(|c| c.is_ascii_digit()) && b.bytes().all(|c| c.is_ascii_digit())).then(|| (a.to_string(), b.to_string()))
}

/// Serves a file with single-range support (players seek with Range).
async fn serve_file(req: &Req, path: &Path, size: u64, name: &str) -> Resp {
    let (mut start, mut end, mut status) = (0u64, size.saturating_sub(1), 200u16);
    let empty = size == 0;
    let mut end_neg = empty; // `end` is -1 for an empty file
    if let Some((a, b)) = req.headers().get("range").and_then(|v| v.to_str().ok()).and_then(range_of) {
        if !a.is_empty() || !b.is_empty() {
            let num = |s: &str| s.parse::<f64>().unwrap_or(f64::INFINITY);
            let (s, e): (f64, f64) = if !a.is_empty() {
                (num(&a), if !b.is_empty() { num(&b).min(size as f64 - 1.0) } else { size as f64 - 1.0 })
            } else {
                ((size as f64 - num(&b)).max(0.0), size as f64 - 1.0)
            };
            if s >= size as f64 || s > e {
                return builder(416).header("content-range", format!("bytes */{size}")).body(full(Bytes::new())).unwrap();
            }
            start = s as u64;
            end = e as u64;
            end_neg = false;
            status = 206;
        }
    }
    let len = if empty || end_neg { 0 } else { end - start + 1 };
    let mut r = builder(status).header("content-type", content_type(name)).header("accept-ranges", "bytes").header("content-length", len.to_string());
    if status == 206 {
        r = r.header("content-range", format!("bytes {start}-{end}/{size}"));
    }
    if empty || req.method() == hyper::Method::HEAD {
        return r.body(full(Bytes::new())).unwrap();
    }
    match file_body(path, start, len).await {
        Ok(b) => r.body(b).unwrap(),
        Err(_) => err(500, "internal"),
    }
}

/// Relays a public Google Drive file: Drive's share links open a web page, not the video, so the room
/// server asks Drive for the file itself and passes it on, Range and all.
async fn serve_drive(req: &Req, id: &str) -> Resp {
    let range = req.headers().get("range").and_then(|v| v.to_str().ok()).map(str::to_string);
    let mut url = format!("https://drive.usercontent.google.com/download?id={}&export=download&confirm=t", crate::mesh::encode_uri_component(id));
    for _ in 0..10 {
        let r = match web_get(&url, range.as_deref()).await {
            Ok(r) => r,
            Err(_) => return err(500, "internal"),
        };
        let status = r.status().as_u16();
        if (300..400).contains(&status) {
            let Some(loc) = r.headers().get("location").and_then(|v| v.to_str().ok()).and_then(|l| url::Url::parse(&url).ok()?.join(l).ok()) else { return err(500, "internal") };
            url = loc.to_string();
            continue;
        }
        let ctype = r.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
        if !(200..300).contains(&status) || ctype.starts_with("text/html") {
            return err(403, "drive-not-public");
        }
        let mut out = builder(status).header("content-type", if ctype.is_empty() { "video/mp4" } else { &ctype }).header("accept-ranges", "bytes");
        for h in ["content-length", "content-range"] {
            if let Some(v) = r.headers().get(h).filter(|v| !v.is_empty()) {
                out = out.header(h, v.clone());
            }
        }
        let body: Body = r.into_body().map_err(std::io::Error::other).boxed_unsync();
        return out.body(body).unwrap();
    }
    err(500, "internal")
}

/// One HTTPS GET (no redirects followed here).
async fn web_get(url: &str, range: Option<&str>) -> anyhow::Result<hyper::Response<hyper::body::Incoming>> {
    let u = url::Url::parse(url)?;
    anyhow::ensure!(u.scheme() == "https", "not https");
    let host = u.host_str().ok_or_else(|| anyhow::anyhow!("no host"))?.to_string();
    let port = u.port_or_known_default().unwrap_or(443);
    let tcp = tokio::time::timeout(std::time::Duration::from_secs(15), tokio::net::TcpStream::connect((host.as_str(), port))).await??;
    let name = rustls::pki_types::ServerName::try_from(host.clone())?;
    let tls = tokio_rustls::TlsConnector::from(crate::tls::web_client_config()?).connect(name, tcp).await?;
    let (mut s, conn) = hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(tls)).await?;
    tokio::spawn(conn);
    let path = match u.query() {
        Some(q) => format!("{}?{q}", u.path()),
        None => u.path().to_string(),
    };
    let mut req = hyper::Request::get(path).header("host", host).header("user-agent", "MeshDrop").header("accept", "*/*");
    if let Some(r) = range {
        req = req.header("range", r);
    }
    Ok(s.send_request(req.body(http_body_util::Empty::<Bytes>::new())?).await?)
}

pub struct WatchHandler {
    rooms: Arc<WatchRooms>,
    page: Page,
    misses: Mutex<HashMap<String, Vec<u64>>>,
}

fn member_ok(m: &str) -> bool {
    (8..=40).contains(&m.len()) && m.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

async fn read_json(body: hyper::body::Incoming) -> Result<Value, WatchError> {
    let mut body = body;
    let mut out = Vec::new();
    while let Some(fr) = body.frame().await {
        let fr = fr.map_err(|_| WatchError::new(400, "bad-json"))?;
        if let Ok(c) = fr.into_data() {
            if out.len() + c.len() > 16 * 1024 {
                return Err(WatchError::new(413, "too-large"));
            }
            out.extend_from_slice(&c);
        }
    }
    serde_json::from_slice::<Value>(&out).ok().filter(Value::is_object).ok_or_else(|| WatchError::new(400, "bad-json"))
}

fn js_string(v: Option<&Value>) -> String {
    // String(c.m ?? '')
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.as_f64().map(|f| if f.fract() == 0.0 && f.abs() < 1e21 { format!("{}", f as i64) } else { f.to_string() }).unwrap_or_default(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Array(_)) => String::new(),
        Some(Value::Object(_)) => "[object Object]".into(),
    }
}

impl WatchHandler {
    pub fn new(rooms: Arc<WatchRooms>, page: Page) -> Arc<WatchHandler> {
        Arc::new(WatchHandler { rooms, page, misses: Mutex::new(HashMap::new()) })
    }

    /// A guessed code costs: a few wrong codes a minute per address, no more.
    fn miss(&self, req: &Req) -> bool {
        let ip = req.extensions().get::<SocketAddr>().map(|a| a.ip().to_string()).unwrap_or_default();
        let now = now_ms();
        let mut misses = self.misses.lock().unwrap();
        let list = misses.entry(ip).or_default();
        list.retain(|&t| now - t < MISS_WINDOW_MS);
        list.push(now);
        let over = list.len() > MAX_MISSES;
        if misses.len() > 10_000 {
            misses.clear();
        }
        over
    }

    /// Serves /w and /w/…; anything else comes back to the caller.
    pub async fn handle(self: &Arc<Self>, req: Req) -> Result<Resp, Req> {
        let path = req.uri().path().to_string();
        if path != "/w" && !path.starts_with("/w/") {
            return Err(req);
        }
        if path == "/w" {
            return Ok(hyper::Response::builder().status(301).header("location", "/w/").body(full(Bytes::new())).unwrap());
        }
        Ok(match self.route(req, &path).await {
            Ok(r) => r,
            Err(e) => err(e.status, &e.code),
        })
    }

    async fn route(&self, req: Req, path: &str) -> Result<Resp, WatchError> {
        let seg: Vec<&str> = path.split('/').skip(2).collect(); // after /w
        let method = req.method().as_str().to_string();
        let page = &self.page;
        if method == "GET" && seg.len() == 1 && seg[0] == "app.js" {
            return Ok(send(200, page.js, "text/javascript; charset=utf-8", &[]));
        }
        if method == "GET" && seg.len() == 1 && seg[0] == "app.css" {
            return Ok(send(200, page.css, "text/css; charset=utf-8", &[]));
        }
        if method == "GET" && seg.len() == 1 && (seg[0].is_empty() || code_ok(&seg[0].to_uppercase())) {
            return Ok(send(200, page.html, "text/html; charset=utf-8", &[("content-security-policy", PAGE_CSP)]));
        }
        if seg[0] == "media" && seg.len() == 3 && (method == "GET" || method == "HEAD") {
            let Some(room) = self.rooms.get(seg[1]) else { return Ok(err(404, "not-found")) };
            let id = seg[2];
            if let Some(d) = id.strip_prefix("drive-").filter(|d| d.len() >= 10 && d.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')) {
                // only the Drive file the room is playing: the server is not an open relay
                let src = room.state().source;
                let playing = src.as_ref().is_some_and(|s| s.get("kind") == Some(&json!("video")) && s.get("url") == Some(&json!(format!("/w/media/{}/{id}", room.code))));
                if !playing {
                    return Ok(err(404, "not-found"));
                }
                return Ok(serve_drive(&req, d).await);
            }
            let Some(f) = room.media(id) else { return Ok(err(404, "not-found")) };
            return Ok(serve_file(&req, &f.path, f.size, &f.name).await);
        }
        if seg[0] != "api" {
            return Ok(err(404, "not-found"));
        }
        if method == "GET" && seg.len() == 2 && seg[1] == "time" {
            return Ok(json_resp(200, &json!({ "now": now_ms() }), &[]));
        }
        let room = seg.get(1).filter(|c| !c.is_empty() && code_ok(&c.to_uppercase())).and_then(|c| self.rooms.get(c));
        let Some(room) = room else {
            if self.miss(&req) {
                return Ok(err(429, "slow-down"));
            }
            return Ok(json_resp(404, &json!({ "error": "no-such-room" }), &[("access-control-allow-origin", "*")]));
        };
        if method == "GET" && seg.len() == 2 {
            return Ok(json_resp(200, &json!({ "code": room.code, "name": room.name }), &[("access-control-allow-origin", "*")]));
        }
        let q = crate::localsend::query(req.uri().query());
        if method == "GET" && seg.len() == 3 && seg[2] == "events" {
            let m = q.get("m").cloned().unwrap_or_default();
            if !member_ok(&m) {
                return Ok(err(400, "bad-member"));
            }
            let raw: String = q.get("n").map(String::as_str).unwrap_or("").chars().map(|c| if (c as u32) < 0x20 { ' ' } else { c }).collect();
            let name = js_slice(js_trim(&raw), 40);
            let name = if name.is_empty() { "Guest".to_string() } else { name };
            let rx = room.attach(&m, &name, room.is_host(q.get("h").map(String::as_str)))?;
            let s = futures_util::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|b| (Ok::<_, std::io::Error>(Frame::data(b)), rx)) });
            return Ok(builder(200)
                .header("content-type", "text/event-stream; charset=utf-8")
                .header("connection", "keep-alive")
                .header("x-accel-buffering", "no")
                .body(StreamBody::new(s).boxed_unsync())
                .unwrap());
        }
        if req.headers().get("x-watch").and_then(|v| v.to_str().ok()) != Some("1") {
            return Ok(err(403, "forbidden"));
        }
        if method == "POST" && seg.len() == 3 && seg[2] == "cmd" {
            let c = read_json(req.into_body()).await?;
            let state = room.command(&js_string(c.get("m")), c.get("h").and_then(Value::as_str), &c)?;
            return Ok(json_resp(200, &json!({ "state": state.to_json() }), &[]));
        }
        if method == "POST" && seg.len() == 3 && seg[2] == "upload" {
            if !room.is_host(q.get("h").map(String::as_str)) {
                return Ok(err(403, "host-only"));
            }
            let len = req.headers().get("content-length").and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse::<f64>().ok());
            if len.is_some_and(|l| l.is_finite() && l > MAX_UPLOAD as f64) {
                return Ok(err(413, "too-large"));
            }
            let raw = q.get("name").cloned().unwrap_or_else(|| "video".into());
            let name = js_slice(&raw.chars().map(|c| if (c as u32) < 0x20 || c == '/' || c == '\\' { '_' } else { c }).collect::<String>(), 120);
            let name = if name.is_empty() { "video".to_string() } else { name };
            let dir = self.rooms.media_dir(&room.code);
            let mut b = std::fs::DirBuilder::new();
            b.recursive(true);
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
            b.create(&dir).map_err(|_| WatchError::new(500, "internal"))?;
            let id = B64URL.encode(random(9));
            let path = dir.join(&id);
            let size = match receive(req.into_body(), &path).await {
                Ok(n) => n,
                Err(e) => {
                    let _ = tokio::fs::remove_file(&path).await;
                    return Err(e);
                }
            };
            room.add_media(&id, Media { path, name, size, owned: true });
            let by = q.get("m").cloned().unwrap_or_default();
            let state = room.play_media(&id, &by)?;
            return Ok(json_resp(201, &json!({ "id": id, "state": state.to_json() }), &[]));
        }
        Ok(err(404, "not-found"))
    }
}

/// Streams an upload into `path` (owner-only), at most MAX_UPLOAD bytes.
async fn receive(body: hyper::body::Incoming, path: &Path) -> Result<u64, WatchError> {
    let mut o = tokio::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    o.mode(0o600);
    let mut f = o.open(path).await.map_err(|_| WatchError::new(500, "internal"))?;
    let mut body = body;
    let mut size = 0u64;
    while let Some(fr) = body.frame().await {
        let fr = fr.map_err(|_| WatchError::new(500, "internal"))?;
        if let Ok(c) = fr.into_data() {
            size += c.len() as u64;
            if size > MAX_UPLOAD {
                return Err(WatchError::new(413, "too-large"));
            }
            f.write_all(&c).await.map_err(|_| WatchError::new(500, "internal"))?;
        }
    }
    f.flush().await.map_err(|_| WatchError::new(500, "internal"))?;
    Ok(size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources() {
        let p = |u: &str| parse_source(u, "ABCDEF").unwrap().map(|(s, t)| (s.to_string(), t));
        assert_eq!(p("https://youtu.be/dQw4w9WgXcQ?t=1m30s").unwrap(), (json!({ "kind": "youtube", "id": "dQw4w9WgXcQ", "title": "YouTube video" }).to_string(), 90.0));
        assert_eq!(p("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=1h2m3").unwrap().1, 3723.0);
        assert_eq!(p("https://m.youtube.com/shorts/dQw4w9WgXcQ").unwrap().1, 0.0);
        assert!(p("https://youtube.com/watch?v=short").is_none());
        assert!(p("ftp://x/y.mp4").is_none());
        assert!(p("nonsense").is_none());
        assert!(p("https://www.dropbox.com/s/abc/My%20Film.mp4?dl=0").unwrap().0.contains(r#""url":"https://www.dropbox.com/s/abc/My%20Film.mp4?raw=1","title":"My Film.mp4""#));
        assert!(p("https://drive.google.com/file/d/1AbCdEfGhIjK/view").unwrap().0.contains("/w/media/ABCDEF/drive-1AbCdEfGhIjK"));
        assert!(p("https://drive.google.com/open?id=short").is_none());
        assert_eq!((start_of("90"), start_of("5s"), start_of("1m2h"), start_of("s"), start_of("")), (90.0, 5.0, 0.0, 0.0, 0.0));
        assert!(code_ok(&new_code()) && !code_ok("ABCDE0"));
        assert_eq!((js_num(1.0).to_string(), js_num(1.5).to_string()), ("1".into(), "1.5".into()));
    }
}
