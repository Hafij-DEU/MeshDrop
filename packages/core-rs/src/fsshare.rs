//! Device files: a paired device opens this device's folders with `{kind:'fs', op, …}` app messages (a
//! port of the desktop's fsshare.ts and Android's FsShare.java). Paths are virtual, "/<root>/a/b": a root
//! is one shared folder and nothing outside it is reachable, links included. Files move in pieces: a
//! read gives at most `READ` bytes, a write takes at most `WRITE`.

use base64::Engine as _;
use serde_json::{json, Value};
use std::io;
use crate::os::FileExt;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

pub const READ: u64 = 512 * 1024;
pub const WRITE: usize = 160 * 1024;
const MAX_LIST: usize = 5000;
pub const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

/// A shared folder and the name the other side sees.
#[derive(Clone, Debug)]
pub struct Root {
    pub name: String,
    pub dir: PathBuf,
}

/// The code the other side shows in words.
#[derive(Debug, PartialEq)]
struct Code(&'static str);
type R<T> = Result<T, Code>;

impl From<io::Error> for Code {
    fn from(e: io::Error) -> Code {
        Code(match e.kind() {
            io::ErrorKind::NotFound => "not-found",
            io::ErrorKind::AlreadyExists | io::ErrorKind::DirectoryNotEmpty => "exists",
            _ => "denied",
        })
    }
}

/// A PC's shared roots: Home, and each drive mounted under /media/<user>, /run/media/<user> or /mnt.
pub fn home_roots() -> Vec<Root> {
    let home = crate::os::home();
    let user = home.file_name().unwrap_or_default().to_os_string();
    let mut out = vec![Root { name: "Home".into(), dir: home }];
    for base in [Path::new("/media").join(&user), Path::new("/run/media").join(&user), "/mnt".into()] {
        let Ok(rd) = std::fs::read_dir(&base) else { continue };
        let mut names: Vec<_> = rd.flatten().map(|e| e.file_name()).collect();
        names.sort();
        for n in names {
            let dir = base.join(&n);
            if !dir.is_dir() {
                continue;
            }
            let mut name = n.to_string_lossy().into_owned();
            while out.iter().any(|r| r.name == name) {
                name.push('_');
            }
            out.push(Root { name, dir });
        }
    }
    out
}

fn parts(vpath: &Value) -> R<Vec<&str>> {
    let v = vpath.as_str().filter(|v| v.len() <= 4096 && !v.contains('\0')).ok_or(Code("bad-path"))?;
    let p: Vec<&str> = v.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    if p.contains(&"..") || !p.iter().skip(1).all(|n| crate::os::plain_name(n)) {
        return Err(Code("bad-path"));
    }
    Ok(p)
}

fn is_root(vpath: &Value) -> bool {
    parts(vpath).map_or(true, |p| p.len() <= 1)
}

/// The real path of "/Root/a/b" inside its root.
fn resolve(roots: &[Root], vpath: &Value, must_exist: bool) -> R<PathBuf> {
    let p = parts(vpath)?;
    let root = p.first().and_then(|n| roots.iter().find(|r| r.name == *n)).ok_or(Code("not-found"))?;
    let base = crate::os::canonicalize(&root.dir)?;
    // the nearest ancestor that exists decides where a (maybe new) path really is
    let mut n = p.len();
    let at = |n: usize| p[1..n].iter().fold(base.clone(), |d, x| d.join(x));
    while n > 1 && at(n).symlink_metadata().is_err() {
        n -= 1;
    }
    if must_exist && n < p.len() {
        // a folder that may not be looked into is not a missing file
        return Err(match at(n + 1).symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => Code("denied"),
            _ => Code("not-found"),
        });
    }
    let real = crate::os::canonicalize(&at(n))?;
    if !real.starts_with(&base) {
        return Err(Code("denied"));
    }
    Ok(p[n..].iter().fold(real, |d, x| d.join(x)))
}

fn num(v: &Value) -> u64 {
    v.as_u64().or_else(|| v.as_f64().map(|f| f.max(0.0) as u64)).unwrap_or(0)
}

