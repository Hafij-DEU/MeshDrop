//! What the core needs from the operating system where Linux/Android and Windows differ. The rest of
//! the core uses these names and stays the same on both.
//!
//! On Windows a file's Unix mode does not exist: `mode` is accepted and ignored there (what MeshDrop
//! keeps is in the user's own `%LOCALAPPDATA%`, which other users cannot read).

use std::fs::{File, Metadata, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

#[cfg(unix)]
pub use std::os::unix::fs::{DirBuilderExt, FileExt, OpenOptionsExt};

/// The user's home folder.
pub fn home() -> PathBuf {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    #[cfg(windows)]
    let first = var("USERPROFILE");
    #[cfg(not(windows))]
    let first = var("HOME");
    first.or_else(|| var("HOME")).unwrap_or_else(|| "/".into())
}

/// A path below a folder, with "/" between the names on every system.
pub fn slashed(rel: &Path) -> String {
    let s = rel.to_string_lossy().into_owned();
    if cfg!(windows) {
        s.replace('\\', "/")
    } else {
        s
    }
}

/// Listens on `port` (0: any) for IPv6 and IPv4 alike, on IPv4 only where there is no IPv6. Windows keeps an IPv6
/// socket to IPv6 unless told otherwise, so nobody would reach it over IPv4.
pub async fn listen_everywhere(port: u16) -> io::Result<tokio::net::TcpListener> {
    let both = || {
        let s = socket2::Socket::new(socket2::Domain::IPV6, socket2::Type::STREAM, Some(socket2::Protocol::TCP))?;
        s.set_only_v6(false)?;
        #[cfg(unix)] // on Windows this would let another program take the port over
        s.set_reuse_address(true)?;
        s.set_nonblocking(true)?;
        s.bind(&std::net::SocketAddr::from((std::net::Ipv6Addr::UNSPECIFIED, port)).into())?;
        s.listen(1024)?;
        tokio::net::TcpListener::from_std(s.into())
    };
    match both() {
        Ok(l) => Ok(l),
        // Windows would let IPv4 alone listen beside the program that has the port
        Err(e) if e.kind() == io::ErrorKind::AddrInUse => Err(e),
        Err(_) => tokio::net::TcpListener::bind((std::net::Ipv4Addr::UNSPECIFIED, port)).await,
    }
}

/// The next connection. An error is about one client (on Windows one that hung up too soon is an error here)
/// or passes by itself (too many open files), so a listener never ends because of it.
pub async fn accept(l: &tokio::net::TcpListener) -> (tokio::net::TcpStream, std::net::SocketAddr) {
    loop {
        match l.accept().await {
            Ok(c) => return c,
            Err(e) if matches!(e.kind(), io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted | io::ErrorKind::Interrupted) => {}
            Err(_) => tokio::time::sleep(std::time::Duration::from_millis(100)).await,
        }
    }
}

/// The file a download goes into: goes on after the `have` bytes in it, or starts empty at 0. Not `append` and then
/// `set_len(0)`: Windows refuses to shorten a file that is open for appending.
pub fn part_file(p: &Path, have: u64) -> io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.create(true);
    if have > 0 { o.append(true) } else { o.write(true).truncate(true) };
    o.open(p)
}

/// `root` with the "/"-separated `rel` below it. Name by name: on Windows `join` would keep the "/" inside,
/// and Explorer finds no file by such a path.
pub fn below(root: &Path, rel: &str) -> PathBuf {
    let mut p = root.to_path_buf();
    p.extend(rel.split('/').filter(|n| !n.is_empty()));
    p
}

/// Whether one name from another device can be one file name here. On Windows "\", ":" and a dot or
/// space at the end would name something else than what was asked for.
pub fn plain_name(name: &str) -> bool {
    !cfg!(windows) || !(name.contains(['\\', ':', '/']) || name.ends_with(['.', ' ']))
}

