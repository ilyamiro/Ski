//! Updates for a Ski installed from a package of its GitHub releases: the daily check (off unless
//! turned on in Settings), the download, and the installation as root through polkit, or `sudo` in a
//! terminal without it.
//! A Ski from anywhere else (Nix, the AUR, Cargo, Docker, a build of one's own) is left to
//! whatever installed it.
//!
//! The root side is Ski itself, started as `ski --apply-update <package> <file> <sha256>`. It reads
//! the file once and installs exactly the bytes whose checksum it compared, so nothing can swap the
//! package between the check and the installation.
use std::ffi::OsStr;
use std::fmt;
use std::fs::{DirBuilder, File, OpenOptions, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use eframe::egui;
use serde::{Deserialize, Serialize};

use crate::fs::{admin, atomic, engine, terminal};
use crate::i18n::{tr, trf};
use crate::plugins::checksum::Sha256;

/// The argument that makes Ski install a downloaded package as root and quit.
pub const APPLY_FLAG: &str = "--apply-update";

const CHECK_EVERY: Duration = Duration::from_secs(24 * 60 * 60);
/// How often a window that stays open looks whether a check is due. Shorter than `CHECK_EVERY`
/// because the wait stands still while the computer sleeps; also how soon a failed check is repeated.
const LOOK_EVERY: Duration = Duration::from_secs(30 * 60);

/// Where every package puts the binary.
const INSTALLED: &str = "/usr/bin/ski";
/// `maintainer` in Cargo.toml, which tells the release's .deb from another package named "ski".
const DEB_MAINTAINER: &str = "ilyamiro";
/// Far above the size of a package; keeps a wrong answer from filling the disk or the memory.
const MAX_SIZE: u64 = 256 << 20;
/// The programs the root side runs are only looked up here, whatever PATH it was started with.
const ROOT_PATH: &str = "/usr/sbin:/usr/bin:/sbin:/bin";

/// A release number, `X.Y.Z`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Version(u64, u64, u64);

impl Version {
    /// `X.Y.Z` or `vX.Y.Z`. Nothing else passes, so a version is safe to build file names and addresses from.
    fn parse(text: &str) -> Option<Self> {
        let mut parts = text.strip_prefix('v').unwrap_or(text).split('.');
        let mut number = || parts.next().filter(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))?.parse().ok();
        let version = Self(number()?, number()?, number()?);
        parts.next().is_none().then_some(version)
    }

    /// The version of the Ski that is running.
    pub fn current() -> Self {
        Self::parse(env!("CARGO_PKG_VERSION")).unwrap_or(Self(0, 0, 0))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

impl TryFrom<String> for Version {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        Self::parse(&text).ok_or_else(|| format!("not a version: {text}"))
    }
}

impl From<Version> for String {
    fn from(version: Version) -> Self {
        version.to_string()
    }
}

/// The kinds of package a release has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Package {
    Deb,
    Rpm,
    /// The `.tar.gz` unpacked over `/`.
    Tar,
}

impl Package {
    const ALL: [Package; 3] = [Package::Deb, Package::Rpm, Package::Tar];

    fn id(self) -> &'static str {
        match self {
            Package::Deb => "deb",
            Package::Rpm => "rpm",
            Package::Tar => "tar",
        }
    }

    /// The name `.github/workflows/release.yml` gives this package.
    fn asset(self, version: Version) -> String {
        match self {
            Package::Deb => format!("ski_{version}_amd64.deb"),
            Package::Rpm => format!("ski-{version}-1.x86_64.rpm"),
            Package::Tar => format!("ski-{version}-x86_64-linux.tar.gz"),
        }
    }

    /// The package of a GitHub release this Ski was installed from; `None` when it came from anywhere else.
    fn detect() -> Option<Self> {
        // An image-based system (Fedora Silverblue) keeps /usr read-only
        if !in_place() || Path::new("/run/ostree-booted").exists() {
            return None;
        }
        if let Some(owner) = answer("dpkg-query", &["--search", INSTALLED]) {
            let name = owner.split([':', ',']).next().unwrap_or_default();
            let maintainer = answer("dpkg-query", &["--show", "--showformat=${Maintainer}", name]);
            return (name == "ski" && maintainer.as_deref() == Some(DEB_MAINTAINER)).then_some(Package::Deb);
        }
        if let Some(owner) = answer("rpm", &["--query", "--file", "--queryformat", "%{NAME} %{RELEASE} %{VENDOR}", INSTALLED]) {
            // A distribution's or COPR's build carries a vendor, and usually "1.fc45" for its release
            return (owner == "ski 1 (none)").then_some(Package::Rpm);
        }
        // Owned by the package of another system, such as the AUR's: that one updates it
        let owned = [
            ("pacman", &["--query", "--owns", "--quiet", INSTALLED][..]),
            ("apk", &["info", "--who-owns", INSTALLED][..]),
            ("xbps-query", &["--ownedby", INSTALLED][..]),
            ("qfile", &["--quiet", INSTALLED][..]),
        ]
        .iter()
        .any(|(program, args)| answer(program, args).is_some());
        // The tarball brings its license; a binary copied into place by hand does not
        (!owned && Path::new("/usr/share/licenses/ski/LICENSE").is_file()).then_some(Package::Tar)
    }
}

