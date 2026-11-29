//! Race-safe writes for Ski's own configuration and cache files.
//!
//! Files are written to a unique sibling temporary path in the same directory and moved into place
//! with `rename`, so concurrent readers always see a complete file instead of an empty or truncated
//! one. Read-modify-write paths can also wrap their work in [`with_lock`] to serialize concurrent
//! updates across threads and processes without leaving lock files on disk.
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_TMP: AtomicU64 = AtomicU64::new(0);

/// Returns `file`'s containing directory, falling back to `.` for bare file names.
pub(crate) fn parent_dir(file: &Path) -> &Path {
    match file.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    }
}

/// Runs `f` while holding an exclusive advisory lock on `dir`.
pub(crate) fn with_lock<R>(dir: &Path, f: impl FnOnce() -> R) -> R {
    let _ = std::fs::create_dir_all(dir);
    #[cfg(unix)]
    {
        let _guard = lock_dir(dir);
        f()
    }
    #[cfg(not(unix))]
    {
        static IN_PROCESS: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = IN_PROCESS.lock().unwrap_or_else(|e| e.into_inner());
        f()
    }
}

/// Writes `bytes` to `file` atomically via a unique sibling temporary file and `rename`.
///
/// If `file` is an existing symlink whose target resolves, updates the target in place so symlinked
/// dotfiles stay linked.
pub(crate) fn write(file: &Path, bytes: impl AsRef<[u8]>) -> io::Result<()> {
    let target = resolve_target(file);
    let dir = parent_dir(&target);
    std::fs::create_dir_all(dir)?;

    let mut attempts = 0;
    let (tmp, mut out) = loop {
        let mut name = OsString::from(".");
        if let Some(base) = target.file_name() {
            name.push(base);
        }
        let seq = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
        name.push(format!(".tmp.{}.{seq}", std::process::id()));
        let candidate = dir.join(name);
        match OpenOptions::new().write(true).create_new(true).open(&candidate) {
            Ok(f) => break (candidate, f),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && attempts < 16 => attempts += 1,
            Err(e) => return Err(e),
        }
    };

    if let Ok(meta) = std::fs::metadata(&target) {
        let _ = out.set_permissions(meta.permissions());
    }
    // No fsync: saves run on the UI thread on every folder change, and the rename alone is what
    // keeps other windows from reading a half-written file
    let res = out.write_all(bytes.as_ref());
    drop(out);
    let res = res.and_then(|()| std::fs::rename(&tmp, &target));
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

fn resolve_target(file: &Path) -> PathBuf {
    if std::fs::symlink_metadata(file).is_ok_and(|m| m.file_type().is_symlink())
        && let Ok(target) = std::fs::canonicalize(file)
    {
        return target;
    }
    file.to_path_buf()
}

#[cfg(unix)]
struct DirLock(File);

#[cfg(unix)]
impl Drop for DirLock {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        // SAFETY: `self.0` remains an open directory descriptor until dropped after this call.
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

#[cfg(unix)]
fn lock_dir(dir: &Path) -> Option<DirLock> {
    use std::os::fd::AsRawFd;
    let file = File::open(dir).ok()?;
    let fd = file.as_raw_fd();
    loop {
        // SAFETY: `fd` is a valid open file descriptor owned by `file`.
        let rc = unsafe { libc::flock(fd, libc::LOCK_EX) };
        if rc == 0 {
            return Some(DirLock(file));
        }
        if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let seq = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("ski_atomic_{name}_{}_{seq}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn atomic_write_never_exposes_empty_or_partial_content() {
        let dir = Arc::new(TempDir::new("race"));
        let file = Arc::new(dir.0.join("data.json"));
        write(&file, br#"{"writer":0,"seq":0,"pad":"initial"}"#).unwrap();

        let done = Arc::new(AtomicBool::new(false));
        let mut writers = Vec::new();
        for w in 0..4 {
            let file = Arc::clone(&file);
            writers.push(std::thread::spawn(move || {
                let pad = "x".repeat(4096);
                for seq in 0..40 {
                    let body = format!(r#"{{"writer":{w},"seq":{seq},"pad":"{pad}"}}"#);
                    write(&file, body).unwrap();
                }
            }));
        }
        let mut readers = Vec::new();
        for _ in 0..3 {
            let file = Arc::clone(&file);
            let done = Arc::clone(&done);
            readers.push(std::thread::spawn(move || {
                while !done.load(Ordering::Relaxed) {
                    let text = std::fs::read_to_string(&*file).unwrap();
                    let val: serde_json::Value = serde_json::from_str(&text)
                        .unwrap_or_else(|e| panic!("observed partial/invalid JSON ({e}): {text:?}"));
                    let pad = val["pad"].as_str().unwrap();
                    assert!(
                        pad == "initial" || (pad.len() == 4096 && pad.bytes().all(|b| b == b'x')),
                        "unexpected pad payload: {text:?}"
                    );
                }
            }));
        }
        for w in writers {
            w.join().unwrap();
        }
        done.store(true, Ordering::Relaxed);
        for r in readers {
            r.join().unwrap();
        }
        let leftover: Vec<_> = std::fs::read_dir(&dir.0)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.file_name()))
            .collect();
        assert_eq!(leftover, vec!["data.json"]);
    }

    #[test]
    fn with_lock_serializes_read_modify_write() {
        let dir = Arc::new(TempDir::new("lock"));
        let file = Arc::new(dir.0.join("count.txt"));
        write(&file, b"0").unwrap();

        let mut threads = Vec::new();
        for _ in 0..6 {
            let dir = Arc::clone(&dir);
            let file = Arc::clone(&file);
            threads.push(std::thread::spawn(move || {
                for _ in 0..30 {
                    with_lock(&dir.0, || {
                        let cur: u64 = std::fs::read_to_string(&*file).unwrap().trim().parse().unwrap();
                        write(&file, (cur + 1).to_string()).unwrap();
                    });
                }
            }));
        }
        for t in threads {
            t.join().unwrap();
        }
        let final_count: u64 = std::fs::read_to_string(&*file).unwrap().trim().parse().unwrap();
        assert_eq!(final_count, 180);
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_preserves_symlink_target_and_permissions() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = TempDir::new("symlink");
        let target_dir = dir.0.join("dotfiles");
        let config_dir = dir.0.join("config");
        std::fs::create_dir_all(&target_dir).unwrap();
        std::fs::create_dir_all(&config_dir).unwrap();

        let real = target_dir.join("settings.json");
        std::fs::write(&real, br#"{"theme":"nord"}"#).unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();

        let link = config_dir.join("settings.json");
        symlink(&real, &link).unwrap();

        write(&link, br#"{"theme":"light"}"#).unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read_to_string(&real).unwrap(), r#"{"theme":"light"}"#);
        assert_eq!(std::fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o600);
    }
}