/// Node's name for an error, for those a Drive transfer looks at.
pub fn error_code(e: &io::Error) -> Option<&'static str> {
    Some(match errno(e)? {
        1 => "EPERM",
        2 => "ENOENT",
        5 => "EIO",
        6 => "ENXIO",
        13 => "EACCES",
        19 => "ENODEV",
        20 => "ENOTDIR",
        28 => "ENOSPC",
        116 => "ESTALE",
        _ => return None,
    })
}

/// No hard links here: EPERM, EACCES (Android's SELinux refuses them to every app), ENOTSUP, ENOSYS, EMLINK.
pub fn no_hardlink(e: &io::Error) -> bool {
    matches!(errno(e), Some(1 | 13 | 95 | 38 | 31))
}

/// EXDEV: the two places are on different drives.
pub fn other_drive(e: &io::Error) -> bool {
    errno(e) == Some(18)
}

#[cfg(unix)]
mod sys {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    pub fn set_mode(p: &Path, mode: u32) -> io::Result<()> {
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode))
    }

    /// Makes a secret's file readable by its owner only, when it is not yet.
    pub fn keep_private(p: &Path) -> io::Result<()> {
        if std::fs::metadata(p)?.permissions().mode() & 0o777 != 0o600 {
            set_mode(p, 0o600)?;
        }
        Ok(())
    }

    /// Which file or folder a path is (device, number): the same after a rename.
    pub fn file_id(p: &Path) -> io::Result<(u64, u64)> {
        std::fs::metadata(p).map(|m| (m.dev(), m.ino()))
    }

    /// The modification time in ms, with the fraction, as Node gives it.
    pub fn mtime_ms(m: &Metadata) -> f64 {
        m.mtime() as f64 * 1e3 + m.mtime_nsec() as f64 / 1e6
    }

    /// `dev:ino:size:mtimeMs:ctimeMs`, as the app (`sourceSignature`) writes it.
    pub fn signature(_: &Path, m: &Metadata) -> String {
        let ms = |s: i64, ns: i64| s as f64 * 1000.0 + ns as f64 / 1e6;
        format!("{}:{}:{}:{}:{}", m.dev() as f64, m.ino() as f64, m.size() as f64, ms(m.mtime(), m.mtime_nsec()), ms(m.ctime(), m.ctime_nsec()))
    }

    /// Whether a process of this number is there (and ours).
    pub fn is_running(pid: u32) -> bool {
        // SAFETY: signal 0 only checks that the process exists.
        unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
    }

    /// What is typed in the terminal stays hidden until this is dropped.
    pub struct Hidden(Option<libc::termios>);

    pub fn hide_typing() -> Hidden {
        // SAFETY: termios calls on stdin only, with a struct tcgetattr filled.
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(0, &mut t) != 0 {
                return Hidden(None);
            }
            let old = t;
            t.c_lflag &= !libc::ECHO;
            libc::tcsetattr(0, libc::TCSANOW, &t);
            Hidden(Some(old))
        }
    }

    impl Drop for Hidden {
        fn drop(&mut self) {
            if let Some(old) = &self.0 {
                // SAFETY: the settings tcgetattr gave.
                unsafe { libc::tcsetattr(0, libc::TCSANOW, old) };
            }
        }
    }

    pub fn is_program(p: &Path) -> bool {
        std::fs::metadata(p).is_ok_and(|m| m.mode() & 0o111 != 0)
    }

    pub fn writable_dir(p: &Path) -> bool {
        use std::os::unix::ffi::OsStrExt;
        // SAFETY: access(2) on a NUL-terminated path.
        p.is_dir() && std::ffi::CString::new(p.as_os_str().as_bytes()).is_ok_and(|c| unsafe { libc::access(c.as_ptr(), libc::W_OK | libc::X_OK) } == 0)
    }

    /// Opens `p`, but not through a link that stands there.
    pub fn open_nofollow(o: &mut OpenOptions, p: &Path) -> io::Result<File> {
        // O_NOFOLLOW from libc: its value differs on arm64
        o.custom_flags(libc::O_NOFOLLOW).open(p)
    }

    /// The file behind a descriptor the app gave up.
    ///
    /// # Safety
    /// The descriptor must be open and nobody else may close it.
    pub unsafe fn from_fd(fd: i64) -> io::Result<File> {
        Ok(std::os::fd::FromRawFd::from_raw_fd(fd as i32))
    }

    pub fn canonicalize(p: &Path) -> io::Result<PathBuf> {
        std::fs::canonicalize(p)
    }

    pub fn rename(from: &Path, to: &Path) -> io::Result<()> {
        std::fs::rename(from, to)
    }

    /// The error's number, as Linux numbers them.
    pub fn errno(e: &io::Error) -> Option<i32> {
        e.raw_os_error()
    }
}