/// What `program` prints, when it exists, succeeds and prints anything.
fn answer(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program).args(args).env("LC_ALL", "C").stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success() && !text.is_empty()).then_some(text)
}

/// Whether this is a Ski that a package could have installed, run by someone who can be asked for a
/// password. Releases are for x86_64 Linux only.
fn in_place() -> bool {
    cfg!(all(target_os = "linux", target_arch = "x86_64")) && !admin::is_admin() && crate::instance::exe().is_ok_and(|exe| exe == Path::new(INSTALLED))
}

/// Whether an update replaced the binary since this process started. Linux then calls the running
/// one "… (deleted)", while `instance::exe` still has the path it was started from.
fn replaced() -> bool {
    crate::instance::exe().is_ok_and(|started| std::env::current_exe().is_ok_and(|now| now != started))
}

// ---------------------------------------------------------------------------------------------
// Looking for a new version

/// A release that has a package for this system.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    pub version: Version,
    /// Of the package, in bytes.
    pub size: u64,
}

/// A newer version, and the package of it to install.
#[derive(Debug, Clone)]
pub struct Offer {
    pub package: Package,
    pub release: Release,
}

/// What the last check found, shared by every Ski of this user: `~/.local/state/ski/update.json`.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct State {
    /// When GitHub last answered, in seconds since 1970.
    checked: u64,
    latest: Option<Release>,
    /// The person put the update off: it is offered again after the next check.
    dismissed: bool,
}

fn state_file() -> Option<PathBuf> {
    dirs::state_dir().or_else(dirs::data_dir).map(|d| d.join("ski").join("update.json"))
}

impl State {
    fn load(file: &Path) -> Self {
        std::fs::read(file).ok().and_then(|text| serde_json::from_slice(&text).ok()).unwrap_or_default()
    }

    fn change(file: &Path, change: impl FnOnce(&mut Self)) -> Self {
        atomic::with_lock(atomic::parent_dir(file), || {
            let mut state = Self::load(file);
            change(&mut state);
            if let Ok(text) = serde_json::to_vec_pretty(&state) {
                let _ = atomic::write(file, text);
            }
            state
        })
    }

    /// Whether a day has passed since the last check. A time in the future means the clock was
    /// set back, which must not put the check off.
    fn due(&self, now: u64) -> bool {
        now < self.checked || now - self.checked >= CHECK_EVERY.as_secs()
    }

    fn offer(&self, current: Version) -> Option<&Release> {
        self.latest.as_ref().filter(|r| !self.dismissed && r.version > current)
    }
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The person closed the offer. It comes back after the next check.
pub fn dismiss() {
    if let Some(file) = state_file() {
        State::change(&file, |state| state.dismissed = true);
    }
}

/// Watches for a new version for as long as it lives.
pub struct Watch {
    pub offers: mpsc::Receiver<Offer>,
    /// Dropped along with the window, which wakes the thread up to end.
    _alive: mpsc::Sender<()>,
}

/// Look for a new version now, unless the last check is recent, and again every 24 hours. `None`
/// when no package of a release can have installed this Ski.
pub fn watch(ctx: &egui::Context) -> Option<Watch> {
    let file = state_file().filter(|_| in_place())?;
    let (tx, offers) = mpsc::channel();
    let (alive, gone) = mpsc::channel::<()>();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let Some(package) = Package::detect() else { return };
        // Until the window closes, or another one has installed the update
        while !replaced() {
            let mut state = State::load(&file);
            if state.due(unix_now()) {
                match Source::GITHUB.latest(package) {
                    Ok(latest) => state = State::change(&file, |s| *s = State { checked: unix_now(), latest, dismissed: false }),
                    // Offline, most likely
                    Err(err) => eprintln!("ski: could not check for updates: {err}"),
                }
            }
            if let Some(release) = state.offer(Version::current()) {
                if tx.send(Offer { package, release: release.clone() }).is_err() {
                    return;
                }
                ctx.request_repaint();
            }
            if gone.recv_timeout(LOOK_EVERY) != Err(mpsc::RecvTimeoutError::Timeout) {
                return;
            }
        }
    });
    Some(Watch { offers, _alive: alive })
}