fn serve(roots: &[Root], msg: &Value) -> R<Value> {
    let ok = json!({ "ok": true });
    match msg["op"].as_str().unwrap_or_default() {
        "roots" => Ok(json!({ "roots": roots.iter().map(|r| json!({ "name": r.name, "path": format!("/{}", r.name) })).collect::<Vec<_>>() })),
        "list" => {
            let dir = resolve(roots, &msg["path"], true)?;
            let mut entries = vec![];
            for f in std::fs::read_dir(dir).map_err(|_| Code("denied"))?.flatten().take(MAX_LIST) {
                // a broken link or a file that went away is left out
                let Ok(st) = std::fs::metadata(f.path()) else { continue };
                let mtime = match st.modified().map(|t| t.duration_since(UNIX_EPOCH)) {
                    Ok(Ok(d)) => d.as_millis() as i64,
                    Ok(Err(e)) => -(e.duration().as_millis() as i64),
                    Err(_) => 0,
                };
                entries.push(json!({ "name": f.file_name().to_string_lossy(), "dir": st.is_dir(), "size": if st.is_dir() { 0 } else { st.len() }, "mtime": mtime }));
            }
            Ok(json!({ "path": msg["path"], "entries": entries }))
        }
        "read" => {
            let real = resolve(roots, &msg["path"], true)?;
            // looked at before it is opened: opening a named pipe would wait for its writer
            if !std::fs::metadata(&real)?.is_file() {
                return Err(Code("bad-path"));
            }
            let f = std::fs::File::open(real)?;
            let size = f.metadata()?.len();
            let off = num(&msg["off"]);
            let len = Some(num(&msg["len"])).filter(|n| *n > 0).unwrap_or(READ).min(READ).min(size.saturating_sub(off));
            let mut buf = vec![0u8; len as usize];
            let mut got = 0;
            while got < buf.len() {
                match f.read_at(&mut buf[got..], off + got as u64)? {
                    0 => break,
                    n => got += n,
                }
            }
            buf.truncate(got);
            Ok(json!({ "data": B64.encode(&buf), "size": size, "eof": off + got as u64 >= size }))
        }
        "write" => {
            // pieces go to "<name>.meshdrop-part"; the last one (done) puts the file in place
            if is_root(&msg["path"]) {
                return Err(Code("bad-path"));
            }
            let real = resolve(roots, &msg["path"], false)?;
            let data = B64.decode(msg["data"].as_str().unwrap_or_default()).map_err(|_| Code("denied"))?;
            if data.len() > WRITE {
                return Err(Code("too-large"));
            }
            let off = num(&msg["off"]);
            let mut part = real.clone().into_os_string();
            part.push(".meshdrop-part");
            if off == 0 {
                match std::fs::remove_file(&part) {
                    Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
                    _ => {}
                }
            }
            // never through a link somebody put there
            let f = crate::os::open_nofollow(std::fs::OpenOptions::new().write(true).create(true).truncate(false), Path::new(&part))?;
            f.write_all_at(&data, off)?;
            drop(f);
            if msg["done"] == true {
                std::fs::rename(&part, &real)?;
            }
            Ok(ok)
        }
        "mkdir" => {
            let real = resolve(roots, &msg["path"], false)?;
            if real.symlink_metadata().is_ok() {
                return Err(Code("exists"));
            }
            std::fs::create_dir_all(real)?;
            Ok(ok)
        }
        "delete" => {
            if is_root(&msg["path"]) {
                return Err(Code("denied"));
            }
            let real = resolve(roots, &msg["path"], true)?;
            if real.symlink_metadata()?.is_dir() {
                std::fs::remove_dir_all(real)?;
            } else {
                std::fs::remove_file(real)?;
            }
            Ok(ok)
        }
        "rename" => {
            if is_root(&msg["path"]) || is_root(&msg["to"]) {
                return Err(Code("denied"));
            }
            let (from, to) = (resolve(roots, &msg["path"], true)?, resolve(roots, &msg["to"], false)?);
            if to.symlink_metadata().is_ok() {
                return Err(Code("exists"));
            }
            std::fs::rename(from, to)?;
            Ok(ok)
        }
        _ => Err(Code("bad-path")),
    }
}

/// The status and body a request gets. `roots` None: this device may not share files yet.
pub fn reply(on: bool, roots: Option<&[Root]>, msg: &Value) -> (u16, Value) {
    let r = match roots {
        _ if !on => Err(Code("off")),
        None => Err(Code("permission")),
        Some(r) => serve(r, msg),
    };
    match r {
        Ok(v) => (200, v),
        Err(Code(c)) => (if c == "not-found" { 404 } else if c == "exists" { 409 } else { 403 }, json!({ "error": c })),
    }
}

