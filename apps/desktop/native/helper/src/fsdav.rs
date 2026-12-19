// meshdrop-helper fsdav: Device files for other apps. A WebDAV server on 127.0.0.1 that shows each
// paired device's shared folders at dav://127.0.0.1:<port>/<token>/<device>/. The server, the
// protocol and the read-ahead / write-behind live here; the mesh link is still MeshDrop's (Node), so
// every device call goes back to it as one JSON line on stdout and comes back as one on stdin:
//
//   helper -> app   {"q":7,"names":true}                         the device folder names
//                   {"q":8,"dev":"<id>","msg":{...},"ms":30000}  one {kind:'fs'} call
//   app -> helper   {"q":7,"names":[["Redmi Pad","<id>"],...]}
//                   {"q":8,"status":200,"body":{...}}            or {"q":8,"error":"..."}
//
// The first line out is {"ready":{"port":N,"token":"..."}}. The helper exits when stdin closes.
//
//   meshdrop-helper fsdav --dir <config dir> [--port 47820] [--window 4] [--read 524288] [--write 163840]

use anyhow::{anyhow, Context, Result};
use base64::Engine as _;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, UNIX_EPOCH};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

// ---------------------------------------------------------------------------------------------
// The line protocol to the app

struct Rpc {
    out: Mutex<io::Stdout>,
    pending: Mutex<HashMap<u64, mpsc::Sender<Value>>>,
    next: AtomicU64,
}

impl Rpc {
    fn send_line(&self, v: &Value) {
        let mut o = self.out.lock().unwrap();
        let _ = writeln!(o, "{v}");
        let _ = o.flush();
    }

    /// One call to the app; `None` when it does not answer within `ms` (plus slack).
    fn call(&self, mut v: Value, ms: u64) -> Option<Value> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        self.pending.lock().unwrap().insert(id, tx);
        v["q"] = json!(id);
        self.send_line(&v);
        let r = rx.recv_timeout(Duration::from_millis(ms + 5_000)).ok();
        self.pending.lock().unwrap().remove(&id);
        r
    }

    fn reader(self: Arc<Self>) {
        let stdin = io::stdin();
        for line in stdin.lock().lines() {
            let Ok(line) = line else { break };
            let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
            if let Some(id) = v.get("q").and_then(Value::as_u64) {
                if let Some(tx) = self.pending.lock().unwrap().remove(&id) {
                    let _ = tx.send(v);
                }
            }
        }
        // the app is gone: so is the bridge
        std::process::exit(0);
    }
}

// ---------------------------------------------------------------------------------------------
// Paths, entries, errors

#[derive(Debug)]
struct DavError(u16);
type DavResult<T> = std::result::Result<T, DavError>;

#[derive(Clone)]
struct Entry {
    name: String,
    dir: bool,
    size: u64,
    mtime: f64,
}

impl Entry {
    fn dir(name: &str) -> Self {
        Entry { name: name.to_string(), dir: true, size: 0, mtime: 0.0 }
    }
    fn from(v: &Value) -> Option<Self> {
        Some(Entry {
            name: v.get("name")?.as_str()?.to_string(),
            dir: v.get("dir").and_then(Value::as_bool).unwrap_or(false),
            size: v.get("size").and_then(Value::as_f64).unwrap_or(0.0).max(0.0) as u64,
            mtime: v.get("mtime").and_then(Value::as_f64).unwrap_or(0.0),
        })
    }
}

/// "/<token>/<device>/<root>/a" split: `vpath` is "\0" for a device name nobody has.
struct Parsed {
    segs: Vec<String>,
    device: Option<String>,
    vpath: String,
}

struct Dav {
    rpc: Arc<Rpc>,
    token: String,
    window: usize,
    read: u64,
    write: usize,
}