/// Where releases are listed and downloaded from.
struct Source {
    latest: &'static str,
    /// Followed by `/v<version>/<file>`.
    downloads: &'static str,
    https_only: bool,
}

#[derive(Deserialize)]
struct ReleaseJson {
    tag_name: String,
    assets: Vec<AssetJson>,
}

#[derive(Deserialize)]
struct AssetJson {
    name: String,
    size: u64,
}

impl Source {
    const GITHUB: Source = Source {
        latest: "https://api.github.com/repos/ilyamiro/Ski/releases/latest",
        downloads: "https://github.com/ilyamiro/Ski/releases/download",
        https_only: true,
    };

    fn get(&self, url: &str) -> io::Result<ureq::Body> {
        use ureq::tls::{RootCerts, TlsConfig};
        let config = ureq::Agent::config_builder()
            .https_only(self.https_only)
            .user_agent(concat!("ski/", env!("CARGO_PKG_VERSION")))
            // The system's certificates: ones built in would grow old along with this binary
            .tls_config(TlsConfig::builder().root_certs(RootCerts::PlatformVerifier).build())
            .timeout_resolve(Some(Duration::from_secs(15)))
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_recv_response(Some(Duration::from_secs(30)))
            .timeout_recv_body(Some(Duration::from_secs(30 * 60)))
            .build();
        ureq::Agent::new_with_config(config).get(url).call().map(|response| response.into_body()).map_err(io::Error::other)
    }

    fn text(&self, url: &str) -> io::Result<String> {
        self.get(url)?.into_with_config().limit(4 << 20).read_to_string().map_err(io::Error::other)
    }

    /// The newest release (GitHub leaves out drafts and pre-releases); `None` while it lacks a file
    /// an update needs, as the release workflow publishes a release before all of them are up.
    fn latest(&self, package: Package) -> io::Result<Option<Release>> {
        let json: ReleaseJson = serde_json::from_str(&self.text(self.latest)?)?;
        let Some(version) = Version::parse(&json.tag_name) else { return Ok(None) };
        let size_of = |name: &str| json.assets.iter().find(|a| a.name == name).map(|a| a.size);
        Ok(size_of("SHA256SUMS").and(size_of(&package.asset(version))).map(|size| Release { version, size }))
    }

    /// Fetch the package of `offer` and compare it with the release's checksums.
    fn download(&self, offer: &Offer, progress: &Progress) -> io::Result<Download> {
        let version = offer.release.version;
        let name = offer.package.asset(version);
        let sums = self.text(&format!("{}/v{version}/SHA256SUMS", self.downloads))?;
        let expected = checksum_of(&sums, &name).ok_or_else(|| io::Error::other(tr("The release has no checksum for this package")))?;

        let dir = PrivateDir::new(0o700)?;
        let file = dir.0.join(&name);
        let body = self.get(&format!("{}/v{version}/{name}", self.downloads))?;
        progress.total.store(body.content_length().unwrap_or(offer.release.size), Relaxed);
        let mut reader = body.into_with_config().limit(MAX_SIZE).reader();
        let mut out = File::create_new(&file)?;
        let mut hasher = Sha256::new();
        let mut buffer = vec![0; 128 << 10];
        loop {
            if progress.cancel.load(Relaxed) {
                return Err(engine::cancelled());
            }
            let n = reader.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            out.write_all(&buffer[..n])?;
            hasher.update(&buffer[..n]);
            progress.done.fetch_add(n as u64, Relaxed);
        }
        if hasher.finish() != expected {
            return Err(damaged());
        }
        Ok(Download { package: offer.package, file, sha256: expected, dir })
    }
}

fn damaged() -> io::Error {
    io::Error::other(tr("The downloaded package is damaged. Try again"))
}

