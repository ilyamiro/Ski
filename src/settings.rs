//! User preferences, stored as JSON in `~/.config/ski/settings.json`.
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::app::ViewMode;
use crate::i18n::tr;
use crate::ui::icons;
use crate::fs::places::SidebarPlace;
use crate::fs::scanner::{SortBy, SortOrder};
use crate::ui::icon_style::IconStyle;
use crate::ui::material::Column;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Palette name: `system` follows the Serpantinum colors, `custom:<id>` is the user's theme in
    /// `~/.local/state/ski/themes/<id>.json`, otherwise the id of a file in `assets/themes`.
    pub theme: String,
    /// `system` follows the desktop language, otherwise a code from `i18n::Language`.
    pub language: String,
    /// Accent color as `#rrggbb`; `None` keeps the palette's own.
    pub accent: Option<String>,
    /// Font file for the interface; `None` is the bundled Adwaita Sans.
    pub font: Option<PathBuf>,
    pub font_name: Option<String>,
    pub scale: f32,
    /// How round the corners are, relative to the default: 1.0 is the Material look, 0.0 square.
    pub corner_scale: f32,
    /// How opaque the window is, 1 to 100 percent.
    pub opacity: u8,
    /// How folders, file icons and glyphs are drawn.
    pub icon_style: IconStyle,

    pub view_mode: ViewMode,
    /// The file dialog's own list or grid, kept apart from the main window's.
    pub chooser_view_mode: ViewMode,
    pub sort_by: SortBy,
    pub sort_order: SortOrder,
    pub show_hidden: bool,
    pub folders_first: bool,
    pub columns: Vec<Column>,
    /// Dragged list column widths, indexed like `Column::ALL`; 0 keeps the default.
    pub column_widths: [f32; 6],

    // Startup
    pub start_location: StartLocation,
    pub start_path: Option<PathBuf>,
    pub last_dir: Option<PathBuf>,
    /// The folders of the open tabs and which one was shown, kept for `StartLocation::RestoreTabs`.
    pub session_tabs: Vec<PathBuf>,
    pub session_active: usize,
    // Behavior
    pub single_click_open: bool,
    pub vim_keys: bool,
    pub open_in_new_window: bool,
    /// Stay running after the window closes, so the next one opens at once.
    pub run_in_background: bool,
    /// Ask GitHub once a day for a new release; only for a Ski installed from a release package.
    pub check_updates: bool,
    pub confirm_delete: bool,
    /// Copies to the same disk run one after the other.
    pub queue_copies: bool,
    /// Command that opens a terminal; `{}` stands for the folder. Empty finds one by itself.
    pub terminal: String,
    /// Folder whose files are offered as templates for new files; `None` is the desktop's own.
    pub templates_dir: Option<PathBuf>,
    pub type_to_filter: bool,
    /// Typing a name selects the matching file of the folder (unless `type_to_filter` takes the keys).
    pub type_ahead: bool,
    /// A sideways two-finger swipe over the listing goes back or forward.
    pub swipe_navigation: bool,
    /// How far one notch of the mouse wheel scrolls, as a multiple of `SCROLL_STEP` points.
    pub scroll_speed: f32,
    /// Switches of the bundled plugins by id; a plugin not listed keeps its default.
    pub plugins: std::collections::BTreeMap<String, bool>,
    /// Where searches look, and whether they match case or look inside files.
    pub search_scope: crate::fs::search::SearchScope,
    pub search_case: bool,
    pub search_contents: bool,
    // View
    pub density: Density,
    pub grid_size: GridSize,
    pub grid_name_lines: u8,
    pub show_sidebar: bool,
    /// Every disk and partition in the sidebar's Devices, internal ones too; off lists only what is
    /// plugged in or mounted under `/run/media`, `/media` or `/mnt`, beside Computer.
    pub show_all_partitions: bool,
    /// Built-in sidebar places the user hid, from the sidebar's menu or Settings → Sidebar.
    pub hidden_places: Vec<SidebarPlace>,
    /// Places off by default (`SidebarPlace::opt_in`) that the user turned on.
    pub shown_places: Vec<SidebarPlace>,
    /// How the user customised the right-click menus in Settings → Context menu.
    pub context_menus: ContextMenus,
    pub show_status_bar: bool,
    pub show_thumbnails: bool,
    /// Previews and folder item counts also for files on servers, which reads them over the network.
    pub remote_previews: bool,
    /// Initial state of the "Remember password" switch in server login dialogs.
    pub remember_passwords: bool,
    pub show_extensions: bool,
    pub relative_dates: bool,
    pub decimal_units: bool,
    pub folder_sizes: FolderSizeMode,
    /// Folder sizes show the space used on disk instead of the sum of file lengths.
    pub size_on_disk: bool,
    pub animations: bool,
    pub remember_view_per_folder: bool,
    pub folder_views: std::collections::HashMap<PathBuf, ViewMode>,
    // Keybindings: overrides only; missing actions use `Action::default_binding`.
    pub keybinds: std::collections::BTreeMap<String, Vec<String>>,
}

