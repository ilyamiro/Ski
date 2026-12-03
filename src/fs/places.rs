use std::collections::HashMap;
use std::path::PathBuf;
use crate::ui::icons;

/// Stand-in location of the Recent view, which lists files from many folders.
pub const RECENT_PATH: &str = "ski:recent";
/// Stand-in location of the Bookmarks view, which lists the hearted files and folders.
pub const BOOKMARKS_PATH: &str = "ski:bookmarks";

/// Whether `path` names a view that lists items from many folders instead of a folder.
pub fn is_virtual(path: &std::path::Path) -> bool {
    path.as_os_str() == RECENT_PATH || path.as_os_str() == BOOKMARKS_PATH
}

/// What a sidebar destination opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaceKind {
    Folder,
    /// Files and folders used lately, from every folder.
    Recent,
    /// Files and folders the user marked with a heart.
    Bookmarks,
}

/// A place the sidebar always offers, which the user can hide and show again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum SidebarPlace {
    Home,
    Recent,
    Bookmarks,
    Trash,
    Desktop,
    Documents,
    Downloads,
    Pictures,
    Music,
    Videos,
    Computer,
    /// The Connect to server entry under the servers.
    ConnectToServer,
}

impl SidebarPlace {
    /// Off until the user turns it on, so it is kept in the list of places shown, not hidden.
    pub fn opt_in(self) -> bool {
        self == SidebarPlace::ConnectToServer
    }
}

/// Sidebar sections, separated by dividers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaceGroup {
    Main,
    Folders,
    Devices,
}

#[derive(Debug, Clone)]
pub struct Place {
    pub name: String,
    pub path: PathBuf,
    pub icon: &'static str,
    pub kind: PlaceKind,
    pub group: PlaceGroup,
    /// The device behind a drive entry.
    pub drive: Option<super::drives::Drive>,
    /// Which built-in place this is; drives and the like are `None`.
    pub builtin: Option<SidebarPlace>,
}

impl Place {
    pub fn new(name: impl Into<String>, path: PathBuf, icon: &'static str, group: PlaceGroup) -> Self {
        Self { name: name.into(), path, icon, kind: PlaceKind::Folder, group, drive: None, builtin: None }
    }

    /// Pinned folders and files, saved in `~/.config/ski/pins.json`.
    pub fn load_pins() -> Vec<PathBuf> {
        pins_file().map(|f| load_paths_from(&f)).unwrap_or_default()
    }

    /// Reads `pins.json` while distinguishing a missing file (`None`) from invalid JSON or I/O errors (`Some(Err)`).
    pub(crate) fn read_pins() -> Option<Result<Vec<PathBuf>, String>> {
        read_paths_from(&pins_file()?)
    }

    pub fn save_pins(pins: &[PathBuf]) {
        if crate::fs::admin::is_admin() {
            return;
        }
        if let Some(file) = pins_file() {
            save_paths_to(&file, pins);
        }
    }

    /// Bookmarked files and folders, saved in `$XDG_STATE_HOME/ski/bookmarks.json`.
    pub fn load_bookmarks() -> Vec<PathBuf> {
        bookmarks_file().map(|f| load_paths_from(&f)).unwrap_or_default()
    }

    pub fn save_bookmarks(bookmarks: &[PathBuf]) {
        if let Some(file) = bookmarks_file() {
            save_paths_to(&file, bookmarks);
        }
    }

    pub fn default_places() -> Vec<Place> {
        use PlaceGroup::{Devices, Folders, Main};
        let builtin = |place: Place, id: SidebarPlace| Place { builtin: Some(id), ..place };
        let mut places = Vec::new();

        if let Some(home) = dirs::home_dir() {
            places.push(builtin(Place::new("Home", home, icons::HOME, Main), SidebarPlace::Home));
        }
        places.push(Place {
            kind: PlaceKind::Recent,
            ..builtin(Place::new("Recent", PathBuf::from(RECENT_PATH), icons::RECENT, Main), SidebarPlace::Recent)
        });
        places.push(Place {
            kind: PlaceKind::Bookmarks,
            ..builtin(Place::new("Bookmarks", PathBuf::from(BOOKMARKS_PATH), icons::HEART, Main), SidebarPlace::Bookmarks)
        });
        if let Some(trash) = super::trash::files_dir() {
            // Created on demand, so the destination always exists
            let _ = std::fs::create_dir_all(&trash);
            places.push(builtin(Place::new("Trash", trash, icons::TRASH, Main), SidebarPlace::Trash));
        }

        let user_dirs = [
            ("Desktop", dirs::desktop_dir(), icons::DESKTOP, SidebarPlace::Desktop),
            ("Documents", dirs::document_dir(), icons::DOCUMENTS, SidebarPlace::Documents),
            ("Downloads", dirs::download_dir(), icons::DOWNLOAD, SidebarPlace::Downloads),
            ("Pictures", dirs::picture_dir(), icons::IMAGE, SidebarPlace::Pictures),
            ("Music", dirs::audio_dir(), icons::AUDIO, SidebarPlace::Music),
            ("Videos", dirs::video_dir(), icons::VIDEO, SidebarPlace::Videos),
        ];
        for (name, dir, icon, id) in user_dirs {
            if let Some(dir) = dir.filter(|d| d.exists()) {
                places.push(builtin(Place::new(name, dir, icon, Folders), id));
            }
        }

        // Drives follow from a background listing (see `drives_ui`), as `lsblk` would hold up the first frame
        places.push(builtin(Place::new("Computer", PathBuf::from("/"), icons::STORAGE, Devices), SidebarPlace::Computer));

        // Compare against canonical paths so symlinked folders still highlight
        for place in &mut places {
            if place.kind == PlaceKind::Folder
                && place.drive.as_ref().is_none_or(|d| d.mounted)
                && let Ok(canonical) = place.path.canonicalize() {
                    place.path = canonical;
                }
        }
        places
    }
}