/// The hash of `name` in the output of `sha256sum`.
fn checksum_of(sums: &str, name: &str) -> Option<String> {
    sums.lines()
        .filter_map(|line| line.split_once(char::is_whitespace))
        // A star before the name marks a file read in binary mode
        .find(|(_, file)| file.trim_start().trim_start_matches('*') == name)
        .map(|(hash, _)| hash.to_ascii_lowercase())
        .filter(|hash| hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
}

// ---------------------------------------------------------------------------------------------
// Installing it

/// A new folder of our own in the temporary one, removed with everything in it when dropped.
struct PrivateDir(PathBuf);

impl PrivateDir {
    fn new(mode: u32) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
        let name = format!("ski-update-{}-{nanos}-{}", std::process::id(), NEXT.fetch_add(1, Relaxed));
        let dir = std::env::temp_dir().join(name);
        // Fails on anything that already has the name, so nobody else can have prepared the folder
        DirBuilder::new().mode(mode).create(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for PrivateDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A package that was downloaded and matches its checksum.
pub struct Download {
    package: Package,
    file: PathBuf,
    sha256: String,
    dir: PrivateDir,
}

/// How far a download is, and the way to stop it.
#[derive(Default)]
pub struct Progress {
    pub done: AtomicU64,
    pub total: AtomicU64,
    pub cancel: AtomicBool,
}

/// What an update reports on its way.
pub enum Step {
    /// polkit asks for the password.
    AskingPolkit,
    /// A terminal was opened, and asks for the password there.
    AskingTerminal,
    Installed,
    /// The password prompt was closed. The package can be installed without another download.
    Dismissed(Download),
    /// `Some` when the package itself is fine and only its installation failed.
    Failed(String, Option<Download>),
}

/// Download the package of `offer`, unless `ready` already is it, and install it. Runs until that is
/// done, so on a thread of its own. `custom_terminal` is the terminal command from the settings.
pub fn update(offer: &Offer, ready: Option<Download>, custom_terminal: &str, progress: &Progress, report: impl Fn(Step)) {
    // Another window was faster
    if replaced() {
        return report(Step::Installed);
    }
    let download = match ready.map_or_else(|| Source::GITHUB.download(offer, progress), Ok) {
        Ok(download) => download,
        Err(err) => return report(Step::Failed(err.to_string(), None)),
    };
    if progress.cancel.load(Relaxed) {
        return;
    }
    report(Step::AskingPolkit);
    let answer = match ask_polkit(&download) {
        Answer::NoPolkit => {
            report(Step::AskingTerminal);
            ask_terminal(&download, custom_terminal)
        }
        answer => answer,
    };
    report(match answer {
        Answer::Installed => Step::Installed,
        Answer::Dismissed => Step::Dismissed(download),
        Answer::Failed(err) => Step::Failed(err, Some(download)),
        Answer::NoPolkit => Step::Failed(tr("Could not get administrator rights. Is a polkit agent running?").to_owned(), Some(download)),
    });
}

enum Answer {
    Installed,
    Dismissed,
    Failed(String),
    /// polkit is not installed, or nothing in this session shows its password prompt.
    NoPolkit,
}

fn ask_polkit(download: &Download) -> Answer {
    let Some(pkexec) = admin::pkexec() else { return Answer::NoPolkit };
    // Without an agent pkexec would ask on the terminal Ski was started from, where nobody looks
    let out = Command::new(pkexec)
        .args(["--disable-internal-agent", INSTALLED, APPLY_FLAG, download.package.id()])
        .arg(&download.file)
        .arg(&download.sha256)
        .stdin(Stdio::null())
        .output();
    match out {
        Ok(out) => polkit_answer(out.status.code(), &String::from_utf8_lossy(&out.stderr)),
        Err(_) => Answer::NoPolkit,
    }
}

/// 126 is a dismissed prompt. 127 covers a password refused for good, no agent and no polkit at all,
/// which only the message tells apart. Everything else comes from `apply`.
fn polkit_answer(code: Option<i32>, stderr: &str) -> Answer {
    match code {
        Some(0) => Answer::Installed,
        Some(126) => Answer::Dismissed,
        Some(127) if stderr.contains("Not authorized") => Answer::Failed(tr("The password was not accepted").to_owned()),
        Some(127) => Answer::NoPolkit,
        _ => {
            // The last lines say what went wrong; a package manager may print a lot before them
            let lines: Vec<&str> = stderr.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
            let tail = lines[lines.len().saturating_sub(4)..].join("\n");
            Answer::Failed(if tail.is_empty() { tr("The package could not be installed").to_owned() } else { tail })
        }
    }
}

fn quoted(text: &OsStr) -> String {
    format!("'{}'", text.to_string_lossy().replace('\'', "'\\''"))
}

/// The script the terminal runs: the installation as root, whose exit code goes into `status`.
fn terminal_script(elevate: &str, download: &Download, status: &Path) -> String {
    let command = [OsStr::new(INSTALLED), OsStr::new(APPLY_FLAG), OsStr::new(download.package.id()), download.file.as_os_str(), OsStr::new(&download.sha256)].map(quoted).join(" ");
    let command = if elevate == "su" { format!("su root -c {}", quoted(OsStr::new(&command))) } else { format!("{elevate} {command}") };
    let status = quoted(status.as_os_str());
    // Moved into place, so the file is never read half written. The trap reports a closed terminal
    // and Ctrl+C
    format!(
        "report() {{ echo \"$1\" > {status}.new && mv {status}.new {status}; }}\n\
         trap 'report 129; exit 129' HUP INT TERM\n\
         {command}\n\
         code=$?\n\
         report $code\n\
         if [ $code -ne 0 ]; then printf '\\n%s ' {hint}; read -r _; fi\n",
        hint = quoted(OsStr::new(tr("Press Enter to close this window")))
    )
}

/// Install through a terminal, where sudo (or doas, or su) asks for the password.
fn ask_terminal(download: &Download, custom: &str) -> Answer {
    let on_path = |program: &str| std::env::var_os("PATH").is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(program).is_file()));
    let elevate = ["sudo", "doas"].into_iter().find(|program| on_path(program)).unwrap_or("su");
    let status = download.dir.0.join("status");
    let script = download.dir.0.join("install.sh");
    // Left over from an earlier try
    let _ = std::fs::remove_file(&status);
    if let Err(err) = std::fs::write(&script, terminal_script(elevate, download, &status)) {
        return Answer::Failed(err.to_string());
    }
    let command = ["sh".to_owned(), script.to_string_lossy().into_owned()];
    // A terminal in the settings that cannot be told to run a command leaves it to an installed one that can
    match terminal::run(&command, custom).or_else(|| terminal::run(&command, "")) {
        Some(Ok(())) => {}
        Some(Err(err)) => return Answer::Failed(err.to_string()),
        None => return Answer::Failed(tr("No terminal found. Set one in Settings → Behavior").to_owned()),
    }
    // Most terminals hand the command to a server process and return at once, so the script reports back
    loop {
        std::thread::sleep(Duration::from_millis(300));
        if let Ok(code) = std::fs::read_to_string(&status) {
            return match code.trim() {
                "0" => Answer::Installed,
                "129" => Answer::Dismissed,
                _ => Answer::Failed(tr("The package could not be installed").to_owned()),
            };
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The root side

/// `ski --apply-update <package> <file> <sha256>`: returns the exit code.
pub fn apply(args: &[String]) -> i32 {
    crate::i18n::set_language(crate::i18n::system_language());
    match try_apply(args) {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("{err}");
            1
        }
    }
}

fn try_apply(args: &[String]) -> io::Result<()> {
    let [package, file, sha256] = args else { return Err(io::Error::other(format!("usage: ski {APPLY_FLAG} deb|rpm|tar FILE SHA256"))) };
    let package = Package::ALL.into_iter().find(|p| p.id() == package).ok_or_else(|| io::Error::other(format!("unknown package: {package}")))?;
    if !admin::is_admin() {
        return Err(io::Error::other(tr("Administrator rights are needed to install the update")));
    }
    // SAFETY: umask has no preconditions. What is installed must be readable by everyone, whatever
    // the person's own mask is.
    unsafe { libc::umask(0o022) };

    let data = read_checked(Path::new(file), sha256)?;
    if package == Package::Tar {
        return unpack(&data, Path::new("/"));
    }
    // A copy only root can write to. apt reads it as a user of its own, so everyone may read it
    let dir = PrivateDir::new(0o755)?;
    let copy = dir.0.join(format!("ski.{}", package.id()));
    std::fs::write(&copy, &data)?;
    install_with(package, &copy)
}

/// The contents of `file`, if they have the checksum `sha256`.
fn read_checked(file: &Path, sha256: &str) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    File::open(file)?.take(MAX_SIZE).read_to_end(&mut data)?;
    let mut hasher = Sha256::new();
    hasher.update(&data);
    if hasher.finish() == sha256 { Ok(data) } else { Err(damaged()) }
}

/// The package managers for a kind of package, best first: the ones that also bring in what a new
/// version may newly depend on, then the bare tool.
fn installers(package: Package) -> &'static [(&'static str, &'static [&'static str])] {
    match package {
        // Waits for an apt that runs already, such as the automatic security updates
        Package::Deb => &[("apt-get", &["-o", "DPkg::Lock::Timeout=120", "install", "--yes"]), ("dpkg", &["--install"])],
        // The packages of a release are not signed, which zypper asks about; their checksum was compared
        Package::Rpm => &[
            ("zypper", &["--non-interactive", "--no-refresh", "install", "--allow-unsigned-rpm"]),
            ("dnf", &["install", "--assumeyes"]),
            ("rpm", &["--upgrade"]),
        ],
        Package::Tar => &[],
    }
}