/// An entry of the right-click menu of files and folders that Settings can hide. Entries that go
/// by two names (Pin and Unpin) share one key, and a submenu has no key of its own: it shows while
/// any of its entries does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MenuKey {
    Open,
    OpenInNewTab,
    OpenInNewWindow,
    OpenTerminal,
    OpenAsAdmin,
    OpenWith,
    ShowInFolder,
    Bookmark,
    Pin,
    CustomIconImage,
    CustomIconGlyph,
    CustomIconColor,
    UseAsFolderIcon,
    Copy,
    Cut,
    Paste,
    SelectAll,
    InvertSelection,
    SelectMatching,
    Rename,
    Trash,
    DeleteForever,
    CopyTo,
    MoveTo,
    Duplicate,
    CreateLink,
    Compress,
    ExtractHere,
    ExtractTo,
    NewFile,
    NewFolder,
    UndoRedo,
    Refresh,
    CalculateSize,
    CopyPath,
    Properties,
    /// An entry a plugin adds; its icon and name come from the plugin.
    Plugin(PluginKey),
}

/// The right-click menus Settings can customise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MenuKind {
    /// A file.
    File,
    /// A folder.
    Folder,
    /// The empty part of a folder.
    Background,
}

/// A submenu of the right-click menus. They are fixed; Settings moves entries in and out of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SubmenuId {
    OpenIn,
    CustomIcon,
    Select,
    MoreActions,
    /// One the user made, which `MenuConfig::custom_groups` names.
    Custom(u32),
    /// The submenu a plugin folds its entries into (Git, Tags, Actions), by the plugin's id, which
    /// no language changes.
    Group(PluginKey),
}

/// A submenu the user made in Settings → Context menu.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CustomGroup {
    pub id: u32,
    pub name: String,
    /// One of `GROUP_ICONS`.
    pub icon: String,
}

/// The icons a made submenu can have.
pub const GROUP_ICONS: [&str; 14] = [
    icons::MORE, icons::FOLDER, icons::APPS, icons::TUNE, icons::TAG, icons::BOOKMARK, icons::ARCHIVE,
    icons::CODE, icons::STORAGE, icons::TERMINAL, icons::SHIELD, icons::COG, icons::HEART, icons::FILTER,
];

/// An entry a plugin adds to a menu: its plugin and entry, as `plugin:entry`. The text is kept
/// for good once, so the key stays `Copy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PluginKey(pub &'static str);

impl Serialize for PluginKey {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.0)
    }
}

impl<'de> Deserialize<'de> for PluginKey {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(PluginKey(crate::plugins::intern(&String::deserialize(deserializer)?)))
    }
}

/// The key of a plugin's entry: the plugin and the entry's id, never its name.
pub fn plugin_menu_key(plugin: &str, id: &str) -> MenuKey {
    MenuKey::Plugin(PluginKey(crate::plugins::intern(&format!("{plugin}:{id}"))))
}

impl SubmenuId {
    pub fn icon(self) -> &'static str {
        match self {
            SubmenuId::OpenIn => icons::NEW_TAB,
            SubmenuId::CustomIcon => icons::IMAGE,
            SubmenuId::Select => icons::SELECT_ALL,
            SubmenuId::MoreActions | SubmenuId::Custom(_) | SubmenuId::Group(_) => icons::MORE,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SubmenuId::OpenIn => tr("Open in"),
            SubmenuId::CustomIcon => tr("Custom icon"),
            SubmenuId::Select => tr("Select"),
            SubmenuId::MoreActions => tr("More actions"),
            SubmenuId::Custom(_) => "",
            SubmenuId::Group(plugin) => plugin_group_name(plugin.0),
        }
    }
}

/// The name of the submenu a plugin folds its entries into, in the language in use.
pub fn plugin_group_name(plugin: &'static str) -> &'static str {
    match plugin {
        "git" => tr("Git"),
        "tags" => tr("Tags"),
        "actions" => tr("Actions"),
        other => other,
    }
}

/// An entry or a submenu, as a group of a right-click menu lists them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum MenuNode {
    Entry(MenuKey),
    Submenu(SubmenuId, Vec<MenuKey>),
}