#[cfg(windows)]
mod sys {
    use super::*;
    use std::ffi::c_void;
    use std::os::windows::fs::OpenOptionsExt as _;
    use std::os::windows::io::AsRawHandle;
    use std::time::Duration;

    #[repr(C)]
    #[derive(Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct HandleInfo {
        attributes: u32,
        created: FileTime,
        accessed: FileTime,
        written: FileTime,
        volume: u32,
        size_high: u32,
        size_low: u32,
        links: u32,
        index_high: u32,
        index_low: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct SystemTime {
        year: u16,
        month: u16,
        weekday: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        ms: u16,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetFileInformationByHandle(file: *mut c_void, info: *mut HandleInfo) -> i32;
        fn FileTimeToSystemTime(t: *const FileTime, out: *mut SystemTime) -> i32;
        fn SystemTimeToTzSpecificLocalTime(zone: *const c_void, utc: *const SystemTime, out: *mut SystemTime) -> i32;
        fn GetStdHandle(which: u32) -> *mut c_void;
        fn GetConsoleMode(console: *mut c_void, mode: *mut u32) -> i32;
        fn SetConsoleMode(console: *mut c_void, mode: u32) -> i32;
        fn GetExitCodeProcess(process: *mut c_void, code: *mut u32) -> i32;
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn TerminateProcess(process: *mut c_void, code: u32) -> i32;
        fn CloseHandle(h: *mut c_void) -> i32;
    }

    /// 100 ns steps from 1601 to 1970.
    const EPOCH: i64 = 116_444_736_000_000_000;

    pub trait FileExt {
        fn read_at(&self, buf: &mut [u8], at: u64) -> io::Result<usize>;
        fn read_exact_at(&self, buf: &mut [u8], at: u64) -> io::Result<()>;
        fn write_all_at(&self, buf: &[u8], at: u64) -> io::Result<()>;
    }

    /// Reads and writes at a place. Unlike on Unix the file's own position moves too, so a file read
    /// this way is not also read in order.
    impl FileExt for File {
        fn read_at(&self, buf: &mut [u8], at: u64) -> io::Result<usize> {
            std::os::windows::fs::FileExt::seek_read(self, buf, at)
        }

