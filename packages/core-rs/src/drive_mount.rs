//! Google Drive as a folder in the file manager: what a paste into it uploads, moving, copying and trashing
//! on Drive itself, and what its WebDAV server answers.
//!
//! `driveMountPaste` and `driveMountManage` run as jobs of `drive_sync` (`driveSyncWait`, `driveSyncStop`).
//! When a name is taken and nobody said what to do, they end with `conflict: {name, canMerge}`.

use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs::{self, Metadata};
use std::future::Future;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;

use crate::drive::{api, ask, ask_times, enc, folder, list, need, text, trash_one};
use crate::drive_sync::{begin, numbered, on_drive, Job, Listing, Remote};

fn strings(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect()
}

fn is_folder(f: &Value) -> bool {
    f["isFolder"] == true
}

/// The one folder among the items of a name; None when there is something else, or more.
fn one_folder(items: &[Value]) -> Option<&str> {
    match items {
        [one] if is_folder(one) => one["id"].as_str(),
        _ => None,
    }
}

fn conflict(name: &str, can_merge: bool) -> Result<Option<Value>> {
    Ok(Some(json!({ "conflict": { "name": name, "canMerge": can_merge } })))
}

// ---- the source of a Cut ---------------------------------------------------------------------------

/// What tells whether a file is still the one that was cut: written like the app's `sourceSignature`.
fn signature(m: &Metadata) -> String {
    let ms = |s: i64, ns: i64| s as f64 * 1000.0 + ns as f64 / 1e6;
    format!("{}:{}:{}:{}:{}", m.dev() as f64, m.ino() as f64, m.size() as f64, ms(m.mtime(), m.mtime_nsec()), ms(m.ctime(), m.ctime_nsec()))
}

/// Removes `dir` and the folders above it up to `root`, as far as they are empty.
fn prune(dir: &Path, root: &Path) {
    let mut dir = dir;
    while dir.starts_with(root) && fs::canonicalize(dir).is_ok_and(|real| real == dir) && fs::remove_dir(dir).is_ok() {
        let Some(up) = dir.parent() else { return };
        dir = up;
    }
}

/// `{path, signature, root?}`: deletes the source of a Cut when it is still the same file.
fn remove_cut(a: &Value) -> Result<Value> {
    let path = Path::new(need(a, "path")?);
    let same = fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && Some(&*signature(&m)) == text(a, "signature")) && fs::canonicalize(path).is_ok_and(|real| real == path);
    if !same || fs::remove_file(path).is_err() {
        return Ok(json!(false));
    }
    if let (Some(root), Some(dir)) = (text(a, "root"), path.parent()) {
        prune(dir, Path::new(root));
    }
    Ok(json!(true))
}

// ---- pasting files from this computer ---------------------------------------------------------------

/// Something to upload: its name on Drive and the Drive folder it goes to.
struct Item {
    path: PathBuf,
    name: String,
    info: Metadata,
    parent: String,
    label: String,
    /// The pasted folder it is in, for a Cut.
    root: Option<PathBuf>,
}

/// The folder `name` in `parent`; made when it is not there and `create` says so.
async fn child_folder(drive: &mut Remote<'_>, parent: &str, name: &str, create: bool) -> Result<String> {
    let token = drive.token();
    let there = drive.listing(parent).await?;
    let same_name = there.get(name).map_or(&[][..], Vec::as_slice);
    if let Some(id) = one_folder(same_name) {
        return Ok(id.into());
    }
    anyhow::ensure!(same_name.is_empty() && create, "Drive folder “{name}” is missing or ambiguous.");
    let made = folder(&json!({ "token": token, "name": name, "parentId": parent, "find": true })).await?;
    let id = need(&made, "id")?.to_owned();
    there.insert(name.into(), vec![json!({ "id": id, "name": name, "size": 0, "isFolder": true })]);
    Ok(id)
}

fn look(path: &Path) -> Result<Metadata> {
    fs::symlink_metadata(path).with_context(|| format!("Could not read “{}”", path.display()))
}

