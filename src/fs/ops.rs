//! File operations: copy, move, compress and extract. Everything here blocks, so the app runs
//! it on a worker thread through the engine (`fs::engine`).
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

use super::engine::{self, Shared};
use crate::i18n::tr;

/// Copies keep their permissions where the file system has them. Windows shares (SMB through
/// GVfs), FAT and exFAT drives and some FUSE mounts refuse to change them; the copy itself is
/// still good, so that refusal is not an error.
pub fn keep_mode(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(e) if matches!(e.raw_os_error(), Some(libc::EOPNOTSUPP | libc::ENOSYS | libc::EPERM)) => Ok(()),
        other => other,
    }
}

/// A name for `name` inside `dir` that does not exist yet: `a.txt`, `a (copy).txt`, `a (copy 2).txt`, ...
pub fn unique_path(dir: &Path, name: &std::ffi::OsStr, suffix: &str) -> PathBuf {
    unique_path_where(dir, name, suffix, |_| false)
}

/// Like `unique_path`, and also steers clear of the paths `reserved` says are about to be used.
pub fn unique_path_where(dir: &Path, name: &std::ffi::OsStr, suffix: &str, reserved: impl Fn(&Path) -> bool) -> PathBuf {
    let free = |p: &Path| p.symlink_metadata().is_err() && !reserved(p);
    let direct = dir.join(name);
    if free(&direct) {
        return direct;
    }
    let name = name.to_string_lossy();
    let (stem, ext) = split_name(&name);
    for n in 1.. {
        let tag = if n == 1 { format!(" ({suffix})") } else { format!(" ({suffix} {n})") };
        let candidate = dir.join(format!("{stem}{tag}{ext}"));
        if free(&candidate) {
            return candidate;
        }
    }
    unreachable!()
}

/// `("archive", ".tar.gz")` / `("photo", ".png")` / `("Makefile", "")`.
fn split_name(name: &str) -> (&str, &str) {
    for double in [".tar.gz", ".tar.xz", ".tar.bz2", ".tar.zst"] {
        if let Some(stem) = name.strip_suffix(double)
            && !stem.is_empty() {
                return (stem, &name[stem.len()..]);
            }
    }
    match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    }
}

fn copy_tree(src: &Path, dst: &Path) -> io::Result<()> {
    let meta = src.symlink_metadata()?;
    if meta.file_type().is_symlink() {
        std::os::unix::fs::symlink(std::fs::read_link(src)?, dst)
    } else if meta.is_dir() {
        std::fs::create_dir(dst)?;
        for entry in std::fs::read_dir(src)? {
            let entry = entry?;
            copy_tree(&entry.path(), &dst.join(entry.file_name()))?;
        }
        keep_mode(std::fs::set_permissions(dst, meta.permissions()))
    } else {
        // Not `std::fs::copy`: it fails the whole copy when the target refuses the permissions
        let mut reader = std::fs::File::open(src)?;
        let mut writer = std::fs::File::create(dst)?;
        io::copy(&mut reader, &mut writer)?;
        keep_mode(writer.set_permissions(meta.permissions()))
    }
}

/// Rename `src` to the exact path `dst`, copying across filesystems when it has to.
pub fn move_path(src: &Path, dst: &Path) -> io::Result<()> {
    match std::fs::rename(src, dst) {
        Ok(()) => Ok(()),
        // Different filesystem: copy, then remove the original
        Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
            copy_tree(src, dst)?;
            remove_tree(src)
        }
        Err(e) => Err(e),
    }
}