impl MenuKey {
    pub fn icon(self) -> &'static str {
        use MenuKey as K;
        match self {
            K::Open => icons::OPEN,
            K::OpenInNewTab => icons::NEW_TAB,
            K::OpenInNewWindow => icons::NEW_WINDOW,
            K::OpenTerminal => icons::TERMINAL,
            K::OpenAsAdmin => icons::SHIELD,
            K::OpenWith => icons::APPS,
            K::ShowInFolder => icons::FOLDER,
            K::Bookmark => icons::HEART,
            K::Pin => icons::PIN,
            K::CustomIconImage | K::UseAsFolderIcon => icons::IMAGE,
            K::CustomIconGlyph => icons::SHAPE,
            K::CustomIconColor => icons::PALETTE,
            K::Copy | K::CopyPath => icons::COPY,
            K::Cut => icons::CUT,
            K::Paste => icons::PASTE,
            K::SelectAll => icons::SELECT_ALL,
            K::InvertSelection => icons::SELECT_INVERSE,
            K::SelectMatching => icons::SELECT_PATTERN,
            K::Rename => icons::RENAME,
            K::Trash => icons::TRASH,
            K::DeleteForever => icons::DELETE_FOREVER,
            K::CopyTo => icons::FOLDER_COPY,
            K::MoveTo => icons::FOLDER_MOVE,
            K::Duplicate => icons::DUPLICATE,
            K::CreateLink => icons::LINK,
            K::Compress => icons::COMPRESS,
            K::ExtractHere | K::ExtractTo => icons::EXTRACT,
            K::NewFile => icons::FILE_PLUS,
            K::NewFolder => icons::FOLDER_PLUS,
            K::UndoRedo => icons::UNDO,
            K::Refresh => icons::REFRESH,
            K::CalculateSize => icons::STORAGE,
            K::Properties => icons::INFO,
            K::Plugin(_) => icons::MORE,
        }
    }

    /// The entry's name; `in_submenu` is for where the submenu's name already says "Open in".
    pub fn label(self, in_submenu: bool) -> &'static str {
        use MenuKey as K;
        match self {
            K::Open => tr("Open"),
            K::OpenInNewTab => if in_submenu { tr("New tab") } else { tr("Open in new tab") },
            K::OpenInNewWindow => if in_submenu { tr("New window") } else { tr("Open in new window") },
            K::OpenTerminal => if in_submenu { tr("Terminal") } else { tr("Open in terminal") },
            K::OpenAsAdmin => tr("Open as administrator"),
            K::OpenWith => tr("Open with…"),
            K::ShowInFolder => tr("Show in folder"),
            K::Bookmark => tr("Add to bookmarks"),
            K::Pin => tr("Pin to sidebar"),
            K::CustomIconImage => tr("Image…"),
            K::CustomIconGlyph => tr("Glyph…"),
            K::CustomIconColor => tr("Accent color…"),
            K::UseAsFolderIcon => tr("Use as folder icon"),
            K::Copy => tr("Copy"),
            K::Cut => tr("Cut"),
            K::Paste => tr("Paste"),
            K::SelectAll => tr("Select all"),
            K::InvertSelection => tr("Invert selection"),
            K::SelectMatching => tr("Select matching…"),
            K::Rename => tr("Rename"),
            K::Trash => tr("Move to trash"),
            K::DeleteForever => tr("Delete permanently"),
            K::CopyTo => tr("Copy to…"),
            K::MoveTo => tr("Move to…"),
            K::Duplicate => tr("Duplicate"),
            K::CreateLink => tr("Create link"),
            K::Compress => tr("Compress…"),
            K::ExtractHere => tr("Extract here"),
            K::ExtractTo => tr("Extract to…"),
            K::NewFile => tr("New file"),
            K::NewFolder => tr("New folder"),
            K::UndoRedo => tr("Undo"),
            K::Refresh => tr("Refresh"),
            K::CalculateSize => tr("Calculate size"),
            K::CopyPath => tr("Copy path"),
            K::Properties => tr("Properties"),
            K::Plugin(_) => "",
        }
    }

    /// The entries whose name depends on where they sit; the others keep theirs everywhere.
    pub fn renamed_by_place(self) -> bool {
        matches!(self, MenuKey::OpenInNewTab | MenuKey::OpenInNewWindow | MenuKey::OpenTerminal)
    }
}

/// The groups of a menu as the app builds them, which Settings starts from. Entries can be moved
/// to any place from here, so a menu lists every entry it may ever show.
pub fn default_menu_layout(kind: MenuKind) -> Vec<Vec<MenuNode>> {
    use MenuKey as K;
    use MenuNode::{Entry, Submenu};
    let more = |extract: bool| {
        let mut keys = vec![K::Duplicate, K::CreateLink, K::Compress];
        if extract {
            keys.extend([K::ExtractHere, K::ExtractTo]);
        }
        Submenu(SubmenuId::MoreActions, keys)
    };
    let manage = || {
        vec![Entry(K::Rename), Entry(K::Trash), Entry(K::DeleteForever), Entry(K::CopyTo), Entry(K::MoveTo), more(true)]
    };
    let custom_icon = || Submenu(SubmenuId::CustomIcon, vec![K::CustomIconImage, K::CustomIconGlyph, K::CustomIconColor]);
    let info = || vec![Entry(K::CalculateSize), Entry(K::CopyPath), Entry(K::Properties)];
    match kind {
        MenuKind::File => vec![
            vec![Entry(K::Open), Entry(K::OpenWith), Entry(K::ShowInFolder)],
            vec![Entry(K::Bookmark), Entry(K::Pin), Entry(K::UseAsFolderIcon)],
            vec![Entry(K::Copy), Entry(K::Cut)],
            manage(),
            info(),
        ],
        MenuKind::Folder => vec![
            vec![
                Entry(K::Open),
                Submenu(SubmenuId::OpenIn, vec![K::OpenInNewTab, K::OpenInNewWindow, K::OpenTerminal, K::OpenAsAdmin]),
                Entry(K::OpenWith),
                Entry(K::ShowInFolder),
            ],
            vec![Entry(K::Bookmark), Entry(K::Pin), custom_icon()],
            vec![Entry(K::Copy), Entry(K::Cut)],
            manage(),
            info(),
        ],
        MenuKind::Background => vec![
            vec![Entry(K::NewFile), Entry(K::NewFolder)],
            vec![Entry(K::UndoRedo)],
            vec![Entry(K::Paste), Submenu(SubmenuId::Select, vec![K::SelectAll, K::InvertSelection, K::SelectMatching])],
            vec![Entry(K::Bookmark), Entry(K::Pin), custom_icon(), Entry(K::OpenTerminal), Entry(K::OpenWith), Entry(K::OpenAsAdmin)],
            vec![Entry(K::Refresh)],
            vec![Entry(K::CopyPath), Entry(K::Properties)],
        ],
    }
}

/// What the user changed in one right-click menu.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MenuConfig {
    pub hidden: Vec<MenuKey>,
    /// The menu's groups as arranged; empty keeps the app's own arrangement.
    pub layout: Vec<Vec<MenuNode>>,
    /// The submenus made here; each is a `MenuNode::Submenu(SubmenuId::Custom(id), ..)` of the layout.
    pub custom_groups: Vec<CustomGroup>,
}