/// Bookmarks are state rather than settings; platforms without a state directory use the data one.
fn bookmarks_file() -> Option<PathBuf> {
    dirs::state_dir().or_else(dirs::data_dir).map(|d| d.join("ski").join("bookmarks.json"))
}

pub(crate) fn pins_file() -> Option<PathBuf> {
    crate::fs::admin::config_override().or_else(dirs::config_dir).map(|d| d.join("ski").join("pins.json"))
}

fn read_paths_from(file: &std::path::Path) -> Option<Result<Vec<PathBuf>, String>> {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
        Err(err) => return Some(Err(err.to_string())),
    };
    let paths = match serde_json::from_str::<Vec<PathBuf>>(&text) {
        Ok(paths) => paths,
        Err(err) => return Some(Err(err.to_string())),
    };
    // Folders on a server stay while it is not connected; opening one connects
    Some(Ok(paths.into_iter().filter(|p| p.exists() || super::network::address_of(p).is_some()).collect()))
}

fn load_paths_from(file: &std::path::Path) -> Vec<PathBuf> {
    match read_paths_from(file) {
        Some(Ok(paths)) => paths,
        _ => Vec::new(),
    }
}

fn save_paths_to(file: &std::path::Path, paths: &[PathBuf]) {
    if let Ok(json) = serde_json::to_string_pretty(paths) {
        let _ = crate::fs::atomic::write(file, json);
    }
}