/// Delete a file, symlink or whole folder.
pub fn remove_tree(path: &Path) -> io::Result<()> {
    if path.is_dir() && !path.is_symlink() { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveFormat {
    Zip,
    TarGz,
    TarXz,
    TarBz2,
    TarZst,
    SevenZ,
}

impl ArchiveFormat {
    pub const ALL: [ArchiveFormat; 6] = [
        ArchiveFormat::Zip,
        ArchiveFormat::TarGz,
        ArchiveFormat::TarXz,
        ArchiveFormat::TarBz2,
        ArchiveFormat::TarZst,
        ArchiveFormat::SevenZ,
    ];

    pub fn extension(self) -> &'static str {
        match self {
            ArchiveFormat::Zip => ".zip",
            ArchiveFormat::TarGz => ".tar.gz",
            ArchiveFormat::TarXz => ".tar.xz",
            ArchiveFormat::TarBz2 => ".tar.bz2",
            ArchiveFormat::TarZst => ".tar.zst",
            ArchiveFormat::SevenZ => ".7z",
        }
    }

    /// Zip and tar.gz are built in; the rest need the system's `tar` / `7z` and their compressors.
    pub fn available(self) -> bool {
        match self {
            ArchiveFormat::Zip | ArchiveFormat::TarGz => true,
            ArchiveFormat::TarXz => have("xz"),
            ArchiveFormat::TarBz2 => have("bzip2"),
            ArchiveFormat::TarZst => have("zstd"),
            ArchiveFormat::SevenZ => have("7z") || have("7za"),
        }
    }
}

pub fn have(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(program).is_file()))
}

pub fn seven_zip() -> &'static str {
    if have("7z") { "7z" } else { "7za" }
}

/// Whether the installed `7z` / `7za` was built with a RAR codec. NixOS's `p7zip`, for example,
/// omits the unfree RAR plugin and fails on `.rar` archives.
pub fn seven_zip_supports_rar() -> bool {
    if !(have("7z") || have("7za")) {
        return false;
    }
    let Ok(output) = Command::new(seven_zip()).arg("i").stdin(Stdio::null()).output() else {
        return false;
    };
    seven_zip_info_has_rar(&String::from_utf8_lossy(&output.stdout))
}

fn seven_zip_info_has_rar(info: &str) -> bool {
    info.lines()
        .skip_while(|l| !l.starts_with("Formats:"))
        .skip(1)
        .take_while(|l| !l.trim().is_empty())
        .any(|l| l.split_whitespace().any(|w| w.eq_ignore_ascii_case("rar") || w.eq_ignore_ascii_case("rar5")))
}

/// Whether `path` looks like an archive this module can unpack.
pub fn is_archive(path: &Path) -> bool {
    let name = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    [
        ".zip", ".jar", ".apk", ".tar", ".tar.gz", ".tgz", ".tar.xz", ".txz", ".tar.bz2", ".tbz2", ".tar.zst", ".tzst",
        ".gz", ".xz", ".bz2", ".zst", ".7z", ".rar", ".iso", ".cab", ".deb", ".rpm",
    ]
    .iter()
    .any(|ext| name.ends_with(ext))
}

/// Whether opening `path` unpacks it next to itself, as on macOS. Archives that are programs or
/// disk images (`.jar`, `.apk`, `.iso`, `.deb`, ...) still go to the app that handles them.
pub fn unpacks_on_open(path: &Path) -> bool {
    let name = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    is_archive(path) && ![".jar", ".apk", ".iso", ".cab", ".deb", ".rpm"].iter().any(|ext| name.ends_with(ext))
}

/// Folder name an archive extracts into: `photos.tar.gz` -> `photos`.
pub fn archive_stem(path: &Path) -> String {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    for ext in [".tar.gz", ".tar.xz", ".tar.bz2", ".tar.zst", ".tgz", ".txz", ".tbz2", ".tzst"] {
        if let Some(stem) = name.strip_suffix(ext) {
            return stem.to_owned();
        }
    }
    split_name(&name).0.to_owned()
}

