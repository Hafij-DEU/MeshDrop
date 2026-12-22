//! Uploading a folder to Google Drive: what of it is there already and what is to be uploaded, making its
//! folders on Drive, and the check that everything arrived.
//!
//! Each of these runs as a job of `drive_sync`: `driveFolderPlan`, `driveFolderMake`, `driveFolderVerify`
//! and `driveFilesPlan` give its number, `driveSyncWait` its news and its `end`, `driveSyncStop` stops it.

use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::drive::{digest, folder, list, need, text};
use crate::drive_sync::{begin, on_drive, scan, Found, Job, Remote};

fn strings(a: &Value, k: &str) -> Vec<String> {
    a[k].as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect()
}

fn file_name(p: &Path) -> String {
    p.file_name().unwrap_or(p.as_os_str()).to_string_lossy().into_owned()
}

/// A path below the folder with `/` between its parts, whatever the system uses.
fn slashed(rel: &str) -> String {
    if cfg!(windows) {
        rel.replace('\\', "/")
    } else {
        rel.into()
    }
}

async fn files_of(root: &Path) -> Result<(Vec<Found>, bool)> {
    let root = root.to_path_buf();
    Ok(tokio::task::spawn_blocking(move || scan(&root, false)).await?)
}

/// A folder's place on Drive, as far as it exists there.
#[derive(Clone)]
struct Place {
    id: Option<String>,
    /// Something else has its name, or the name of a folder above it.
    conflict: bool,
}

async fn place(drive: &mut Remote<'_>, known: &mut HashMap<String, Place>, dir: &str) -> Result<Place> {
    let (mut at, mut here) = (String::new(), known[""].clone());
    for part in dir.split('/').filter(|p| !p.is_empty()) {
        if !at.is_empty() {
            at.push('/');
        }
        at.push_str(part);
        if let Some(p) = known.get(&at) {
            here = p.clone();
            continue;
        }
        let next = match &here.id {
            Some(id) => {
                let same_name = drive.listing(id).await?.get(part).map_or(&[][..], Vec::as_slice);
                let one = (same_name.len() == 1 && same_name[0]["isFolder"] == true).then(|| same_name[0]["id"].as_str().map(String::from)).flatten();
                Place { conflict: here.conflict || (!same_name.is_empty() && one.is_none()), id: one }
            }
            None => Place { id: None, conflict: here.conflict },
        };
        known.insert(at.clone(), next.clone());
        here = next;
    }
    Ok(here)
}