impl MenuConfig {
    /// The icon and name a submenu goes by.
    pub fn submenu_look(&self, id: SubmenuId) -> (&'static str, &'static str) {
        match id {
            SubmenuId::Custom(n) => self.custom_groups.iter().find(|g| g.id == n).map_or((icons::MORE, ""), |g| {
                (GROUP_ICONS.iter().copied().find(|i| *i == g.icon).unwrap_or(icons::MORE), crate::plugins::intern(&g.name))
            }),
            id => (id.icon(), id.label()),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ContextMenus {
    pub file: MenuConfig,
    pub folder: MenuConfig,
    pub background: MenuConfig,
}

impl ContextMenus {
    pub fn get(&self, kind: MenuKind) -> &MenuConfig {
        match kind {
            MenuKind::File => &self.file,
            MenuKind::Folder => &self.folder,
            MenuKind::Background => &self.background,
        }
    }

    pub fn get_mut(&mut self, kind: MenuKind) -> &mut MenuConfig {
        match kind {
            MenuKind::File => &mut self.file,
            MenuKind::Folder => &mut self.folder,
            MenuKind::Background => &mut self.background,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum StartLocation {
    #[default]
    Launch,
    Home,
    LastVisited,
    Custom,
    /// Every tab that was open when Ski closed.
    RestoreTabs,
}

/// When folders get a size in the listing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum FolderSizeMode {
    Off,
    /// Only the folders you ask about ("Calculate size").
    #[default]
    OnDemand,
    /// Every folder in the listing.
    Always,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Density {
    Compact,
    #[default]
    Comfortable,
    Spacious,
}

impl Density {
    pub const ALL: [Density; 3] = [Density::Compact, Density::Comfortable, Density::Spacious];

    pub fn label(self) -> &'static str {
        match self {
            Density::Compact => tr("Compact"),
            Density::Comfortable => tr("Comfortable"),
            Density::Spacious => tr("Spacious"),
        }
    }

    /// One step larger (`1`) or smaller (`-1`), stopping at the ends.
    pub fn step(self, delta: i32) -> Self {
        let at = Self::ALL.iter().position(|d| *d == self).unwrap_or(1) as i32;
        Self::ALL[(at + delta).clamp(0, Self::ALL.len() as i32 - 1) as usize]
    }

    pub fn row_height(self) -> f32 {
        match self {
            Density::Compact => 30.0,
            Density::Comfortable => 38.0,
            Density::Spacious => 48.0,
        }
    }
}

/// Size of the picture box of a grid tile, in points.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct GridSize(u32);

impl GridSize {
    pub const MIN: u32 = 32;
    pub const MAX: u32 = 256;
    const STEP: u32 = 16;

    /// Older settings stored the size as a name.
    fn from_name(name: &str) -> Option<Self> {
        Some(Self(match name {
            "Small" => 56,
            "Medium" => 72,
            "Large" => 96,
            _ => return None,
        }))
    }

    pub fn label(self) -> String {
        format!("{} px", self.0)
    }

    /// One step larger (`1`) or smaller (`-1`), stopping at the ends.
    pub fn step(self, delta: i32) -> Self {
        let next = self.0 as i32 + delta * Self::STEP as i32;
        Self(next.clamp(Self::MIN as i32, Self::MAX as i32) as u32)
    }

    pub fn can_step(self, delta: i32) -> bool {
        self.step(delta) != self
    }

    pub fn cell_size(self) -> (f32, f32) {
        let w = (self.0 as f32 + 44.0).max(92.0);
        (w, w + 12.0)
    }

    pub fn icon_size(self) -> f32 {
        self.0 as f32 * 0.92
    }

    pub fn picture_size(self) -> f32 {
        self.0 as f32
    }
}

impl Default for GridSize {
    fn default() -> Self {
        Self(72)
    }
}

impl<'de> Deserialize<'de> for GridSize {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Px(u32),
            Name(String),
        }
        Ok(match Raw::deserialize(deserializer)? {
            Raw::Px(px) => Self(px.clamp(Self::MIN, Self::MAX)),
            Raw::Name(name) => Self::from_name(&name).unwrap_or_default(),
        })
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: "system".to_owned(),
            language: "system".to_owned(),
            terminal: String::new(),
            templates_dir: None,
            accent: None,
            font: None,
            font_name: None,
            scale: 1.0,
            corner_scale: 1.0,
            opacity: 100,
            icon_style: IconStyle::default(),
            view_mode: ViewMode::List,
            chooser_view_mode: ViewMode::List,
            sort_by: SortBy::Name,
            sort_order: SortOrder::Ascending,
            show_hidden: false,
            folders_first: true,
            columns: vec![Column::Size, Column::Modified],
            column_widths: [0.0; 6],
            start_location: StartLocation::Launch,
            start_path: None,
            last_dir: None,
            session_tabs: Vec::new(),
            session_active: 0,
            single_click_open: false,
            vim_keys: false,
            open_in_new_window: false,
            run_in_background: true,
            check_updates: false,
            confirm_delete: true,
            queue_copies: true,
            type_to_filter: false,
            type_ahead: true,
            swipe_navigation: false,
            scroll_speed: SCROLL_SPEED_DEFAULT,
            plugins: Default::default(),
            search_scope: Default::default(),
            search_case: false,
            search_contents: false,
            density: Density::Comfortable,
            grid_size: GridSize::default(),
            grid_name_lines: 2,
            show_sidebar: true,
            show_all_partitions: true,
            hidden_places: Vec::new(),
            shown_places: Vec::new(),
            context_menus: ContextMenus::default(),
            show_status_bar: true,
            show_thumbnails: true,
            remote_previews: false,
            remember_passwords: true,
            show_extensions: true,
            relative_dates: true,
            decimal_units: false,
            folder_sizes: FolderSizeMode::default(),
            size_on_disk: false,
            animations: true,
            remember_view_per_folder: false,
            folder_views: Default::default(),
            keybinds: Default::default(),
        }
    }
}

/// Points one wheel notch scrolls at speed 1. egui's own 40 felt slow beside other file managers.
pub const SCROLL_STEP: f32 = 60.0;
pub const SCROLL_SPEED_DEFAULT: f32 = 1.0;
/// What the slider in the settings covers; `settings.json` may hold any value in `SCROLL_SPEED_RANGE`.
pub const SCROLL_SPEED_SLIDER: std::ops::RangeInclusive<f32> = 0.25..=2.25;
pub const SCROLL_SPEED_RANGE: std::ops::RangeInclusive<f32> = 0.1..=5.0;

pub(crate) fn file() -> Option<PathBuf> {
    crate::fs::admin::config_override().or_else(dirs::config_dir).map(|d| d.join("ski").join("settings.json"))
}

/// Settings fixed from outside, next to `settings.json`: the home-manager module writes them
/// (`programs.ski.settings`). Ski never writes this file; what it sets wins over `settings.json`
/// on every read, so a setting it names can be changed in the window only until the next read.
pub(crate) fn managed_file() -> Option<PathBuf> {
    file().map(|f| f.with_file_name("managed.json"))
}

/// `over` laid onto `base`: objects merge key by key, anything else replaces what was there.
fn merge(base: &mut serde_json::Value, over: serde_json::Value) {
    match (base, over) {
        (serde_json::Value::Object(base), serde_json::Value::Object(over)) => {
            for (key, value) in over {
                merge(base.entry(key).or_insert(serde_json::Value::Null), value);
            }
        }
        (base, over) => *base = over,
    }
}

#[derive(Debug)]
pub enum ReadError {
    Io(std::io::Error),
    Json(serde_json::Error),
}

impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(err) => err.fmt(f),
            Self::Json(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for ReadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Json(err) => Some(err),
        }
    }
}