/// Pack `sources` (all in the same folder) into the archive `out`, counting the bytes packed into
/// `shared`; pausing and cancelling the job work through it too.
pub fn compress(sources: &[PathBuf], out: &Path, format: ArchiveFormat, shared: &Shared) -> io::Result<()> {
    let base = sources
        .first()
        .and_then(|p| p.parent())
        .ok_or_else(|| io::Error::other(tr("Nothing to compress")))?
        .to_path_buf();
    let names: Vec<_> = sources.iter().filter_map(|p| p.file_name().map(|n| n.to_owned())).collect();
    let (mut files, mut bytes) = (0, 0);
    for source in sources {
        engine::measure(source, &mut files, &mut bytes);
    }
    shared.files_total.store(files, Relaxed);
    shared.bytes_total.store(bytes, Relaxed);
    let result = match format {
        ArchiveFormat::Zip => write_zip(&base, &names, out, shared),
        ArchiveFormat::TarGz => {
            let encoder = flate2::write::GzEncoder::new(std::fs::File::create(out)?, flate2::Compression::default());
            write_tar(encoder, &base, &names, shared)?.finish().map(|_| ())
        }
        ArchiveFormat::TarXz | ArchiveFormat::TarBz2 | ArchiveFormat::TarZst => {
            // The tar stream is made here and piped through the compressor, so every byte is counted
            let mut cmd = Command::new(match format {
                ArchiveFormat::TarXz => "xz",
                ArchiveFormat::TarBz2 => "bzip2",
                _ => "zstd",
            });
            cmd.arg("-c").stdin(Stdio::piped()).stdout(std::fs::File::create(out)?).stderr(Stdio::piped());
            if format == ArchiveFormat::TarZst {
                cmd.arg("-q");
            }
            let mut child = cmd.spawn()?;
            let stdin = child.stdin.take().ok_or_else(|| io::Error::other("no pipe to the compressor"))?;
            let written = write_tar(stdin, &base, &names, shared).map(drop);
            if let Err(e) = written {
                let _ = child.kill();
                let output = child.wait_with_output()?;
                // A compressor that gave up breaks the pipe: what it said is the reason
                return Err(if engine::is_cancel(&e) { e } else { command_error(&output.stderr, &[]).unwrap_or(e) });
            }
            let output = child.wait_with_output()?;
            if output.status.success() { Ok(()) } else { Err(command_error(&output.stderr, &[]).unwrap_or_else(|| io::Error::other("command failed"))) }
        }
        ArchiveFormat::SevenZ => {
            let mut cmd = Command::new(seven_zip());
            // -bsp1: percentages on stdout, which become bytes of the total
            cmd.current_dir(&base).arg("a").arg("-y").arg("-bsp1").arg("-bso0").arg(out).args(&names);
            run_with_percent(cmd, shared, 0, bytes)
        }
    };
    if result.is_err() {
        let _ = std::fs::remove_file(out);
    }
    result
}

/// Passes reads or writes through to `inner`, adding the bytes to the job's progress. It waits
/// while the job is paused and fails once it is cancelled.
struct Counted<'a, T> {
    inner: T,
    shared: &'a Shared,
}

impl<R: Read> Read for Counted<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.shared.checkpoint()?;
        let n = self.inner.read(buf)?;
        self.shared.bytes_done.fetch_add(n as u64, Relaxed);
        Ok(n)
    }
}

/// Zip reads its index at the end first; those bytes count too, and the total is set right after.
impl<S: io::Seek> io::Seek for Counted<'_, S> {
    fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

fn write_tar<W: Write>(out: W, base: &Path, names: &[std::ffi::OsString], shared: &Shared) -> io::Result<W> {
    fn add<W: Write>(builder: &mut tar::Builder<W>, path: &Path, name: &Path, shared: &Shared) -> io::Result<()> {
        shared.checkpoint()?;
        let meta = path.symlink_metadata()?;
        let mut header = tar::Header::new_gnu();
        header.set_metadata_in_mode(&meta, tar::HeaderMode::Complete);
        if meta.is_dir() {
            builder.append_data(&mut header, name, io::empty())?;
            for entry in std::fs::read_dir(path)? {
                let entry = entry?;
                add(builder, &entry.path(), &name.join(entry.file_name()), shared)?;
            }
        } else if meta.file_type().is_symlink() {
            builder.append_link(&mut header, name, std::fs::read_link(path)?)?;
        } else if meta.is_file() {
            builder.append_data(&mut header, name, Counted { inner: std::fs::File::open(path)?, shared })?;
            shared.files_done.fetch_add(1, Relaxed);
        } else {
            // Devices and pipes have no contents
            builder.append_path_with_name(path, name)?;
        }
        Ok(())
    }

    let mut builder = tar::Builder::new(out);
    builder.follow_symlinks(false);
    for name in names {
        add(&mut builder, &base.join(name), Path::new(name), shared)?;
    }
    builder.into_inner()
}

/// The last line a failed command printed, as the error to show.
fn command_error(stderr: &[u8], stdout: &[u8]) -> Option<io::Error> {
    let text = String::from_utf8_lossy(if stderr.is_empty() { stdout } else { stderr });
    text.lines().rev().map(str::trim).find(|l| !l.is_empty()).map(|l| io::Error::other(l.to_owned()))
}

