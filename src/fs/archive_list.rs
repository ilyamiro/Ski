//! What is inside an archive, for the Quick Look preview. Nothing is written to disk.
//!
//! Zip is read from its central directory (instant). Tar archives are streamed, through `xz`,
//! `bzip2` or `zstd` when compressed that way, and the listing stops after `MAX_ENTRIES` entries or
//! `TIME_LIMIT`, since a tar has no index and reading all of a big one means unpacking it all.
//! Everything else (7z, iso, deb, rpm, ...) is listed by `7z l -slt`, while `.rar` uses `unrar`,
//! `bsdtar` (libarchive), or RAR-capable `7z`. Names inside an archive are untrusted: `sanitize`
//! strips control characters before anything is drawn.
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use super::ops;

pub const MAX_ENTRIES: usize = 2000;
pub const TIME_LIMIT: Duration = Duration::from_secs(10);
const MAX_NAME: usize = 300;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveEntry {
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub encrypted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cut {
    Entries,
    Time,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listing {
    pub entries: Vec<ArchiveEntry>,
    /// Set when the listing stopped early.
    pub cut: Option<Cut>,
    /// Size of the archive file.
    pub packed: u64,
    /// Sum of the sizes of the entries listed.
    pub unpacked: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// The program that reads this kind of archive is not installed.
    NoTool(&'static str),
    Other(String),
}

/// Control and direction-changing characters out, length capped.
pub fn sanitize(name: &str) -> String {
    let clean: String = name
        .chars()
        .filter(|c| !c.is_control() && !matches!(*c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .collect();
    if clean.chars().count() > MAX_NAME {
        format!("{}…", clean.chars().take(MAX_NAME).collect::<String>())
    } else {
        clean
    }
}

/// Whether the archive holds several files that can be listed: a lone compressed file (`log.gz`)
/// has no tree to show.
pub fn is_listable(path: &Path) -> bool {
    let name = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let single = [".gz", ".xz", ".bz2", ".zst"].iter().any(|e| name.ends_with(e)) && !name.contains(".tar.");
    ops::is_archive(path) && !single
}

pub fn list(path: &Path, cancel: &AtomicBool) -> Result<Listing, Failure> {
    list_capped(path, MAX_ENTRIES, TIME_LIMIT, cancel)
}

pub fn list_capped(path: &Path, cap: usize, limit: Duration, cancel: &AtomicBool) -> Result<Listing, Failure> {
    let name = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let ends = |exts: &[&str]| exts.iter().any(|e| name.ends_with(e));
    let deadline = Instant::now() + limit;
    let fail = |e: io::Error| Failure::Other(e.to_string());
    let mut listing = if ends(&[".zip", ".jar", ".apk"]) {
        list_zip(path, cap).map_err(fail)?
    } else if ends(&[".tar.gz", ".tgz"]) {
        let file = std::fs::File::open(path).map_err(fail)?;
        list_tar(flate2::read::GzDecoder::new(file), cap, deadline, cancel).map_err(fail)?
    } else if ends(&[".tar"]) {
        list_tar(std::fs::File::open(path).map_err(fail)?, cap, deadline, cancel).map_err(fail)?
    } else if let Some(tool) = ends(&[".tar.xz", ".txz"]).then_some("xz").or_else(|| ends(&[".tar.bz2", ".tbz2"]).then_some("bzip2")).or_else(|| ends(&[".tar.zst", ".tzst"]).then_some("zstd")) {
        if !ops::have(tool) {
            return Err(Failure::NoTool(tool));
        }
        let mut child = Command::new(tool).arg("-dc").arg("--").arg(path).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().map_err(fail)?;
        let out = child.stdout.take().ok_or_else(|| Failure::Other("no output".into()))?;
        let result = list_tar(out, cap, deadline, cancel);
        let _ = child.kill();
        let _ = child.wait();
        result.map_err(fail)?
    } else if ends(&[".rar"]) {
        list_rar(path, cap, deadline, cancel)?
    } else {
        list_7z(path, cap, deadline, cancel)?
    };
    listing.packed = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    listing.unpacked = listing.entries.iter().fold(0u64, |sum, e| sum.saturating_add(e.size));
    Ok(listing)
}

fn list_zip(path: &Path, cap: usize) -> io::Result<Listing> {
    let mut zip = zip::ZipArchive::new(BufReader::new(std::fs::File::open(path)?)).map_err(io::Error::other)?;
    let mut listing = Listing::default();
    for i in 0..zip.len() {
        if listing.entries.len() >= cap {
            listing.cut = Some(Cut::Entries);
            break;
        }
        let file = zip.by_index_raw(i).map_err(io::Error::other)?;
        listing.entries.push(ArchiveEntry { path: sanitize(&file.name().map(|n| n.replace('\\', "/")).unwrap_or_default()), is_dir: file.is_dir(), size: file.size(), encrypted: file.encrypted() });
    }
    Ok(listing)
}

/// A reader that fails once the time is up or the preview was abandoned.
struct Limited<'a, R> {
    inner: R,
    deadline: Instant,
    cancel: &'a AtomicBool,
}

impl<R: Read> Read for Limited<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        if Instant::now() > self.deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "time limit"));
        }
        self.inner.read(buf)
    }
}