fn read_optional_text(path: &std::path::Path) -> std::io::Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

fn read_optional_source(path: Option<&std::path::Path>) -> Result<Option<String>, ReadError> {
    let Some(path) = path else { return Ok(None) };
    read_optional_text(path).map_err(ReadError::Io)
}

/// Applies changes between `base` and `desired` onto `target`. Objects merge recursively key by
/// key so unrelated settings saved concurrently on disk stay intact.
fn apply_json_diff(target: &mut serde_json::Value, base: &serde_json::Value, desired: &serde_json::Value) {
    if desired == base {
        return;
    }
    match (target, base, desired) {
        (
            serde_json::Value::Object(target_map),
            serde_json::Value::Object(base_map),
            serde_json::Value::Object(desired_map),
        ) => {
            for (key, base_val) in base_map {
                if !desired_map.contains_key(key) {
                    target_map.remove(key);
                } else if let (Some(desired_val), Some(target_val)) = (desired_map.get(key), target_map.get_mut(key)) {
                    apply_json_diff(target_val, base_val, desired_val);
                }
            }
            for (key, desired_val) in desired_map {
                match base_map.get(key) {
                    None => {
                        target_map.insert(key.clone(), desired_val.clone());
                    }
                    Some(base_val) if desired_val != base_val && !target_map.contains_key(key) => {
                        target_map.insert(key.clone(), desired_val.clone());
                    }
                    _ => {}
                }
            }
        }
        (target, _, desired) => *target = desired.clone(),
    }
}

fn backup_unreadable_file(file: &std::path::Path) {
    let Ok(bytes) = std::fs::read(file) else { return };
    if bytes.is_empty() {
        return;
    }
    let mut bak = file.as_os_str().to_os_string();
    bak.push(".bak");
    let _ = crate::fs::atomic::write(std::path::Path::new(&bak), bytes);
}

impl Settings {
    pub fn load() -> Self {
        Self::load_or_report().0
    }

    pub(crate) fn load_or_report() -> (Self, Option<String>) {
        Self::load_or_report_from(file().as_deref(), managed_file().as_deref())
    }

    fn load_or_report_from(own_file: Option<&std::path::Path>, managed: Option<&std::path::Path>) -> (Self, Option<String>) {
        match Self::read_from(own_file, managed) {
            Some(Ok(settings)) => (settings, None),
            Some(Err(err)) => (Self::default(), Some(err.to_string())),
            None => (Self::default(), None),
        }
    }

    /// The settings as the files have them now, `managed.json` over `settings.json`: `None` when
    /// there is neither, an error when one cannot be read or is not valid JSON (say, half way through
    /// an edit by hand).
    pub fn read() -> Option<Result<Self, ReadError>> {
        Self::read_from(file().as_deref(), managed_file().as_deref())
    }

    fn read_from(own_file: Option<&std::path::Path>, managed: Option<&std::path::Path>) -> Option<Result<Self, ReadError>> {
        let own = match read_optional_source(own_file) {
            Ok(text) => text,
            Err(err) => return Some(Err(err)),
        };
        let managed = match read_optional_source(managed) {
            Ok(text) => text,
            Err(err) => return Some(Err(err)),
        };
        if own.is_none() && managed.is_none() {
            return None;
        }
        Some(Self::from_texts(own.as_deref(), managed.as_deref()).map_err(ReadError::Json))
    }