const MIME: &[(&str, &str)] = &[
    ("jpg", "image/jpeg"), ("jpeg", "image/jpeg"), ("png", "image/png"), ("gif", "image/gif"), ("webp", "image/webp"),
    ("heic", "image/heic"), ("svg", "image/svg+xml"), ("mp4", "video/mp4"), ("mkv", "video/x-matroska"), ("webm", "video/webm"),
    ("mov", "video/quicktime"), ("mp3", "audio/mpeg"), ("m4a", "audio/mp4"), ("ogg", "audio/ogg"), ("opus", "audio/ogg"),
    ("flac", "audio/flac"), ("wav", "audio/wav"), ("pdf", "application/pdf"), ("txt", "text/plain"), ("md", "text/markdown"),
    ("json", "application/json"), ("zip", "application/zip"), ("apk", "application/vnd.android.package-archive"),
    ("html", "text/html"), ("csv", "text/csv"),
    ("docx", "application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
    ("xlsx", "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"),
    ("pptx", "application/vnd.openxmlformats-officedocument.presentationml.presentation"),
];

fn mime_of(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map(|(_, e)| e).unwrap_or(name).to_ascii_lowercase();
    MIME.iter().find(|(e, _)| *e == ext).map(|(_, m)| *m).unwrap_or("application/octet-stream")
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// encodeURIComponent: everything but A-Z a-z 0-9 - _ . ! ~ * ' ( ) is %XX of its UTF-8 bytes.
fn enc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

/// decodeURIComponent; `None` for a broken escape or bytes that are not UTF-8.
fn dec(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut o = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let h = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            o.push(u8::from_str_radix(h, 16).ok()?);
            i += 3;
        } else {
            o.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(o).ok()
}

fn href(segs: &[String], dir: bool) -> String {
    let mut h = String::from("/");
    h.push_str(&segs.iter().map(|s| enc(s)).collect::<Vec<_>>().join("/"));
    if dir && !segs.is_empty() {
        h.push('/');
    }
    h
}

fn http_date(ms: f64) -> String {
    httpdate::fmt_http_date(UNIX_EPOCH + Duration::from_millis(ms.max(0.0) as u64))
}

impl Dav {
    fn names(&self) -> Vec<(String, String)> {
        let Some(r) = self.rpc.call(json!({ "names": true }), 5_000) else { return vec![] };
        r.get("names")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|p| Some((p.get(0)?.as_str()?.to_string(), p.get(1)?.as_str()?.to_string())))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn fs(&self, device: &str, mut msg: Value, ms: u64) -> DavResult<Value> {
        msg["kind"] = json!("fs");
        let r = self.rpc.call(json!({ "dev": device, "msg": msg, "ms": ms }), ms).ok_or(DavError(502))?;
        if r.get("error").is_some() {
            return Err(DavError(502));
        }
        match r.get("status").and_then(Value::as_u64).unwrap_or(0) {
            200 => Ok(match r.get("body") {
                Some(b) if !b.is_null() => b.clone(),
                _ => json!({}),
            }),
            404 => Err(DavError(404)),
            409 => Err(DavError(409)),
            403 => Err(DavError(403)),
            _ => Err(DavError(502)),
        }
    }

    fn parse(&self, url: &str) -> Option<Parsed> {
        let path = url.split(['?', '#']).next().unwrap_or("/");
        let mut segs = Vec::new();
        for s in path.split('/').filter(|s| !s.is_empty()) {
            segs.push(dec(s)?);
        }
        if segs.first().map(String::as_str) != Some(self.token.as_str())
            || segs.iter().any(|s| s == ".." || s == "." || s.contains('\0'))
        {
            return None;
        }
        let rest = &segs[1..];
        let device = match rest.first() {
            Some(n) => match self.names().into_iter().find(|(name, _)| name == n) {
                Some((_, id)) => Some(id),
                None => return Some(Parsed { segs, device: None, vpath: "\0".into() }),
            },
            None => None,
        };
        let vpath = format!("/{}", rest.iter().skip(1).cloned().collect::<Vec<_>>().join("/"));
        Some(Parsed { segs, device, vpath })
    }

    fn dev<'a>(&self, p: &'a Parsed) -> DavResult<&'a str> {
        p.device.as_deref().ok_or(DavError(404))
    }

    fn roots(&self, device: &str) -> DavResult<Vec<String>> {
        let r = self.fs(device, json!({ "op": "roots" }), 30_000)?;
        Ok(r.get("roots")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|x| x.get("name")?.as_str().map(String::from)).collect())
            .unwrap_or_default())
    }

    fn list(&self, device: &str, path: &str) -> DavResult<Vec<Entry>> {
        let r = self.fs(device, json!({ "op": "list", "path": path }), 30_000)?;
        Ok(r.get("entries").and_then(Value::as_array).map(|a| a.iter().filter_map(Entry::from).collect()).unwrap_or_default())
    }

    fn stat(&self, p: &Parsed) -> DavResult<Entry> {
        if p.vpath == "\0" {
            return Err(DavError(404));
        }
        let depth = p.segs.len() - 1;
        let name = p.segs.last().unwrap();
        if depth <= 1 {
            return Ok(Entry::dir(name));
        }
        let dev = self.dev(p)?;
        if depth == 2 {
            return if self.roots(dev)?.iter().any(|r| r == name) { Ok(Entry::dir(name)) } else { Err(DavError(404)) };
        }
        let parent = match p.vpath.rfind('/') {
            Some(0) | None => "/".to_string(),
            Some(i) => p.vpath[..i].to_string(),
        };
        self.list(dev, &parent)?.into_iter().find(|e| &e.name == name).ok_or(DavError(404))
    }

    fn children(&self, p: &Parsed) -> DavResult<Vec<Entry>> {
        match p.segs.len() - 1 {
            0 => Ok(self.names().into_iter().map(|(n, _)| Entry::dir(&n)).collect()),
            1 => Ok(self.roots(self.dev(p)?)?.iter().map(|n| Entry::dir(n)).collect()),
            _ => self.list(self.dev(p)?, &p.vpath),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// HTTP/1.1, just enough for WebDAV clients (keep-alive, Content-Length and chunked bodies)

struct Request {
    method: String,
    url: String,
    headers: Vec<(String, String)>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

/// A request body: Content-Length bytes or chunked, never past its end (the next request follows).
struct Body<'a> {
    r: &'a mut BufReader<TcpStream>,
    left: u64,
    chunked: bool,
    done: bool,
}

impl Read for Body<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.done || buf.is_empty() {
            return Ok(0);
        }
        if self.chunked && self.left == 0 {
            let mut line = String::new();
            self.r.read_line(&mut line)?;
            if line.trim().is_empty() {
                line.clear();
                self.r.read_line(&mut line)?; // the CRLF after the previous chunk
            }
            let size = u64::from_str_radix(line.trim().split(';').next().unwrap_or("").trim(), 16)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad chunk"))?;
            if size == 0 {
                // trailers, up to the empty line
                loop {
                    let mut t = String::new();
                    if self.r.read_line(&mut t)? == 0 || t.trim().is_empty() {
                        break;
                    }
                }
                self.done = true;
                return Ok(0);
            }
            self.left = size;
        }
        if self.left == 0 {
            self.done = true;
            return Ok(0);
        }
        let want = buf.len().min(self.left as usize);
        let n = self.r.read(&mut buf[..want])?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.left -= n as u64;
        Ok(n)
    }
}