fn list_tar<R: Read>(reader: R, cap: usize, deadline: Instant, cancel: &AtomicBool) -> io::Result<Listing> {
    let mut archive = tar::Archive::new(Limited { inner: reader, deadline, cancel });
    let mut listing = Listing::default();
    for entry in archive.entries()? {
        let entry = match entry {
            Ok(e) => e,
            Err(e) if e.kind() == io::ErrorKind::TimedOut && !listing.entries.is_empty() => {
                listing.cut = Some(Cut::Time);
                break;
            }
            Err(e) => return Err(e),
        };
        let kind = entry.header().entry_type();
        if kind.is_pax_global_extensions() || kind.is_pax_local_extensions() || kind.is_gnu_longname() || kind.is_gnu_longlink() {
            continue;
        }
        if listing.entries.len() >= cap {
            listing.cut = Some(Cut::Entries);
            break;
        }
        listing.entries.push(ArchiveEntry { path: sanitize(&String::from_utf8_lossy(&entry.path_bytes())), is_dir: kind.is_dir(), size: entry.size(), encrypted: false });
    }
    Ok(listing)
}

/// Builds entries from the text of `7z l -slt`.
#[derive(Default)]
struct SevenZip {
    started: bool,
    fields: HashMap<String, String>,
    entries: Vec<ArchiveEntry>,
}

impl SevenZip {
    fn feed(&mut self, line: &str) {
        if !self.started {
            self.started = line.starts_with("----------");
            return;
        }
        if line.trim().is_empty() {
            self.flush();
        } else if let Some((key, value)) = line.split_once(" = ") {
            self.fields.insert(key.to_owned(), value.to_owned());
        }
    }

    fn flush(&mut self) {
        let fields = std::mem::take(&mut self.fields);
        if let Some(path) = fields.get("Path") {
            let is_dir = fields.get("Folder").is_some_and(|f| f == "+") || fields.get("Attributes").is_some_and(|a| a.starts_with('D'));
            self.entries.push(ArchiveEntry {
                path: sanitize(path),
                is_dir,
                size: fields.get("Size").and_then(|s| s.trim().parse().ok()).unwrap_or(0),
                encrypted: fields.get("Encrypted").is_some_and(|e| e == "+"),
            });
        }
    }
}