/// Runs `command`, reading the percentages it prints on stdout (as `7z -bsp1` does) as a share of
/// `size` bytes on top of `base`. The program is stopped while the job is paused and killed once
/// it is cancelled.
fn run_with_percent(mut command: Command, shared: &Shared, base: u64, size: u64) -> io::Result<()> {
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let Some(mut stdout) = stdout else { return };
            let (mut buf, mut number) = ([0u8; 512], None::<u64>);
            while let Ok(n @ 1..) = stdout.read(&mut buf) {
                for &b in &buf[..n] {
                    match b {
                        b'0'..=b'9' => number = Some(number.unwrap_or(0) * 10 + u64::from(b - b'0')),
                        b'%' => {
                            if let Some(pct) = number.filter(|p| *p <= 100) {
                                shared.bytes_done.store(base + size / 100 * pct + size % 100 * pct / 100, Relaxed);
                            }
                            number = None;
                        }
                        _ => number = None,
                    }
                }
            }
        });
        let errors = scope.spawn(|| {
            let mut text = Vec::new();
            if let Some(mut stderr) = stderr {
                let _ = stderr.read_to_end(&mut text);
            }
            text
        });
        let status = wait_child(&mut child, shared)?;
        let errors = errors.join().unwrap_or_default();
        if status.success() {
            Ok(())
        } else {
            Err(command_error(&errors, &[]).unwrap_or_else(|| io::Error::other("command failed")))
        }
    })
}