/// `{token, destination: [name], paths, cut, conflict?, active: [[folder id, name]]}`: `{uploads, there:
/// [{path, size, parentId, label, fileName, signature?, root?, verified?, verifiedHash?}], emptyDirs:
/// [{path, root}]}`. Makes the folders on Drive; `active` are the uploads waiting already.
async fn paste(j: &Job, a: &Value) -> Result<Option<Value>> {
    let token = || j.token();
    let mut drive = Remote::new("", &token);
    let (cut, choice) = (a["cut"] == true, text(a, "conflict"));
    let destination = strings(&a["destination"]);
    let mut parent = String::from("root");
    for part in &destination {
        parent = child_folder(&mut drive, &parent, part, false).await?;
    }
    let pair = |v: &Value| Some((v[0].as_str()?.to_owned(), v[1].as_str()?.to_owned()));
    let mut active: HashSet<(String, String)> = a["active"].as_array().into_iter().flatten().filter_map(pair).collect();
    let taken = |active: &HashSet<(String, String)>, dir: &str, names: &Listing, name: &str| names.contains_key(name) || active.contains(&(dir.to_owned(), name.to_owned()));

    let label = [vec!["My Drive".to_owned()], destination].concat().join(" / ");
    let mounts = std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()).map(|d| Path::new(&d).join("gvfs"));
    let mut roots = HashSet::new();
    let mut stack = Vec::new();
    for input in strings(&a["paths"]) {
        let input = Path::new(&input);
        let (Some(dir), Some(name)) = (input.parent(), input.file_name()) else { anyhow::bail!("Choose source items with distinct names.") };
        let path = fs::canonicalize(dir).with_context(|| format!("Could not read “{}”", dir.display()))?.join(name);
        let name = name.to_string_lossy().into_owned();
        anyhow::ensure!(roots.insert(name.clone()), "Choose source items with distinct names.");
        anyhow::ensure!(!mounts.as_ref().is_some_and(|m| path.starts_with(m) && path != *m), "Choose a local source for this upload.");
        let info = look(&path)?;
        let root = info.is_dir().then(|| path.clone());
        stack.push(Item { path, name, info, parent: parent.clone(), label: label.clone(), root });
    }
    for item in &mut stack {
        let same_name = drive.listing(&parent).await?.get(&item.name).cloned().unwrap_or_default();
        if same_name.is_empty() {
            continue;
        }
        let can_merge = item.info.is_dir() && one_folder(&same_name).is_some();
        if item.info.is_file() && on_drive(&item.path, item.info.len(), &same_name).await?.is_some() {
            continue;
        }
        if choice.is_none() {
            return conflict(&item.name, can_merge);
        }
        if choice == Some("numbered") || !can_merge {
            let there = drive.listing(&parent).await?;
            item.name = numbered(&item.name, item.info.is_dir(), |n| roots.contains(n) || taken(&active, &parent, there, n));
            roots.insert(item.name.clone());
        }
    }

    let (mut uploads, mut there, mut empty) = (Vec::new(), Vec::new(), Vec::new());
    while let Some(Item { path, name, info, parent, label, root }) = stack.pop() {
        if j.stopped() {
            return Ok(None);
        }
        if info.is_dir() {
            let id = child_folder(&mut drive, &parent, &name, true).await?;
            let targets = drive.listing(&id).await?;
            let names = fs::read_dir(&path).and_then(|d| d.map(|e| Ok(e?.file_name())).collect::<std::io::Result<Vec<_>>>()).with_context(|| format!("Could not read “{}”", path.display()))?;
            let entries: HashSet<String> = names.iter().map(|n| n.to_string_lossy().into_owned()).collect();
            if let (true, true, Some(root)) = (names.is_empty(), cut, &root) {
                empty.push(json!({ "path": path.to_string_lossy(), "root": root.to_string_lossy() }));
            }
            for entry in names {
                let child = path.join(&entry);
                let info = look(&child)?;
                let mut to = entry.to_string_lossy().into_owned();
                if info.is_dir() && targets.get(&to).is_some_and(|l| one_folder(l).is_none()) {
                    to = numbered(&to, true, |n| entries.contains(n) || taken(&active, &id, targets, n));
                }
                stack.push(Item { path: child, name: to, info, parent: id.clone(), label: format!("{label} / {name}"), root: root.clone() });
            }
            continue;
        }
        anyhow::ensure!(info.is_file(), "“{name}” is a link or special file and cannot be uploaded.");
        let children = drive.listing(&parent).await?;
        let same_name = children.get(&name).map_or(&[][..], Vec::as_slice);
        let found = on_drive(&path, info.len(), same_name).await?;
        let mut to = name.clone();
        if !same_name.is_empty() && found.is_none() {
            if choice.is_none() {
                return conflict(&name, false);
            }
            to = numbered(&name, false, |n| taken(&active, &parent, children, n) || stack.iter().any(|e| e.parent == parent && e.name == n));
        }
        anyhow::ensure!(active.insert((parent.clone(), to.clone())), "An upload for “{to}” is already queued in that destination.");
        let mut v = json!({ "path": path.to_string_lossy(), "size": info.len(), "parentId": parent, "label": label, "fileName": to });
        if cut {
            v["signature"] = json!(signature(&info));
            v["root"] = json!(root.map(|r| r.to_string_lossy().into_owned()));
        }
        match found {
            Some((algo, hash)) => {
                (v["verified"], v["verifiedHash"]) = (json!(algo), json!(hash));
                there.push(v);
            }
            None => uploads.push(v),
        }
    }
    Ok(Some(json!({ "uploads": uploads, "there": there, "emptyDirs": empty })))
}