    /// `settings.json`'s text with `managed.json`'s laid over it.
    fn from_texts(own: Option<&str>, managed: Option<&str>) -> Result<Self, serde_json::Error> {
        let mut value = match own {
            Some(text) => serde_json::from_str(text)?,
            None => serde_json::Value::Object(Default::default()),
        };
        if let Some(managed) = managed {
            merge(&mut value, serde_json::from_str(managed)?);
        }
        serde_json::from_value(value)
    }

    /// The tabs of the last session that can still be opened, and the position of the one that was
    /// shown among them. Folders that no longer exist are dropped.
    pub fn restorable_session(&self) -> (Vec<PathBuf>, usize) {
        let kept: Vec<PathBuf> = self.session_tabs.iter().filter(|p| p.is_dir()).cloned().collect();
        let active = self.session_tabs.get(self.session_active).filter(|p| p.is_dir());
        let shown = active.map_or(0, |_| self.session_tabs[..self.session_active].iter().filter(|p| p.is_dir()).count());
        let shown = shown.min(kept.len().saturating_sub(1));
        (kept, shown)
    }

    /// Saves only fields that changed since `previous`, merging onto whatever is currently on disk
    /// under an advisory lock. When `overwrite_invalid` is false, an unreadable or broken file on
    /// disk is left untouched; when true, it is rescued to a `.bak` sibling before replacing it.
    pub(crate) fn save_changes(&self, previous: &Self, overwrite_invalid: bool) -> Result<(), String> {
        if crate::fs::admin::is_admin() {
            return Ok(());
        }
        let Some(file) = file() else { return Ok(()) };
        self.save_changes_to(&file, previous, overwrite_invalid)
    }

    pub(crate) fn save_changes_to(&self, file: &std::path::Path, previous: &Self, overwrite_invalid: bool) -> Result<(), String> {
        crate::fs::atomic::with_lock(crate::fs::atomic::parent_dir(file), || {
            let desired_val = serde_json::to_value(self).map_err(|e| e.to_string())?;
            let disk_state = match read_optional_text(file) {
                Ok(None) => Ok(None),
                Ok(Some(text)) => match serde_json::from_str::<serde_json::Value>(&text) {
                    Ok(val) if val.is_object() => Ok(Some(val)),
                    Ok(_) => Err("expected a JSON object".to_owned()),
                    Err(err) => Err(err.to_string()),
                },
                Err(err) => Err(err.to_string()),
            };
            let merged = match disk_state {
                Ok(None) => desired_val,
                Ok(Some(mut disk)) => {
                    let base_val = serde_json::to_value(previous).map_err(|e| e.to_string())?;
                    apply_json_diff(&mut disk, &base_val, &desired_val);
                    disk
                }
                Err(err) if !overwrite_invalid => return Err(err),
                Err(_) => {
                    backup_unreadable_file(file);
                    desired_val
                }
            };
            let json = serde_json::to_string_pretty(&merged).map_err(|e| e.to_string())?;
            crate::fs::atomic::write(file, json).map_err(|e| e.to_string())
        })
    }

    /// Whether `self` and `other` match on all shared user preferences, ignoring per-window
    /// session/view fields (`session_tabs`, `session_active`, `last_dir`, `folder_views`, the
    /// chooser's `chooser_view_mode` in main windows, and `view_mode` in chooser windows or when
    /// per-folder view memory is enabled).
    pub(crate) fn same_preferences(&self, other: &Self, is_chooser: bool) -> bool {
        let mut a = self.clone();
        let mut b = other.clone();
        let ignore_view_mode = is_chooser || (a.remember_view_per_folder && b.remember_view_per_folder);
        for s in [&mut a, &mut b] {
            s.session_tabs.clear();
            s.session_active = 0;
            s.last_dir = None;
            s.folder_views.clear();
            if !is_chooser {
                s.chooser_view_mode = ViewMode::List;
            }
            if ignore_view_mode {
                s.view_mode = ViewMode::List;
            }
        }
        a == b
    }

