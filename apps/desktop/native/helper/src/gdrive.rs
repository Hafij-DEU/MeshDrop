//! The folder side of Google Drive live sync (`meshdrop-helper`); Drive itself is in core-rs/src/drive.rs.
//!
//! Subcommands:
//! - `gdrive-scan <dir>`       : Parallel rayon recursive folder scan + stat -> JSON array.
//! - `gdrive-watch <dir>`      : Native Linux `notify` (inotify) recursive folder watcher emitting
//!                               debounced JSON `{"event":"changed"}` lines on stdout.

use anyhow::{Context, Result};
use notify::{Config as NotifyConfig, RecommendedWatcher, RecursiveMode, Watcher};
use rayon::prelude::*;
use serde::Serialize;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant, UNIX_EPOCH};

// ---------------------------------------------------------------------------
// 1. Parallel folder scanner (`gdrive-scan`)
// ---------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ScannedFile {
    path: String,
    rel: String,
    size: u64,
    mtime_ms: u64,
}

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut subdirs = Vec::new();
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let p = entry.path();
        if ft.is_dir() {
            subdirs.push(p);
        } else if ft.is_file() {
            out.push(p);
        }
    }
    for sub in subdirs {
        collect_files(&sub, out);
    }
}

pub fn run_scan(args: &[String]) -> Result<()> {
    let dir = args
        .first()
        .context("usage: meshdrop-helper gdrive-scan <dir>")?;
    let root = PathBuf::from(dir);
    let mut paths = Vec::new();
    collect_files(&root, &mut paths);

    let scanned: Vec<ScannedFile> = paths
        .par_iter()
        .filter_map(|p| {
            let meta = fs::metadata(p).ok()?;
            if !meta.is_file() {
                return None;
            }
            let mtime_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            let rel = p.strip_prefix(&root).ok()?.to_string_lossy().into_owned();
            Some(ScannedFile {
                path: p.to_string_lossy().into_owned(),
                rel,
                size: meta.len(),
                mtime_ms,
            })
        })
        .collect();

    println!("{}", serde_json::to_string(&scanned)?);
    Ok(())
}

// ---------------------------------------------------------------------------
// 2. Native Linux `notify` Live Sync Watcher (`gdrive-watch <dir>`)
// ---------------------------------------------------------------------------

pub fn run_watch(args: &[String]) -> Result<()> {
    let dir = args
        .first()
        .context("usage: meshdrop-helper gdrive-watch <dir>")?;
    let (tx, rx) = mpsc::channel();
    let mut watcher = RecommendedWatcher::new(
        move |res| {
            let _ = tx.send(res);
        },
        NotifyConfig::default(),
    )?;
    watcher.watch(Path::new(dir), RecursiveMode::Recursive)?;

    let mut pending_since: Option<Instant> = None;
    let debounce = Duration::from_millis(1500);
    let stdout = io::stdout();
    loop {
        match rx.recv_timeout(Duration::from_millis(300)) {
            Ok(Ok(_event)) => {
                pending_since = Some(Instant::now());
            }
            Ok(Err(_)) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Some(t) = pending_since {
                    if t.elapsed() >= debounce {
                        pending_since = None;
                        let mut lock = stdout.lock();
                        if writeln!(lock, r#"{{"event":"changed"}}"#).is_err() {
                            break;
                        }
                        let _ = lock.flush();
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    Ok(())
}