impl Body<'_> {
    fn drain(&mut self) -> io::Result<()> {
        io::copy(self, &mut io::sink()).map(|_| ())
    }
    /// Fills `buf` as far as the body goes; returns how much it got.
    fn fill(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut n = 0;
        while n < buf.len() {
            let m = self.read(&mut buf[n..])?;
            if m == 0 {
                break;
            }
            n += m;
        }
        Ok(n)
    }
}

fn read_head(r: &mut BufReader<TcpStream>) -> io::Result<Option<Request>> {
    let mut raw = Vec::new();
    loop {
        let mut line = Vec::new();
        if r.read_until(b'\n', &mut line)? == 0 {
            return Ok(None);
        }
        if raw.is_empty() && (line == b"\r\n" || line == b"\n") {
            continue; // stray CRLF between requests
        }
        raw.extend_from_slice(&line);
        if line == b"\r\n" || line == b"\n" {
            break;
        }
        if raw.len() > 64 * 1024 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "head too large"));
        }
    }
    let mut hs = [httparse::EMPTY_HEADER; 64];
    let mut req = httparse::Request::new(&mut hs);
    match req.parse(&raw) {
        Ok(httparse::Status::Complete(_)) => Ok(Some(Request {
            method: req.method.unwrap_or("GET").to_string(),
            url: req.path.unwrap_or("/").to_string(),
            headers: req
                .headers
                .iter()
                .map(|h| (h.name.to_string(), String::from_utf8_lossy(h.value).into_owned()))
                .collect(),
        })),
        _ => Err(io::Error::new(io::ErrorKind::InvalidData, "bad request")),
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK", 201 => "Created", 204 => "No Content", 206 => "Partial Content", 207 => "Multi-Status",
        400 => "Bad Request", 403 => "Forbidden", 404 => "Not Found", 405 => "Method Not Allowed", 409 => "Conflict",
        412 => "Precondition Failed", 416 => "Range Not Satisfiable", 502 => "Bad Gateway", _ => "Internal Server Error",
    }
}

