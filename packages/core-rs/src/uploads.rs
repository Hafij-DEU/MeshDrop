//! Landing received files in the inbox, as `ensureDir` and `land` in `guest/uploads.ts`: folders are
//! created one level at a time (a symlink is never followed), and a file never replaces an existing
//! one (it takes the next free "name (n)").

use crate::sanitize::unique_name;
use anyhow::{bail, Result};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// `root/parts...`, creating each level; an existing non-folder (or a symlink) is an error.
pub fn ensure_dir(root: &Path, parts: &[&str]) -> Result<PathBuf> {
    std::fs::create_dir_all(root)?;
    let mut cur = root.to_path_buf();
    for part in parts {
        cur = cur.join(part);
        if let Err(e) = std::fs::create_dir(&cur) {
            if e.kind() != ErrorKind::AlreadyExists {
                return Err(e.into());
            }
        }
        if !std::fs::symlink_metadata(&cur)?.is_dir() {
            bail!("not a folder: {}", cur.display());
        }
    }
    Ok(cur)
}

/// No hard links here: EPERM, EACCES (Android's SELinux refuses them to every app), ENOTSUP, ENOSYS, EMLINK.
pub(crate) fn no_hardlink(e: &std::io::Error) -> bool {
    matches!(e.raw_os_error(), Some(1 | 13 | 95 | 38 | 31))
}

/// Moves `part` into `dir` as `base` or the next free "name (n)": never over an existing file.
pub fn land(part: &Path, dir: &Path, base: &str) -> Result<PathBuf> {
    loop {
        let dest = dir.join(unique_name(dir, base)?);
        match std::fs::hard_link(part, &dest) {
            Ok(()) => {
                let _ = std::fs::remove_file(part);
                return Ok(dest);
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue, // lost a race for this name
            Err(e) if e.raw_os_error() == Some(18) => {
                // EXDEV: copy without replacing
                let mut src = std::fs::File::open(part)?;
                let mut out = match std::fs::OpenOptions::new().write(true).create_new(true).open(&dest) {
                    Ok(f) => f,
                    Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                    Err(e) => return Err(e.into()),
                };
                std::io::copy(&mut src, &mut out)?;
                let _ = std::fs::remove_file(part);
                return Ok(dest);
            }
            Err(e) if no_hardlink(&e) => {
                std::fs::rename(part, &dest)?; // no hard links here: tiny window, the name was just checked free
                return Ok(dest);
            }
            Err(e) => return Err(e.into()),
        }
    }
}