/// Waits for `child`, stopping it while the job is paused and killing it once the job is cancelled.
fn wait_child(child: &mut Child, shared: &Shared) -> io::Result<ExitStatus> {
    let pid = child.id() as libc::pid_t;
    let mut stopped = false;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if shared.cancel.load(Relaxed) {
            // SIGKILL ends a stopped process too
            let _ = child.kill();
            let _ = child.wait();
            return Err(engine::cancelled());
        }
        let paused = shared.paused.load(Relaxed);
        if paused != stopped {
            // SAFETY: signals a child this function owns and has not reaped
            unsafe { libc::kill(pid, if paused { libc::SIGSTOP } else { libc::SIGCONT }) };
            stopped = paused;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn write_zip(base: &Path, names: &[std::ffi::OsString], out: &Path, shared: &Shared) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    use zip::write::SimpleFileOptions;

    fn add(zip: &mut zip::ZipWriter<std::fs::File>, path: &Path, name: &str, shared: &Shared) -> io::Result<()> {
        shared.checkpoint()?;
        let meta = path.symlink_metadata()?;
        let options = SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .unix_permissions(meta.permissions().mode() & 0o7777)
            .large_file(meta.len() > u32::MAX as u64);
        if meta.is_dir() {
            zip.add_directory(format!("{name}/"), options).map_err(io::Error::other)?;
            for entry in std::fs::read_dir(path)? {
                let entry = entry?;
                add(zip, &entry.path(), &format!("{name}/{}", entry.file_name().to_string_lossy()), shared)?;
            }
        } else if meta.file_type().is_symlink() {
            zip.add_symlink(name, std::fs::read_link(path)?.to_string_lossy(), options).map_err(io::Error::other)?;
        } else {
            zip.start_file(name, options).map_err(io::Error::other)?;
            io::copy(&mut Counted { inner: std::fs::File::open(path)?, shared }, zip)?;
            shared.files_done.fetch_add(1, Relaxed);
        }
        Ok(())
    }

    let mut zip = zip::ZipWriter::new(std::fs::File::create(out)?);
    for name in names {
        add(&mut zip, &base.join(name), &name.to_string_lossy(), shared)?;
    }
    zip.finish().map(|_| ()).map_err(io::Error::other)
}

/// Asks for the password of an encrypted archive, told whether the last one was wrong. An error
/// (the question was dismissed) stops the extraction.
pub type AskPassword<'a> = &'a mut dyn FnMut(bool) -> io::Result<String>;

/// Unpack `archive` into the existing folder `dest`. The archive's bytes are added to the job's
/// progress as they are read; pausing and cancelling the job work through `shared` too.
pub fn extract(archive: &Path, dest: &Path, shared: &Shared, ask: AskPassword) -> io::Result<()> {
    let base = shared.bytes_done.load(Relaxed);
    let size = archive.metadata().map(|m| m.len()).unwrap_or(0);
    let result = extract_counted(archive, dest, shared, base, size, ask);
    // The tools' own counts are close, not exact: the next archive starts where this one ends
    shared.bytes_done.store(base + size, Relaxed);
    result
}

fn extract_counted(archive: &Path, dest: &Path, shared: &Shared, base: u64, size: u64, ask: AskPassword) -> io::Result<()> {
    let name = archive.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let ends = |exts: &[&str]| exts.iter().any(|e| name.ends_with(e));
    let open = || std::fs::File::open(archive).map(|inner| Counted { inner, shared });
    if is_zip(archive) {
        let mut zip = zip::ZipArchive::new(open()?).map_err(io::Error::other)?;
        match zip_password(&mut zip, ask)? {
            None => zip.extract(dest).map_err(zip_error),
            Some(password) => extract_encrypted_zip(&mut zip, dest, password.as_bytes()),
        }
    } else if ends(&[".tar.gz", ".tgz"]) {
        tar::Archive::new(flate2::read::GzDecoder::new(open()?)).unpack(dest)
    } else if ends(&[".tar"]) {
        tar::Archive::new(open()?).unpack(dest)
    } else if ends(&[".tar.xz", ".txz", ".tar.bz2", ".tbz2", ".tar.zst", ".tzst"]) && have("tar") {
        // Fed through Ski so the bytes can be counted; tar cannot tell the compression of a pipe
        let flag = if ends(&[".tar.xz", ".txz"]) {
            "--xz"
        } else if ends(&[".tar.bz2", ".tbz2"]) {
            "--bzip2"
        } else {
            "--zstd"
        };
        let mut cmd = Command::new("tar");
        cmd.arg("-x").arg(flag).arg("-f").arg("-").arg("-C").arg(dest);
        run_fed(cmd, archive, shared)
    } else if ends(&[".rar"]) {
        extract_rar(archive, dest, shared, base, size)
    } else if have("7z") || have("7za") {
        let mut cmd = Command::new(seven_zip());
        let mut out = std::ffi::OsString::from("-o");
        out.push(dest);
        cmd.arg("x").arg("-y").arg("-bsp1").arg("-bso0").arg(out).arg(archive);
        run_with_percent(cmd, shared, base, size)
    } else {
        Err(io::Error::other(tr("No tool installed to unpack this kind of archive (install 7z)")))
    }
}

fn is_zip(archive: &Path) -> bool {
    let name = archive.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    [".zip", ".jar", ".apk"].iter().any(|e| name.ends_with(e))
}

fn zip_error(e: zip::result::ZipError) -> io::Error {
    match e {
        zip::result::ZipError::Io(e) => e,
        e => io::Error::other(e),
    }
}

/// The password of a zip with encrypted entries, asked for until it opens the first of them;
/// `None` when nothing in the zip is encrypted.
fn zip_password<R: Read + io::Seek>(zip: &mut zip::ZipArchive<R>, ask: AskPassword) -> io::Result<Option<String>> {
    let Some(first) = (0..zip.len()).find(|&i| zip.by_index_raw(i).is_ok_and(|f| f.encrypted())) else { return Ok(None) };
    let mut wrong = false;
    loop {
        let password = ask(wrong)?;
        match zip.by_index_decrypt(first, password.as_bytes()) {
            Ok(_) => return Ok(Some(password)),
            Err(zip::result::ZipError::InvalidPassword) => wrong = true,
            Err(e) => return Err(zip_error(e)),
        }
    }
}

/// Unpack a zip whose entries are encrypted with `password` (some may be plain). Names that would
/// land outside `dest` are skipped, and links are made only when they point down inside it.
fn extract_encrypted_zip<R: Read + io::Seek>(zip: &mut zip::ZipArchive<R>, dest: &Path, password: &[u8]) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    for i in 0..zip.len() {
        let encrypted = zip.by_index_raw(i).map_err(zip_error)?.encrypted();
        let mut entry = if encrypted { zip.by_index_decrypt(i, password) } else { zip.by_index(i) }.map_err(zip_error)?;
        let Some(name) = entry.enclosed_name() else { continue };
        let path = dest.join(name);
        if entry.is_dir() {
            std::fs::create_dir_all(&path)?;
            continue;
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if entry.is_symlink() {
            let mut target = String::new();
            entry.read_to_string(&mut target)?;
            let target = Path::new(&target);
            if target.components().all(|c| matches!(c, std::path::Component::Normal(_) | std::path::Component::CurDir)) {
                let _ = std::fs::remove_file(&path);
                std::os::unix::fs::symlink(target, &path)?;
            }
            continue;
        }
        io::copy(&mut entry, &mut std::fs::File::create(&path)?)?;
        if let Some(mode) = entry.unix_mode() {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode & 0o777 | 0o600))?;
        }
    }
    Ok(())
}