fn write_head(w: &mut TcpStream, status: u16, headers: &[(&str, String)]) -> io::Result<()> {
    let mut h = format!("HTTP/1.1 {status} {}\r\n", reason(status));
    for (k, v) in headers {
        h.push_str(&format!("{k}: {v}\r\n"));
    }
    h.push_str("\r\n");
    w.write_all(h.as_bytes())
}

fn empty(w: &mut TcpStream, status: u16) -> io::Result<()> {
    write_head(w, status, &[("Content-Length", "0".into())])
}

/// Why a request failed: a DAV status to answer with, or a broken connection.
enum Failed {
    Dav(DavError),
    Io,
}
impl From<DavError> for Failed {
    fn from(e: DavError) -> Self {
        Failed::Dav(e)
    }
}
impl From<io::Error> for Failed {
    fn from(_: io::Error) -> Self {
        Failed::Io
    }
}

fn serve(dav: Arc<Dav>, stream: TcpStream) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let _ = stream.set_nodelay(true);
    let Ok(mut w) = stream.try_clone() else { return };
    let mut r = BufReader::with_capacity(256 * 1024, stream);
    loop {
        let req = match read_head(&mut r) {
            Ok(Some(q)) => q,
            _ => return,
        };
        let close = req.header("connection").is_some_and(|c| c.eq_ignore_ascii_case("close"));
        let chunked = req.header("transfer-encoding").is_some_and(|t| t.to_ascii_lowercase().contains("chunked"));
        let left = req.header("content-length").and_then(|l| l.trim().parse().ok()).unwrap_or(0);
        let mut body = Body { r: &mut r, left: if chunked { 0 } else { left }, chunked, done: !chunked && left == 0 };
        let mut sent = false;
        let res = handle(&dav, &req, &mut body, &mut w, &mut sent);
        match res {
            Ok(()) => {}
            Err(Failed::Io) => return,
            Err(Failed::Dav(DavError(status))) => {
                if sent {
                    return; // mid-file: the client sees a cut connection
                }
                if body.drain().is_err() || empty(&mut w, status).is_err() {
                    return;
                }
            }
        }
        if body.drain().is_err() || close {
            return;
        }
    }
}