/// `{token, localPath, parentId, rootId?, skip: [path], queued: [[path, folder id]]}`: `{found, files, root?,
/// conflicts, planned: [{path, dir, size}], there: [{path, parentId, size, verified, verifiedHash}], known}`.
/// Only reads Drive. `found` counts all files of the folder, `files` those not in `skip`; `known` has the
/// folders that are on Drive, by path.
async fn plan(j: &Job, a: &Value) -> Result<Option<Value>> {
    let local = PathBuf::from(need(a, "localPath")?);
    let token = || j.token();
    let (all, _) = files_of(&local).await?;
    let found = all.len();
    let skip: HashSet<String> = strings(a, "skip").into_iter().collect();
    let files: Vec<Found> = all.into_iter().filter(|f| !skip.contains(&*f.path.to_string_lossy())).collect();
    j.news(|n| n.total = files.len());
    let mut root = text(a, "rootId").map(String::from);
    if files.is_empty() {
        return Ok(Some(json!({ "found": found, "files": 0, "root": root, "conflicts": 0, "planned": [], "there": [], "known": {} })));
    }
    let mut drive = Remote::new("", &token);
    if root.is_none() {
        let name = file_name(&local);
        let same_name = drive.listing(need(a, "parentId")?).await?.get(&name).cloned().unwrap_or_default();
        match &same_name[..] {
            [] => {}
            [one] if one["isFolder"] == true => root = Some(need(one, "id")?.into()),
            _ => anyhow::bail!("Choose a different Drive destination. \"{name}\" already exists there and does not identify one folder."),
        }
    }
    let pair = |v: &Value| Some((v[0].as_str()?.to_owned(), v[1].as_str()?.to_owned()));
    let queued: HashSet<(String, String)> = a["queued"].as_array().into_iter().flatten().filter_map(pair).collect();
    let mut known = HashMap::from([(String::new(), Place { id: root.clone(), conflict: false })]);
    let (mut planned, mut there, mut conflicts) = (Vec::new(), Vec::new(), 0);
    for (i, f) in files.iter().enumerate() {
        if j.stopped() {
            return Ok(None);
        }
        j.news(|n| n.checked = i);
        let rel = slashed(&f.rel);
        let (dir, name) = rel.rsplit_once('/').unwrap_or(("", &rel));
        let to = place(&mut drive, &mut known, dir).await?;
        let path = f.path.to_string_lossy().into_owned();
        // the folder may have changed since it was scanned
        let size = match fs::metadata(&f.path) {
            Ok(m) if m.is_file() => m.len(),
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {
                conflicts += 1;
                continue;
            }
        };
        if to.conflict || to.id.as_ref().is_some_and(|id| queued.contains(&(path.clone(), id.clone()))) {
            conflicts += 1;
            continue;
        }
        let same_name = match &to.id {
            Some(id) => drive.listing(id).await?.get(name).cloned().unwrap_or_default(),
            None => Vec::new(),
        };
        if same_name.is_empty() {
            planned.push(json!({ "path": path, "dir": dir, "size": size }));
            continue;
        }
        let files_there: Vec<Value> = same_name.into_iter().filter(|f| f["isFolder"] != true).collect();
        match on_drive(&f.path, size, &files_there).await {
            Ok(Some((algo, hash))) => there.push(json!({ "path": path, "parentId": to.id, "size": size, "verified": algo, "verifiedHash": hash })),
            Err(e) if f.path.exists() => return Err(e),
            _ => conflicts += 1,
        }
    }
    let known: HashMap<String, String> = known.into_iter().filter_map(|(dir, p)| Some((dir, p.id?))).collect();
    Ok(Some(json!({ "found": found, "files": files.len(), "root": root, "conflicts": conflicts, "planned": planned, "there": there, "known": known })))
}

/// `{token, rootId?, name?, parentId?, known: {dir: id}, dirs: [dir]}`: finds or makes these folders below
/// the root, and the root itself (`name` in `parentId`) without a `rootId`. News `made`: their ids, by path;
/// the root's is "".
async fn make(j: &Job, a: &Value) -> Result<Option<Value>> {
    let token = || j.token();
    let root = match text(a, "rootId") {
        Some(id) => id.to_owned(),
        None => {
            let f = folder(&json!({ "token": j.token(), "name": need(a, "name")?, "parentId": need(a, "parentId")?, "find": true })).await?;
            need(&f, "id")?.to_owned()
        }
    };
    j.news(|n| n.made.insert(String::new(), json!(root)));
    let mut drive = Remote::new(&root, &token);
    for (dir, id) in a["known"].as_object().into_iter().flatten() {
        if let (false, Some(id)) = (dir.is_empty(), id.as_str()) {
            drive.know(dir, id);
        }
    }
    for dir in strings(a, "dirs") {
        if j.stopped() {
            return Ok(None);
        }
        let id = drive.ensure(&slashed(&dir)).await?;
        j.news(|n| n.made.insert(dir, json!(id)));
    }
    Ok(Some(json!({})))
}

/// `{token, paths, parentId}`: `{planned: [{path, size}], there}`, `there` counting the files that are in
/// that Drive folder already.
async fn plan_files(j: &Job, a: &Value) -> Result<Option<Value>> {
    let paths = strings(a, "paths");
    j.news(|n| n.total = paths.len());
    let token = || j.token();
    let mut drive = Remote::new("", &token);
    let parent = need(a, "parentId")?;
    let (mut planned, mut there) = (Vec::new(), 0);
    for (i, path) in paths.iter().enumerate() {
        if j.stopped() {
            return Ok(None);
        }
        j.news(|n| n.checked = i);
        let name = file_name(Path::new(path));
        let m = fs::metadata(path).with_context(|| format!("Could not read \"{name}\""))?;
        anyhow::ensure!(m.is_file(), "\"{name}\" is not a file.");
        let same_name: Vec<Value> = drive.listing(parent).await?.get(&name).into_iter().flatten().filter(|f| f["isFolder"] != true).cloned().collect();
        if on_drive(Path::new(path), m.len(), &same_name).await?.is_some() {
            there += 1;
        } else {
            planned.push(json!({ "path": path, "size": m.len() }));
        }
    }
    Ok(Some(json!({ "planned": planned, "there": there })))
}