        fn read_exact_at(&self, mut buf: &mut [u8], mut at: u64) -> io::Result<()> {
            while !buf.is_empty() {
                match self.read_at(buf, at) {
                    Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                    Ok(n) => {
                        buf = &mut buf[n..];
                        at += n as u64;
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(e) => return Err(e),
                }
            }
            Ok(())
        }

        fn write_all_at(&self, mut buf: &[u8], mut at: u64) -> io::Result<()> {
            while !buf.is_empty() {
                match std::os::windows::fs::FileExt::seek_write(self, buf, at) {
                    Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                    Ok(n) => {
                        buf = &buf[n..];
                        at += n as u64;
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(e) => return Err(e),
                }
            }
            Ok(())
        }
    }

    pub trait OpenOptionsExt {
        fn mode(&mut self, mode: u32) -> &mut Self;
    }

    impl OpenOptionsExt for OpenOptions {
        fn mode(&mut self, _: u32) -> &mut Self {
            self
        }
    }

    pub trait DirBuilderExt {
        fn mode(&mut self, mode: u32) -> &mut Self;
    }

    impl DirBuilderExt for std::fs::DirBuilder {
        fn mode(&mut self, _: u32) -> &mut Self {
            self
        }
    }

    pub fn set_mode(_: &Path, _: u32) -> io::Result<()> {
        Ok(())
    }

    pub fn keep_private(_: &Path) -> io::Result<()> {
        Ok(())
    }

    /// A handle that only asks about a file or folder: it works on one that is open elsewhere.
    fn look(p: &Path) -> io::Result<File> {
        const BACKUP_SEMANTICS: u32 = 0x0200_0000; // or a folder cannot be opened
        OpenOptions::new().access_mode(0).custom_flags(BACKUP_SEMANTICS).open(p)
    }

    pub fn file_id(p: &Path) -> io::Result<(u64, u64)> {
        let f = look(p)?;
        let mut i = HandleInfo::default();
        // SAFETY: the handle is open and the struct is the one the call fills.
        if unsafe { GetFileInformationByHandle(f.as_raw_handle(), &mut i) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((i.volume as u64, (i.index_high as u64) << 32 | i.index_low as u64))
    }

    pub fn mtime_ms(m: &Metadata) -> f64 {
        let t = std::os::windows::fs::MetadataExt::last_write_time(m) as i64 - EPOCH;
        // in the same steps as Node, so the two give the same number to the last digit
        t.div_euclid(10_000_000) as f64 * 1e3 + (t.rem_euclid(10_000_000) * 100) as f64 / 1e6
    }

    /// `ino:size:mtimeMs`: the parts Node and this give alike on Windows.
    pub fn signature(p: &Path, m: &Metadata) -> String {
        format!("{}:{}:{}", file_id(p).unwrap_or_default().1 as f64, m.len() as f64, mtime_ms(m))
    }

    /// What Windows starts is known by the ending of its name.
    pub fn is_program(_: &Path) -> bool {
        false
    }

    pub fn writable_dir(p: &Path) -> bool {
        p.is_dir()
    }

    pub fn open_nofollow(o: &mut OpenOptions, p: &Path) -> io::Result<File> {
        if std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "a link stands there"));
        }
        o.open(p)
    }

    /// Only Android hands descriptors over.
    ///
    /// # Safety
    /// None needed: it always refuses.
    pub unsafe fn from_fd(_: i64) -> io::Result<File> {
        Err(io::ErrorKind::Unsupported.into())
    }

    /// The real path in its everyday form: `C:\x`, not `\\?\C:\x`.
    pub fn canonicalize(p: &Path) -> io::Result<PathBuf> {
        let real = std::fs::canonicalize(p)?;
        Ok(match real.to_str() {
            Some(s) => PathBuf::from(plain_path(s)),
            None => real,
        })
    }