// ---- moving things on Drive ------------------------------------------------------------------------

/// The items on the way to `path`, My Drive first.
async fn resolve(drive: &mut Remote<'_>, path: &Value) -> Result<Vec<Value>> {
    let mut chain = vec![json!({ "id": "root", "name": "My Drive", "isFolder": true })];
    for part in strings(path) {
        let up = chain.last().expect("My Drive");
        anyhow::ensure!(is_folder(up), "“{}” is not a Drive folder.", up["name"].as_str().unwrap_or(""));
        let id = need(up, "id")?.to_owned();
        match drive.listing(&id).await?.get(&part).map(Vec::as_slice) {
            Some([one]) => chain.push(one.clone()),
            _ => anyhow::bail!("Drive item “{part}” is missing or ambiguous."),
        }
    }
    Ok(chain)
}

/// What is in a folder now, by name and in Drive's order.
async fn contents(j: &Job, id: &str) -> Result<(Vec<Value>, Listing)> {
    let mut all = list(&json!({ "token": j.token(), "parentId": id, "natural": true })).await?;
    let all = all.as_array_mut().map(std::mem::take).unwrap_or_default();
    let mut by_name = Listing::new();
    for f in &all {
        by_name.entry(f["name"].as_str().unwrap_or("").into()).or_default().push(f.clone());
    }
    Ok((all, by_name))
}

struct Relocate<'a> {
    j: &'a Job,
    cut: bool,
    /// My Drive's own id: Drive does not take "root" for a parent to add or remove.
    root: String,
}

impl Relocate<'_> {
    fn real<'b>(&'b self, id: &'b str) -> &'b str {
        if id == "root" {
            &self.root
        } else {
            id
        }
    }

    /// Moves or copies `item` from `parent` to `to` under `name`, or what is in it into the folder `merge`.
    fn go<'b>(&'b self, item: &'b Value, parent: &'b str, to: &'b str, name: &'b str, merge: Option<&'b str>) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'b>> {
        Box::pin(async move {
            anyhow::ensure!(!self.j.stopped(), "MeshDrop quit before this was done.");
            let id = need(item, "id")?;
            if is_folder(item) && (merge.is_some() || !self.cut) {
                let (children, _) = contents(self.j, id).await?;
                let (into, targets) = match merge {
                    Some(m) => (m.to_owned(), contents(self.j, m).await?.1),
                    None => (need(&folder(&json!({ "token": self.j.token(), "name": name, "parentId": to, "find": true })).await?, "id")?.to_owned(), Listing::new()),
                };
                let mut names: HashSet<String> = targets.keys().cloned().collect();
                for child in &children {
                    let name = child["name"].as_str().unwrap_or("");
                    let merge = targets.get(name).and_then(|l| one_folder(l)).filter(|_| is_folder(child));
                    let name = if names.contains(name) && merge.is_none() { numbered(name, is_folder(child), |n| names.contains(n)) } else { name.into() };
                    self.go(child, id, &into, &name, merge).await?;
                    names.insert(name);
                }
                if self.cut && contents(self.j, id).await?.0.is_empty() {
                    trash_one(&self.j.token(), id).await?;
                }
                return Ok(());
            }
            let what = format!("Could not {} “{name}” on Drive", if self.cut { "move" } else { "copy" });
            // once: a second try after a lost answer could copy it twice
            if self.cut {
                let url = api(&format!("files/{}?addParents={}&removeParents={}&fields=id", enc(id), enc(self.real(to)), enc(self.real(parent))));
                ask_times(1, "PATCH", &url, &self.j.token(), Some(json!({ "name": name })), &what).await?;
            } else {
                ask_times(1, "POST", &api(&format!("files/{}/copy?fields=id", enc(id))), &self.j.token(), Some(json!({ "name": name, "parents": [self.real(to)] })), &what).await?;
            }
            Ok(())
        })
    }
}