fn install_with(package: Package, file: &Path) -> io::Result<()> {
    for (program, args) in installers(package) {
        let status = Command::new(program).args(*args).arg(file).env("PATH", ROOT_PATH).env("DEBIAN_FRONTEND", "noninteractive").stdin(Stdio::null()).status();
        return match status {
            Ok(status) if status.success() => Ok(()),
            // zypper: installed, and a restart of the system or of zypper itself is due
            Ok(status) if *program == "zypper" && matches!(status.code(), Some(102 | 103)) => Ok(()),
            Ok(_) => Err(io::Error::other(trf("{} could not install the package", &[program]))),
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => Err(err),
        };
    }
    Err(io::Error::other(tr("The package could not be installed")))
}

/// Unpack the release tarball into `root`. Every file is written beside its target first and only
/// then renamed over it, so a full disk leaves the installed version whole, and a running Ski keeps
/// its old binary.
fn unpack(tarball: &[u8], root: &Path) -> io::Result<()> {
    let mut staged = Vec::new();
    let result = stage(tarball, root, &mut staged).and_then(|()| staged.iter().try_for_each(|(new, target)| std::fs::rename(new, target)));
    if result.is_err() {
        for (new, _) in &staged {
            let _ = std::fs::remove_file(new);
        }
    }
    result
}