fn handle(dav: &Dav, req: &Request, body: &mut Body, w: &mut TcpStream, sent: &mut bool) -> std::result::Result<(), Failed> {
    // only this machine, and not a web page that rebinds a name to 127.0.0.1
    let host = req.header("host").unwrap_or("");
    let host = match host.rfind(':') {
        Some(i) if host[i + 1..].chars().all(|c| c.is_ascii_digit()) && i + 1 < host.len() => &host[..i],
        _ => host,
    };
    if host != "127.0.0.1" && host != "localhost" && host != "[::1]" {
        return Err(DavError(403).into());
    }
    let p = dav.parse(&req.url).ok_or(DavError(404))?;
    let m = req.method.as_str();
    match m {
        "OPTIONS" => {
            body.drain()?;
            write_head(w, 200, &[
                ("DAV", "1".into()),
                ("Allow", "OPTIONS, PROPFIND, GET, HEAD, PUT, MKCOL, DELETE, MOVE".into()),
                ("MS-Author-Via", "DAV".into()),
                ("Content-Length", "0".into()),
            ])?;
            return Ok(());
        }
        "PROPFIND" => {
            body.drain()?;
            return propfind(dav, req, &p, w);
        }
        "GET" | "HEAD" => {
            body.drain()?;
            return get(dav, req, &p, w, m == "HEAD", sent);
        }
        _ => {}
    }
    if p.segs.len() < 4 {
        return Err(DavError(if m == "MKCOL" || m == "PUT" { 403 } else { 405 }).into()); // the top, devices and roots stay
    }
    let dev = dav.dev(&p)?;
    match m {
        "PUT" => put(dav, dev, &p.vpath, body, w),
        "MKCOL" => {
            body.drain()?;
            dav.fs(dev, json!({ "op": "mkdir", "path": p.vpath }), 30_000)
                .map_err(|e| if e.0 == 409 { DavError(405) } else { e })?;
            Ok(empty(w, 201)?)
        }
        "DELETE" => {
            body.drain()?;
            dav.fs(dev, json!({ "op": "delete", "path": p.vpath }), 120_000)?;
            Ok(empty(w, 204)?)
        }
        "MOVE" => {
            body.drain()?;
            let dest = req.header("destination").unwrap_or("");
            let path = match dest.find("://") {
                Some(i) => dest[i + 3..].find('/').map(|j| &dest[i + 3 + j..]).unwrap_or("/"),
                None if dest.starts_with('/') => dest,
                None => return Err(DavError(400).into()),
            };
            let to = dav.parse(path);
            let to = match to {
                Some(t) if t.device.as_deref() == Some(dev) && t.segs.len() >= 4 => t,
                _ => return Err(DavError(502).into()), // only within one device
            };
            let existed = match dav.stat(&to) {
                Ok(_) => true,
                Err(DavError(404)) => false,
                Err(e) => return Err(e.into()),
            };
            if existed {
                if req.header("overwrite").unwrap_or("T").eq_ignore_ascii_case("F") {
                    return Err(DavError(412).into());
                }
                dav.fs(dev, json!({ "op": "delete", "path": to.vpath }), 30_000)?;
            }
            dav.fs(dev, json!({ "op": "rename", "path": p.vpath, "to": to.vpath }), 30_000)?;
            Ok(empty(w, if existed { 204 } else { 201 })?)
        }
        _ => Err(DavError(405).into()),
    }
}

fn propfind(dav: &Dav, req: &Request, p: &Parsed, w: &mut TcpStream) -> std::result::Result<(), Failed> {
    let me = dav.stat(p)?;
    let depth = req.header("depth").unwrap_or("1");
    let mut rows = vec![(p.segs.clone(), me.clone())];
    if me.dir && depth != "0" {
        for c in dav.children(p)? {
            let mut s = p.segs.clone();
            s.push(c.name.clone());
            rows.push((s, c));
        }
    }
    let mut x = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<D:multistatus xmlns:D=\"DAV:\">");
    for (segs, e) in rows {
        let mut props = format!("<D:displayname>{}</D:displayname>", xml(if segs.len() > 1 { &e.name } else { "MeshDrop" }));
        props.push_str(if e.dir { "<D:resourcetype><D:collection/></D:resourcetype>" } else { "<D:resourcetype/>" });
        if e.mtime != 0.0 {
            props.push_str(&format!("<D:getlastmodified>{}</D:getlastmodified>", http_date(e.mtime)));
        }
        if !e.dir {
            props.push_str(&format!(
                "<D:getcontentlength>{}</D:getcontentlength><D:getcontenttype>{}</D:getcontenttype>",
                e.size,
                xml(mime_of(&e.name))
            ));
        }
        x.push_str(&format!(
            "<D:response><D:href>{}</D:href><D:propstat><D:prop>{props}</D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>",
            xml(&href(&segs, e.dir))
        ));
    }
    x.push_str("</D:multistatus>");
    write_head(w, 207, &[("Content-Type", "application/xml; charset=utf-8".into()), ("Content-Length", x.len().to_string())])?;
    w.write_all(x.as_bytes())?;
    Ok(())
}