/// `{token, operation: new-folder|trash|relocate, destination: [name], name?, sources?: [[name]], cut?,
/// conflict?}`: `{message}`.
async fn manage(j: &Job, a: &Value) -> Result<Option<Value>> {
    let token = || j.token();
    let mut drive = Remote::new("", &token);
    let (operation, cut, choice) = (need(a, "operation")?, a["cut"] == true, text(a, "conflict"));
    let done = |message: &str| Ok(Some(json!({ "message": message })));
    let id = |f: &Value| f["id"].as_str().unwrap_or("").to_owned();
    let mut sources = Vec::new();
    for path in a["sources"].as_array().into_iter().flatten() {
        sources.push(resolve(&mut drive, path).await?);
    }
    let ids: HashSet<String> = sources.iter().map(|c| id(&c[c.len() - 1])).collect();
    anyhow::ensure!(
        ids.len() == sources.len() && !sources.iter().any(|c| c.len() < 2 || c[..c.len() - 1].iter().any(|f| ids.contains(&id(f)))),
        "Select each item once without also selecting its parent folder."
    );
    if operation == "trash" {
        for c in &sources {
            trash_one(&j.token(), &id(&c[c.len() - 1])).await?;
        }
        return done("Moved to Google Drive Trash.");
    }

    let chain = resolve(&mut drive, &a["destination"]).await?;
    let target = &chain[chain.len() - 1];
    anyhow::ensure!(is_folder(target), "Choose a Google Drive folder.");
    let to = id(target);
    let existing = drive.listing(&to).await?;
    if operation == "new-folder" {
        let name = need(a, "name")?;
        anyhow::ensure!(!existing.contains_key(name), "“{name}” already exists here.");
        folder(&json!({ "token": j.token(), "name": name, "parentId": to, "find": true })).await?;
        return done("Folder created on Google Drive.");
    }
    anyhow::ensure!(operation == "relocate", "Invalid mounted Drive action.");
    anyhow::ensure!(!chain.iter().any(|f| ids.contains(&id(f))), "Choose a destination outside the selected folders.");

    let mut names: HashSet<String> = existing.keys().cloned().collect();
    let mut plan = Vec::new();
    for c in &sources {
        let (item, parent) = (&c[c.len() - 1], id(&c[c.len() - 2]));
        if cut && parent == to {
            continue;
        }
        let name = item["name"].as_str().unwrap_or("");
        let match_id = existing.get(name).and_then(|l| one_folder(l)).filter(|m| is_folder(item) && *m != id(item));
        let collision = names.contains(name);
        if collision && choice.is_none() {
            return conflict(name, match_id.is_some());
        }
        let merge = match_id.filter(|_| collision && choice == Some("merge")).map(String::from);
        let name = if collision && merge.is_none() { numbered(name, is_folder(item), |n| names.contains(n)) } else { name.into() };
        names.insert(name.clone());
        plan.push((item, parent, name, merge));
    }
    if plan.is_empty() {
        return done("Already in this Google Drive folder.");
    }
    let root = ask("GET", &api("files/root?fields=id"), &j.token(), None, "Could not identify My Drive").await?;
    let r = Relocate { j, cut, root: need(&root, "id")?.into() };
    for (item, parent, name, merge) in &plan {
        r.go(item, parent, &to, name, merge.as_deref()).await?;
    }
    done(if cut { "Moved on Google Drive." } else { "Copied on Google Drive." })
}

// ---- WebDAV ----------------------------------------------------------------------------------------

fn unescape(part: &str) -> Result<String> {
    let mut out = Vec::new();
    let mut bytes = part.bytes();
    while let Some(b) = bytes.next() {
        out.push(match b {
            b'%' => {
                let hex = [bytes.next(), bytes.next()].map(|b| (b.unwrap_or(0) as char).to_digit(16));
                let [Some(hi), Some(lo)] = hex else { anyhow::bail!("URI malformed") };
                (hi * 16 + lo) as u8
            }
            b => b,
        });
    }
    String::from_utf8(out).context("URI malformed")
}