/// Custom folder icons: folder path -> image path, saved in `~/.config/ski/folder_icons.json`.
pub fn load_folder_icons() -> HashMap<PathBuf, PathBuf> {
    config_file("folder_icons.json")
        .and_then(|f| std::fs::read_to_string(f).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_folder_icons(icons: &HashMap<PathBuf, PathBuf>) {
    let Some(file) = config_file("folder_icons.json") else { return };
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(json) = serde_json::to_string_pretty(icons) {
        let _ = std::fs::write(file, json);
    }
}

static FOLDER_GLYPHS: std::sync::RwLock<Option<HashMap<PathBuf, char>>> = std::sync::RwLock::new(None);

/// Custom folder glyphs: folder path -> a glyph of the bundled icon font, saved in
/// `~/.config/ski/folder_glyphs.json`. Held globally, like the icon style, so every place a folder's
/// icon is drawn can look it up.
fn with_glyphs<R>(f: impl FnOnce(&mut HashMap<PathBuf, char>) -> R) -> R {
    let mut guard = FOLDER_GLYPHS.write().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(|| {
        config_file("folder_glyphs.json")
            .and_then(|f| std::fs::read_to_string(f).ok())
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    });
    f(map)
}

pub fn folder_glyph(folder: &std::path::Path) -> Option<char> {
    with_glyphs(|m| m.get(folder).copied())
}

/// Set (or with `None` remove) a folder's glyph; true when something changed.
pub fn set_folder_glyph(folder: &std::path::Path, glyph: Option<char>) -> bool {
    with_glyphs(|m| {
        let changed = match glyph {
            Some(c) => m.insert(folder.to_path_buf(), c) != Some(c),
            None => m.remove(folder).is_some(),
        };
        if changed && let Some(file) = config_file("folder_glyphs.json") {
            if let Some(dir) = file.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if let Ok(json) = serde_json::to_string_pretty(&*m) {
                let _ = std::fs::write(file, json);
            }
        }
        changed
    })
}

/// A folder that was renamed or moved keeps its glyph.
pub fn move_folder_glyph(old: &std::path::Path, new: &std::path::Path) {
    if let Some(c) = folder_glyph(old) {
        set_folder_glyph(old, None);
        set_folder_glyph(new, Some(c));
    }
}

static FOLDER_COLORS: std::sync::RwLock<Option<HashMap<PathBuf, [u8; 3]>>> = std::sync::RwLock::new(None);

fn parse_rgb_hex(s: &str) -> Option<[u8; 3]> {
    let hex = s.trim().strip_prefix('#')?;
    if hex.len() != 6 || !hex.is_ascii() {
        return None;
    }
    Some([
        u8::from_str_radix(&hex[0..2], 16).ok()?,
        u8::from_str_radix(&hex[2..4], 16).ok()?,
        u8::from_str_radix(&hex[4..6], 16).ok()?,
    ])
}

fn format_rgb_hex([r, g, b]: [u8; 3]) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

fn load_folder_colors_from(file: &std::path::Path) -> HashMap<PathBuf, [u8; 3]> {
    std::fs::read_to_string(file)
        .ok()
        .and_then(|s| serde_json::from_str::<HashMap<PathBuf, String>>(&s).ok())
        .map(|raw| raw.into_iter().filter_map(|(k, v)| Some((k, parse_rgb_hex(&v)?))).collect())
        .unwrap_or_default()
}

fn save_folder_colors_to(file: &std::path::Path, colors: &HashMap<PathBuf, [u8; 3]>) {
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let hex_map: HashMap<&std::path::Path, String> = colors.iter().map(|(k, &v)| (k.as_path(), format_rgb_hex(v))).collect();
    if let Ok(json) = serde_json::to_string_pretty(&hex_map) {
        let _ = crate::fs::atomic::write(file, json);
    }
}

/// Custom folder accent colors: folder path -> RGB color saved as `#rrggbb` in
/// `~/.config/ski/folder_colors.json`. Held globally, like custom glyphs, so every place a folder's
/// icon is drawn can look it up.
fn with_colors<R>(f: impl FnOnce(&mut HashMap<PathBuf, [u8; 3]>) -> R) -> R {
    let mut guard = FOLDER_COLORS.write().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(|| {
        config_file("folder_colors.json")
            .map(|f| load_folder_colors_from(&f))
            .unwrap_or_default()
    });
    f(map)
}

pub fn folder_color(folder: &std::path::Path) -> Option<[u8; 3]> {
    if let Some(map) = FOLDER_COLORS.read().unwrap_or_else(|e| e.into_inner()).as_ref() {
        return map.get(folder).copied();
    }
    with_colors(|m| m.get(folder).copied())
}

/// Set (or with `None` remove) a folder's accent color; true when something changed.
pub fn set_folder_color(folder: &std::path::Path, color: Option<[u8; 3]>) -> bool {
    with_colors(|m| {
        let changed = match color {
            Some(c) => m.insert(folder.to_path_buf(), c) != Some(c),
            None => m.remove(folder).is_some(),
        };
        if changed && let Some(file) = config_file("folder_colors.json") {
            save_folder_colors_to(&file, m);
        }
        changed
    })
}

/// A folder that was renamed or moved keeps its accent color.
pub fn move_folder_color(old: &std::path::Path, new: &std::path::Path) {
    if let Some(c) = folder_color(old) {
        set_folder_color(old, None);
        set_folder_color(new, Some(c));
    }
}

fn config_file(name: &str) -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("ski").join(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("ski_places_{name}_{}_{n}", std::process::id()));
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
    fn read_paths_distinguishes_missing_invalid_and_existing_files() {
        let dir = TempDir::new("read");
        let file = dir.0.join("pins.json");
        assert!(read_paths_from(&file).is_none());

        std::fs::write(&file, "{ not json").unwrap();
        assert!(matches!(read_paths_from(&file), Some(Err(_))));
        assert!(load_paths_from(&file).is_empty());

        let kept = dir.0.join("kept");
        let missing = dir.0.join("missing");
        std::fs::create_dir_all(&kept).unwrap();
        save_paths_to(&file, &[kept.clone(), missing]);

        let entries: Vec<_> = std::fs::read_dir(&dir.0)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.file_name()))
            .collect();
        assert!(entries.contains(&std::ffi::OsString::from("pins.json")));
        assert!(!entries.iter().any(|n| n.to_string_lossy().contains(".tmp.")), "temp files left behind: {entries:?}");

        assert_eq!(read_paths_from(&file).unwrap().unwrap(), vec![kept]);
    }

    #[test]
    fn folder_colors_round_trip_and_skip_invalid_hex() {
        let dir = TempDir::new("colors");
        let file = dir.0.join("folder_colors.json");
        assert!(load_folder_colors_from(&file).is_empty());

        let mut colors = HashMap::new();
        colors.insert(PathBuf::from("/tmp/work"), [0x8a, 0xb4, 0xf8]);
        colors.insert(PathBuf::from("/tmp/music"), [0xff, 0x9a, 0xa2]);
        save_folder_colors_to(&file, &colors);

        let loaded = load_folder_colors_from(&file);
        assert_eq!(loaded, colors);

        std::fs::write(&file, r##"{"/a":"#AABBCC","/b":"not-a-color","/c":"#123"}"##).unwrap();
        let parsed = load_folder_colors_from(&file);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed.get(std::path::Path::new("/a")), Some(&[0xaa, 0xbb, 0xcc]));
    }
}