    fn plain_path(s: &str) -> String {
        if let Some(share) = s.strip_prefix(r"\\?\UNC\") {
            return format!(r"\\{share}");
        }
        s.strip_prefix(r"\\?\").filter(|r| r.as_bytes().get(1) == Some(&b':')).unwrap_or(s).to_string()
    }

    /// Replaces `to`. A virus scanner or the indexer may hold a new file for a moment: tried again then.
    pub fn rename(from: &Path, to: &Path) -> io::Result<()> {
        let mut left = 10;
        loop {
            match std::fs::rename(from, to) {
                Err(e) if left > 0 && matches!(e.raw_os_error(), Some(5 | 32 | 33)) && !to.is_dir() => {
                    left -= 1;
                    std::thread::sleep(Duration::from_millis(20));
                }
                r => return r,
            }
        }
    }

    /// The error's number, as Linux numbers them: the rest of the core knows only those.
    pub fn errno(e: &io::Error) -> Option<i32> {
        Some(match e.raw_os_error()? {
            2 | 3 | 53 | 67 => 2,        // ENOENT: file, path, network path, network name not found
            4 => 24,                     // EMFILE
            5 | 32 | 33 => 13,           // EACCES: denied, or in use by another program
            1 | 50 => 95,                // ENOTSUP
            15 | 20 | 21 | 55 => 19,     // ENODEV: no such drive or unit, not ready, network resource gone
            17 => 18,                    // EXDEV
            19 => 30,                    // EROFS
            23 | 31 | 483 | 1117 => 5,   // EIO: CRC, general failure, device errors
            39 | 112 => 28,              // ENOSPC
            80 | 183 => 17,              // EEXIST
            111 | 206 => 36,             // ENAMETOOLONG
            145 => 39,                   // ENOTEMPTY
            267 => 20,                   // ENOTDIR
            1142 => 31,                  // EMLINK
            1295 => 122,                 // EDQUOT
            _ => return None,
        })
    }

    /// (year, month, day, hour, minute, second) in local time.
    pub fn local_parts(ms: u64) -> Option<(i32, i32, i32, i32, i32, i32)> {
        let t = (ms as i64).checked_mul(10_000)?.checked_add(EPOCH)?;
        let ft = FileTime { low: t as u32, high: (t >> 32) as u32 };
        let (mut utc, mut l) = (SystemTime::default(), SystemTime::default());
        // SAFETY: both calls only fill the struct they are given; no zone means the computer's own.
        let ok = unsafe { FileTimeToSystemTime(&ft, &mut utc) != 0 && SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut l) != 0 };
        ok.then_some((l.year as i32, l.month as i32, l.day as i32, l.hour as i32, l.minute as i32, l.second as i32))
    }

    /// Whether a process of this number is there.
    pub fn is_running(pid: u32) -> bool {
        const LOOK: u32 = 0x1000; // PROCESS_QUERY_LIMITED_INFORMATION
        const STILL_ACTIVE: u32 = 259;
        // SAFETY: the handle is checked and closed here.
        unsafe {
            let h = OpenProcess(LOOK, 0, pid);
            if h.is_null() {
                return false;
            }
            let mut code = 0;
            let ok = GetExitCodeProcess(h, &mut code) != 0;
            CloseHandle(h);
            ok && code == STILL_ACTIVE
        }
    }

    const STDIN: u32 = -10i32 as u32;

    /// What is typed in the terminal stays hidden until this is dropped.
    pub struct Hidden(Option<u32>);

    pub fn hide_typing() -> Hidden {
        const ECHO: u32 = 4;
        let mut mode = 0;
        // SAFETY: the handle is the program's own standard input; both calls only fail on a file.
        unsafe {
            let h = GetStdHandle(STDIN);
            if GetConsoleMode(h, &mut mode) == 0 || SetConsoleMode(h, mode & !ECHO) == 0 {
                return Hidden(None);
            }
        }
        Hidden(Some(mode))
    }

    impl Drop for Hidden {
        fn drop(&mut self) {
            if let Some(mode) = self.0 {
                // SAFETY: as above.
                unsafe { SetConsoleMode(GetStdHandle(STDIN), mode) };
            }
        }
    }