    /// Merges shared preferences from `incoming` while keeping this window's own session and
    /// per-folder state so reloading external changes cannot trigger a write-back loop.
    pub(crate) fn with_shared_from(&self, incoming: &Self, is_chooser: bool) -> Self {
        let mut merged = incoming.clone();
        merged.session_tabs = self.session_tabs.clone();
        merged.session_active = self.session_active;
        merged.last_dir = self.last_dir.clone();
        merged.folder_views = self.folder_views.clone();
        if !is_chooser && self.remember_view_per_folder && incoming.remember_view_per_folder {
            merged.view_mode = self.view_mode;
        }
        merged
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_customised_context_menu_survives_saving_and_old_files_still_load() {
        let mut settings = Settings::default();
        let key = plugin_menu_key("git", "stage");
        settings.context_menus.file = MenuConfig {
            hidden: vec![MenuKey::Copy, key],
            layout: vec![vec![MenuNode::Entry(key), MenuNode::Submenu(SubmenuId::Custom(3), vec![MenuKey::Cut])]],
            custom_groups: vec![CustomGroup { id: 3, name: "Mine".into(), icon: icons::MORE.into() }],
        };
        let text = serde_json::to_string(&settings).unwrap();
        let back: Settings = serde_json::from_str(&text).unwrap();
        assert_eq!(back.context_menus, settings.context_menus);
        let without: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(without.context_menus, ContextMenus::default());
        assert!(without.remember_passwords);
        let disabled: Settings = serde_json::from_str(r#"{ "remember_passwords": false }"#).unwrap();
        assert!(!disabled.remember_passwords);
    }

    use super::*;

    #[test]
    fn managed_settings_win_key_by_key() {
        let own = r#"{ "theme": "nord", "show_hidden": true, "plugins": { "git": false, "tags": true } }"#;
        let managed = r#"{ "theme": "light", "icon_style": "System", "scroll_speed": 1.5, "plugins": { "git": true } }"#;
        let s = Settings::from_texts(Some(own), Some(managed)).unwrap();
        assert_eq!(s.theme, "light");
        assert!(s.show_hidden, "a key only settings.json has is kept");
        assert_eq!(s.icon_style, IconStyle::System);
        assert_eq!(s.scroll_speed, 1.5);
        assert_eq!(s.plugins.get("git"), Some(&true));
        assert_eq!(s.plugins.get("tags"), Some(&true), "maps merge instead of being replaced");
    }

    #[test]
    fn managed_settings_alone_fill_in_the_defaults() {
        let s = Settings::from_texts(None, Some(r#"{ "view_mode": "Grid" }"#)).unwrap();
        assert_eq!(s.view_mode, ViewMode::Grid);
        assert_eq!(s.scroll_speed, SCROLL_SPEED_DEFAULT);
        assert!(Settings::from_texts(Some("{ broken"), None).is_err());
        assert!(Settings::from_texts(None, Some("[1, 2")).is_err());
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("ski_settings_{name}_{}_{n}", std::process::id()));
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
    fn save_changes_merges_concurrent_updates_and_preserves_unknown_keys() {
        let dir = TempDir::new("merge");
        let file = dir.0.join("settings.json");
        std::fs::write(
            &file,
            r#"{
  "theme": "nord",
  "opacity": 80,
  "plugins": { "git": false },
  "future_key": "keep"
}"#,
        )
        .unwrap();

        let base = Settings::read_from(Some(&file), None).unwrap().unwrap();
        let mut window_a = base.clone();
        window_a.theme = "light".to_owned();
        window_a.plugins.insert("tags".to_owned(), true);
        window_a.save_changes_to(&file, &base, false).unwrap();

        // Window B still holds the older snapshot `base` when it saves a different setting
        let mut window_b = base.clone();
        window_b.show_hidden = true;
        window_b.plugins.insert("archive".to_owned(), false);
        window_b.save_changes_to(&file, &base, false).unwrap();

        let raw: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(raw["theme"], "light");
        assert_eq!(raw["show_hidden"], true);
        assert_eq!(raw["opacity"], 80);
        assert_eq!(raw["future_key"], "keep");
        assert_eq!(raw["plugins"]["git"], false);
        assert_eq!(raw["plugins"]["tags"], true);
        assert_eq!(raw["plugins"]["archive"], false);
    }

    #[test]
    fn save_changes_removes_deleted_map_entries_only() {
        let dir = TempDir::new("remove");
        let file = dir.0.join("settings.json");
        std::fs::write(&file, r#"{ "keybinds": { "Copy": ["Ctrl+C"], "Paste": ["Ctrl+V"] } }"#).unwrap();

        let base = Settings::read_from(Some(&file), None).unwrap().unwrap();
        let mut window_b = base.clone();
        window_b.keybinds.insert("Cut".to_owned(), vec!["Ctrl+X".to_owned()]);
        window_b.save_changes_to(&file, &base, false).unwrap();

        let mut window_a = base.clone();
        window_a.keybinds.remove("Copy");
        window_a.save_changes_to(&file, &base, false).unwrap();

        let loaded = Settings::read_from(Some(&file), None).unwrap().unwrap();
        assert!(!loaded.keybinds.contains_key("Copy"));
        assert_eq!(loaded.keybinds.get("Paste"), Some(&vec!["Ctrl+V".to_owned()]));
        assert_eq!(loaded.keybinds.get("Cut"), Some(&vec!["Ctrl+X".to_owned()]));
    }

    #[test]
    fn save_changes_refuses_to_clobber_invalid_disk_file_unless_explicit() {
        let dir = TempDir::new("invalid");
        let file = dir.0.join("settings.json");
        std::fs::write(&file, "{ broken json").unwrap();

        let (loaded, report) = Settings::load_or_report_from(Some(&file), None);
        assert!(report.is_some());
        assert_eq!(loaded, Settings::default());

        let mut modified = loaded.clone();
        modified.view_mode = ViewMode::Grid;
        // Background session/view sync must never wipe a broken settings file
        assert!(modified.save_changes_to(&file, &loaded, false).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "{ broken json");

        // Explicit save rescues the broken content to .bak before replacing settings.json
        modified.save_changes_to(&file, &loaded, true).unwrap();
        assert_eq!(std::fs::read_to_string(dir.0.join("settings.json.bak")).unwrap(), "{ broken json");
        let reread = Settings::read_from(Some(&file), None).unwrap().unwrap();
        assert_eq!(reread.view_mode, ViewMode::Grid);
    }

    #[test]
    fn managed_settings_do_not_leak_into_settings_json_when_unrelated_fields_change() {
        let dir = TempDir::new("managed");
        let own = dir.0.join("settings.json");
        let managed = dir.0.join("managed.json");
        std::fs::write(&own, r#"{ "opacity": 100 }"#).unwrap();
        std::fs::write(&managed, r#"{ "opacity": 75 }"#).unwrap();

        let loaded = Settings::read_from(Some(&own), Some(&managed)).unwrap().unwrap();
        assert_eq!(loaded.opacity, 75);

        let mut updated = loaded.clone();
        updated.show_hidden = true;
        updated.save_changes_to(&own, &loaded, false).unwrap();

        let raw: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&own).unwrap()).unwrap();
        assert_eq!(raw["opacity"], 100, "settings.json keeps the user's own value for managed keys");
        assert_eq!(raw["show_hidden"], true);
    }

    #[test]
    fn read_from_reports_non_utf8_as_error_and_leaves_file_intact() {
        let dir = TempDir::new("binary");
        let file = dir.0.join("settings.json");
        std::fs::write(&file, [0xffu8, 0xfeu8, b'{']).unwrap();

        assert!(matches!(Settings::read_from(Some(&file), None), Some(Err(ReadError::Io(_)))));
        let (loaded, report) = Settings::load_or_report_from(Some(&file), None);
        assert!(report.is_some());
        let mut modified = loaded.clone();
        modified.show_hidden = true;
        assert!(modified.save_changes_to(&file, &loaded, false).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), vec![0xffu8, 0xfeu8, b'{']);
    }

    #[test]
    fn concurrent_settings_saves_never_corrupt_or_drop_changes() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let dir = Arc::new(TempDir::new("concurrent"));
        let file = Arc::new(dir.0.join("settings.json"));
        let base = Settings::default();
        base.save_changes_to(&file, &base, false).unwrap();

        let done = Arc::new(AtomicBool::new(false));
        let mut writers = Vec::new();
        for w in 0..4 {
            let file = Arc::clone(&file);
            let base = base.clone();
            writers.push(std::thread::spawn(move || {
                for step in 0..10 {
                    let mut next = base.clone();
                    next.plugins.insert(format!("w{w}_{step}"), true);
                    next.save_changes_to(&file, &base, false).unwrap();
                }
            }));
        }
        let reader = {
            let file = Arc::clone(&file);
            let done = Arc::clone(&done);
            std::thread::spawn(move || {
                while !done.load(Ordering::Relaxed) {
                    let res = Settings::read_from(Some(&file), None)
                        .expect("settings.json should never disappear")
                        .expect("settings.json should never parse as invalid/empty");
                    let _ = res;
                }
            })
        };

        for w in writers {
            w.join().unwrap();
        }
        done.store(true, Ordering::Relaxed);
        reader.join().unwrap();

        let final_settings = Settings::read_from(Some(&file), None).unwrap().unwrap();
        for w in 0..4 {
            for step in 0..10 {
                assert_eq!(final_settings.plugins.get(&format!("w{w}_{step}")), Some(&true));
            }
        }
    }

    #[test]
    fn same_preferences_ignores_session_and_window_mode_churn() {
        let base = Settings::default();
        let mut other_window = base.clone();
        other_window.session_tabs = vec![PathBuf::from("/tmp/other")];
        other_window.session_active = 2;
        other_window.last_dir = Some(PathBuf::from("/tmp/other"));
        other_window.folder_views.insert(PathBuf::from("/tmp/other"), ViewMode::Grid);
        other_window.chooser_view_mode = ViewMode::Grid;

        assert!(other_window.same_preferences(&base, false));

        // Chooser ignores main window's `view_mode`, and main window reloads on `view_mode` unless per-folder is active
        let mut main_grid = base.clone();
        main_grid.view_mode = ViewMode::Grid;
        assert!(main_grid.same_preferences(&base, true));
        assert!(!main_grid.same_preferences(&base, false));

        let per_folder_a = Settings { remember_view_per_folder: true, view_mode: ViewMode::List, ..Default::default() };
        let mut per_folder_b = per_folder_a.clone();
        per_folder_b.view_mode = ViewMode::Grid;
        per_folder_b.folder_views.insert(PathBuf::from("/b"), ViewMode::Grid);
        assert!(per_folder_b.same_preferences(&per_folder_a, false));

        let mut pref_changed = other_window.clone();
        pref_changed.opacity = 85;
        assert!(!pref_changed.same_preferences(&base, false));
    }

    #[test]
    fn with_shared_from_keeps_window_session_while_applying_external_preferences() {
        let mut local = Settings {
            session_tabs: vec![PathBuf::from("/local")],
            session_active: 0,
            last_dir: Some(PathBuf::from("/local")),
            remember_view_per_folder: true,
            view_mode: ViewMode::List,
            ..Default::default()
        };
        local.folder_views.insert(PathBuf::from("/local"), ViewMode::List);

        let mut incoming = Settings {
            theme: "nord".to_owned(),
            opacity: 80,
            session_tabs: vec![PathBuf::from("/other")],
            session_active: 3,
            last_dir: Some(PathBuf::from("/other")),
            remember_view_per_folder: true,
            view_mode: ViewMode::Grid,
            ..Default::default()
        };
        incoming.folder_views.insert(PathBuf::from("/other"), ViewMode::Grid);

        let merged = local.with_shared_from(&incoming, false);
        assert_eq!(merged.theme, "nord");
        assert_eq!(merged.opacity, 80);
        assert_eq!(merged.session_tabs, local.session_tabs);
        assert_eq!(merged.session_active, local.session_active);
        assert_eq!(merged.last_dir, local.last_dir);
        assert_eq!(merged.folder_views, local.folder_views);
        assert_eq!(merged.view_mode, ViewMode::List);
    }
}