/// "a.txt", then "a (2).txt"…: the first name not in `taken`.
pub fn free_name(name: &str, taken: &std::collections::HashSet<String>) -> String {
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => name.split_at(i),
        _ => (name, ""),
    };
    let mut free = name.to_string();
    let mut i = 2;
    while taken.contains(&free) {
        free = format!("{stem} ({i}){ext}");
        i += 1;
    }
    free
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn err(r: (u16, Value)) -> (u16, String) {
        (r.0, r.1["error"].as_str().unwrap_or("none").to_string())
    }

    #[cfg(unix)] // links need a permission on Windows
    #[test]
    fn nothing_outside_a_root_is_reachable() {
        let tmp = std::env::temp_dir().join(format!("fsshare-{}-{:?}", std::process::id(), std::thread::current().id()));
        let (home, out) = (tmp.join("home"), tmp.join("out"));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join("secret"), "s").unwrap();
        std::fs::write(home.join("a.txt"), "hello").unwrap();
        std::os::unix::fs::symlink(&out, home.join("link")).unwrap();
        std::os::unix::fs::symlink(out.join("secret"), home.join("b.meshdrop-part")).unwrap();
        std::os::unix::fs::symlink(out.join("gone"), home.join("broken")).unwrap();
        let roots = [Root { name: "Home".into(), dir: home.clone() }];
        let go = |m: Value| reply(true, Some(&roots), &m);
        assert_eq!(err(reply(false, Some(&roots), &json!({ "op": "roots" }))), (403, "off".into()));
        assert_eq!(err(reply(true, None, &json!({ "op": "roots" }))), (403, "permission".into()));
        assert_eq!(go(json!({ "op": "roots" })).1, json!({ "roots": [{ "name": "Home", "path": "/Home" }] }));
        assert_eq!(err(go(json!({ "op": "list", "path": "/Home/../.." }))), (403, "bad-path".into()));
        assert_eq!(err(go(json!({ "op": "list", "path": "/Nope" }))), (404, "not-found".into()));
        assert_eq!(err(go(json!({ "op": "list", "path": "/" }))), (404, "not-found".into()));
        for m in [json!({ "op": "read", "path": "/Home/link/secret" }), json!({ "op": "write", "path": "/Home/link/new", "data": "" }), json!({ "op": "delete", "path": "/Home/link/secret" }), json!({ "op": "delete", "path": "/Home/link" }), json!({ "op": "mkdir", "path": "/Home/link/x/y" }), json!({ "op": "rename", "path": "/Home/a.txt", "to": "/Home/link/a" }), json!({ "op": "delete", "path": "/Home" }), json!({ "op": "delete", "path": 5 })] {
            assert_eq!(go(m.clone()).0, 403, "{m}");
        }
        // a piece never goes through a link left at the part's name
        assert_eq!(go(json!({ "op": "write", "path": "/Home/b", "off": 3, "data": "eHg=" })).0, 403);
        assert_eq!(go(json!({ "op": "write", "path": "/Home/b", "off": 0, "data": "eHg=", "done": true })).0, 200);
        assert_eq!(std::fs::read(home.join("b")).unwrap(), b"xx");
        assert_eq!(std::fs::read(out.join("secret")).unwrap(), b"s");
        assert!(!out.join("new").exists() && !out.join("x").exists());

        let r = go(json!({ "op": "read", "path": "/Home/a.txt", "off": 3 })).1;
        assert_eq!((r["data"].as_str(), r["size"].as_u64(), r["eof"].as_bool()), (Some("bG8="), Some(5), Some(true)));
        assert_eq!(go(json!({ "op": "read", "path": "/Home/a.txt", "off": 99 })).1["data"], "");
        assert_eq!(err(go(json!({ "op": "read", "path": "/Home" }))), (403, "bad-path".into()));
        let l = go(json!({ "op": "list", "path": "/Home" })).1;
        assert!(l["entries"].as_array().unwrap().iter().all(|e| e["name"] != "broken"));
        assert_eq!(go(json!({ "op": "mkdir", "path": "/Home/d/e" })).0, 200);
        assert_eq!(err(go(json!({ "op": "mkdir", "path": "/Home/d" }))), (409, "exists".into()));
        assert_eq!(err(go(json!({ "op": "rename", "path": "/Home/a.txt", "to": "/Home/b" }))), (409, "exists".into()));
        assert_eq!(go(json!({ "op": "rename", "path": "/Home/a.txt", "to": "/Home/d/a" })).0, 200);
        assert_eq!(go(json!({ "op": "delete", "path": "/Home/d" })).0, 200);
        assert_eq!(err(go(json!({ "op": "delete", "path": "/Home/d" }))), (404, "not-found".into()));
        assert_eq!(err(go(json!({ "op": "format", "path": "/Home" }))), (403, "bad-path".into()));
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn free_names() {
        let t = ["a.txt", "a (2).txt", ".x", "n"].map(String::from).into();
        assert_eq!(["a.txt", ".x", "n", "b"].map(|n| free_name(n, &t)), ["a (3).txt", ".x (2)", "n (2)", "b"]);
    }
}