/// `{token, localPath, driveFolderId}`: whether every file here is on Drive, the same: the numbers and
/// lists of the report.
async fn verify(j: &Job, a: &Value) -> Result<Option<Value>> {
    let local = need(a, "localPath")?;
    anyhow::ensure!(Path::new(local).exists(), "Local folder not found: {local}");
    let (files, complete) = files_of(Path::new(local)).await?;
    j.news(|n| n.total = files.len());

    let mut remote: HashMap<String, Value> = HashMap::new();
    let mut folders = vec![(need(a, "driveFolderId")?.to_owned(), String::new())];
    while let Some((id, prefix)) = folders.pop() {
        if j.stopped() {
            return Ok(None);
        }
        let all = list(&json!({ "token": j.token(), "parentId": id, "natural": true })).await?;
        for f in all.as_array().into_iter().flatten() {
            let rel = format!("{prefix}{}", f["name"].as_str().unwrap_or(""));
            if f["isFolder"] == true {
                folders.push((need(f, "id")?.into(), format!("{rel}/")));
                continue;
            }
            // of several files with one name, the newest
            let time = |v: &Value| v["modifiedTime"].as_str().unwrap_or("").to_owned();
            if remote.get(&rel).is_none_or(|old| time(f) > time(old)) {
                remote.insert(rel, f.clone());
            }
        }
    }

    let (mut missing, mut mismatched) = (Vec::new(), Vec::new());
    let (mut total, mut good, mut good_bytes, mut sha, mut matched) = (0, 0, 0, false, 0);
    for (i, f) in files.iter().enumerate() {
        if j.stopped() {
            return Ok(None);
        }
        j.news(|n| n.checked = i);
        let rel = slashed(&f.rel);
        let size = fs::metadata(&f.path)?.len();
        total += size;
        let mut issue = json!({ "localPath": f.path.to_string_lossy(), "relPath": rel, "size": size });
        let Some(there) = remote.get(&rel) else {
            missing.push(issue);
            continue;
        };
        matched += 1;
        let there_size = there["size"].as_u64().unwrap_or(0);
        let mut reason = None;
        if there_size != size {
            reason = Some(format!("Size mismatch (local {size} B vs Drive {there_size} B)"));
        } else {
            let sum = [("sha256", "sha256Checksum", "SHA-256"), ("md5", "md5Checksum", "MD5")].into_iter().find_map(|(algo, key, label)| Some((algo, text(there, key)?, label)));
            if let Some((algo, sum, label)) = sum {
                sha |= algo == "sha256";
                if !digest(&fs::File::open(&f.path)?, algo).await?.eq_ignore_ascii_case(sum) {
                    reason = Some(format!("{label} checksum mismatch"));
                }
            }
        }
        match reason {
            Some(r) => {
                issue["reason"] = json!(r);
                mismatched.push(issue);
            }
            None => {
                good += 1;
                good_bytes += size;
            }
        }
    }
    Ok(Some(json!({
        "totalLocalFiles": files.len(), "totalLocalBytes": total, "verifiedFiles": good, "verifiedBytes": good_bytes,
        "extraRemoteFiles": remote.len() - matched, "algorithm": if sha { "SHA-256" } else { "MD5" },
        // a folder that could not be read may hold files that are not on Drive
        "safeToDelete": complete && !files.is_empty() && good == files.len(),
        "missing": missing, "mismatched": mismatched,
    })))
}

/// The methods `driveFolderPlan`, `driveFolderMake`, `driveFolderVerify` and `driveFilesPlan`; none of these: nothing.
pub fn call(m: &str, a: &Value) -> Option<Result<Value>> {
    let a = a.clone();
    Some(match m {
        "driveFolderPlan" => begin(a, |j, a| Box::pin(async move { plan(&j, &a).await })),
        "driveFolderMake" => begin(a, |j, a| Box::pin(async move { make(&j, &a).await })),
        "driveFolderVerify" => begin(a, |j, a| Box::pin(async move { verify(&j, &a).await })),
        "driveFilesPlan" => begin(a, |j, a| Box::pin(async move { plan_files(&j, &a).await })),
        _ => return None,
    })
}