fn get(dav: &Dav, req: &Request, p: &Parsed, w: &mut TcpStream, head: bool, sent_head: &mut bool) -> std::result::Result<(), Failed> {
    let e = dav.stat(p)?;
    if e.dir {
        // a plain listing for a browser
        let mut list = String::new();
        for c in dav.children(p)? {
            let mut s = p.segs.clone();
            s.push(c.name.clone());
            list.push_str(&format!("<li><a href=\"{}\">{}{}</a></li>", xml(&href(&s, c.dir)), xml(&c.name), if c.dir { "/" } else { "" }));
        }
        let b = format!("<!doctype html><meta charset=\"utf-8\"><ul>{list}</ul>");
        write_head(w, 200, &[("Content-Type", "text/html; charset=utf-8".into()), ("Content-Length", b.len().to_string())])?;
        if !head {
            w.write_all(b.as_bytes())?;
        }
        return Ok(());
    }
    let size = e.size;
    let mut start: u64 = 0;
    let mut end: i64 = size as i64 - 1;
    let mut status = 200;
    if let Some(rg) = req.header("range").and_then(|r| r.strip_prefix("bytes=")) {
        if let Some((a, b)) = rg.split_once('-') {
            let digits = |s: &str| s.chars().all(|c| c.is_ascii_digit());
            if digits(a) && digits(b) && size > 0 {
                if !a.is_empty() {
                    start = a.parse().unwrap_or(0);
                    if !b.is_empty() {
                        end = end.min(b.parse().unwrap_or(i64::MAX));
                    }
                } else if !b.is_empty() {
                    start = size.saturating_sub(b.parse().unwrap_or(0));
                }
                if start as i64 > end || start >= size {
                    write_head(w, 416, &[("Content-Range", format!("bytes */{size}")), ("Content-Length", "0".into())])?;
                    return Ok(());
                }
                status = 206;
            }
        }
    }
    let end = end.max(0) as u64;
    let len = if size == 0 { 0 } else { end - start + 1 };
    let mut hs = vec![
        ("Content-Type", mime_of(&e.name).to_string()),
        ("Content-Length", len.to_string()),
        ("Accept-Ranges", "bytes".to_string()),
    ];
    if e.mtime != 0.0 {
        hs.push(("Last-Modified", http_date(e.mtime)));
    }
    if status == 206 {
        hs.push(("Content-Range", format!("bytes {start}-{end}/{size}")));
    }
    write_head(w, status, &hs)?;
    *sent_head = true;
    if head || len == 0 {
        return Ok(());
    }
    // read ahead: up to `window` pieces requested at once, written in order
    let dev = dav.dev(p)?.to_string();
    let piece = |at: u64| -> thread::JoinHandle<DavResult<Vec<u8>>> {
        let want = dav.read.min(end - at + 1);
        let rpc = dav.rpc.clone();
        let dev = dev.clone();
        let path = p.vpath.clone();
        thread::spawn(move || {
            let d = Dav { rpc, token: String::new(), window: 0, read: 0, write: 0 };
            let r = d.fs(&dev, json!({ "op": "read", "path": path, "off": at, "len": want }), 60_000)?;
            B64.decode(r.get("data").and_then(Value::as_str).unwrap_or("")).map_err(|_| DavError(502))
        })
    };
    let mut ahead: VecDeque<thread::JoinHandle<DavResult<Vec<u8>>>> = VecDeque::new();
    let mut next = start;
    let mut sent = start;
    while sent <= end {
        while ahead.len() < dav.window && next <= end {
            ahead.push_back(piece(next));
            next += dav.read.min(end - next + 1);
        }
        let data = ahead.pop_front().unwrap().join().map_err(|_| DavError(500))??;
        if data.is_empty() {
            break;
        }
        w.write_all(&data)?;
        let expected = dav.read.min(end - sent + 1);
        sent += data.len() as u64;
        if (data.len() as u64) < expected {
            // a short piece (the phone sent less than asked): continue from where it stopped
            ahead.clear();
            next = sent;
        }
    }
    Ok(())
}