fn stage(tarball: &[u8], root: &Path, staged: &mut Vec<(PathBuf, PathBuf)>) -> io::Result<()> {
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(tarball));
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let kind = entry.header().entry_type();
        // Plain files and folders under usr/ are all the release has
        let inside = path.starts_with("usr") && path.components().all(|c| matches!(c, Component::Normal(_)));
        if !inside || !(kind.is_file() || kind.is_dir()) {
            return Err(io::Error::other(trf("Unexpected entry in the package: {}", &[&path.display()])));
        }
        let target = root.join(&path);
        if kind.is_dir() {
            std::fs::create_dir_all(&target)?;
            continue;
        }
        let dir = atomic::parent_dir(&target);
        std::fs::create_dir_all(dir)?;
        let new = dir.join(format!(".ski-update-{}-{}", std::process::id(), staged.len()));
        let mut out = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&new)?;
        let mode = if entry.header().mode()? & 0o111 != 0 { 0o755 } else { 0o644 };
        staged.push((new, target));
        io::copy(&mut entry, &mut out)?;
        out.set_permissions(Permissions::from_mode(mode))?;
        out.sync_all()?;
    }
    if staged.iter().any(|(_, target)| *target == root.join("usr/bin/ski")) { Ok(()) } else { Err(damaged()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn sha256(data: &[u8]) -> String {
        let mut hasher = Sha256::new();
        hasher.update(data);
        hasher.finish()
    }

    fn version(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    /// A GitHub of our own on localhost that answers with `files`, by path.
    fn serve(files: Vec<(String, Vec<u8>)>) -> Source {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base: &'static str = Box::leak(format!("http://{}", listener.local_addr().unwrap()).into_boxed_str());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut request = Vec::new();
                let mut buffer = [0; 1024];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = stream.read(&mut buffer).unwrap();
                    if n == 0 {
                        break;
                    }
                    request.extend_from_slice(&buffer[..n]);
                }
                let request = String::from_utf8_lossy(&request).into_owned();
                let path = request.split(' ').nth(1).unwrap_or_default();
                let (status, body) = match files.iter().find(|(p, _)| p == path) {
                    Some((_, body)) => ("200 OK", body.as_slice()),
                    None => ("404 Not Found", &b""[..]),
                };
                let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(body);
            }
        });
        Source { latest: Box::leak(format!("{base}/latest").into_boxed_str()), downloads: base, https_only: false }
    }

    fn offer(package: Package, text: &str) -> Offer {
        Offer { package, release: Release { version: version(text), size: 1 } }
    }

    fn tarball(entries: &[(&str, &str, u32)]) -> Vec<u8> {
        let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast()));
        for (path, contents, mode) in entries {
            let mut header = tar::Header::new_gnu();
            // Written straight into the header: `set_path` refuses the bad paths these tests need
            header.as_gnu_mut().unwrap().name[..path.len()].copy_from_slice(path.as_bytes());
            header.set_size(contents.len() as u64);
            header.set_mode(*mode);
            header.set_cksum();
            builder.append(&header, contents.as_bytes()).unwrap();
        }
        builder.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn versions_are_read_strictly_and_compared_as_numbers() {
        assert_eq!(version("v0.8.0"), version("0.8.0"));
        assert!(version("0.10.0") > version("0.9.12"));
        assert!(version("1.0.0") > version("0.99.99"));
        for bad in ["", "v1.2", "1.2.3.4", "1.2.3-rc1", "1.2.+3", "../1.2.3", "1..3"] {
            assert_eq!(Version::parse(bad), None, "{bad}");
        }
        assert_eq!(Version::current().to_string(), env!("CARGO_PKG_VERSION"));
    }

    /// The updater finds packages by name and by maintainer, both of which are decided elsewhere.
    #[test]
    fn the_release_workflow_still_makes_the_packages_the_updater_looks_for() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let workflow = std::fs::read_to_string(root.join(".github/workflows/release.yml")).unwrap();
        for package in Package::ALL {
            let name = package.asset(version("1.2.3")).replace("1.2.3", "${version}");
            assert!(workflow.contains(&format!("dist/{name}")), "release.yml makes no {name}");
        }
        assert!(workflow.contains("SHA256SUMS"));
        let manifest = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
        assert!(manifest.contains(&format!("maintainer = \"{DEB_MAINTAINER}\"")));
    }

    #[test]
    fn checks_are_a_day_apart_and_a_dismissed_offer_waits_for_the_next() {
        let hour = 60 * 60;
        let release = Release { version: version("0.9.0"), size: 1 };
        let mut state = State { checked: 100 * hour, latest: Some(release.clone()), dismissed: false };
        assert!(!crate::settings::Settings::default().check_updates, "only checks once turned on");
        assert!(State::default().due(100 * hour), "never checked");
        assert!(!state.due(123 * hour));
        assert!(state.due(124 * hour));
        assert!(state.due(99 * hour), "the clock was set back");
        assert_eq!(state.offer(version("0.8.0")), Some(&release));
        assert_eq!(state.offer(version("0.9.0")), None);
        assert_eq!(state.offer(version("0.10.0")), None);
        state.dismissed = true;
        assert_eq!(state.offer(version("0.8.0")), None);
    }

    #[test]
    fn the_state_file_survives_a_round_trip_and_garbage() {
        let dir = PrivateDir::new(0o700).unwrap();
        let file = dir.0.join("ski/update.json");
        State::change(&file, |s| *s = State { checked: 7, latest: Some(Release { version: version("1.2.3"), size: 9 }), dismissed: false });
        State::change(&file, |s| s.dismissed = true);
        let state = State::load(&file);
        assert_eq!((state.checked, state.dismissed, state.latest.unwrap().version), (7, true, version("1.2.3")));
        std::fs::write(&file, r#"{ "checked": 7, "latest": { "version": "../../x", "size": 1 } }"#).unwrap();
        assert!(State::load(&file).latest.is_none());
    }

    #[test]
    fn a_release_counts_once_its_files_are_up() {
        let json = |assets: &[&str]| {
            let assets: Vec<_> = assets.iter().map(|name| serde_json::json!({ "name": name, "size": 42 })).collect();
            serde_json::json!({ "tag_name": "v0.9.0", "assets": assets, "draft": false }).to_string().into_bytes()
        };
        let source = serve(vec![("/latest".into(), json(&["SHA256SUMS", "ski_0.9.0_amd64.deb"]))]);
        assert_eq!(source.latest(Package::Deb).unwrap(), Some(Release { version: version("0.9.0"), size: 42 }));
        assert_eq!(source.latest(Package::Rpm).unwrap(), None);
        let source = serve(vec![("/latest".into(), json(&["ski_0.9.0_amd64.deb"]))]);
        assert_eq!(source.latest(Package::Deb).unwrap(), None);
        assert!(serve(Vec::new()).latest(Package::Deb).is_err());
    }

    #[test]
    fn a_download_is_kept_only_with_the_right_checksum() {
        let data = vec![7u8; 300_000];
        let sums = format!("{}  ski-0.9.0-1.x86_64.rpm\n{}  ski_0.9.0_amd64.deb\n", sha256(b"other"), sha256(&data));
        let source = serve(vec![
            ("/v0.9.0/SHA256SUMS".into(), sums.into_bytes()),
            ("/v0.9.0/ski_0.9.0_amd64.deb".into(), data.clone()),
            ("/v0.9.0/ski-0.9.0-1.x86_64.rpm".into(), data.clone()),
        ]);
        let progress = Progress::default();
        let download = source.download(&offer(Package::Deb, "0.9.0"), &progress).unwrap();
        assert_eq!(read_checked(&download.file, &download.sha256).unwrap(), data);
        assert_eq!((progress.done.load(Relaxed), progress.total.load(Relaxed)), (300_000, 300_000));
        std::fs::write(&download.file, "swapped").unwrap();
        assert!(read_checked(&download.file, &download.sha256).is_err());
        let dir = download.dir.0.clone();
        drop(download);
        assert!(!dir.exists());

        assert!(source.download(&offer(Package::Rpm, "0.9.0"), &Progress::default()).is_err(), "wrong checksum");
        assert!(source.download(&offer(Package::Tar, "0.9.0"), &Progress::default()).is_err(), "no checksum");
        let cancelled = Progress { cancel: true.into(), ..Default::default() };
        assert!(source.download(&offer(Package::Deb, "0.9.0"), &cancelled).is_err_and(|e| engine::is_cancel(&e)));
    }

    #[test]
    fn github_is_only_reached_over_https() {
        let source = Source { https_only: true, ..serve(vec![("/latest".into(), b"{}".to_vec())]) };
        assert!(source.text(source.latest).is_err());
    }

    #[test]
    fn checksum_lists_are_read() {
        let hash = "AB".repeat(32);
        assert_eq!(checksum_of(&format!("{hash}  a.deb\n"), "a.deb"), Some(hash.to_lowercase()));
        assert_eq!(checksum_of(&format!("{hash} *a.deb\n"), "a.deb"), Some(hash.to_lowercase()));
        assert_eq!(checksum_of(&format!("{hash}  a.deb.sig\n"), "a.deb"), None);
        assert_eq!(checksum_of("1234  a.deb\n", "a.deb"), None);
    }

    #[test]
    fn pkexec_answers_are_told_apart() {
        assert!(matches!(polkit_answer(Some(0), ""), Answer::Installed));
        assert!(matches!(polkit_answer(Some(126), "Request dismissed"), Answer::Dismissed));
        assert!(matches!(polkit_answer(Some(127), "Error executing command as another user: No authentication agent found.\n"), Answer::NoPolkit));
        assert!(matches!(polkit_answer(Some(127), "Error executing command as another user: Not authorized\n"), Answer::Failed(_)));
        assert!(matches!(polkit_answer(Some(1), "a\nb\n\nc\nd\ne\n"), Answer::Failed(e) if e == "b\nc\nd\ne"));
    }

    #[test]
    fn the_terminal_script_reports_how_it_went() {
        let dir = PrivateDir::new(0o700).unwrap();
        let status = dir.0.join("it's status");
        let download = Download { package: Package::Deb, file: dir.0.join("a b.deb"), sha256: "00".into(), dir: PrivateDir::new(0o700).unwrap() };
        for (elevate, code) in [("true", "0"), ("false", "1")] {
            let run = Command::new("sh").arg("-c").arg(terminal_script(elevate, &download, &status)).stdin(Stdio::null()).output().unwrap();
            assert!(run.stderr.is_empty(), "{}", String::from_utf8_lossy(&run.stderr));
            assert_eq!(std::fs::read_to_string(&status).unwrap().trim(), code);
        }
        assert!(terminal_script("su", &download, &status).contains("su root -c ''\\''/usr/bin/ski'\\'' "));
    }

    #[test]
    fn a_tarball_replaces_the_installed_files() {
        let root = PrivateDir::new(0o700).unwrap();
        std::fs::create_dir_all(root.0.join("usr/bin")).unwrap();
        std::fs::write(root.0.join("usr/bin/ski"), "old").unwrap();
        let running = File::open(root.0.join("usr/bin/ski")).unwrap();
        unpack(&tarball(&[("usr/bin/ski", "new", 0o4777), ("usr/share/applications/ski.desktop", "entry", 0o600)]), &root.0).unwrap();
        assert_eq!(std::fs::read_to_string(root.0.join("usr/bin/ski")).unwrap(), "new");
        assert_eq!(io::read_to_string(running).unwrap(), "old", "the running binary was written to");
        let mode = |path: &str| root.0.join(path).metadata().unwrap().permissions().mode() & 0o7777;
        assert_eq!((mode("usr/bin/ski"), mode("usr/share/applications/ski.desktop")), (0o755, 0o644));
        assert_eq!(std::fs::read_dir(root.0.join("usr/bin")).unwrap().count(), 1, "leftovers");
    }

    #[test]
    fn a_bad_tarball_changes_nothing() {
        let root = PrivateDir::new(0o700).unwrap();
        std::fs::create_dir_all(root.0.join("usr/bin")).unwrap();
        std::fs::write(root.0.join("usr/bin/ski"), "old").unwrap();
        for bad in ["usr/../etc/passwd", "etc/passwd", "/usr/bin/x"] {
            assert!(unpack(&tarball(&[("usr/bin/ski", "new", 0o755), (bad, "x", 0o644)]), &root.0).is_err(), "{bad}");
        }
        assert!(unpack(&tarball(&[("usr/bin/other", "x", 0o755)]), &root.0).is_err(), "no Ski in it");
        let whole = tarball(&[("usr/bin/ski", "new", 0o755)]);
        assert!(unpack(&whole[..whole.len() / 2], &root.0).is_err(), "cut short");
        assert_eq!(std::fs::read_to_string(root.0.join("usr/bin/ski")).unwrap(), "old");
        assert_eq!(std::fs::read_dir(root.0.join("usr/bin")).unwrap().count(), 1, "leftovers");
    }
}