/// A part of a path in a link, written like `encodeURIComponent` does.
fn escape(part: &str) -> String {
    [("%21", "!"), ("%27", "'"), ("%28", "("), ("%29", ")"), ("%2A", "*")].iter().fold(enc(part), |s, (from, to)| s.replace(from, to))
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// `{token, method, path, depth?}`, `path` below `/webdav/` as it came: `{status, headers, body?}`; for a
/// GET of a file `{file: {id, mimeType}}`, whose bytes the app passes on.
async fn dav(a: &Value) -> Result<Value> {
    let method = need(a, "method")?;
    let token = need(a, "token")?.to_owned();
    let token = move || token.clone();
    let mut drive = Remote::new("", &token);
    let parts = text(a, "path").unwrap_or("").split('/').filter(|p| !p.is_empty()).map(unescape).collect::<Result<Vec<_>>>()?;
    let answer = |status: u16, body: &str| Ok(json!({ "status": status, "headers": {}, "body": body }));
    if method == "MKCOL" {
        let Some((name, up)) = parts.split_last() else { return answer(405, "") };
        let mut parent = String::from("root");
        for part in up {
            let next = drive.listing(&parent).await?.get(part).and_then(|l| l.iter().find(|f| is_folder(f))).and_then(|f| text(f, "id")).map(String::from);
            match next {
                Some(id) => parent = id,
                None => return answer(409, "Parent folder not found"),
            }
        }
        folder(&json!({ "token": token(), "name": name, "parentId": parent, "find": true })).await?;
        return answer(201, "");
    }
    let mut cur = json!({ "id": "root", "name": "My Drive", "isFolder": true });
    for part in &parts {
        let next = drive.listing(need(&cur, "id")?).await?.get(part).and_then(|l| l.first()).cloned();
        match next {
            Some(f) => cur = f,
            None => return answer(404, "Not found"),
        }
    }
    let kind = |f: &Value| f["mimeType"].as_str().filter(|m| !m.is_empty()).unwrap_or("application/octet-stream").to_owned();
    match method {
        "PROPFIND" => {
            let entry = |href: &str, f: &Value| {
                let props = if is_folder(f) {
                    "<D:resourcetype><D:collection/></D:resourcetype>".into()
                } else {
                    format!("<D:resourcetype/><D:getcontentlength>{}</D:getcontentlength><D:getcontenttype>{}</D:getcontenttype>", f["size"], xml(f["mimeType"].as_str().unwrap_or("")))
                };
                let name = xml(f["name"].as_str().unwrap_or(""));
                format!("<D:response><D:href>{}</D:href><D:propstat><D:prop><D:displayname>{name}</D:displayname>{props}</D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>", xml(href))
            };
            let slash = |f: &Value| if is_folder(f) { "/" } else { "" };
            let base = if parts.is_empty() { "/webdav/".into() } else { format!("/webdav/{}{}", parts.iter().map(|p| escape(p)).collect::<Vec<_>>().join("/"), slash(&cur)) };
            let mut body = entry(&base, &cur);
            if is_folder(&cur) && text(a, "depth") != Some("0") {
                let all = list(&json!({ "token": token(), "parentId": need(&cur, "id")?, "natural": true })).await?;
                for f in all.as_array().into_iter().flatten() {
                    body.push_str(&entry(&format!("{base}{}{}", escape(f["name"].as_str().unwrap_or("")), slash(f)), f));
                }
            }
            Ok(json!({
                "status": 207, "headers": { "Content-Type": "application/xml; charset=utf-8" },
                "body": format!("<?xml version=\"1.0\" encoding=\"utf-8\"?><D:multistatus xmlns:D=\"DAV:\">{body}</D:multistatus>"),
            }))
        }
        "GET" | "HEAD" if is_folder(&cur) => answer(200, "MeshDrop Google Drive WebDAV"),
        "HEAD" => Ok(json!({ "status": 200, "headers": { "Content-Type": kind(&cur), "Content-Length": cur["size"].to_string(), "Accept-Ranges": "bytes" } })),
        "GET" => Ok(json!({ "file": { "id": cur["id"], "mimeType": kind(&cur) } })),
        _ => answer(405, "Method Not Allowed"),
    }
}

/// The methods `driveMountPaste`, `driveMountManage`, `driveCutRemove`, `driveCutPrune` and `driveDav`; none of
/// these: nothing.
pub async fn call(m: &str, a: &Value) -> Option<Result<Value>> {
    Some(match m {
        "driveMountPaste" => begin(a.clone(), |j, a| Box::pin(async move { paste(&j, &a).await })),
        "driveMountManage" => begin(a.clone(), |j, a| Box::pin(async move { manage(&j, &a).await })),
        "driveCutRemove" => remove_cut(a),
        "driveCutPrune" => {
            for d in a["dirs"].as_array().into_iter().flatten() {
                if let (Some(path), Some(root)) = (text(d, "path"), text(d, "root")) {
                    prune(Path::new(path), Path::new(root));
                }
            }
            Ok(Value::Null)
        }
        "driveDav" => dav(a).await,
        _ => return None,
    })
}