/// Runs `command` with `archive` fed to its stdin, counting the bytes. A cancelled job kills it.
fn run_fed(mut command: Command, archive: &Path, shared: &Shared) -> io::Result<()> {
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn()?;
    let stderr = child.stderr.take();
    let stdin = child.stdin.take();
    std::thread::scope(|scope| {
        let errors = scope.spawn(|| {
            let mut text = Vec::new();
            if let Some(mut stderr) = stderr {
                let _ = stderr.read_to_end(&mut text);
            }
            text
        });
        let fed = match stdin {
            Some(mut stdin) => std::fs::File::open(archive).and_then(|inner| io::copy(&mut Counted { inner, shared }, &mut stdin)),
            None => Err(io::Error::other("no pipe to the program")),
        };
        if let Err(e) = &fed
            && engine::is_cancel(e)
        {
            let _ = child.kill();
            let _ = child.wait();
            return Err(engine::cancelled());
        }
        let status = child.wait()?;
        let errors = errors.join().unwrap_or_default();
        if !status.success() {
            return Err(command_error(&errors, &[]).unwrap_or_else(|| io::Error::other("command failed")));
        }
        fed.map(drop)
    })
}

/// Unpack a `.rar` archive. Tries `unrar` first for full RAR5 support, then `bsdtar` (libarchive,
/// free software and bundled on NixOS), then `unar`, and finally `7z` when built with RAR support.
fn extract_rar(archive: &Path, dest: &Path, shared: &Shared, base: u64, size: u64) -> io::Result<()> {
    let mut last_err = None;
    let mut attempt = |cmd: Command| match run_with_percent(cmd, shared, base, size) {
        Ok(()) => Some(Ok(())),
        Err(e) if engine::is_cancel(&e) => Some(Err(e)),
        Err(e) => {
            last_err = Some(e);
            None
        }
    };
    if have("unrar") {
        let mut target = dest.as_os_str().to_os_string();
        if !target.as_encoded_bytes().ends_with(b"/") {
            target.push("/");
        }
        let mut cmd = Command::new("unrar");
        cmd.args(["x", "-o+", "-y", "-p-", "--"]).arg(archive).arg(target);
        if let Some(done) = attempt(cmd) {
            return done;
        }
    }
    if have("bsdtar") {
        let mut cmd = Command::new("bsdtar");
        cmd.arg("-xf").arg(archive).arg("-C").arg(dest);
        if let Some(done) = attempt(cmd) {
            return done;
        }
    }
    if have("unar") {
        let mut cmd = Command::new("unar");
        cmd.args(["-q", "-f", "-D", "-o"]).arg(dest).arg(archive);
        if let Some(done) = attempt(cmd) {
            return done;
        }
    }
    if seven_zip_supports_rar() {
        let mut cmd = Command::new(seven_zip());
        let mut out = std::ffi::OsString::from("-o");
        out.push(dest);
        cmd.arg("x").arg("-y").arg("-bsp1").arg("-bso0").arg(out).arg(archive);
        if let Some(done) = attempt(cmd) {
            return done;
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::other(tr("No tool installed to unpack RAR archives (install unrar, libarchive or unar)"))))
}