fn put(dav: &Dav, dev: &str, vpath: &str, body: &mut Body, w: &mut TcpStream) -> std::result::Result<(), Failed> {
    // pieces in flight. The first (offset 0) goes alone: it creates the part file; the last (done) waits
    // for all the others, because it moves the file into place
    let failed: Arc<Mutex<Option<u16>>> = Arc::new(Mutex::new(None));
    let mut flying: VecDeque<thread::JoinHandle<()>> = VecDeque::new();
    let settle = |flying: &mut VecDeque<thread::JoinHandle<()>>, failed: &Arc<Mutex<Option<u16>>>| -> DavResult<()> {
        for h in flying.drain(..) {
            let _ = h.join();
        }
        match *failed.lock().unwrap() {
            Some(s) => Err(DavError(s)),
            None => Ok(()),
        }
    };
    let send = |at: u64, data: &[u8], done: bool| -> DavResult<Value> {
        dav.fs(dev, json!({ "op": "write", "path": vpath, "off": at, "data": B64.encode(data), "done": done }), 60_000)
    };
    let mut off: u64 = 0;
    // one piece is always held back, so the last request can carry done:true
    let mut held: Option<Vec<u8>> = None;
    loop {
        let mut buf = vec![0u8; dav.write];
        let n = body.fill(&mut buf)?;
        buf.truncate(n);
        let eof = n < dav.write;
        if let Some(h) = held.take() {
            let at = off;
            off += h.len() as u64;
            let last = eof && n == 0;
            if at == 0 || last {
                settle(&mut flying, &failed)?;
                send(at, &h, last)?;
            } else {
                while flying.len() >= dav.window {
                    let _ = flying.pop_front().unwrap().join();
                }
                if let Some(s) = *failed.lock().unwrap() {
                    return Err(DavError(s).into());
                }
                let rpc = dav.rpc.clone();
                let (dev, vpath, f) = (dev.to_string(), vpath.to_string(), failed.clone());
                flying.push_back(thread::spawn(move || {
                    let d = Dav { rpc, token: String::new(), window: 0, read: 0, write: 0 };
                    let r = d.fs(&dev, json!({ "op": "write", "path": vpath, "off": at, "data": B64.encode(&h), "done": false }), 60_000);
                    if let Err(e) = r {
                        f.lock().unwrap().get_or_insert(e.0);
                    }
                }));
            }
            if last {
                break;
            }
        }
        if eof {
            // the final piece (possibly empty: a 0-byte file still needs its done:true)
            settle(&mut flying, &failed)?;
            send(off, &buf, true)?;
            break;
        }
        held = Some(buf);
    }
    Ok(empty(w, 201)?)
}

// ---------------------------------------------------------------------------------------------

fn token(dir: &PathBuf) -> String {
    let file = dir.join("fsdav-token");
    let tok = fs::read_to_string(&file).map(|t| t.trim().to_string()).unwrap_or_default();
    if tok.len() >= 32 && tok.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return tok;
    }
    let mut raw = [0u8; 20];
    getrandom::getrandom(&mut raw).expect("random");
    let tok: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    // without the file the token lasts until MeshDrop quits
    if fs::write(&file, &tok).is_ok() {
        let _ = fs::set_permissions(&file, fs::Permissions::from_mode(0o600));
    }
    tok
}

fn arg<T: std::str::FromStr>(args: &[String], name: &str, def: T) -> T {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).and_then(|v| v.parse().ok()).unwrap_or(def)
}

pub fn run(args: &[String]) -> Result<()> {
    let dir = PathBuf::from(
        args.iter().position(|a| a == "--dir").and_then(|i| args.get(i + 1)).ok_or_else(|| anyhow!("--dir is required"))?,
    );
    let want: u16 = arg(args, "--port", 47820);
    let tok = token(&dir);
    let listener = TcpListener::bind(("127.0.0.1", want))
        .or_else(|_| TcpListener::bind(("127.0.0.1", 0)))
        .context("bind 127.0.0.1")?;
    let port = listener.local_addr()?.port();
    // Harbor Files reads this to show "My devices (MeshDrop)" in its sidebar
    let url_file = dir.join("fsdav-url");
    if fs::write(&url_file, format!("dav://127.0.0.1:{port}/{tok}/\n")).is_ok() {
        let _ = fs::set_permissions(&url_file, fs::Permissions::from_mode(0o600));
    }
    let rpc = Arc::new(Rpc { out: Mutex::new(io::stdout()), pending: Mutex::new(HashMap::new()), next: AtomicU64::new(1) });
    rpc.send_line(&json!({ "ready": { "port": port, "token": tok } }));
    {
        let rpc = rpc.clone();
        thread::spawn(move || rpc.reader());
    }
    let dav = Arc::new(Dav {
        rpc,
        token: tok,
        window: arg(args, "--window", 4usize).max(1),
        read: arg(args, "--read", 512 * 1024u64).max(1),
        write: arg(args, "--write", 160 * 1024usize).max(1),
    });
    for s in listener.incoming() {
        let Ok(s) = s else { continue };
        let dav = dav.clone();
        thread::spawn(move || serve(dav, s));
    }
    Ok(())
}