fn stream_lines(
    mut command: Command,
    cap: usize,
    deadline: Instant,
    cancel: &AtomicBool,
    mut feed: impl FnMut(Option<&str>) -> usize,
) -> Result<(Option<Cut>, Vec<String>, String), Failure> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Failure::Other(e.to_string()))?;
    let out = child.stdout.take().ok_or_else(|| Failure::Other("no output".into()))?;
    let err = child.stderr.take().map(|mut err| {
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = err.read_to_string(&mut text);
            text
        })
    });
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in BufReader::new(out).split(b'\n').map_while(Result::ok) {
            if tx.send(String::from_utf8_lossy(&line).trim_end_matches('\r').to_owned()).is_err() {
                break;
            }
        }
    });
    let (mut cut, mut head) = (None, Vec::new());
    loop {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        if Instant::now() > deadline {
            cut = Some(Cut::Time);
            break;
        }
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(line) => {
                if head.len() < 20 {
                    head.push(line.clone());
                }
                if feed(Some(&line)) > cap {
                    cut = Some(Cut::Entries);
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                if feed(None) > cap {
                    cut = Some(Cut::Entries);
                }
                break;
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    let stderr = err.and_then(|t| t.join().ok()).unwrap_or_default();
    Ok((cut, head, stderr))
}

fn list_7z(path: &Path, cap: usize, deadline: Instant, cancel: &AtomicBool) -> Result<Listing, Failure> {
    if !(ops::have("7z") || ops::have("7za")) {
        return Err(Failure::NoTool("7z"));
    }
    let mut cmd = Command::new(ops::seven_zip());
    cmd.args(["l", "-slt", "--"]).arg(path);
    let mut parser = SevenZip::default();
    let (cut, head, stderr) = stream_lines(cmd, cap, deadline, cancel, |line| {
        match line {
            Some(line) => parser.feed(line),
            None => parser.flush(),
        }
        parser.entries.len()
    })?;
    if parser.entries.len() > cap {
        parser.entries.truncate(cap);
    }
    if parser.entries.is_empty() && cut.is_none() {
        let reason = stderr
            .lines()
            .chain(head.iter().map(String::as_str))
            .rev()
            .find(|l| l.contains("ERROR") || l.contains("Can not"))
            .unwrap_or("nothing to list");
        return Err(Failure::Other(sanitize(reason)));
    }
    Ok(Listing { entries: parser.entries, cut, ..Listing::default() })
}

/// Builds entries from the text of `unrar vt -p-`.
#[derive(Default)]
struct Unrar {
    name: Option<String>,
    is_dir: bool,
    size: u64,
    encrypted: bool,
    entries: Vec<ArchiveEntry>,
}

impl Unrar {
    fn feed(&mut self, line: &str) {
        let trimmed = line.trim_start();
        if trimmed.is_empty() {
            self.flush();
            return;
        }
        if let Some((key, value)) = trimmed.split_once(": ") {
            match key {
                "Name" => {
                    if self.name.is_some() {
                        self.flush();
                    }
                    self.name = Some(value.to_owned());
                }
                "Type" => self.is_dir = value.trim().eq_ignore_ascii_case("directory"),
                "Size" => self.size = value.trim().parse().unwrap_or(0),
                "Flags" => self.encrypted = value.to_ascii_lowercase().contains("encrypted"),
                _ => {}
            }
        }
    }

    fn flush(&mut self) {
        let Some(name) = self.name.take() else { return };
        self.entries.push(ArchiveEntry {
            path: sanitize(&name.replace('\\', "/")),
            is_dir: self.is_dir,
            size: if self.is_dir { 0 } else { self.size },
            encrypted: self.encrypted,
        });
        self.is_dir = false;
        self.size = 0;
        self.encrypted = false;
    }
}

/// Parse one line of `LC_ALL=C.UTF-8 bsdtar -tvf` output:
/// `-rw-r--r--  0 0      0           5 Dec  1 23:13 a.txt`
fn parse_bsdtar_line(line: &str) -> Option<ArchiveEntry> {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut next_tok = || -> Option<&str> {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        (i > start).then(|| &line[start..i])
    };
    let mode = next_tok()?;
    let first = mode.as_bytes().first().copied()?;
    if !matches!(first, b'-' | b'd' | b'l' | b'b' | b'c' | b'p' | b's' | b'h') || mode.len() < 10 {
        return None;
    }
    let _links = next_tok()?;
    let _user = next_tok()?;
    let _group = next_tok()?;
    let size_tok = next_tok()?;
    let size = if matches!(first, b'b' | b'c') && size_tok.ends_with(',') {
        let _minor = next_tok()?;
        0
    } else {
        size_tok.parse::<u64>().unwrap_or(0)
    };
    let _month = next_tok()?;
    let _day = next_tok()?;
    let _time_or_year = next_tok()?;
    // Exactly one space separates the timestamp column from the entry path
    if bytes.get(i) != Some(&b' ') {
        return None;
    }
    let raw_path = &line[i + 1..];
    let path = match first {
        b'l' => raw_path.split_once(" -> ").map_or(raw_path, |(p, _)| p),
        b'h' => raw_path.split_once(" link to ").map_or(raw_path, |(p, _)| p),
        _ => raw_path,
    };
    if path.is_empty() {
        return None;
    }
    let is_dir = first == b'd' || path.ends_with('/');
    Some(ArchiveEntry {
        path: sanitize(&path.replace('\\', "/")),
        is_dir,
        size: if is_dir { 0 } else { size },
        encrypted: false,
    })
}

fn list_unrar(path: &Path, cap: usize, deadline: Instant, cancel: &AtomicBool) -> Result<Listing, Failure> {
    let mut cmd = Command::new("unrar");
    cmd.args(["vt", "-p-", "--"]).arg(path).env("LC_ALL", "C.UTF-8").env_remove("LANGUAGE");
    let mut parser = Unrar::default();
    let (cut, head, stderr) = stream_lines(cmd, cap, deadline, cancel, |line| {
        match line {
            Some(line) => parser.feed(line),
            None => parser.flush(),
        }
        parser.entries.len()
    })?;
    if parser.entries.len() > cap {
        parser.entries.truncate(cap);
    }
    if parser.entries.is_empty() && cut.is_none() {
        let reason = stderr
            .lines()
            .chain(head.iter().map(String::as_str))
            .rev()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("nothing to list");
        return Err(Failure::Other(sanitize(reason)));
    }
    Ok(Listing { entries: parser.entries, cut, ..Listing::default() })
}

fn list_bsdtar(path: &Path, cap: usize, deadline: Instant, cancel: &AtomicBool) -> Result<Listing, Failure> {
    let mut cmd = Command::new("bsdtar");
    cmd.arg("-tvf").arg(path).env("LC_ALL", "C.UTF-8").env_remove("LANGUAGE");
    let mut entries = Vec::new();
    let (cut, head, stderr) = stream_lines(cmd, cap, deadline, cancel, |line| {
        if let Some(entry) = line.and_then(parse_bsdtar_line) {
            entries.push(entry);
        }
        entries.len()
    })?;
    if entries.len() > cap {
        entries.truncate(cap);
    }
    if entries.is_empty() && cut.is_none() {
        let reason = stderr
            .lines()
            .chain(head.iter().map(String::as_str))
            .rev()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("nothing to list");
        return Err(Failure::Other(sanitize(reason)));
    }
    Ok(Listing { entries, cut, ..Listing::default() })
}

fn list_rar(path: &Path, cap: usize, deadline: Instant, cancel: &AtomicBool) -> Result<Listing, Failure> {
    let mut last_err = None;
    if ops::have("unrar") {
        match list_unrar(path, cap, deadline, cancel) {
            Ok(listing) => return Ok(listing),
            Err(e) => last_err = Some(e),
        }
    }
    if ops::have("bsdtar") {
        match list_bsdtar(path, cap, deadline, cancel) {
            Ok(listing) => return Ok(listing),
            Err(e) => last_err = Some(e),
        }
    }
    if ops::seven_zip_supports_rar() {
        match list_7z(path, cap, deadline, cancel) {
            Ok(listing) => return Ok(listing),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or(Failure::NoTool("unrar / libarchive")))
}

/// The entries as a tree for display: nodes in display order (folders first, by name), each with
/// its depth; folders carry the sum of what is below them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub name: String,
    pub depth: usize,
    pub is_dir: bool,
    pub size: u64,
    /// Files in the subtree (1 for a file).
    pub files: usize,
    pub encrypted: bool,
    /// Index of the node after this one's subtree.
    pub end: usize,
}

pub fn tree(entries: &[ArchiveEntry]) -> Vec<Node> {
    struct Raw {
        name: String,
        is_dir: bool,
        size: u64,
        encrypted: bool,
        children: Vec<usize>,
    }
    let mut raw = vec![Raw { name: String::new(), is_dir: true, size: 0, encrypted: false, children: Vec::new() }];
    let mut lookup: HashMap<(usize, String), usize> = HashMap::new();
    for entry in entries {
        let parts: Vec<&str> = entry.path.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
        let mut at = 0;
        for (i, part) in parts.iter().enumerate() {
            let last = i + 1 == parts.len();
            let id = *lookup.entry((at, (*part).to_owned())).or_insert_with(|| {
                raw.push(Raw { name: (*part).to_owned(), is_dir: !last || entry.is_dir, size: 0, encrypted: false, children: Vec::new() });
                raw.len() - 1
            });
            if lookup.get(&(at, (*part).to_owned())) == Some(&id) && !raw[at].children.contains(&id) {
                raw[at].children.push(id);
            }
            if !last {
                raw[id].is_dir = true;
            } else if !entry.is_dir {
                raw[id].size = entry.size;
                raw[id].encrypted = entry.encrypted;
            }
            at = id;
        }
    }
    let mut files = vec![0usize; raw.len()];
    // Children always come after their parent, so sums run from the end
    let parent_of: HashMap<usize, usize> = raw.iter().enumerate().flat_map(|(p, r)| r.children.iter().map(move |c| (*c, p))).collect();
    for id in (1..raw.len()).rev() {
        if !raw[id].is_dir {
            files[id] += 1;
        }
        if let Some(&p) = parent_of.get(&id) {
            let (size, count) = (raw[id].size, files[id]);
            raw[p].size = raw[p].size.saturating_add(size);
            files[p] += count;
        }
    }
    let mut out = Vec::new();
    fn walk(raw: &[Raw], files: &[usize], id: usize, depth: usize, out: &mut Vec<Node>) {
        let mut kids = raw[id].children.clone();
        kids.sort_by(|a, b| (!raw[*a].is_dir, &raw[*a].name).cmp(&(!raw[*b].is_dir, &raw[*b].name)));
        for kid in kids {
            let at = out.len();
            out.push(Node { name: raw[kid].name.clone(), depth, is_dir: raw[kid].is_dir, size: raw[kid].size, files: files[kid], encrypted: raw[kid].encrypted, end: 0 });
            walk(raw, files, kid, depth + 1, out);
            out[at].end = out.len();
        }
    }
    walk(&raw, &files, 0, 0, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::ops::{ArchiveFormat, compress};

    #[test]
    fn a_lone_compressed_file_has_no_tree() {
        for name in ["a.zip", "a.tar.gz", "a.tgz", "a.tar.zst", "a.7z"] {
            assert!(is_listable(Path::new(name)), "{name}");
        }
        for name in ["log.gz", "dump.sql.xz", "data.bz2", "backup.zst", "notes.txt"] {
            assert!(!is_listable(Path::new(name)), "{name}");
        }
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("ski-archive-list-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src/d/e")).unwrap();
        std::fs::write(dir.join("src/a.txt"), "hello").unwrap();
        std::fs::write(dir.join("src/d/e/b.txt"), "world!!").unwrap();
        dir
    }

    fn names(l: &Listing) -> Vec<&str> {
        let mut n: Vec<&str> = l.entries.iter().map(|e| e.path.trim_end_matches('/')).collect();
        n.sort_unstable();
        n
    }

    fn check(format: ArchiveFormat) {
        if !format.available() {
            return;
        }
        let dir = scratch(format.extension().trim_start_matches('.'));
        let out = dir.join(format!("pack{}", format.extension()));
        compress(&[dir.join("src/a.txt"), dir.join("src/d")], &out, format, &Default::default()).unwrap();
        let listing = list(&out, &AtomicBool::new(false)).unwrap();
        assert!(names(&listing).contains(&"a.txt") && names(&listing).contains(&"d/e/b.txt"), "{format:?}: {:?}", names(&listing));
        assert_eq!(listing.unpacked, 12, "{format:?}");
        assert!(listing.packed > 0 && listing.cut.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lists_zip_tar_gz_and_the_tools_that_exist() {
        for format in ArchiveFormat::ALL {
            check(format);
        }
    }

    #[test]
    fn long_listings_are_cut() {
        let dir = scratch("cap");
        for n in 0..40 {
            std::fs::write(dir.join("src").join(format!("f{n}")), "x").unwrap();
        }
        for format in [ArchiveFormat::Zip, ArchiveFormat::TarGz] {
            let out = dir.join(format!("many{}", format.extension()));
            compress(&[dir.join("src")], &out, format, &Default::default()).unwrap();
            let listing = list_capped(&out, 10, TIME_LIMIT, &AtomicBool::new(false)).unwrap();
            assert_eq!((listing.entries.len(), listing.cut), (10, Some(Cut::Entries)), "{format:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn names_lose_control_characters_and_length() {
        assert_eq!(sanitize("a\u{1b}[31mb\nc\u{202e}d"), "a[31mbcd");
        assert_eq!(sanitize(&"x".repeat(400)).chars().count(), MAX_NAME + 1);
        // A tar with such a name is listed clean
        let dir = scratch("names");
        let out = dir.join("odd.tar");
        let mut builder = tar::Builder::new(std::fs::File::create(&out).unwrap());
        let mut header = tar::Header::new_gnu();
        header.set_size(1);
        header.set_cksum();
        builder.append_data(&mut header, "bad\u{7}name\u{1b}", &b"x"[..]).unwrap();
        builder.finish().unwrap();
        let listing = list(&out, &AtomicBool::new(false)).unwrap();
        assert_eq!(listing.entries[0].path, "badname");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_seven_zip_output() {
        let text = "7-Zip\n\nListing archive: x.7z\n\n--\nPath = x.7z\nType = 7z\n\n----------\nPath = dir\nFolder = +\nSize = 0\n\nPath = dir/secret.bin\nFolder = -\nSize = 42\nEncrypted = +\n\nPath = top.txt\nSize = 7\nAttributes = A_ -rw-r--r--\n";
        let mut parser = SevenZip::default();
        text.lines().for_each(|l| parser.feed(l));
        parser.flush();
        let e = &parser.entries;
        assert_eq!(e.len(), 3);
        assert!(e[0].is_dir && !e[1].is_dir && e[1].encrypted && e[1].size == 42);
        assert_eq!((e[2].path.as_str(), e[2].size, e[2].encrypted), ("top.txt", 7, false));
    }

    #[test]
    fn parses_bsdtar_and_unrar_output() {
        let lines = "\
-rw-r--r--  0 0      0           5 Jan 15  2020 my dir/file with spaces.txt
-rw-r--r--  0 0      0           2 Dec  1 23:13  leading.txt
drwxr-xr-x  0 0      0           0 Dec  1 23:13 my dir
lrwxrwxrwx  0 0      0           0 Dec  1 23:13 link -> target
";
        let entries: Vec<_> = lines.lines().filter_map(parse_bsdtar_line).collect();
        assert_eq!(entries.len(), 4);
        assert_eq!((entries[0].path.as_str(), entries[0].size, entries[0].is_dir), ("my dir/file with spaces.txt", 5, false));
        assert_eq!((entries[1].path.as_str(), entries[1].size), (" leading.txt", 2));
        assert_eq!((entries[2].path.as_str(), entries[2].is_dir), ("my dir", true));
        assert_eq!((entries[3].path.as_str(), entries[3].is_dir), ("link", false));

        let unrar_text = "\
Archive: sample.rar
Details: RAR 5

        Name: dir/secret.bin
        Type: File
        Size: 42
       Flags: encrypted 

        Name: dir
        Type: Directory
";
        let mut parser = Unrar::default();
        unrar_text.lines().for_each(|l| parser.feed(l));
        parser.flush();
        assert_eq!(parser.entries.len(), 2);
        assert_eq!((parser.entries[0].path.as_str(), parser.entries[0].size, parser.entries[0].encrypted, parser.entries[0].is_dir), ("dir/secret.bin", 42, true, false));
        assert_eq!((parser.entries[1].path.as_str(), parser.entries[1].is_dir), ("dir", true));
    }

    #[test]
    fn lists_rar_archive() {
        if !(ops::have("unrar") || ops::have("bsdtar") || ops::seven_zip_supports_rar()) {
            println!("skip rar list: no RAR-capable tool on PATH");
            return;
        }
        let dir = std::env::temp_dir().join(format!("ski-archive-list-rar-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("sample.rar");
        std::fs::write(&out, crate::fs::ops::tests::SAMPLE_RAR).unwrap();
        let listing = list(&out, &AtomicBool::new(false)).unwrap();
        assert!(names(&listing).contains(&"a.txt") && names(&listing).contains(&"d/e/b.txt"), "{:?}", names(&listing));
        assert_eq!(listing.unpacked, 12);
        assert_eq!(listing.packed, crate::fs::ops::tests::SAMPLE_RAR.len() as u64);
        assert!(listing.cut.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_tree_sums_folders_and_puts_them_first() {
        let file = |p: &str, size| ArchiveEntry { path: p.into(), is_dir: false, size, encrypted: false };
        let nodes = tree(&[file("z.txt", 1), file("d/e/b.txt", 7), file("./d/a.txt", 5), file("/abs/x", 2)]);
        let shown: Vec<(usize, &str, u64, usize)> = nodes.iter().map(|n| (n.depth, n.name.as_str(), n.size, n.files)).collect();
        assert_eq!(shown, vec![(0, "abs", 2, 1), (1, "x", 2, 1), (0, "d", 12, 2), (1, "e", 7, 1), (2, "b.txt", 7, 1), (1, "a.txt", 5, 1), (0, "z.txt", 1, 1)]);
        assert_eq!(nodes[2].end, 6, "a folder's subtree ends before the next sibling");
    }
}