/// Extract into a fresh folder next to the archive (`<archive stem>`), returning that folder.
pub fn extract_beside(archive: &Path, shared: &Shared, ask: AskPassword) -> io::Result<PathBuf> {
    let parent = archive.parent().ok_or_else(|| io::Error::other("no parent folder"))?;
    // An encrypted zip asks for its password before its folder appears; one that cannot be read
    // is left to the extraction to report
    let mut known = match is_zip(archive).then(|| std::fs::File::open(archive).ok().and_then(|f| zip::ZipArchive::new(io::BufReader::new(f)).ok())).flatten() {
        Some(mut zip) => zip_password(&mut zip, ask)?,
        None => None,
    };
    let mut ask = |wrong: bool| match known.take() {
        Some(password) => Ok(password),
        None => ask(wrong),
    };
    let dest = unique_path(parent, std::ffi::OsStr::new(&archive_stem(archive)), "extracted");
    std::fs::create_dir(&dest)?;
    match extract(archive, &dest, shared, &mut ask) {
        Ok(()) => Ok(dest),
        Err(e) => {
            let _ = std::fs::remove_dir_all(&dest);
            Err(e)
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// RAR5 archive containing `a.txt` ("hello") and `d/e/b.txt` ("world!!").
    pub(crate) const SAMPLE_RAR: &[u8] = &[
        82, 97, 114, 33, 26, 7, 1, 0, 51, 146, 181, 229, 10, 1, 5, 6, 0, 5, 1, 1, 128, 128, 0, 18,
        36, 186, 10, 35, 2, 3, 11, 133, 0, 4, 133, 0, 164, 131, 2, 134, 166, 16, 54, 128, 0, 1, 5,
        97, 46, 116, 120, 116, 10, 3, 19, 110, 70, 15, 107, 48, 116, 185, 6, 104, 101, 108, 108,
        111, 127, 212, 22, 161, 39, 2, 3, 11, 135, 0, 4, 135, 0, 164, 131, 2, 1, 17, 203, 48, 128,
        0, 1, 9, 100, 47, 101, 47, 98, 46, 116, 120, 116, 10, 3, 19, 110, 70, 15, 107, 48, 116,
        185, 6, 119, 111, 114, 108, 100, 33, 33, 193, 32, 233, 109, 27, 2, 3, 11, 0, 1, 0, 237,
        131, 1, 128, 0, 1, 3, 100, 47, 101, 10, 3, 19, 110, 70, 15, 107, 48, 116, 185, 6, 139, 171,
        213, 186, 25, 2, 3, 11, 0, 1, 0, 237, 131, 1, 128, 0, 1, 1, 100, 10, 3, 19, 110, 70, 15,
        107, 48, 116, 185, 6, 29, 119, 86, 81, 3, 5, 4, 0,
    ];

    #[test]
    fn seven_zip_rar_detection_reads_formats_section() {
        let without = "7-Zip\n\nFormats:\n 0 C   F  7z  7z\n 0  Iso  iso\n\nCodecs:\n 0  Rar\n";
        assert!(!seven_zip_info_has_rar(without));
        let with = "7-Zip\n\nFormats:\n 0 C   F  7z  7z\n 0  Rar5  rar r00\n\nCodecs:\n";
        assert!(seven_zip_info_has_rar(with));
    }

    #[test]
    fn extracts_rar_archive() {
        if !(have("unrar") || have("bsdtar") || have("unar") || seven_zip_supports_rar()) {
            println!("skip rar extract: no RAR-capable tool on PATH");
            return;
        }
        let root = std::env::temp_dir().join(format!("ski_rar_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let archive = root.join("sample.rar");
        std::fs::write(&archive, SAMPLE_RAR).unwrap();
        let dest = extract_beside(&archive, &Default::default(), &mut |_| Err(engine::cancelled())).unwrap();
        assert_eq!(std::fs::read_to_string(dest.join("a.txt")).unwrap(), "hello");
        assert_eq!(std::fs::read_to_string(dest.join("d/e/b.txt")).unwrap(), "world!!");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn encrypted_zips_ask_for_the_password_until_it_fits() {
        use zip::unstable::write::FileOptionsExt;
        let root = std::env::temp_dir().join(format!("ski_zip_password_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let plain = zip::write::SimpleFileOptions::default();
        for (name, locked) in [
            ("aes.zip", plain.with_aes_encryption(zip::AesMode::Aes256, "secret")),
            ("zipcrypto.zip", plain.with_deprecated_encryption(b"secret").unwrap()),
        ] {
            let archive = root.join(name);
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
            zip.start_file("readme.txt", plain).unwrap();
            zip.write_all(b"open").unwrap();
            zip.start_file("d/secret.txt", locked).unwrap();
            zip.write_all(b"hidden").unwrap();
            zip.finish().unwrap();

            // A ZipCrypto check byte lets 1 wrong password in 256 through, so only AES tries one
            let mut answers = if name == "aes.zip" { vec!["wrong", "secret"] } else { vec!["secret"] }.into_iter();
            let mut asked = Vec::new();
            let folder = root.join(archive_stem(&archive));
            let dest = extract_beside(&archive, &Default::default(), &mut |wrong| {
                assert!(!folder.exists(), "{name}: the folder appears only once the password fits");
                asked.push(wrong);
                Ok(answers.next().unwrap().to_owned())
            })
            .unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(asked, if name == "aes.zip" { vec![false, true] } else { vec![false] }, "{name}");
            assert_eq!(std::fs::read_to_string(dest.join("readme.txt")).unwrap(), "open", "{name}");
            assert_eq!(std::fs::read_to_string(dest.join("d/secret.txt")).unwrap(), "hidden", "{name}");
            std::fs::remove_dir_all(&dest).unwrap();

            // Dismissing the question cancels and leaves no folder behind
            let err = extract_beside(&archive, &Default::default(), &mut |_| Err(engine::cancelled())).unwrap_err();
            assert!(engine::is_cancel(&err), "{name}");
            assert!(!dest.exists(), "{name}");
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn keep_mode_lets_copies_onto_shares_without_permissions_through() {
        // GVfs's SMB mount answers a chmod with "Operation not supported (os error 95)"
        assert!(keep_mode(Err(io::Error::from_raw_os_error(libc::EOPNOTSUPP))).is_ok());
        assert!(keep_mode(Err(io::Error::from_raw_os_error(libc::EPERM))).is_ok());
        assert!(keep_mode(Err(io::Error::from_raw_os_error(libc::ENOSPC))).is_err());
    }

    #[test]
    fn archives_unpack_on_open_but_packages_and_images_do_not() {
        for name in ["a.zip", "a.tar.gz", "a.tar.xz", "log.gz", "a.7z", "a.rar"] {
            assert!(unpacks_on_open(Path::new(name)), "{name}");
        }
        for name in ["a.jar", "a.apk", "a.iso", "a.deb", "a.rpm", "a.cab", "a.txt"] {
            assert!(!unpacks_on_open(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn roundtrip() {
        let root = std::env::temp_dir().join(format!("ski_ops_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let src = root.join("src");
        std::fs::create_dir_all(src.join("d/e")).unwrap();
        std::fs::write(src.join("a.txt"), "hello").unwrap();
        std::fs::write(src.join("d/e/b.txt"), "world").unwrap();
        let srcs = vec![src.join("a.txt"), src.join("d")];
        for fmt in ArchiveFormat::ALL {
            if !fmt.available() { println!("skip {:?}", fmt); continue; }
            let out = src.join(format!("pack{}", fmt.extension()));
            let shared = engine::Shared::default();
            compress(&srcs, &out, fmt, &shared).unwrap_or_else(|e| panic!("{fmt:?} compress: {e}"));
            assert_eq!(shared.bytes_total.load(Relaxed), 10, "{fmt:?}");
            if fmt != ArchiveFormat::SevenZ {
                assert_eq!(shared.bytes_done.load(Relaxed), 10, "{fmt:?}");
                assert_eq!(shared.files_done.load(Relaxed), 2, "{fmt:?}");
            }
            let shared = engine::Shared::default();
            let dest = extract_beside(&out, &shared, &mut |_| Err(engine::cancelled())).unwrap_or_else(|e| panic!("{fmt:?} extract: {e}"));
            assert_eq!(shared.bytes_done.load(Relaxed), out.metadata().unwrap().len(), "{fmt:?}");
            assert_eq!(std::fs::read_to_string(dest.join("a.txt")).unwrap(), "hello", "{fmt:?}");
            assert_eq!(std::fs::read_to_string(dest.join("d/e/b.txt")).unwrap(), "world", "{fmt:?}");
            println!("ok {:?} -> {}", fmt, dest.display());
        }
        assert!(unique_path(&src, std::ffi::OsStr::new("d"), "copy").ends_with("d (copy)"));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