    /// Ends a program we started.
    pub fn end_process(pid: u32) {
        const TERMINATE: u32 = 1;
        // SAFETY: the handle is checked and closed here.
        unsafe {
            let h = OpenProcess(TERMINATE, 0, pid);
            if !h.is_null() {
                TerminateProcess(h, 1);
                CloseHandle(h);
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn everyday_paths() {
            assert_eq!(plain_path(r"\\?\C:\a\b"), r"C:\a\b");
            assert_eq!(plain_path(r"\\?\UNC\pc\share\a"), r"\\pc\share\a");
            assert_eq!(plain_path(r"\\?\Volume{1}\a"), r"\\?\Volume{1}\a");
            assert_eq!(plain_path(r"C:\a"), r"C:\a");
        }

        #[test]
        fn local_time_is_near_utc() {
            // 2026-06-15 12:00 UTC: the day is 14, 15 or 16 June in every zone
            let (y, m, d, ..) = local_parts(1_781_524_800_000).unwrap();
            assert_eq!((y, m), (2026, 6));
            assert!((14..=16).contains(&d));
        }
    }
}

pub use sys::*;

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("meshdrop-os-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[tokio::test]
    async fn listens_for_ipv4_and_ipv6() {
        let l = listen_everywhere(0).await.unwrap();
        let port = l.local_addr().unwrap().port();
        for ip in ["127.0.0.1", "::1"] {
            if ip == "::1" && !l.local_addr().unwrap().is_ipv6() {
                continue; // no IPv6 on this computer
            }
            let (c, _) = tokio::join!(tokio::net::TcpStream::connect((ip, port)), accept(&l));
            c.unwrap();
        }
        assert!(listen_everywhere(port).await.is_err(), "a port in use is refused");
    }

    #[test]
    fn a_download_goes_on_or_starts_again() {
        use std::io::Write;
        let d = dir("part");
        let p = d.join("p");
        for (have, add, want) in [(0, "abc", "abc"), (3, "def", "abcdef"), (0, "xy", "xy"), (0, "", "")] {
            part_file(&p, have).unwrap().write_all(add.as_bytes()).unwrap();
            assert_eq!(std::fs::read_to_string(&p).unwrap(), want);
        }
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn reads_and_writes_at_a_place() {
        let d = dir("at");
        let f = OpenOptions::new().read(true).write(true).create(true).truncate(true).mode(0o600).open(d.join("f")).unwrap();
        f.write_all_at(b"world", 6).unwrap();
        f.write_all_at(b"hello ", 0).unwrap();
        let mut b = [0u8; 11];
        f.read_exact_at(&mut b, 0).unwrap();
        assert_eq!(&b, b"hello world");
        assert_eq!(f.read_at(&mut b, 11).unwrap(), 0, "the end is no error");
        assert_eq!(f.read_exact_at(&mut b, 1).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_file_keeps_its_id_and_signature_until_it_changes() {
        let d = canonicalize(&dir("id")).unwrap();
        let (a, b) = (d.join("a"), d.join("b"));
        std::fs::write(&a, "1").unwrap();
        std::fs::write(&b, "1").unwrap();
        let sig = |p: &Path| signature(p, &std::fs::symlink_metadata(p).unwrap());
        let (id, first) = (file_id(&a).unwrap(), sig(&a));
        assert_ne!(id, file_id(&b).unwrap());
        assert_eq!(first, sig(&a));
        assert!(file_id(&d).is_ok(), "a folder has one too");
        rename(&a, &b).unwrap();
        assert_eq!(id, file_id(&b).unwrap(), "renamed over another file");
        std::fs::write(&b, "22").unwrap();
        assert_ne!(first, sig(&b));
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn names_the_missing_file_error() {
        let e = File::open(std::env::temp_dir().join("meshdrop-not-there")).unwrap_err();
        assert_eq!(error_code(&e), Some("ENOENT"));
    }

    #[test]
    fn joins_name_by_name() {
        let p = below(Path::new("top"), "a/b c/d.txt");
        assert_eq!(p, Path::new("top").join("a").join("b c").join("d.txt"));
        let sep = std::path::MAIN_SEPARATOR;
        assert_eq!(p.to_str().unwrap(), format!("top{sep}a{sep}b c{sep}d.txt"));
        assert_eq!(slashed(&p), "top/a/b c/d.txt");
        assert_eq!(below(Path::new("top"), ""), Path::new("top"));
    }

    #[test]
    fn a_name_is_one_name() {
        assert!(plain_name("a b.txt"));
        for n in ["..\\x", "C:", "a.", "a "] {
            assert_eq!(plain_name(n), !cfg!(windows), "{n}");
        }
    }
}
