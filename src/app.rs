use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use eframe::egui;

use crate::i18n::{tr, tr_dyn, trf, trn};

mod chooser_ui;
pub mod chrome;
mod color_picker;
mod dnd;
mod drives_ui;
mod file_actions;
mod folder_sizes;
mod glyph_picker;
mod icon_gallery;
mod settings_window;
pub(crate) use settings_window::{settings_trace, wake_windows};
mod theme_editor;
mod jobs_ui;
mod listing_motion;
mod network_ui;
mod perms;
mod plugin_ui;
mod quick_look;
mod swipe;
mod watching;
mod tabs;
mod update_ui;
use swipe::{Swipe, SwipeDetector};
use tabs::TabSlot;
use network_ui::OpenIn;

use crate::fs::{
    drives::Drive,
    network::{self, Address},
    file_item::FileItem,
    apps::{self, AppEntry},
    places::{load_folder_icons, save_folder_icons, Place, PlaceGroup, PlaceKind, SidebarPlace, BOOKMARKS_PATH, RECENT_PATH, is_virtual},
    props::{FolderScan, Properties},
    scanner::{natural_cmp, read_folder, sort_items, starts_with_folded, ListOptions, TypeFilter},
    recent,
    glob,
    search::{Search, SearchOptions, SearchScope},
    trash,
};
use crate::fs::batch_rename::{self, Entry as RenameEntry, Mode as RenameMode, Rules as RenameRules};
use crate::fs::engine::{self, ConflictRequest, Effect, Engine, JobKind, Op, Outcome, PasswordRequest};
use crate::fs::history::{Edit, History, UndoEntry};
use crate::fs::templates::{self, Template};
use crate::fs::ops::{self, ArchiveFormat};
use crate::fs::scanner::{SortBy, SortOrder};
use crate::plugins::{Badge, Plugins, Tone};
use crate::settings::{Density, MenuKey, MenuKind, Settings};
use crate::thumbs::Thumbnails;
use crate::ui::{
    icons,
    material::{self, chip, segmented, file_row, file_tile, icon_button, menu_item, nav_item, ButtonKind, Column, FooterSpec, CONTROL_HEIGHT},
    theme::SerpantinumTheme,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ViewMode {
    List,
    Grid,
}

/// What a right click landed on.
#[derive(Clone)]
enum MenuTarget {
    Item(FileItem),
    Folder,
    Pin(PathBuf),
    /// The hamburger menu next to the search field.
    Main,
    /// The Trash entry of the sidebar.
    TrashPlace(PathBuf),
    /// The Recent or Bookmarks entry of the sidebar, and where it leads.
    View(SidebarPlace, PathBuf),
    /// The empty part of the sidebar, below its entries.
    Sidebar,
    /// A folder place of the sidebar, and which built-in place it is.
    Place(PathBuf, Option<SidebarPlace>),
    /// A drive of the sidebar: its device, name and where it is mounted (empty when it is not).
    Drive(Drive, String, PathBuf),
    /// A server of the sidebar's Network section.
    Server(Box<network_ui::NetRow>),
    /// The Connect to server entry under the servers.
    ConnectEntry,
}

type MenuEntry = (&'static str, &'static str, MenuAction);

/// "Open as administrator" for a real folder, unless Ski already is one or cannot elevate.
fn admin_entry(path: &Path) -> Option<MenuEntry> {
    (path.is_dir() && !trash::is_trash_folder(path) && crate::fs::admin::available())
        .then(|| (icons::SHIELD, tr("Open as administrator"), MenuAction::OpenAsAdmin(path.to_path_buf())))
}

struct ContextMenu {
    pos: egui::Pos2,
    target: MenuTarget,
    /// "Open with <default app>" for files that have one; resolved off the UI thread.
    open_label: Option<String>,
    label_rx: Option<mpsc::Receiver<Option<String>>>,
    /// The keyboard focus is in the flyout of a submenu entry.
    in_flyout: bool,
}

#[derive(Clone)]
enum MenuAction {
    /// A greyed-out entry; the text says why it can't be used.
    Unavailable(&'static str),
    Open(FileItem),
    OpenPath(PathBuf),
    OpenInNewTab(PathBuf),
    OpenInNewWindow(PathBuf),
    CopyPath(PathBuf),
    Properties(PathBuf),
    OpenWith(PathBuf),
    SetIcon(PathBuf),
    SetGlyph(PathBuf),
    SetColor(PathBuf),
    Copy(Vec<PathBuf>),
    Cut(Vec<PathBuf>),
    Paste,
    SelectAll,
    CopyTo(Vec<PathBuf>),
    MoveTo(Vec<PathBuf>),
    Compress(Vec<PathBuf>),
    Rename(PathBuf),
    RenameMany(Vec<PathBuf>),
    Trash(Vec<PathBuf>),
    DeleteForever(Vec<PathBuf>),
    Restore(Vec<PathBuf>),
    EmptyTrash,
    ExtractHere(Vec<PathBuf>),
    ExtractTo(Vec<PathBuf>),
    UseAsIcon(PathBuf),
    Pin(PathBuf),
    Unpin(PathBuf),
    Bookmark(PathBuf),
    Unbookmark(PathBuf),
    /// Show or hide a built-in place of the sidebar.
    ShowPlace(SidebarPlace, bool),
    /// List the hidden places in the sidebar, faded, each with a box to tick it back in.
    EditSidebar(bool),
    /// Settings, on the Sidebar page.
    SidebarSettings,
    /// Entries that open to the side while the pointer rests on this one.
    Submenu(Vec<MenuEntry>),
    NewFile,
    NewFolder,
    Refresh,
    NewWindow,
    OpenSettings,
    Shortcuts,
    NewTab,
    Undo,
    Redo,
    Duplicate(Vec<PathBuf>),
    MakeLink(Vec<PathBuf>),
    OpenTerminal(PathBuf),
    OpenAsAdmin(PathBuf),
    InvertSelection,
    SelectPattern,
    Mount(String, String),
    Unmount(String, String, PathBuf),
    Eject(String, String, PathBuf),
    /// An entry a plugin added: the plugin's id, the entry's id and the files it applies to.
    Plugin(&'static str, String, Vec<PathBuf>, Option<&'static str>),
    /// Measure these folders.
    CalcSize(Vec<PathBuf>),
    ConnectToServer,
    Connect(Address, OpenIn),
    /// Disconnect the server mounted at this folder.
    Disconnect(PathBuf),
    SaveServer(Address),
    EditServer(usize),
    RemoveServer(usize),
    ForgetPassword(Address),
}

/// The key Settings knows an entry of a menu by: a built-in one's, or the plugin's entry.
fn entry_key(entry: &MenuEntry) -> Option<MenuKey> {
    match &entry.2 {
        MenuAction::Plugin(plugin, id, ..) => Some(crate::settings::plugin_menu_key(plugin, id)),
        action => action.menu_key(),
    }
}

/// An entry of the menu taken apart: its key and, for a plugin's entry that sat in the submenu
/// the plugin folds its entries into, that plugin's id.
type PoolEntry = (MenuKey, Option<&'static str>, MenuEntry);

fn take_key(pool: &mut Vec<PoolEntry>, key: MenuKey, in_submenu: bool) -> Vec<MenuEntry> {
    let mut found = Vec::new();
    pool.retain(|(k, _, entry)| {
        if *k != key {
            return true;
        }
        let mut entry = entry.clone();
        if key.renamed_by_place() {
            entry.1 = key.label(in_submenu);
        }
        found.push(entry);
        false
    });
    found
}

fn take_folded(pool: &mut Vec<PoolEntry>, group: &str) -> Vec<MenuEntry> {
    let mut found = Vec::new();
    pool.retain(|(_, g, entry)| {
        if *g != Some(group) {
            return true;
        }
        found.push(entry.clone());
        false
    });
    found
}

/// Applies Settings → Context menu to the groups of a menu: drops what was hidden (an emptied
/// submenu goes, one left with a single entry gives it back to the menu) and, when the user
/// rearranged the menu, builds it again from their layout out of the same entries.
fn customize_menu(groups: &mut Vec<Vec<MenuEntry>>, config: &crate::settings::MenuConfig, kind: MenuKind) {
    use crate::settings::{MenuNode, SubmenuId};
    fn hide(entries: &mut Vec<MenuEntry>, hidden: &[MenuKey]) {
        for entry in entries.iter_mut() {
            if let MenuAction::Submenu(sub) = &mut entry.2 {
                hide(sub, hidden);
            }
        }
        entries.retain(|entry| match &entry.2 {
            MenuAction::Submenu(sub) => !sub.is_empty(),
            _ => entry_key(entry).is_none_or(|key| !hidden.contains(&key)),
        });
        for entry in entries.iter_mut() {
            if let MenuAction::Submenu(sub) = &mut entry.2
                && sub.len() == 1
            {
                *entry = sub.remove(0);
                // Out of "Open in", the entry needs its whole name again
                if let Some(key) = entry_key(entry).filter(|k| k.renamed_by_place()) {
                    entry.1 = key.label(false);
                }
            }
        }
    }
    for group in groups.iter_mut() {
        hide(group, &config.hidden);
    }
    if config.layout.is_empty() {
        return;
    }

    // Every entry by its key, and the groups with none to put back where they were
    fn keyed(entry: &MenuEntry) -> bool {
        match &entry.2 {
            MenuAction::Submenu(sub) => sub.iter().any(keyed),
            _ => entry_key(entry).is_some(),
        }
    }
    let mut pool: Vec<PoolEntry> = Vec::new();
    let mut foreign: Vec<Vec<MenuEntry>> = Vec::new();
    let mut stray: Vec<MenuEntry> = Vec::new();
    for group in std::mem::take(groups) {
        if !group.iter().any(keyed) {
            foreign.push(group);
            continue;
        }
        for entry in group {
            let (folded, singles) = match entry.2 {
                MenuAction::Submenu(sub) => {
                    let plugin = match sub.first() {
                        Some((_, _, MenuAction::Plugin(plugin, ..))) => Some(*plugin),
                        _ => None,
                    };
                    (plugin, sub)
                }
                _ => (None, vec![entry]),
            };
            for single in singles {
                match entry_key(&single) {
                    Some(key) => pool.push((key, folded, single)),
                    None => stray.push(single),
                }
            }
        }
    }
    let mut out: Vec<Vec<MenuEntry>> = Vec::new();
    for layout_group in &config.layout {
        let mut group = Vec::new();
        for node in layout_group {
            match node {
                MenuNode::Entry(key) => group.extend(take_key(&mut pool, *key, false)),
                MenuNode::Submenu(id, keys) => {
                    let mut inside: Vec<MenuEntry> = keys.iter().flat_map(|key| take_key(&mut pool, *key, true)).collect();
                    // What a plugin adds to its submenu later (a new tag) joins it
                    if let SubmenuId::Group(plugin) = id {
                        inside.extend(take_folded(&mut pool, plugin.0));
                    }
                    let made = matches!(id, SubmenuId::Custom(_));
                    match inside.len() {
                        0 => {}
                        // A submenu the user made stays one, however few entries it has left
                        1 if !made => {
                            let mut only = inside.remove(0);
                            if let Some(key) = entry_key(&only).filter(|k| k.renamed_by_place()) {
                                only.1 = key.label(false);
                            }
                            group.push(only);
                        }
                        _ => {
                            let (mut icon, label) = config.submenu_look(*id);
                            if matches!(id, SubmenuId::Group(_)) {
                                icon = inside[0].0;
                            }
                            group.push((icon, label, MenuAction::Submenu(inside)));
                        }
                    }
                }
            }
        }
        out.push(group);
    }
    out.retain(|g| !g.is_empty());
    // What the layout does not know of (a plugin turned on since) gets a group of its own, where
    // the menu has its plugins' entries
    let mut left: Vec<MenuEntry> = Vec::new();
    while let Some(name) = pool.iter().find_map(|(_, g, _)| *g) {
        let mut entries = take_folded(&mut pool, name);
        if entries.len() == 1 {
            left.push(entries.remove(0));
        } else {
            left.push((entries[0].0, crate::settings::plugin_group_name(name), MenuAction::Submenu(entries)));
        }
    }
    left.extend(pool.into_iter().map(|(_, _, entry)| entry));
    left.extend(stray);
    let at = |len: usize| if kind == MenuKind::Background { 1.min(len) } else { len.saturating_sub(1) };
    if !left.is_empty() {
        out.insert(at(out.len()), left);
    }
    for group in foreign {
        out.insert(at(out.len()), group);
    }
    *groups = out;
}

impl MenuAction {
    /// The Settings entry that hides this one, for the entries of the file and folder menus.
    fn menu_key(&self) -> Option<MenuKey> {
        Some(match self {
            MenuAction::Open(_) => MenuKey::Open,
            MenuAction::OpenInNewTab(_) => MenuKey::OpenInNewTab,
            MenuAction::OpenInNewWindow(_) => MenuKey::OpenInNewWindow,
            MenuAction::OpenTerminal(_) => MenuKey::OpenTerminal,
            MenuAction::OpenAsAdmin(_) => MenuKey::OpenAsAdmin,
            MenuAction::OpenWith(_) => MenuKey::OpenWith,
            MenuAction::OpenPath(_) => MenuKey::ShowInFolder,
            MenuAction::Bookmark(_) | MenuAction::Unbookmark(_) => MenuKey::Bookmark,
            MenuAction::Pin(_) | MenuAction::Unpin(_) => MenuKey::Pin,
            MenuAction::SetIcon(_) => MenuKey::CustomIconImage,
            MenuAction::SetGlyph(_) => MenuKey::CustomIconGlyph,
            MenuAction::SetColor(_) => MenuKey::CustomIconColor,
            MenuAction::UseAsIcon(_) => MenuKey::UseAsFolderIcon,
            MenuAction::Copy(_) => MenuKey::Copy,
            MenuAction::Cut(_) => MenuKey::Cut,
            MenuAction::Paste => MenuKey::Paste,
            MenuAction::SelectAll => MenuKey::SelectAll,
            MenuAction::InvertSelection => MenuKey::InvertSelection,
            MenuAction::SelectPattern => MenuKey::SelectMatching,
            MenuAction::Rename(_) | MenuAction::RenameMany(_) => MenuKey::Rename,
            MenuAction::Trash(_) => MenuKey::Trash,
            MenuAction::DeleteForever(_) => MenuKey::DeleteForever,
            MenuAction::CopyTo(_) => MenuKey::CopyTo,
            MenuAction::MoveTo(_) => MenuKey::MoveTo,
            MenuAction::Duplicate(_) => MenuKey::Duplicate,
            MenuAction::MakeLink(_) => MenuKey::CreateLink,
            MenuAction::Compress(_) => MenuKey::Compress,
            MenuAction::ExtractHere(_) => MenuKey::ExtractHere,
            MenuAction::ExtractTo(_) => MenuKey::ExtractTo,
            MenuAction::NewFile => MenuKey::NewFile,
            MenuAction::NewFolder => MenuKey::NewFolder,
            MenuAction::Undo | MenuAction::Redo => MenuKey::UndoRedo,
            MenuAction::Refresh => MenuKey::Refresh,
            MenuAction::CalcSize(_) => MenuKey::CalculateSize,
            MenuAction::CopyPath(_) => MenuKey::CopyPath,
            MenuAction::Properties(_) => MenuKey::Properties,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TransferOp {
    Copy,
    Move,
    Extract,
}

/// What a confirmation dialog does once accepted.
pub(crate) enum ConfirmAction {
    DeleteForever(Vec<PathBuf>),
    EmptyTrash,
    /// The dialog's choice replaces files that exist: each one asked about in turn, the answer sent once all agreed.
    ReplaceFile { queue: Vec<PathBuf>, answer: Vec<PathBuf> },
    /// A plugin entry that asked "are you sure?": the plugin, the entry and its files.
    Plugin(&'static str, String, Vec<PathBuf>),
}

/// Action offered by a toast, such as undoing a move to the trash.
enum ToastAction {
    Undo,
    /// Put back a place just hidden from the sidebar.
    ShowPlace(SidebarPlace),
}

struct Toast {
    message: String,
    since: std::time::Instant,
    action: Option<ToastAction>,
    /// Fading out; removed once the fade finished.
    leaving: bool,
}

/// A context menu that was just closed, kept on screen while it fades away.
struct MenuGhost {
    origin: egui::Pos2,
    /// The spot that was clicked, which the menu shrinks back into.
    from: egui::Pos2,
    groups: Vec<Vec<MenuEntry>>,
    open_label: Option<String>,
}

pub(crate) enum Dialog {
    Create { is_dir: bool, name: String, error: Option<String>, first_frame: bool, templates: Vec<Template>, template: usize, edited: bool },
    Rename { path: PathBuf, name: String, error: Option<String>, first_frame: bool },
    Confirm { title: String, body: String, confirm: String, action: ConfirmAction },
    Alert { title: String, body: String },
    /// An executable script was opened: run it, or open it as text.
    RunScript { path: PathBuf },
    Properties { props: Box<Properties>, scan: Option<FolderScan>, tab: usize },
    OpenWith {
        path: PathBuf,
        mime: String,
        apps: Vec<AppEntry>,
        /// Indexes into `apps`: the app currently used, the ones made for this type, everything else.
        default: Option<usize>,
        recommended: Vec<usize>,
        others: Vec<usize>,
        selected: Option<usize>,
        query: String,
        first_frame: bool,
        for_file: bool,
        for_type: bool,
    },
    BatchRename { entries: Vec<RenameEntry>, rules: RenameRules, first_frame: bool },
    Compress {
        sources: Vec<PathBuf>,
        name: String,
        format: ArchiveFormat,
        first_frame: bool,
    },
    Shortcuts,
    /// A copy or move found its target name taken and waits for the answer.
    Conflict { request: Option<ConflictRequest>, all: bool },
    /// An extraction found the archive encrypted and waits for its password.
    ArchivePassword { request: Option<PasswordRequest>, password: String, reveal: bool, first_frame: bool },
    SelectPattern { pattern: String, case: bool, first_frame: bool },
    /// A dialog a plugin draws itself: the plugin's id.
    Plugin(&'static str),
    QuickLook { item: Box<FileItem>, preview: Box<quick_look::Preview> },
    /// The address of a server to connect to; `busy` is the connection it started.
    Connect { text: String, save: bool, error: Option<String>, first_frame: bool, busy: Option<u64> },
    /// A server asks for an account, or the passphrase of an SSH key, for the connection `id`.
    Login {
        id: u64,
        server: String,
        user: String,
        domain: String,
        password: String,
        show_domain: bool,
        /// The label of the button that connects without an account, when the server allows that.
        anonymous: Option<&'static str>,
        retry: bool,
        remember: bool,
        reveal: bool,
        first_frame: bool,
        kind: crate::fs::network::LoginKind,
    },
    /// A server asks a question, such as whether to trust its key.
    NetQuestion { id: u64, title: String, body: String, choices: Vec<String> },
    EditServer { index: usize, name: String, text: String, error: Option<String>, first_frame: bool },
    /// A new version of Ski, and how its installation goes; `SkiApp::updates` holds the state.
    Update,
}

/// Rubber-band drag selection started inside the file listing.
struct DragSelect {
    /// Origin in content coordinates (`screen_y + scroll_offset.y`).
    start_content: egui::Pos2,
    /// Current pointer position in screen coordinates.
    current_screen: egui::Pos2,
    /// Selection before the drag began, kept when Ctrl or Shift is held.
    base_selection: BTreeSet<usize>,
    /// True once pointer travel passed the drag threshold.
    active: bool,
}

/// The folder picker of Copy to / Move to / Extract to, shown in a window of its own.
struct Picker {
    op: TransferOp,
    items: Vec<PathBuf>,
    dir: PathBuf,
    path_input: String,
    /// A subfolder picked in the list; the destination when set, otherwise `dir`.
    chosen: Option<PathBuf>,
    /// Subfolders of `dir`, read when the folder changes.
    folders: Vec<PathBuf>,
    /// Set when choosing an image for this folder instead of a destination.
    icon_for: Option<PathBuf>,
    /// Images in `dir`, only read when choosing an icon.
    images: Vec<PathBuf>,
}

impl Picker {
    fn enter(&mut self, dir: PathBuf) {
        self.path_input = dir.to_string_lossy().into_owned();
        self.folders = std::fs::read_dir(&dir)
            .map(|rd| {
                rd.flatten()
                    .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
                    .map(|e| e.path())
                    .filter(|p| p.is_dir())
                    .collect()
            })
            .unwrap_or_default();
        self.folders.sort_by(|a, b| by_file_name(a, b));
        self.images = if self.icon_for.is_some() {
            let mut images: Vec<PathBuf> = std::fs::read_dir(&dir)
                .map(|rd| rd.flatten().filter(|e| !e.file_name().to_string_lossy().starts_with('.')).map(|e| e.path()).filter(|p| crate::thumbs::is_image(p)).collect())
                .unwrap_or_default();
            images.sort_by(|a, b| by_file_name(a, b));
            images
        } else {
            Vec::new()
        };
        self.dir = dir;
        self.chosen = None;
    }
}

fn by_file_name(a: &Path, b: &Path) -> std::cmp::Ordering {
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    natural_cmp(&name(a), &name(b))
}

pub struct SkiApp {
    current_path: PathBuf,
    items: Vec<FileItem>,
    selected_index: Option<usize>,
    /// Every selected row (Ctrl / Shift click); `selected_index` is the focused one.
    selection: BTreeSet<usize>,
    anchor: Option<usize>,
    last_cursor: Option<usize>,
    /// Files copied or cut, waiting for a paste (`true` = cut).
    clipboard: Option<(Vec<PathBuf>, bool)>,
    engine: Engine,
    history: History,
    /// The undo or redo that is running, so a second one waits for it.
    history_job: Option<u64>,
    /// A folder read in the background after a job finished, for the folder it was started in.
    pending_reload: Option<(PathBuf, mpsc::Receiver<std::io::Result<Vec<FileItem>>>)>,
    /// The folder is still being read, so there is nothing to show yet.
    loading: bool,
    /// What to select once the listing in the making arrives: the selected files, the focused one, and whether to scroll to it.
    restore_selection: Option<(Vec<PathBuf>, Option<PathBuf>, bool)>,
    /// Tells when the folders on show change on disk.
    watching: watching::Watching,
    /// Files plugin jobs were started to remove, by job.
    job_removals: HashMap<u64, Vec<PathBuf>>,
    /// The folder size mode the View options switch went on from, which turning it off restores.
    sizes_before_always: crate::settings::FolderSizeMode,
    pending_conflicts: VecDeque<ConflictRequest>,
    pending_passwords: VecDeque<PasswordRequest>,
    jobs_popover: bool,
    jobs_button_rect: egui::Rect,
    /// Where each listed item was drawn last frame (for the menu key).
    last_item_rects: Vec<(usize, egui::Rect)>,
    /// Names that running duplications will create, so a second one picks another.
    reserved: Vec<PathBuf>,
    /// A folder another part of the app wants shown (settings buttons), opened at the next frame.
    pub(crate) pending_open: Option<PathBuf>,
    drive_state: drives_ui::DriveState,
    net: network_ui::NetState,
    updates: update_ui::Updates,
    /// For work that reports back from other threads.
    ctx: egui::Context,
    /// Where each pinned row was drawn last frame, for reordering by dragging.
    pin_rects: Vec<egui::Rect>,
    /// The sidebar lists its hidden places too, faded, each with a box to tick it back in.
    sidebar_editing: bool,
    dnd: Option<dnd::Dnd>,
    /// Files dropped into the folder on show, selected as they turn up in the listing.
    arrivals: Option<dnd::Arrivals>,
    /// Drags to and from other windows, and the text clipboard, where the platform allows (see wayland_dnd.rs).
    pub(crate) wl_dnd: Option<crate::wayland_dnd::WaylandDnd>,
    /// Drags out of the window on X11, where winit cannot start one.
    pub(crate) x11_dnd: Option<crate::x11_dnd::X11Dnd>,
    /// The compositor took over a drag, so the button press that began it will never be released here.
    release_pointer: bool,
    drop_zones: Vec<dnd::DropZone>,
    /// The part of the window the listing fills (drops on items must land inside it).
    dnd_view: egui::Rect,
    error_message: Option<String>,

    // Dynamic shell theme from Serpantinum
    pub(crate) theme: SerpantinumTheme,
    /// The same palette left solid, for menus, dialogs and popovers, which never fade with the window.
    pub(crate) popup_theme: SerpantinumTheme,

    // Navigation history
    back_history: Vec<PathBuf>,
    forward_history: Vec<PathBuf>,

    // Search and display options
    search_query: String,
    /// The folder a search began in (the one open when the query was first typed).
    search_root: Option<PathBuf>,
    pub(crate) show_hidden: bool,
    pub(crate) folders_first: bool,
    type_filter: TypeFilter,
    pub(crate) view_mode: ViewMode,
    pub(crate) sort_by: SortBy,
    pub(crate) sort_order: SortOrder,

    // Path edit mode (Ctrl+L)
    is_editing_path: bool,
    /// The path field has been on screen since editing began.
    path_field_open: bool,
    path_input: String,
    /// Folders that continue the typed path, with the one picked by the arrow keys.
    path_suggestions: Vec<String>,
    path_suggestions_for: String,
    path_suggestion_sel: Option<usize>,
    /// Where the suggestion list was drawn last frame, so a click on it doesn't end editing.
    path_popup_rect: Option<egui::Rect>,

    thumbs: Thumbnails,
    search: Search,
    /// Results of the previous query kept on screen while the new search runs; the ones it does
    /// not find again leave when it ends, so typing narrows the list instead of blanking it.
    search_unconfirmed: HashSet<PathBuf>,

    // Places
    pub(crate) places: Vec<Place>,

    // Header search field and settings popup
    show_search: bool,
    focus_search: bool,
    show_settings: bool,
    settings_button_rect: egui::Rect,
    main_button_rect: egui::Rect,

    // Optional list columns, pinned folders, context menu and modal dialog
    pub(crate) columns: Vec<Column>,
    folder_icons: HashMap<PathBuf, PathBuf>,
    open_overrides: HashMap<PathBuf, String>,
    pub(crate) app_icons: HashMap<String, Option<egui::TextureHandle>>,
    /// Failure report of the administrator Ski being started, if it has one to give
    admin_launch: Option<std::sync::mpsc::Receiver<std::io::Error>>,

    // Persisted preferences, and what the next frame has to re-apply to egui
    pub(crate) settings: Settings,
    pub(crate) saved_settings: Settings,
    /// True while the settings file on disk could not be read or parsed, so background sync does not overwrite it.
    pub(crate) settings_unreadable: bool,
    pub(crate) system_theme: SerpantinumTheme,
    /// Follows the files a theme comes from; `None` when none could be watched.
    theme_watch: Option<crate::theme_watch::ThemeWatch>,
    /// Follows `settings.json`, so an edit by hand applies at once; `None` when it could not be watched.
    settings_watch: Option<crate::settings_watch::SettingsWatch>,
    from_theme: SerpantinumTheme,
    target_theme: SerpantinumTheme,
    from_popup_theme: SerpantinumTheme,
    target_popup_theme: SerpantinumTheme,
    theme_anim_start: Option<f64>,
    pub(crate) theme_dirty: bool,
    pub(crate) fonts_dirty: bool,
    /// The main window was asked to close while a side window was up; it closes once they are gone
    quit_pending: Option<std::time::Instant>,
    pins: Vec<PathBuf>,
    bookmarks: Vec<PathBuf>,
    /// The submenu entry (group, index) whose flyout is open, and where the flyout was drawn.
    menu_sub: Option<(usize, usize)>,
    menu_sub_rect: Option<egui::Rect>,
    menu: Option<ContextMenu>,
    pub(crate) dialog: Option<Dialog>,
    picker: Option<Picker>,
    glyph_picker: Option<glyph_picker::GlyphPicker>,
    color_picker: Option<color_picker::ColorPicker>,
    /// The window showing every icon of an icon style, open on that style.
    pub(crate) icon_gallery: Option<crate::ui::icon_style::IconStyle>,
    /// Which two file kinds (from `ICON_SAMPLES`) the icon style cards show beside the folder; drawn again each time Settings opens.
    pub(crate) icon_card_samples: [usize; 2],
    /// The theme editor is open over Settings, and which color's picker is open in it.
    /// The Settings window, while it is open.
    pub(crate) settings_win: Option<crate::settings_ui::SettingsState>,
    /// Settings was asked for while open: bring its window forward.
    pub(crate) settings_raise: bool,
    /// Settings just opened: its first category takes the keyboard focus.
    pub(crate) settings_fresh: bool,
    pub(crate) theme_editor: bool,
    theme_picker: Option<&'static str>,
    /// What the editor is working on; kept while it fades out.
    theme_draft: Option<theme_editor::ThemeDraft>,
    motion: listing_motion::ListingMotion,
    /// How far the listing is scrolled, and how far each folder was when it was left.
    scrolled: f32,
    scrolled_at: HashMap<PathBuf, f32>,
    /// Where the listing of a folder just arrived at starts out, until it is first drawn.
    landing: Option<f32>,
    /// The spot the open dialog grew out of.
    dialog_from: Option<egui::Pos2>,
    /// The folders the path bar showed last, and those just left, which fade out of it.
    crumbs_shown: Vec<ShownCrumb>,
    crumbs_leaving: Vec<ShownCrumb>,
    sizes: folder_sizes::SizeScheduler,
    /// Rows of `items` on screen after the last frame, so their folders are measured first.
    visible_rows: std::ops::Range<usize>,
    /// Tiles per row in the grid view, so the vertical arrows move by a whole row.
    grid_cols: usize,
    /// Set when Ski runs as the open / save dialog of other programs.
    pub(crate) chooser: Option<crate::chooser::Chooser>,
    pub(crate) closing_dialog: Option<Dialog>,
    /// Kind of the dialog on screen, to notice when a new one appears and should take keyboard focus.
    dialog_kind: Option<std::mem::Discriminant<Dialog>>,
    /// Set when a menu click ran this frame, so it is not also read as a click outside a dialog it just opened.
    menu_click_consumed: bool,

    menu_ghost: Option<MenuGhost>,
    window_title: String,

    status_toast: Option<Toast>,

    // Flag to scroll to selected item on next frame
    scroll_to_selected: bool,
    // Accumulated Ctrl+scroll / pinch zoom, in log units
    zoom_accum: f32,
    swipe: SwipeDetector,

    drag_select: Option<DragSelect>,
    last_rubberband: Option<egui::Rect>,

    pub(crate) capturing_key: bool,

    // Tabs: the one on screen is the app itself, the others are parked in their slot
    tabs: Vec<TabSlot>,
    active_tab: usize,
    /// Tabs that were closed with the place they had, the latest last, for "Reopen closed tab".
    closed_tabs: Vec<(usize, tabs::TabState)>,
    next_tab_id: u64,
    /// A tab that was just opened, so it grows in.
    tab_enter: Option<u64>,
    /// A parked tab with a search comes back; the search runs again.
    restart_search: bool,

    pub(crate) plugins: Plugins,
    /// What was typed to jump to a file, and when the last letter came.
    type_ahead: (String, std::time::Instant),
}

impl SkiApp {
    pub fn new(initial_path: PathBuf, theme: SerpantinumTheme, settings: Settings, ctx: &egui::Context) -> Self {
        apps::preload();
        ctx.add_plugin(material::Popouts::default());
        crate::ui::fonts::preload();
        // Ctrl+= / Ctrl+- resize icons (see `zoom_icons`), not the whole interface
        ctx.options_mut(|o| o.zoom_with_keyboard = false);
        let places = Place::default_places();
        let canonical_path = initial_path.canonicalize().unwrap_or(initial_path);

        let mut settings = settings;
        let faded = { let mut t = theme; t.fade(settings.opacity); t };
        crate::ui::theme::apply(ctx, &faded, &theme);
        settings.last_dir = Some(canonical_path.clone());
        crate::fs::file_item::set_format_options(settings.decimal_units, settings.relative_dates);
        crate::fs::file_item::set_show_extensions(settings.show_extensions);
        network::set_remote_previews(settings.remote_previews);
        let view_mode = if settings.remember_view_per_folder {
            settings.folder_views.get(&canonical_path).copied().unwrap_or(settings.view_mode)
        } else {
            settings.view_mode
        };

        let plugins = Plugins::bundled(&settings.plugins);
        let mut app = Self {
            current_path: canonical_path.clone(),
            items: Vec::new(),
            selected_index: None,
            selection: BTreeSet::new(),
            anchor: None,
            last_cursor: None,
            clipboard: None,
            engine: Engine::new(ctx),
            history: History::default(),
            history_job: None,
            pending_reload: None,
            loading: false,
            restore_selection: None,
            watching: watching::Watching::new(ctx),
            job_removals: HashMap::new(),
            sizes_before_always: crate::settings::FolderSizeMode::OnDemand,
            pending_conflicts: VecDeque::new(),
            pending_passwords: VecDeque::new(),
            jobs_popover: false,
            jobs_button_rect: egui::Rect::NOTHING,
            last_item_rects: Vec::new(),
            reserved: Vec::new(),
            pending_open: None,
            drive_state: drives_ui::DriveState::new(),
            net: network_ui::NetState::new(),
            updates: update_ui::Updates::default(),
            ctx: ctx.clone(),
            pin_rects: Vec::new(),
            sidebar_editing: false,
            dnd: None,
            arrivals: None,
            drop_zones: Vec::new(),
            dnd_view: egui::Rect::NOTHING,
            wl_dnd: None,
            x11_dnd: None,
            release_pointer: false,
            error_message: None,
            theme: faded,
            popup_theme: theme,
            back_history: Vec::new(),
            forward_history: Vec::new(),
            search_query: String::new(),
            search_root: None,
            show_hidden: settings.show_hidden,
            folders_first: settings.folders_first,
            type_filter: TypeFilter::All,
            view_mode,
            sort_by: settings.sort_by,
            sort_order: settings.sort_order,
            is_editing_path: false,
            path_field_open: false,
            path_suggestions: Vec::new(),
            path_suggestions_for: String::new(),
            path_suggestion_sel: None,
            path_popup_rect: None,
            path_input: canonical_path.to_string_lossy().to_string(),
            thumbs: Thumbnails::new(ctx),
            search: Search::new(),
            search_unconfirmed: HashSet::new(),
            places,
            show_search: false,
            focus_search: false,
            show_settings: false,
            settings_button_rect: egui::Rect::NOTHING,
            main_button_rect: egui::Rect::NOTHING,
            columns: settings.columns.clone(),
            folder_icons: load_folder_icons(),
            open_overrides: apps::load_overrides(),
            app_icons: HashMap::new(),
            admin_launch: None,
            saved_settings: settings.clone(),
            settings,
            settings_unreadable: false,
            system_theme: SerpantinumTheme::load(),
            theme_watch: crate::theme_watch::ThemeWatch::new(ctx),
            settings_watch: crate::settings_watch::SettingsWatch::new(ctx),
            from_theme: faded,
            target_theme: faded,
            from_popup_theme: theme,
            target_popup_theme: theme,
            theme_anim_start: None,
            theme_dirty: false,
            fonts_dirty: false,
            quit_pending: None,
            pins: Place::load_pins(),
            bookmarks: Place::load_bookmarks(),
            menu_sub: None,
            menu_sub_rect: None,
            menu: None,
            dialog: None,
            picker: None,
            glyph_picker: None,
            color_picker: None,
            icon_gallery: None,
            icon_card_samples: [0, 1],
            settings_win: None,
            settings_raise: false,
            settings_fresh: false,
            theme_editor: false,
            theme_picker: None,
            theme_draft: None,
            motion: listing_motion::ListingMotion::default(),
            scrolled: 0.0,
            scrolled_at: HashMap::new(),
            landing: None,
            dialog_from: None,
            crumbs_shown: Vec::new(),
            crumbs_leaving: Vec::new(),
            sizes: Default::default(),
            visible_rows: 0..0,
            grid_cols: 1,
            chooser: None,
            closing_dialog: None,
            dialog_kind: None,
            menu_click_consumed: false,
            menu_ghost: None,
            window_title: String::new(),
            status_toast: None,
            scroll_to_selected: false,
            zoom_accum: 0.0,
            swipe: SwipeDetector::default(),
            drag_select: None,
            last_rubberband: None,
            capturing_key: false,
            tabs: vec![TabSlot::live(0)],
            active_tab: 0,
            closed_tabs: Vec::new(),
            next_tab_id: 1,
            tab_enter: None,
            restart_search: false,
            plugins,
            type_ahead: (String::new(), std::time::Instant::now()),
        };

        app.reload_items();
        app.request_drive_listing(ctx, true);
        app.request_network_listing(ctx, true);
        app
    }

    pub fn navigate_to(&mut self, target: PathBuf) {
        if target == self.current_path {
            return;
        }
        if let Some((address, password)) = Self::server_target(&target) {
            self.open_address(address, password, OpenIn::Here);
            return;
        }

        let canonical = if is_virtual(&target) { target } else { target.canonicalize().unwrap_or(target) };
        if is_virtual(&canonical) || canonical.is_dir() {
            let toward = if canonical.starts_with(&self.current_path) { 1.0 } else { 0.0 };
            self.back_history.push(self.current_path.clone());
            self.forward_history.clear();
            if !is_virtual(&canonical) {
                recent::record(&canonical);
            }
            self.arrive(canonical, toward, false);
        } else {
            self.open_file(&canonical);
        }
    }

    /// The server address `target` stands for: one typed as an address, or a folder on a server
    /// that is not connected now. Opening it connects first.
    fn server_target(target: &Path) -> Option<(Address, Option<String>)> {
        if let Some(text) = target.to_str().filter(|t| Address::looks_like(t) && !t.starts_with("file://")) {
            return Address::parse_login(text);
        }
        (network::is_remote(target) && network::is_disconnected(target)).then(|| network::address_of(target).map(|a| (a, None))).flatten()
    }

    /// What the path field shows for `path`: a server address for a folder on a server.
    pub(crate) fn path_text(path: &Path) -> String {
        network::display_path(path).unwrap_or_else(|| path.to_string_lossy().into_owned())
    }

    /// Switch to `path` after the history was updated: reset everything that belonged to the old place.
    /// `toward` is the side it lies on, and `again` tells it was on show before (Back and Forward).
    fn arrive(&mut self, path: PathBuf, toward: f32, again: bool) {
        self.sizes.cancel_all();
        let left = std::mem::replace(&mut self.current_path, path);
        // Coming out of a folder, it is selected and in view, as it was when it was opened
        let child = left.strip_prefix(&self.current_path).ok().and_then(|rest| rest.components().next()).map(|c| self.current_path.join(c));
        self.landing = Some(if again || child.is_some() { self.scrolled_at.get(&self.current_path).copied().unwrap_or(0.0) } else { 0.0 });
        self.scrolled_at.insert(left, std::mem::take(&mut self.scrolled));
        // That was about the folder just left
        self.scroll_to_selected = false;
        self.restore_selection = child.clone().filter(|_| self.chooser.is_none()).map(|c| (vec![c.clone()], Some(c), false));
        match child {
            Some(child) => self.motion.close(child),
            None if self.motion.open(&self.current_path) => {}
            None => self.motion.go(toward),
        }
        if !self.in_recent() {
            self.settings.last_dir = Some(self.current_path.clone());
            if self.settings.remember_view_per_folder && self.chooser.is_none()
                && let Some(&saved_mode) = self.settings.folder_views.get(&self.current_path) {
                    self.view_mode = saved_mode;
                }
        }
        self.path_input = Self::path_text(&self.current_path);
        self.selected_index = None;
        self.drag_select = None;
        self.last_rubberband = None;
        self.search_query.clear();
        self.search_root = None;
        self.search.cancel();
        self.show_search = false;
        self.is_editing_path = false;
        self.open_listing();
    }

    /// Read the folder just arrived at. A folder that answers at once is shown at once; a slow drive
    /// gets "Loading…" while it is read, rather than a window that does not respond.
    fn open_listing(&mut self) {
        self.reload_items_later();
        if self.take_reload(std::time::Duration::from_millis(80)) {
            self.items.clear();
            self.error_message = None;
            self.loading = true;
            self.selection.clear();
            self.sync_selection(true);
        }
    }

    /// Showing Recent or Bookmarks, which list items from many folders, rather than a folder.
    pub fn in_recent(&self) -> bool {
        is_virtual(&self.current_path)
    }

    fn in_bookmarks(&self) -> bool {
        self.current_path.as_os_str() == BOOKMARKS_PATH
    }

    fn in_trash(&self) -> bool {
        trash::contains(&self.current_path)
    }

    /// The listing mixes items from many folders (search results, Recent).
    fn is_mixed_listing(&self) -> bool {
        self.in_recent() || !self.search_query.trim().is_empty()
    }

    /// Whether new files can be created or pasted into what is shown.
    fn can_modify_here(&self) -> bool {
        !self.is_mixed_listing() && !self.in_trash()
    }

    pub fn go_back(&mut self) {
        if let Some(prev) = self.back_history.pop() {
            self.forward_history.push(self.current_path.clone());
            self.arrive(prev, -1.0, true);
        }
    }

    pub fn go_forward(&mut self) {
        if let Some(next) = self.forward_history.pop() {
            self.back_history.push(self.current_path.clone());
            self.arrive(next, 1.0, true);
        }
    }

    pub fn go_up(&mut self) {
        if self.in_recent() {
            self.go_back();
        } else if trash::is_trash_folder(&self.current_path) {
            if let Some(home) = dirs::home_dir() {
                self.navigate_to(home);
            }
        } else if let Some(parent) = self.current_path.parent() {
            self.navigate_to(parent.to_path_buf());
        }
    }

    pub fn refresh(&mut self) {
        // Also reload the theme from disk in case the wallpaper / Matugen theme changed
        self.system_theme = SerpantinumTheme::load();
        self.rebuild_theme();
        self.sizes.cancel_all();
        crate::fs::dirsize::clear();
        self.reread_items();
        self.set_toast(tr("Refreshed"));
    }

    fn list_options(&self) -> ListOptions {
        ListOptions {
            show_hidden: self.show_hidden,
            sort_by: self.sort_by,
            sort_order: self.sort_order,
            folders_first: self.folders_first,
            type_filter: self.type_filter,
        }
    }

    /// Put the listing in the current sort order, keeping the same files selected.
    fn resort_items(&mut self) {
        self.edit_listing(|_| {});
    }

    /// Change the listing, put it in the current sort order and keep the same files selected
    /// (the ones `edit` removed drop out of the selection).
    fn edit_listing(&mut self, edit: impl FnOnce(&mut Vec<FileItem>)) {
        self.edit_listing_sorted(true, edit);
    }

    /// `edit_listing`; `sort` is false for Recent and Bookmarks, which keep their own order.
    fn edit_listing_sorted(&mut self, sort: bool, edit: impl FnOnce(&mut Vec<FileItem>)) {
        let focus = self.selected_index.and_then(|i| self.items.get(i)).map(|i| i.path.clone());
        let selected = self.selected_paths();
        edit(&mut self.items);
        if sort {
            let opts = self.list_options();
            sort_items(&mut self.items, &opts);
        }
        let places: HashMap<&Path, usize> = self.items.iter().enumerate().map(|(i, item)| (item.path.as_path(), i)).collect();
        self.selection = selected.iter().filter_map(|p| places.get(p.as_path()).copied()).collect();
        self.selected_index = focus.as_ref().and_then(|p| places.get(p.as_path()).copied());
        self.anchor = self.selected_index;
        self.last_cursor = self.selected_index;
        self.reveal_arrivals();
    }

    /// The sort changed: the listing is reordered where it is, keeping the same files selected.
    /// Reading the folder again would stall on a big folder or a slow drive for no new information;
    /// the monitors already keep the listing current. Recent and Bookmarks keep their own order.
    pub(crate) fn apply_sort(&mut self) {
        if self.in_recent() && self.search_query.trim().is_empty() {
            self.reload_items();
        } else {
            self.resort_items();
        }
    }

    pub fn reload_items(&mut self) {
        self.pending_reload = None;
        self.resync_watch();
        let opts = self.list_options();
        let listing = if self.in_recent() { Ok(self.recent_items()) } else { read_folder(&self.current_path, &opts) };
        self.show_listing(listing);
    }

    /// Read the listing again after an option changed (hidden files, the type filter, the end of a search),
    /// keeping the same files selected. A folder that answers at once is swapped in at once; a slow drive
    /// keeps the old listing on show until it replies, instead of freezing the window.
    pub(crate) fn reread_items(&mut self) {
        self.keep_selection_through_reload();
        if self.in_recent() {
            return self.reload_items();
        }
        self.reload_items_later();
        self.take_reload(std::time::Duration::from_millis(80));
    }

    /// Read the folder again on another thread, so the window keeps answering while a slow drive replies.
    /// The listing is swapped in by `poll_reload` once it is read.
    pub(crate) fn reload_items_later(&mut self) {
        if self.in_recent() {
            return self.reload_items();
        }
        self.resync_watch();
        let (path, opts) = (self.current_path.clone(), self.list_options());
        let (tx, rx) = mpsc::channel();
        let read = path.clone();
        std::thread::spawn(move || {
            let _ = tx.send(read_folder(&read, &opts));
        });
        self.pending_reload = Some((path, rx));
    }

    /// Once per frame: take in a folder read by `reload_items_later`. True while it is still being read.
    pub(crate) fn poll_reload(&mut self) -> bool {
        self.take_reload(std::time::Duration::ZERO)
    }

    /// `poll_reload`, waiting up to `wait` for the folder.
    fn take_reload(&mut self, wait: std::time::Duration) -> bool {
        let Some((path, rx)) = &self.pending_reload else { return false };
        match rx.recv_timeout(wait) {
            Ok(listing) => {
                let same = *path == self.current_path;
                self.pending_reload = None;
                if same {
                    self.show_listing(listing);
                }
                false
            }
            Err(mpsc::RecvTimeoutError::Timeout) => true,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                self.pending_reload = None;
                false
            }
        }
    }

    /// Previews are made for the rows on screen first, then for up to two screenfuls below and
    /// one above, so scrolling finds them ready without decoding an entire huge folder up front.
    fn prioritize_previews(&mut self) {
        if !self.settings.show_thumbnails || self.visible_rows.is_empty() {
            return;
        }
        let shown = self.visible_rows.clone();
        let page = shown.len().max(1);
        let below = shown.end..shown.end.saturating_add((2 * page).min(128));
        let above = shown.start.saturating_sub(page.min(64))..shown.start;
        let order = shown.chain(below).chain(above.rev());
        self.thumbs.set_visible(order.filter_map(|i| self.items.get(i)).map(|i| i.path.as_path()));
    }

    pub(crate) fn sync_thumbnails_setting(&mut self) {
        if self.settings.show_thumbnails {
            self.thumbs.preload(self.items.iter().map(|i| (i.path.as_path(), (i.modified, i.size))));
        } else {
            self.thumbs.clear();
        }
    }

    fn show_listing(&mut self, listing: std::io::Result<Vec<FileItem>>) {
        self.loading = false;
        match listing {
            Ok(mut items) => {
                items.retain(|i| self.chooser_accepts(i));
                self.items = items;
                self.error_message = None;
                if self.settings.show_thumbnails {
                    self.thumbs.preload(self.items.iter().map(|i| (i.path.as_path(), (i.modified, i.size))));
                }
                for item in self.items.iter().filter(|i| i.is_dir) {
                    if let Some(icon) = self.folder_icons.get(&item.path) {
                        self.thumbs.ensure(icon);
                    }
                }
                if self.items.is_empty() {
                    self.selected_index = None;
                } else if let Some(idx) = self.selected_index
                    && idx >= self.items.len() {
                        self.selected_index = Some(self.items.len() - 1);
                    }
            }
            Err(err) => {
                self.items.clear();
                self.selected_index = None;
                self.error_message = Some(err.to_string());
            }
        }
        self.sync_selection(true);
        if let Some((selected, focus, scroll)) = self.restore_selection.take() {
            let at = |p: &PathBuf| self.items.iter().position(|i| &i.path == p);
            let selection: BTreeSet<usize> = selected.iter().filter_map(at).collect();
            let focus = focus.as_ref().and_then(at).or_else(|| selection.iter().next().copied());
            self.selection = selection;
            self.selected_index = focus;
            self.anchor = focus;
            self.last_cursor = focus;
            self.scroll_to_selected = scroll && focus.is_some();
        }
        self.reveal_arrivals();
        if !is_virtual(&self.current_path) {
            let here = self.current_path.clone();
            self.plugins.directory_changed(&here);
        }
    }

    /// Whether the listing of a folder shows `item`: hidden files, the type filter and the file chooser decide.
    fn listed(&self, item: &FileItem) -> bool {
        (self.show_hidden || !item.is_hidden) && self.type_filter.matches(item) && self.chooser_accepts(item)
    }

    /// Whether the file chooser, if this is one, offers `item`.
    fn chooser_accepts(&self, item: &FileItem) -> bool {
        match &self.chooser {
            Some(ch) if ch.spec.mode == crate::chooser::Mode::Folder => item.is_dir,
            Some(ch) => item.is_dir || ch.accepts(&item.path),
            None => true,
        }
    }

    /// Show a file that was just made or renamed into the open folder without reading the whole folder again,
    /// which stalls the window on a big folder or a slow drive. Whatever the listing hides stays hidden.
    fn add_listed(&mut self, path: &Path) {
        let fresh = FileItem::from_path(path).filter(|item| self.listed(item));
        if let Some(item) = &fresh && self.settings.show_thumbnails {
            self.thumbs.refresh(path, (item.modified, item.size));
        }
        self.edit_listing(|items| {
            items.retain(|i| i.path != path);
            items.extend(fresh);
        });
        let here = self.current_path.clone();
        self.plugins.directory_changed(&here);
    }

    /// Take `paths` out of the open folder's listing without reading the folder again.
    fn remove_listed(&mut self, paths: &[PathBuf]) {
        let paths: HashSet<&Path> = paths.iter().map(PathBuf::as_path).collect();
        self.edit_listing(|items| items.retain(|i| !paths.contains(i.path.as_path())));
        self.selected_index = None;
        self.sync_selection(true);
        let here = self.current_path.clone();
        self.plugins.directory_changed(&here);
    }

    /// The files and folders used lately, most recent first, or the bookmarked ones in the Bookmarks view.
    fn recent_items(&self) -> Vec<FileItem> {
        const LIMIT: usize = 150;
        let paths = if self.in_bookmarks() { self.bookmarks.clone() } else { recent::load() };
        paths
            .into_iter()
            .filter(|p| self.show_hidden || !p.components().any(|c| c.as_os_str().to_string_lossy().starts_with('.')))
            .filter_map(|p| FileItem::from_path(&p).filter(|_| p.symlink_metadata().is_ok()))
            .filter(|i| self.type_filter.accepts(i))
            .take(LIMIT)
            .collect()
    }

    /// Bring the listing up to date after files changed under it.
    fn refresh_listing(&mut self) {
        if self.is_mixed_listing() {
            self.items.retain(|i| i.path.symlink_metadata().is_ok());
            self.selected_index = None;
            self.sync_selection(true);
        } else {
            self.reload_items();
        }
    }

    fn open_file(&mut self, path: &Path) {
        recent::record(path);
        let chosen = self.open_overrides.get(path).cloned();
        if let Some(id) = chosen {
            let app = self.installed_apps().iter().find(|a| a.id == id).cloned();
            match app {
                Some(app) => {
                    if let Err(err) = apps::launch(&app, path) {
                        self.set_toast(trf("Failed to start {}: {}", &[&app.name, &err]));
                    }
                    return;
                }
                // The chosen app is gone; fall back to the system default
                None => {
                    self.open_overrides.remove(path);
                    apps::save_overrides(&self.open_overrides);
                }
            }
        }
        // As on macOS, an archive is unpacked into a folder next to it rather than opened
        if ops::unpacks_on_open(path) {
            self.extract_beside(vec![path.to_path_buf()]);
            return;
        }
        // Programs are run here, as Nautilus and Dolphin do: xdg-open only looks for an app to show
        // a file in, and with none set for programs it hands them to the web browser
        match apps::program_kind(path) {
            Some(apps::Program::Binary) => {
                if let Err(err) = apps::run_program(path) {
                    self.set_toast(trf("Failed to open file: {}", &[&err]));
                }
                return;
            }
            Some(apps::Program::Script) => {
                self.dialog = Some(Dialog::RunScript { path: path.to_path_buf() });
                return;
            }
            None => {}
        }
        if let Err(err) = open::that_detached(path) {
            self.set_toast(trf("Failed to open file: {}", &[&err]));
        }
    }

    /// Keep `selection` in step with the focused row when something else (keyboard, reload)
    /// moved it. Pass `force` after the listing itself changed.
    fn sync_selection(&mut self, force: bool) {
        if force || self.selected_index != self.last_cursor {
            self.selection = self.selected_index.into_iter().collect();
            self.anchor = self.selected_index;
            self.last_cursor = self.selected_index;
        }
        let len = self.items.len();
        self.selection.retain(|i| *i < len);
    }

    /// Plain click selects one row, Ctrl toggles it, Shift selects the range from the anchor.
    fn click_select(&mut self, idx: usize, modifiers: egui::Modifiers) {
        if modifiers.shift {
            let anchor = self.anchor.unwrap_or(idx);
            let (lo, hi) = (anchor.min(idx), anchor.max(idx));
            if !modifiers.command {
                self.selection.clear();
            }
            self.selection.extend(lo..=hi);
        } else if modifiers.command {
            if !self.selection.remove(&idx) {
                self.selection.insert(idx);
            }
            self.anchor = Some(idx);
        } else {
            self.selection = BTreeSet::from([idx]);
            self.anchor = Some(idx);
        }
        self.selected_index = Some(idx);
        self.last_cursor = Some(idx);
    }

    fn select_all(&mut self) {
        self.selection = (0..self.items.len()).collect();
        self.anchor = Some(0);
        if self.selected_index.is_none() && !self.items.is_empty() {
            self.selected_index = Some(0);
        }
        self.last_cursor = self.selected_index;
    }

    /// Paths of everything selected, in list order.
    fn selected_paths(&self) -> Vec<PathBuf> {
        self.selection.iter().filter_map(|i| self.items.get(*i)).map(|i| i.path.clone()).collect()
    }

    /// The items a context menu on `item` acts on: the whole selection if `item` is part of it.
    fn menu_group(&self, item: &FileItem) -> Vec<FileItem> {
        let in_selection = self.selection.len() > 1
            && self.items.iter().position(|i| i.path == item.path).is_some_and(|idx| self.selection.contains(&idx));
        if in_selection {
            self.selection.iter().filter_map(|i| self.items.get(*i)).cloned().collect()
        } else {
            vec![item.clone()]
        }
    }

    fn describe_count(paths: &[PathBuf]) -> String {
        match paths {
            [one] => format!("“{}”", one.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()),
            many => trn(many.len(), "{} item", "{} items"),
        }
    }

    fn set_clipboard(&mut self, ctx: &egui::Context, paths: Vec<PathBuf>, cut: bool) {
        if paths.is_empty() {
            return;
        }
        let text = paths
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("\n");
        // Other applications paste the files themselves; only where that is impossible, their paths
        if !crate::clipboard::set_files(&paths, cut) {
            ctx.copy_text(text);
        }
        let what = Self::describe_count(&paths);
        let message = if cut { trf("Cut {}", &[&what]) } else { trf("Copied {}", &[&what]) };
        for path in &paths {
            self.motion.pulse(path);
        }
        self.clipboard = Some((paths, cut));
        self.set_toast(message);
    }

    /// Saves an image from the clipboard into the current folder as `Pasted image.png`.
    fn paste_image(&mut self, png: &[u8]) {
        let path = ops::unique_path(&self.current_path, std::ffi::OsStr::new("Pasted image.png"), "copy");
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if let Err(err) = std::fs::write(&path, png) {
            self.set_toast(err.to_string());
            return;
        }
        self.add_listed(&path);
        if let Some(idx) = self.items.iter().position(|i| i.name == name) {
            self.selection = std::iter::once(idx).collect();
            self.selected_index = Some(idx);
            self.anchor = Some(idx);
            self.last_cursor = Some(idx);
            self.scroll_to_selected = true;
        }
        self.history.record(UndoEntry::new(trf("Creation of {}", &[&name]), vec![Edit::Trash(path)]));
        self.set_toast_action(trf("Pasted {}", &[&name]), ToastAction::Undo);
    }

    fn paste(&mut self) {
        // Files copied in another application count too, and win when they are newer than ours
        let external = crate::clipboard::get_files().filter(|(paths, _)| paths.iter().all(|p| p.exists()));
        let Some((paths, cut)) = external.or_else(|| self.clipboard.clone()) else {
            if self.can_modify_here() && let Some(png) = crate::clipboard::get_image_png() {
                self.paste_image(&png);
            } else {
                self.set_toast(tr("Nothing to paste"));
            }
            return;
        };
        if !self.can_modify_here() {
            self.set_toast(tr("Open a regular folder to paste into"));
            return;
        }
        let dest = self.current_path.clone();
        if cut {
            let dest_canon = dest.canonicalize().unwrap_or_else(|_| dest.clone());
            let same_folder = paths.iter().any(|p| {
                p.parent()
                    .map(|parent| parent.canonicalize().unwrap_or_else(|_| parent.to_path_buf()) == dest_canon)
                    .unwrap_or(false)
            });
            if same_folder {
                let any_dir = paths.iter().any(|p| p.is_dir());
                let (title, body) = if paths.len() == 1 && any_dir {
                    (
                        tr("Can't move a folder over itself").to_owned(),
                        tr("The source folder is already in this folder and would overwrite itself.").to_owned(),
                    )
                } else if paths.len() == 1 {
                    (
                        tr("Can't move a file over itself").to_owned(),
                        tr("The source file is already in this folder and would overwrite itself.").to_owned(),
                    )
                } else {
                    (
                        tr("Can't move items over themselves").to_owned(),
                        tr("The source items are already in this folder and would overwrite themselves.").to_owned(),
                    )
                };
                self.dialog = Some(Dialog::Alert { title, body });
                return;
            }
        }
        self.transfer(if cut { TransferOp::Move } else { TransferOp::Copy }, paths, dest);
        if cut {
            self.clipboard = None;
        }
    }

    /// Copy, move or extract `items` into `dest` on a worker thread.
    fn transfer(&mut self, op: TransferOp, items: Vec<PathBuf>, dest: PathBuf) {
        let label = Self::describe_count(&items);
        let target = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| dest.display().to_string());
        let detail = trf("to “{}”", &[&target]);
        match op {
            TransferOp::Extract => {
                let title = trf("Extracting {}…", &[&label]);
                self.engine.spawn(JobKind::Extract, title, detail, move |w| {
                    w.shared.files_total.store(items.len() as u64, std::sync::atomic::Ordering::Relaxed);
                    w.shared.bytes_total.store(items.iter().filter_map(|p| p.metadata().ok()).map(|m| m.len()).sum(), std::sync::atomic::Ordering::Relaxed);
                    let mut failures = Vec::new();
                    for item in &items {
                        if w.shared.checkpoint().is_err() {
                            break;
                        }
                        if let Err(err) = ops::extract(item, &dest, &w.shared, &mut |wrong| w.ask_password(item, wrong)) {
                            if engine::is_cancel(&err) {
                                break;
                            }
                            failures.push(format!("{}: {err}", item.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
                        }
                        w.shared.files_done.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    if w.shared.cancel.load(std::sync::atomic::Ordering::Relaxed) {
                        Outcome::done(tr("Cancelled").to_owned())
                    } else if failures.is_empty() {
                        Outcome::done(trf("Extracted {} to “{}”", &[&label, &target]))
                    } else {
                        Outcome::failed(failures.join(" · "))
                    }
                });
            }
            TransferOp::Copy | TransferOp::Move => {
                let pairs: Vec<(PathBuf, PathBuf)> = items.iter().filter_map(|p| p.file_name().map(|n| (p.clone(), dest.join(n)))).collect();
                let (kind, engine_op, title) = if op == TransferOp::Copy {
                    (JobKind::Copy, Op::Copy, trf("Copying {}", &[&label]))
                } else {
                    (JobKind::Move, Op::Move, trf("Moving {}", &[&label]))
                };
                let key = self.queue_key(engine_op, &items, &dest);
                self.engine.spawn_queued(kind, title, detail, key, move |w| engine::transfer(w, engine_op, pairs));
            }
        }
    }

    fn extract_beside(&mut self, archives: Vec<PathBuf>) {
        let archives: Vec<PathBuf> = archives.into_iter().filter(|p| ops::is_archive(p)).collect();
        if archives.is_empty() {
            return;
        }
        let label = Self::describe_count(&archives);
        let title = trf("Extracting {}…", &[&label]);
        self.engine.spawn(JobKind::Extract, title, String::new(), move |w| {
            use std::sync::atomic::Ordering::Relaxed;
            w.shared.files_total.store(archives.len() as u64, Relaxed);
            w.shared.bytes_total.store(archives.iter().filter_map(|p| p.metadata().ok()).map(|m| m.len()).sum(), Relaxed);
            let mut failures = Vec::new();
            let mut made = Vec::new();
            for archive in &archives {
                if w.shared.checkpoint().is_err() {
                    break;
                }
                match ops::extract_beside(archive, &w.shared, &mut |wrong| w.ask_password(archive, wrong)) {
                    Ok(dir) => made.push(dir),
                    Err(err) if engine::is_cancel(&err) => break,
                    Err(err) => failures.push(format!("{}: {err}", archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())),
                }
                w.shared.files_done.fetch_add(1, Relaxed);
            }
            let effect = if made.is_empty() {
                Effect::None
            } else {
                Effect::Record(UndoEntry::new(trf("Extraction of {}", &[&label]), made.iter().cloned().map(Edit::Trash).collect()))
            };
            if w.shared.cancel.load(Relaxed) {
                Outcome::done(tr("Cancelled").to_owned()).with(effect)
            } else if failures.is_empty() {
                let folder = made.last().and_then(|d| d.file_name().map(|n| n.to_string_lossy().into_owned())).unwrap_or_default();
                Outcome::done(if archives.len() == 1 { trf("Extracted to “{}”", &[&folder]) } else { trf("Extracted {}", &[&label]) }).with(effect)
            } else {
                Outcome::failed(failures.join(" · ")).with(effect)
            }
        });
    }

    fn open_compress_dialog(&mut self, sources: Vec<PathBuf>) {
        let base = self.current_path.clone();
        let sources: Vec<PathBuf> = sources.into_iter().filter(|p| p.parent() == Some(base.as_path())).collect();
        if sources.is_empty() {
            self.set_toast(tr("Open the folder first to compress its files"));
            return;
        }
        let name = match sources.as_slice() {
            [one] => ops::archive_stem(one),
            _ => base.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| tr("Archive").to_owned()),
        };
        self.dialog = Some(Dialog::Compress { sources, name, format: ArchiveFormat::Zip, first_frame: true });
    }

    fn open_pick_folder(&mut self, op: TransferOp, items: Vec<PathBuf>) {
        let dir = self.current_path.clone();
        let mut picker = Picker { op, path_input: String::new(), dir: PathBuf::new(), items, chosen: None, folders: Vec::new(), icon_for: None, images: Vec::new() };
        picker.enter(dir);
        self.picker = Some(picker);
    }

    /// Show the context menu right away. The "Open with <app>" label needs process calls
    /// (`xdg-mime`) and the application scan, so a worker resolves it and the menu fills it in later.
    fn open_menu(&mut self, ctx: &egui::Context, pos: egui::Pos2, target: MenuTarget) {
        // Everything hidden in Settings leaves nothing to show
        if self.menu_entries(&target).iter().all(Vec::is_empty) {
            return;
        }
        // A pin may be a folder; that is found out off the UI thread, where the label is
        let open_with = match &target {
            MenuTarget::Item(item) if !item.is_dir => Some(item.path.clone()),
            MenuTarget::Pin(path) => Some(path.clone()),
            _ => None,
        };
        let label_rx = open_with.map(|path| {
            let (tx, rx) = mpsc::channel();
            let chosen = self.open_overrides.get(&path).cloned();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let label = path.is_file().then(|| chosen.or_else(|| apps::default_for(&apps::mime_of(&path)))).flatten()
                    .and_then(|id| apps::installed().iter().find(|a| a.id == id).map(|a| trf("Open with {}", &[&a.name])));
                let _ = tx.send(label);
                ctx.request_repaint();
            });
            rx
        });
        material::reset_anim(ctx, egui::Id::unique("context_menu_anim"), 0.0);
        self.menu = Some(ContextMenu { pos, target, open_label: None, label_rx, in_flyout: false });
    }

    fn toggle_main_menu(&mut self, ctx: &egui::Context) {
        if matches!(self.menu.as_ref().map(|m| &m.target), Some(MenuTarget::Main)) {
            self.menu = None;
        } else {
            let rect = self.main_button_rect;
            self.open_menu(ctx, egui::pos2(rect.left(), rect.bottom() + POPUP_GAP), MenuTarget::Main);
        }
    }

    /// Another Ski window on the current folder.
    fn new_window(&mut self) {
        let here = self.current_path.clone();
        self.open_window(&here);
    }

    /// Another Ski window on `path`.
    fn open_window(&mut self, path: &Path) {
        if let Some((address, password)) = Self::server_target(path) {
            self.open_address(address, password, OpenIn::NewWindow);
            return;
        }
        let started = crate::instance::exe()
            .and_then(|exe| std::process::Command::new(exe).arg(path).spawn());
        if let Err(err) = started {
            self.set_toast(trf("Could not open a new window: {}", &[&err]));
        }
    }

    /// Takes up a theme file, `settings.json`, or `pins.json` rewritten from outside (or by another
    /// Ski window). The Settings window does this in its own frames too, as the main window gets
    /// none while on another workspace.
    pub(super) fn poll_config_files(&mut self, ctx: &egui::Context) {
        if self.theme_watch.as_mut().is_some_and(|w| w.changed(ctx)) {
            self.reload_external_theme();
        }
        let (settings_changed, pins_changed) = match &self.settings_watch {
            Some(watch) => (watch.settings_changed(), watch.pins_changed()),
            None => (false, false),
        };
        if settings_changed {
            self.reload_settings_file();
        }
        if pins_changed {
            self.reload_pins_file();
        }
    }

    /// Takes up `pins.json` written by another Ski window or external tool without clobbering
    /// existing pins if the file is temporarily unparseable.
    fn reload_pins_file(&mut self) {
        self.apply_reloaded_pins_result(Place::read_pins());
    }

    fn apply_reloaded_pins_result(&mut self, read: Option<Result<Vec<PathBuf>, String>>) {
        let new = match read {
            Some(Ok(pins)) => pins,
            Some(Err(_)) => return,
            None => Vec::new(),
        };
        if new == self.pins {
            return;
        }
        self.pins = new;
        self.pin_rects.clear();
        self.ctx.request_repaint_of(egui::ViewportId::ROOT);
        self.repaint_side_windows();
    }

    /// A generator rewrote the Serpantinum colors or a theme file of the user's.
    fn reload_external_theme(&mut self) {
        self.system_theme = SerpantinumTheme::load();
        crate::ui::theme::reload_user_themes();
        self.rebuild_theme();
    }

    /// Takes up what `settings.json` says after it was written from outside Ski (an edit by hand),
    /// as if each changed setting had been switched in the Settings window.
    fn reload_settings_file(&mut self) {
        let new = match Settings::read() {
            Some(Ok(new)) => {
                self.settings_unreadable = false;
                new
            }
            Some(Err(err)) => {
                self.settings_unreadable = true;
                return self.set_toast(trf("Settings file has an error: {}", &[&err]));
            }
            None => {
                self.settings_unreadable = false;
                return;
            }
        };
        let is_chooser = self.chooser.is_some();
        // Ski's own saves come back here too, and another window writing only its session/view
        // state must not overwrite our open tabs or start a write-back ping-pong loop.
        if new == self.saved_settings || new.same_preferences(&self.saved_settings, is_chooser) {
            return;
        }
        let saved = self.saved_settings.with_shared_from(&new, is_chooser);
        let merged = self.settings.with_shared_from(&new, is_chooser);
        let old = std::mem::replace(&mut self.saved_settings, saved);
        self.settings = merged;
        let s = &self.settings;

        // The file dialog keeps its own view, apart from the main window's
        if is_chooser {
            self.view_mode = s.chooser_view_mode;
        } else if !s.remember_view_per_folder || !old.remember_view_per_folder {
            self.view_mode = s.folder_views.get(&self.current_path).copied().filter(|_| s.remember_view_per_folder).unwrap_or(s.view_mode);
        }
        self.sort_by = s.sort_by;
        self.sort_order = s.sort_order;
        self.show_hidden = s.show_hidden;
        self.folders_first = s.folders_first;
        self.columns = s.columns.clone();
        if let Some(win) = self.settings_win.as_mut() {
            win.hex = s.accent.clone().unwrap_or_default();
        }
        if s.font != old.font {
            self.fonts_dirty = true;
        }
        crate::fs::network::set_remote_previews(s.remote_previews);
        if s.plugins != old.plugins {
            self.plugins.set_enabled_map(&s.plugins);
        }
        let reread = s.show_hidden != old.show_hidden || s.plugins != old.plugins || s.remote_previews != old.remote_previews;
        let resort = s.sort_by != old.sort_by || s.sort_order != old.sort_order || s.folders_first != old.folders_first || s.size_on_disk != old.size_on_disk;
        self.rebuild_theme();
        if reread {
            self.reread_items();
        } else if resort {
            self.apply_sort();
        }
        // Language first, so the toast below is already in the new one
        crate::i18n::set_language(crate::i18n::resolve(&self.settings.language));
        self.set_toast(tr("Settings reloaded"));
        self.repaint_side_windows();
    }

    /// The windows besides the main one (Settings, the icon gallery, Copy to / Move to) draw in
    /// their own redraws, which a change made elsewhere has to ask for. Only open ones are asked:
    /// a redraw asked of a closed window brings it back empty (see `chrome::reap_closed_viewport`).
    fn repaint_side_windows(&self) {
        let open = [
            ("ski_settings", self.settings_win.is_some()),
            ("ski_icon_gallery", self.icon_gallery.is_some()),
            ("ski_folder_picker", self.picker.is_some()),
        ];
        for (id, _) in open.into_iter().filter(|(_, open)| *open) {
            self.ctx.request_repaint_of(egui::ViewportId::from_hash_of(id));
        }
    }

    pub(crate) fn rebuild_theme(&mut self) {
        let mut theme = SerpantinumTheme::from_settings(&self.settings);
        if self.settings.theme == "system" {
            let accent = self.settings.accent.as_deref().and_then(crate::ui::theme::parse_hex);
            theme = self.system_theme;
            if let Some(a) = accent {
                theme.mauve = a;
                theme.blue = a;
            }
            // As `from_settings` does at startup, so a refresh shows the same colors as a fresh launch
            theme.ensure_readable();
        }
        // The theme being made in the editor shows live, saved or not
        if self.theme_editor && let Some(draft) = &self.theme_draft {
            theme = draft.colors.to_theme();
        }
        theme.border_radius = crate::ui::theme::BASE_RADIUS * self.settings.corner_scale;
        let solid = theme;
        theme.fade(self.settings.opacity);
        // The fade starts from what is on screen when the next frame begins (see `sync_settings`)
        if theme != self.target_theme || solid != self.target_popup_theme {
            self.target_theme = theme;
            self.target_popup_theme = solid;
            self.theme_dirty = true;
        }
    }

    /// Re-apply theme / font / scale to egui after a change, and write changed preferences to disk.
    fn sync_settings(&mut self, ctx: &egui::Context) {
        self.apply_look(ctx);
        crate::fs::file_item::set_format_options(self.settings.decimal_units, self.settings.relative_dates);
        crate::fs::file_item::set_show_extensions(self.settings.show_extensions);

        if self.settings.remember_view_per_folder && self.chooser.is_none() {
            self.settings.folder_views.insert(self.current_path.clone(), self.view_mode);
        }
        self.save_changed_settings();
    }

    /// Takes the look the settings ask for (language, theme and its fade, font, scale) into egui.
    /// The Settings window runs this in its own frames too: its context is the main window's, and
    /// on another workspace the main window gets no frames to do it in.
    pub(super) fn apply_look(&mut self, ctx: &egui::Context) {
        crate::i18n::set_language(crate::i18n::resolve(&self.settings.language));
        material::set_animations(self.settings.animations);
        crate::ui::icon_style::set(self.settings.icon_style);
        ctx.all_styles_mut(|s| s.animation_time = material::dur(material::FADE_SECONDS));
        // Ski's step for a wheel notch, times the setting
        let speed = self.settings.scroll_speed;
        let speed = if speed.is_finite() { speed.clamp(*crate::settings::SCROLL_SPEED_RANGE.start(), *crate::settings::SCROLL_SPEED_RANGE.end()) } else { crate::settings::SCROLL_SPEED_DEFAULT };
        ctx.options_mut(|o| o.input_options.line_scroll_speed = crate::settings::SCROLL_STEP * speed);

        // Each window keeps its own input clock, so the fade, stepped by whichever window draws, runs on one shared clock
        static CLOCK: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        let now = CLOCK.get_or_init(std::time::Instant::now).elapsed().as_secs_f64();
        let dur_s = material::dur(material::FADE_SECONDS);
        if self.theme_dirty {
            self.theme_dirty = false;
            self.from_theme = self.theme;
            self.from_popup_theme = self.popup_theme;
            if dur_s <= 0.0 {
                self.theme = self.target_theme;
                self.from_theme = self.target_theme;
                self.popup_theme = self.target_popup_theme;
                self.from_popup_theme = self.target_popup_theme;
                self.theme_anim_start = None;
                crate::ui::theme::apply(ctx, &self.theme, &self.popup_theme);
            } else {
                self.theme_anim_start = Some(now);
            }
        }
        if let Some(start) = self.theme_anim_start {
            let t = if dur_s > 0.0 { ((now - start) as f32 / dur_s).clamp(0.0, 1.0) } else { 1.0 };
            let eased = material::quint_out(t);
            self.theme = self.from_theme.lerp(&self.target_theme, eased);
            self.popup_theme = self.from_popup_theme.lerp(&self.target_popup_theme, eased);
            crate::ui::theme::apply(ctx, &self.theme, &self.popup_theme);
            if t >= 1.0 {
                self.theme = self.target_theme;
                self.from_theme = self.target_theme;
                self.popup_theme = self.target_popup_theme;
                self.from_popup_theme = self.target_popup_theme;
                self.theme_anim_start = None;
            } else {
                ctx.request_repaint();
            }
            self.repaint_side_windows();
        }
        if self.fonts_dirty {
            crate::ui::fonts::install(ctx, self.settings.font.as_deref());
            self.fonts_dirty = false;
        }
        if (ctx.zoom_factor() - self.settings.scale).abs() > f32::EPSILON {
            ctx.set_zoom_factor(self.settings.scale);
        }
    }

    /// Closing the main window while Settings (or another window of its own) is up: those windows
    /// are let go first. One on another workspace gets no frame callbacks, so it cannot finish
    /// closing along with the main window, which then hangs. The close is held back until the main
    /// window's own passes have dropped them.
    fn close_with_side_windows(&mut self, ctx: &egui::Context) {
        let asked = ctx.input(|i| i.viewport().close_requested());
        let side_windows = ctx.input(|i| i.raw.viewports.len() > 1);
        let patient = self.quit_pending.is_none_or(|since| since.elapsed() < std::time::Duration::from_secs(1));
        if asked && patient && (side_windows || self.settings_win.is_some() || self.icon_gallery.is_some() || self.picker.is_some()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.quit_pending.get_or_insert_with(std::time::Instant::now);
            self.settings_win = None;
            self.capturing_key = false;
            self.icon_gallery = None;
            self.picker = None;
            if self.theme_editor {
                self.close_theme_editor();
            }
        }
        if let Some(since) = self.quit_pending {
            // Not held back for long, whatever a window does
            if side_windows && since.elapsed() < std::time::Duration::from_secs(1) {
                ctx.request_repaint();
            } else {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    fn save_changed_settings(&mut self) {
        if self.chooser.is_none() {
            let (paths, active) = self.session();
            self.settings.session_tabs = paths;
            self.settings.session_active = active;
        }
        // The file dialog keeps its view apart, so it neither takes nor changes the main window's
        let (view_mode, chooser_view_mode) = match self.chooser {
            Some(_) => (self.settings.view_mode, self.view_mode),
            None => (self.view_mode, self.settings.chooser_view_mode),
        };
        let current = Settings {
            view_mode,
            chooser_view_mode,
            sort_by: self.sort_by,
            sort_order: self.sort_order,
            show_hidden: self.show_hidden,
            folders_first: self.folders_first,
            columns: self.columns.clone(),
            ..self.settings.clone()
        };
        if current != self.saved_settings {
            if self.settings_unreadable {
                return;
            }
            match current.save_changes(&self.saved_settings, false) {
                Ok(()) => self.saved_settings = current,
                Err(err) => {
                    self.settings_unreadable = true;
                    self.set_toast(trf("Settings file has an error: {}", &[&err]));
                }
            }
        }
    }

    fn toggle_hidden(&mut self) {
        self.show_hidden = !self.show_hidden;
        self.reread_items();
    }

    fn is_act_pressed(&self, ctx: &egui::Context, act: crate::keymap::Action) -> bool {
        // Typing to filter owns the bare letters, so the vim ones don't swallow the first letter of a name
        let vim_keys = self.settings.vim_keys && !self.settings.type_to_filter;
        crate::keymap::is_action_pressed(ctx, &self.settings.keybinds, act, vim_keys)
    }

    /// The icon of an application, decoded on first sight. Only a few are decoded per frame so a long
    /// list opening does not stall; the rest fade in over the next frames.
    pub(crate) fn app_icon(&mut self, ctx: &egui::Context, app: &AppEntry) -> Option<egui::TextureHandle> {
        const PER_PASS: u32 = 3;
        if let Some(known) = self.app_icons.get(&app.id) {
            return known.clone();
        }
        let key = egui::Id::NULL.with("app_icon_budget");
        let pass = ctx.cumulative_pass_nr();
        let (seen, used) = ctx.data(|d| d.get_temp::<(u64, u32)>(key)).unwrap_or((pass, 0));
        let used = if seen == pass { used } else { 0 };
        if used >= PER_PASS {
            ctx.request_repaint();
            return None;
        }
        ctx.data_mut(|d| d.insert_temp(key, (pass, used + 1)));
        let tex = app
            .icon
            .as_deref()
            .and_then(apps::resolve_icon)
            .and_then(|p| apps::load_icon_image(&p, 64))
            .map(|image| ctx.load_texture(format!("app_icon_{}", app.id), image, egui::TextureOptions::LINEAR));
        self.app_icons.insert(app.id.clone(), tex.clone());
        tex
    }

    pub(crate) fn installed_apps(&self) -> std::sync::Arc<Vec<AppEntry>> {
        apps::installed()
    }

    pub(crate) fn set_toast(&mut self, message: impl Into<String>) {
        self.status_toast = Some(Toast { message: message.into(), since: std::time::Instant::now(), action: None, leaving: false });
    }

    fn set_toast_action(&mut self, message: impl Into<String>, action: ToastAction) {
        self.status_toast = Some(Toast { message: message.into(), since: std::time::Instant::now(), action: Some(action), leaving: false });
    }

    /// Step the icon size of the grid, or the row height of the list.
    fn zoom_icons(&mut self, delta: i32) {
        let message = match self.view_mode {
            ViewMode::Grid => {
                let next = self.settings.grid_size.step(delta);
                if next == self.settings.grid_size {
                    return;
                }
                self.settings.grid_size = next;
                trf("Icons {}", &[&next.label()])
            }
            ViewMode::List => {
                let next = self.settings.density.step(delta);
                if next == self.settings.density {
                    return;
                }
                self.settings.density = next;
                trf("{} rows", &[&next.label()])
            }
        };
        self.set_toast(message);
    }

    pub(super) fn close_search(&mut self) {
        self.show_search = false;
        if !self.search_query.is_empty() {
            self.search_query.clear();
            self.search_root = None;
            self.search.cancel();
            self.reread_items();
        }
    }

    /// Search the whole home folder; results replace the folder listing until the query is cleared.
    pub(super) fn on_query_changed(&mut self, ctx: &egui::Context) {
        if self.search_query.trim().is_empty() {
            self.search_root = None;
            self.search.cancel();
            self.reread_items();
        } else {
            if self.search_root.is_none() {
                self.search_root = Some(self.current_path.clone());
            }
            // The shown results that still match stay until the new search confirms or drops them
            let query = self.search_query.trim();
            let (case, filter) = (self.settings.search_case, self.type_filter);
            self.items.retain(|i| filter.accepts(i) && glob::matches(query, &i.name, case));
            self.search_unconfirmed = self.items.iter().map(|i| i.path.clone()).collect();
            self.selected_index = None;
            self.sync_selection(true);
            self.error_message = None;
            // A plugin that understands the query (`tag:work`) answers without a scan
            if let Some(paths) = self.plugins.search_paths(self.search_query.trim()) {
                self.search.cancel();
                self.items = paths.iter().filter(|p| p.symlink_metadata().is_ok()).filter_map(|p| FileItem::from_path(p)).filter(|i| self.type_filter.accepts(i)).collect();
                self.resort_items();
                return;
            }
            let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"));
            let here = self.search_root.clone().filter(|p| p.is_dir() && !trash::contains(p));
            let root = if self.settings.search_scope == SearchScope::ThisFolder { here.unwrap_or(home) } else { home };
            let options = SearchOptions { match_case: self.settings.search_case, contents: self.settings.search_contents };
            self.search.start(ctx, root, self.search_query.trim().to_owned(), self.show_hidden, self.type_filter, options);
        }
    }

    fn move_selection(&mut self, delta: isize, extend: bool) {
        if self.items.is_empty() {
            self.selected_index = None;
            return;
        }

        let new_idx = match self.selected_index {
            Some(curr) => {
                let next = curr as isize + delta;
                if next < 0 {
                    0
                } else if next >= self.items.len() as isize {
                    self.items.len() - 1
                } else {
                    next as usize
                }
            }
            None => {
                if delta >= 0 {
                    0
                } else {
                    self.items.len() - 1
                }
            }
        };

        if extend {
            let anchor = self.anchor.or(self.selected_index).unwrap_or(new_idx);
            self.selection = (anchor.min(new_idx)..=anchor.max(new_idx)).collect();
            self.anchor = Some(anchor);
            self.selected_index = Some(new_idx);
            self.last_cursor = Some(new_idx);
        } else {
            self.selected_index = Some(new_idx);
            self.motion.step();
        }
        self.scroll_to_selected = true;
    }

    /// Files dropped on the window are copied into the folder being shown.
    fn handle_drops(&mut self, ctx: &egui::Context) {
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        if dropped.is_empty() || self.chooser.is_some() {
            return;
        }
        if self.can_modify_here() {
            let dest = self.current_path.clone();
            self.transfer(TransferOp::Copy, dropped, dest);
        } else {
            self.set_toast(tr("Open a regular folder to drop files into"));
        }
    }

    /// Name of the place being shown, for the window title.
    fn location_name(&self) -> String {
        if !self.search_query.trim().is_empty() {
            tr("Search").to_owned()
        } else if self.in_bookmarks() {
            tr("Bookmarks").to_owned()
        } else if self.in_recent() {
            tr("Recent").to_owned()
        } else if trash::is_trash_folder(&self.current_path) {
            tr("Trash").to_owned()
        } else if let Some(mount) = network::mount_of(&self.current_path).filter(|m| m.local == self.current_path) {
            self.server_label(&mount)
        } else {
            self.current_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| tr("Computer").to_owned())
        }
    }

    fn open_selected(&mut self) {
        if let Some(idx) = self.selected_index
            && let Some(item) = self.items.get(idx).cloned() {
                self.open_item(item);
            }
    }

    fn handle_keyboard_inputs(&mut self, ctx: &egui::Context) {
        if self.capturing_key {
            return;
        }

        if ctx.input(|i| i.key_pressed(egui::Key::Escape))
            && !matches!(self.dialog, Some(Dialog::Conflict { .. }))
            // Out of a flyout, Escape only goes back to its entry (`render_menu`)
            && !self.menu.as_ref().is_some_and(|m| m.in_flyout)
            && (self.dialog.is_some() || self.menu.take().is_some()) {
                if let Some(d) = self.dialog.take() {
                    if let Dialog::Plugin(id) = &d {
                        self.plugins.close_window(id);
                    }
                    self.closing_dialog = Some(d);
                }
                return;
            }
        if self.dialog.is_some() || self.menu.is_some() || self.glyph_picker.is_some() || self.color_picker.is_some() {
            return;
        }
        // The operations popover keeps the keyboard to itself, apart from the key that toggles it
        if self.jobs_popover {
            if ctx.input(|i| i.key_pressed(egui::Key::Escape)) || self.is_act_pressed(ctx, crate::keymap::Action::ShowJobs) {
                self.jobs_popover = false;
            }
            return;
        }

        // A widget the user reached with Tab owns Enter and Space, so they don't also open the selection
        if material::focus_visible(ctx)
            && ctx.memory(|m| m.focused()).is_some()
            && ctx.input(|i| i.key_pressed(egui::Key::Enter) || i.key_pressed(egui::Key::Space))
        {
            return;
        }

        // The extra mouse buttons walk through the history, like in every other file manager
        if ctx.input(|i| i.pointer.button_pressed(egui::PointerButton::Extra1)) {
            self.go_back();
        }
        if ctx.input(|i| i.pointer.button_pressed(egui::PointerButton::Extra2)) {
            self.go_forward();
        }
        self.handle_drops(ctx);

        // The name field of a dialog has the focus, and to a text field Ctrl+H is Backspace. Only with
        // Ctrl: a plain key bound to this is a letter of the name
        if self.chooser.is_some() && ctx.egui_wants_keyboard_input() && ctx.input(|i| i.modifiers.command) && self.is_act_pressed(ctx, crate::keymap::Action::ToggleHidden) {
            ctx.input_mut(|i| i.events.retain(|e| !matches!(e, egui::Event::Key { pressed: true, modifiers, .. } if modifiers.command)));
            self.toggle_hidden();
            return;
        }

        if ctx.egui_wants_keyboard_input() {
            // Down leaves the search field for the results, where every arrow walks them as in a folder;
            // Enter opens the result reached
            if self.show_search && !self.is_editing_path && !self.search_query.trim().is_empty() && self.dialog.is_none() {
                if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown)) {
                    if let Some(id) = ctx.memory(|m| m.focused()) {
                        ctx.memory_mut(|m| m.surrender_focus(id));
                    }
                    if self.selected_index.is_none() && !self.items.is_empty() {
                        self.move_selection(1, false);
                    }
                } else if self.selected_index.is_some() && ctx.input(|i| i.key_pressed(egui::Key::Enter)) {
                    self.open_selected();
                }
            }
            if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                self.is_editing_path = false;
                self.close_search();
            }
            return;
        }

        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            if self.menu.take().is_some() {
                return;
            }
            if self.show_settings {
                self.show_settings = false;
                return;
            }
            if self.show_search || !self.search_query.is_empty() {
                self.close_search();
                return;
            }
            if !self.selection.is_empty() {
                self.selection.clear();
                self.selected_index = None;
                self.anchor = None;
                self.last_cursor = None;
                return;
            }
        }

        // Once a name is being typed every letter belongs to it, even those bound to vim keys
        if self.settings.type_ahead && !self.settings.type_to_filter && self.type_ahead_active()
            && ctx.input(|i| !i.modifiers.command && !i.modifiers.alt)
            && let Some(text) = typed_text(ctx)
        {
            self.type_ahead(&text);
            return;
        }

        let mut handled = false;

        if self.is_act_pressed(ctx, crate::keymap::Action::QuickLook) && self.plugins.is_enabled("quick_look") {
            self.open_quick_look();
            handled = true;
        }

        if self.is_act_pressed(ctx, crate::keymap::Action::AssignTags) && self.plugins.is_enabled("tags") && self.chooser.is_none() {
            let paths: Vec<PathBuf> = self.selection.iter().filter_map(|&i| self.items.get(i)).filter(|i| !i.is_symlink).map(|i| i.path.clone()).collect();
            if !paths.is_empty() {
                self.run_plugin_entry(ctx, "tags", "new".to_owned(), paths, None);
            }
            handled = true;
        }

        if self.is_act_pressed(ctx, crate::keymap::Action::ShowShortcuts) {
            self.dialog = Some(Dialog::Shortcuts);
            handled = true;
        }

        if self.is_act_pressed(ctx, crate::keymap::Action::Filter) {
            self.show_search = true;
            self.focus_search = true;
            handled = true;
        }

        let shift = ctx.input(|i| i.modifiers.shift);
        let grid = self.view_mode == ViewMode::Grid;
        let row_step = if grid { self.grid_cols.max(1) as isize } else { 1 };
        if self.is_act_pressed(ctx, crate::keymap::Action::MoveDown) {
            self.move_selection(row_step, shift);
            handled = true;
        }

        if self.is_act_pressed(ctx, crate::keymap::Action::MoveUp) {
            self.move_selection(-row_step, shift);
            handled = true;
        }

        // egui's consume_key ignores an extra Alt, so leave Alt and Ctrl arrows to their shortcuts
        // (Alt+← and Alt+→ go back and forward)
        if grid && !ctx.input(|i| i.modifiers.alt || i.modifiers.command) {
            // Sideways arrows walk the tiles of a row; they stay free in the list
            let side = ctx.input_mut(|i| {
                let mut step = 0;
                for mods in [egui::Modifiers::NONE, egui::Modifiers::SHIFT] {
                    if i.consume_key(mods, egui::Key::ArrowRight) {
                        step = 1;
                    } else if i.consume_key(mods, egui::Key::ArrowLeft) {
                        step = -1;
                    }
                }
                step
            });
            if side != 0 {
                self.move_selection(side, shift);
                handled = true;
            }
        }

        if self.is_act_pressed(ctx, crate::keymap::Action::Open) {
            self.open_selected();
            handled = true;
        }

        if self.is_act_pressed(ctx, crate::keymap::Action::ParentFolder) {
            self.go_up();
            handled = true;
        }

        if self.is_act_pressed(ctx, crate::keymap::Action::First) {
            if !self.items.is_empty() {
                self.selected_index = Some(0);
                self.scroll_to_selected = true;
            }
            handled = true;
        }

        if self.is_act_pressed(ctx, crate::keymap::Action::Last) {
            if !self.items.is_empty() {
                self.selected_index = Some(self.items.len() - 1);
                self.scroll_to_selected = true;
            }
            handled = true;
        }

        if self.is_act_pressed(ctx, crate::keymap::Action::Back) {
            self.go_back();
            handled = true;
        }
        if self.is_act_pressed(ctx, crate::keymap::Action::Forward) {
            self.go_forward();
            handled = true;
        }

        if self.is_act_pressed(ctx, crate::keymap::Action::ListView) {
            self.view_mode = ViewMode::List;
            handled = true;
        }
        if self.is_act_pressed(ctx, crate::keymap::Action::GridView) {
            self.view_mode = ViewMode::Grid;
            handled = true;
        }

        if self.is_act_pressed(ctx, crate::keymap::Action::ZoomIn) {
            self.zoom_icons(1);
            handled = true;
        }
        if self.is_act_pressed(ctx, crate::keymap::Action::ZoomOut) {
            self.zoom_icons(-1);
            handled = true;
        }

        if self.is_act_pressed(ctx, crate::keymap::Action::ToggleHidden) {
            self.toggle_hidden();
            handled = true;
        }

        if self.is_act_pressed(ctx, crate::keymap::Action::PinFolder) {
            let picked: Vec<PathBuf> = self.selection.iter().filter_map(|i| self.items.get(*i)).map(|i| i.path.clone()).collect();
            if !picked.is_empty() && !self.in_trash() {
                for path in picked {
                    self.toggle_pin(path);
                }
            } else if self.in_recent() {
                self.set_toast(tr("Open a folder to pin it"));
            } else {
                self.toggle_pin(self.current_path.clone());
            }
            handled = true;
        }

        if self.is_act_pressed(ctx, crate::keymap::Action::Properties) {
            let target = self
                .selected_index
                .and_then(|idx| self.items.get(idx))
                .map(|item| item.path.clone())
                .unwrap_or_else(|| self.current_path.clone());
            self.open_properties(&target);
            handled = true;
        }

        if !self.picking() && self.is_act_pressed(ctx, crate::keymap::Action::Rename) {
            match self.selected_paths().as_slice() {
                [] => {}
                [one] => self.open_rename(one.clone()),
                many => self.open_batch_rename(many.to_vec()),
            }
            handled = true;
        }

        if self.picking() {
        } else if self.is_act_pressed(ctx, crate::keymap::Action::DeleteForever) {
            self.request_delete_forever(self.selected_paths());
            handled = true;
        } else if self.is_act_pressed(ctx, crate::keymap::Action::Trash) {
            if self.in_trash() {
                self.request_delete_forever(self.selected_paths());
            } else {
                self.trash_paths(self.selected_paths());
            }
            handled = true;
        }

        if !self.picking() && self.is_act_pressed(ctx, crate::keymap::Action::NewFile) {
            self.open_create_dialog(false);
            handled = true;
        }

        if self.is_act_pressed(ctx, crate::keymap::Action::GoHome) {
            if let Some(home) = dirs::home_dir() {
                self.navigate_to(home);
            }
            handled = true;
        }

        if !self.picking() && self.is_act_pressed(ctx, crate::keymap::Action::Undo) {
            self.undo();
            handled = true;
        }
        if !self.picking() && self.is_act_pressed(ctx, crate::keymap::Action::Redo) {
            self.redo();
            handled = true;
        }

        if !self.picking() && self.is_act_pressed(ctx, crate::keymap::Action::Duplicate) {
            self.duplicate(self.selected_paths());
            handled = true;
        }
        if !self.picking() && self.is_act_pressed(ctx, crate::keymap::Action::MakeLink) {
            self.make_links(self.selected_paths());
            handled = true;
        }
        if !self.picking() && self.is_act_pressed(ctx, crate::keymap::Action::OpenTerminal) {
            let here = self.current_path.clone();
            self.open_terminal(&here);
            handled = true;
        }
        if !self.picking() && self.is_act_pressed(ctx, crate::keymap::Action::OpenAsAdmin) {
            let here = self.current_path.clone();
            self.open_as_admin(&here);
            handled = true;
        }
        if self.is_act_pressed(ctx, crate::keymap::Action::InvertSelection) {
            self.invert_selection();
            handled = true;
        }
        if self.is_act_pressed(ctx, crate::keymap::Action::SelectNone) {
            self.deselect_all();
            handled = true;
        }
        if self.is_act_pressed(ctx, crate::keymap::Action::SelectPattern) {
            self.open_select_pattern();
            handled = true;
        }
        if self.is_act_pressed(ctx, crate::keymap::Action::ShowJobs) && !self.engine.jobs.is_empty() {
            self.jobs_popover = !self.jobs_popover;
            handled = true;
        }
        if self.is_act_pressed(ctx, crate::keymap::Action::ContextMenu) {
            self.open_context_menu_here(ctx);
            handled = true;
        }

        if self.is_act_pressed(ctx, crate::keymap::Action::NewTab) {
            let here = self.current_path.clone();
            self.new_tab(here);
            handled = true;
        }
        if self.is_act_pressed(ctx, crate::keymap::Action::CloseTab) {
            self.close_tab(ctx, self.active_tab);
            handled = true;
        }
        if self.is_act_pressed(ctx, crate::keymap::Action::ReopenTab) {
            self.reopen_tab();
            handled = true;
        }
        if self.is_act_pressed(ctx, crate::keymap::Action::NextTab) {
            self.cycle_tab(1);
            handled = true;
        }
        if self.is_act_pressed(ctx, crate::keymap::Action::PrevTab) {
            self.cycle_tab(-1);
            handled = true;
        }

        if self.is_act_pressed(ctx, crate::keymap::Action::Quit) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            handled = true;
        }

        if self.is_act_pressed(ctx, crate::keymap::Action::EditPath) {
            self.is_editing_path = true;
            self.path_input = Self::path_text(&self.current_path);
            handled = true;
        }

        if self.is_act_pressed(ctx, crate::keymap::Action::Refresh) {
            self.refresh();
            handled = true;
        }

        if self.is_act_pressed(ctx, crate::keymap::Action::CopyPath) {
            if let Some(item) = self.selected_index.and_then(|idx| self.items.get(idx)) {
                let path_str = item.path.to_string_lossy().to_string();
                ctx.copy_text(path_str);
                self.set_toast(trf("Copied path: {}", &[&item.name]));
            }
            handled = true;
        }

        if self.may_create_folder() && self.is_act_pressed(ctx, crate::keymap::Action::NewFolder) {
            self.open_create_dialog(true);
            handled = true;
        }

        if !self.picking() && self.is_act_pressed(ctx, crate::keymap::Action::NewWindow) {
            self.new_window();
            handled = true;
        }
        if self.is_act_pressed(ctx, crate::keymap::Action::ConnectToServer) {
            self.open_connect_dialog();
            handled = true;
        }

        if self.is_act_pressed(ctx, crate::keymap::Action::Settings) {
            self.open_settings_dialog();
            handled = true;
        }

        // Ctrl+C / X / V arrive as dedicated events on some platforms and as key presses on others
        let (ev_copy, ev_cut, ev_paste) = ctx.input(|i| {
            let event = |f: fn(&egui::Event) -> bool| i.events.iter().any(f);
            (
                event(|e| matches!(e, egui::Event::Copy)),
                event(|e| matches!(e, egui::Event::Cut)),
                event(|e| matches!(e, egui::Event::Paste(_) | egui::Event::PasteImage(_))),
            )
        });
        if self.picking() {
        } else if ev_copy || self.is_act_pressed(ctx, crate::keymap::Action::Copy) {
            self.set_clipboard(ctx, self.selected_paths(), false);
            handled = true;
        } else if ev_cut || self.is_act_pressed(ctx, crate::keymap::Action::Cut) {
            self.set_clipboard(ctx, self.selected_paths(), true);
            handled = true;
        } else if ev_paste || self.is_act_pressed(ctx, crate::keymap::Action::Paste) {
            self.paste();
            handled = true;
        }
        if self.is_act_pressed(ctx, crate::keymap::Action::SelectAll) {
            self.select_all();
            handled = true;
        }

        // type_to_filter: when on, printable key with no ctrl/alt and nothing focused opens the filter field with it
        if !handled && ctx.input(|i| !i.modifiers.command && !i.modifiers.alt) {
            if self.settings.type_to_filter {
                if let Some(text) = typed_text(ctx) {
                    self.show_search = true;
                    self.focus_search = true;
                    self.search_query.push_str(&text);
                    self.on_query_changed(ctx);
                }
            } else if self.settings.type_ahead
                && let Some(text) = typed_text(ctx)
            {
                self.type_ahead(&text);
            }
        }
    }

    /// Whether letters are still being collected to jump to a file.
    fn type_ahead_active(&self) -> bool {
        !self.type_ahead.0.is_empty() && self.type_ahead.1.elapsed() < TYPE_AHEAD_TIMEOUT
    }

    /// Adds `text` to what was typed and selects the first file whose name starts with all of it.
    fn type_ahead(&mut self, text: &str) {
        if !self.type_ahead_active() {
            self.type_ahead.0.clear();
        }
        self.type_ahead.0.push_str(text);
        self.type_ahead.1 = std::time::Instant::now();
        // Pressing one letter again and again steps through the files that start with it
        let typed = &self.type_ahead.0;
        let first = typed.chars().next().unwrap_or_default();
        let repeated = typed.chars().count() > 1 && typed.chars().all(|c| c == first);
        let needle = if repeated { first.to_string() } else { typed.clone() };
        let after = if repeated { self.selected_index.map_or(0, |i| i + 1) } else { 0 };
        let len = self.items.len();
        let hit = (0..len).map(|n| (after + n) % len).find(|&i| starts_with_folded(&self.items[i].name, &needle));
        if let Some(idx) = hit {
            self.click_select(idx, egui::Modifiers::NONE);
            self.scroll_to_selected = true;
        }
    }
}

/// The printable text typed this frame, if any.
fn typed_text(ctx: &egui::Context) -> Option<String> {
    ctx.input(|i| {
        i.events.iter().find_map(|e| {
            let egui::Event::Text(text) = e else { return None };
            let printable: String = text.chars().filter(|c| !c.is_control()).collect();
            (!printable.is_empty()).then_some(printable)
        })
    })
}

/// A pause this long ends a word typed to jump to a file.
const TYPE_AHEAD_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(750);

/// One step of the breadcrumb path.
struct Crumb {
    icon: Option<&'static str>,
    label: String,
    path: PathBuf,
}

/// A folder as the path bar drew it, with where its name began and when it was left.
struct ShownCrumb {
    path: PathBuf,
    label: String,
    x: f32,
    left: f64,
}

/// Where a folder just arrived at starts out scrolled: at `landing`, how it was left, unless the
/// file selected in it (`focus`, from the top) would be out of view.
fn landing_offset(landing: f32, focus: Option<egui::Rangef>, content: f32, view: f32) -> f32 {
    let end = (content - view).max(0.0);
    let at = landing.clamp(0.0, end);
    match focus {
        Some(row) if row.min < at || row.max > at + view => (row.center() - view / 2.0).clamp(0.0, end),
        _ => at,
    }
}

/// From one floating pill at the bottom of the listing to the next one above it.
const PILL_STEP: f32 = 36.0;

/// Seconds a folder that was left takes to fade out of the path bar.
const CRUMB_FADE: f64 = 0.18;

/// Width of context menus; wide enough for a label next to its shortcut.
const MENU_WIDTH: f32 = 264.0;

/// Content width below which the sidebar is hidden.
const SIDEBAR_BREAKPOINT: f32 = 680.0;
/// Narrowest the path pill may get before header buttons start to drop out.
const TITLE_MIN: f32 = 110.0;
/// The address pill stops growing here and detaches from the controls beside it.
const TITLE_MAX: f32 = 720.0;
/// Room between the header's last control and the window's close button.
const CLOSE_GAP: f32 = 10.0;
/// Outer gutter shared by the sidebar, header, list and status bar so their edges line up.
const PAGE_MARGIN: i8 = 10;
/// Side margin of the header row: puts the round end buttons' icons on the sidebar's icon column.
const HEADER_MARGIN: i8 = PAGE_MARGIN + HEADER_INSET as i8;
const HEADER_INSET: f32 = material::INSET_ICON - material::CONTROL_HEIGHT / 2.0;
/// Where a row's icon starts inside its rounded background; the status bar text lines up with it.
const CONTENT_INSET: i8 = 16;
/// Space between the navigation buttons and the address pill, and between it and the right buttons.
const TITLE_GAP: f32 = 8.0;
/// Space between a header button and the menu or popup that hangs from it.
const POPUP_GAP: f32 = 6.0;
/// Breadcrumb buttons sit as far from the pill's left end as from its top and bottom, so the
/// first icon and label land on the sidebar's icon and label columns.
const CRUMB_HEIGHT: f32 = 26.0;
const CRUMB_INSET: f32 = (material::CONTROL_HEIGHT - CRUMB_HEIGHT) / 2.0;
const CRUMB_ICON_STEP: f32 = material::INSET_LABEL - material::INSET_ICON + 8.0;

impl eframe::App for SkiApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }

    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        // egui-winit's clipboard shortcuts are off (main.rs): the shortcuts become clipboard events
        // here, a paste carrying the system clipboard's text. This runs for every window, Settings
        // and the pickers too
        for event in &mut raw_input.events {
            let egui::Event::Key { key, pressed: true, modifiers, .. } = *event else { continue };
            let command = modifiers.command_only();
            *event = if key == egui::Key::Paste || (command && key == egui::Key::V) || (modifiers.shift_only() && key == egui::Key::Insert) {
                egui::Event::Paste(self.system_text().unwrap_or_default().replace("\r\n", "\n"))
            } else if key == egui::Key::Copy || (command && key == egui::Key::C) {
                egui::Event::Copy
            } else if key == egui::Key::Cut || (command && key == egui::Key::X) {
                egui::Event::Cut
            } else {
                continue;
            };
        }
        if std::mem::take(&mut self.release_pointer) {
            // Far off, so the release cannot count as a click
            let pos = egui::pos2(-10_000.0, -10_000.0);
            raw_input.events.push(egui::Event::PointerMoved(pos));
            raw_input.events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
            raw_input.events.push(egui::Event::PointerGone);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.resume_search(&ctx);
        if let Some(rx) = &self.admin_launch {
            match rx.try_recv() {
                Ok(err) => {
                    self.admin_launch = None;
                    self.set_toast(err.to_string());
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.admin_launch = None,
                Err(std::sync::mpsc::TryRecvError::Empty) => ctx.request_repaint_after(std::time::Duration::from_millis(300)),
            }
        }
        if let Some(dir) = self.pending_open.take() {
            self.dialog = None;
            self.navigate_to(dir);
        }
        material::track_input_mode(&ctx, self.dialog.is_some() || self.menu.is_some() || self.jobs_popover);
        let escape_is_taken = self.dialog.is_some() || self.menu.is_some() || self.jobs_popover || self.picker.is_some() || self.glyph_picker.is_some() || self.color_picker.is_some()
            || self.show_settings || self.capturing_key || self.is_editing_path || !self.search_query.is_empty() || !self.selection.is_empty();
        self.glyph_picker_escape(&ctx);
        self.color_picker_escape(&ctx);
        self.handle_keyboard_inputs(&ctx);
        self.chooser_escape(&ctx, escape_is_taken);
        self.sync_selection(false);
        self.poll_jobs();
        if self.poll_reload() {
            ctx.request_repaint_after(std::time::Duration::from_millis(30));
        }
        self.poll_watch(&ctx);
        self.poll_drives(&ctx);
        self.poll_network(&ctx);
        self.poll_updates(&ctx);
        self.drop_zones.clear();
        self.poll_config_files(&ctx);
        self.close_with_side_windows(&ctx);
        self.sync_settings(&ctx);
        let shown_px = match self.view_mode {
            ViewMode::Grid => self.settings.grid_size.picture_size(),
            ViewMode::List => 32.0,
        };
        self.thumbs.want_pixels(shown_px * ctx.pixels_per_point());
        self.thumbs.poll(&ctx);
        if self.plugins.poll() {
            ctx.request_repaint();
        }
        if self.plugins.busy() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        for message in self.plugins.messages() {
            self.set_toast(message);
        }
        for reaction in self.plugins.reactions() {
            self.apply_reaction(&ctx, reaction);
        }
        self.open_plugin_dialog();
        self.tick_folder_sizes(&ctx);

        let was_running = self.search.is_running();
        let found = self.search.poll();
        if !self.search_query.trim().is_empty() {
            let mut changed = false;
            if !found.is_empty() {
                let shown: HashSet<PathBuf> = self.items.iter().map(|i| i.path.clone()).collect();
                for item in found {
                    self.search_unconfirmed.remove(&item.path);
                    if !shown.contains(&item.path) {
                        self.items.push(item);
                        changed = true;
                    }
                }
            }
            if was_running && !self.search.is_running() && !self.search_unconfirmed.is_empty() {
                let gone = std::mem::take(&mut self.search_unconfirmed);
                self.edit_listing(|items| items.retain(|i| !gone.contains(&i.path)));
            } else if changed {
                self.resort_items();
            }
        }

        // A dialog keeps the title the app asking for a file gave it
        let title = self.chooser.as_ref().and_then(|c| c.spec.title.clone()).unwrap_or_else(|| format!("{} — Ski", self.location_name()));
        if title != self.window_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.window_title = title;
        }

        if let Some(toast) = &mut self.status_toast {
            let lifetime = if toast.action.is_some() { 7.0 } else { 3.0 };
            if !toast.leaving && toast.since.elapsed().as_secs_f32() > lifetime {
                toast.leaving = true;
            }
        }

        let window_width = ui.available_width();
        let sidebar_visible = self.settings.show_sidebar && (window_width >= SIDEBAR_BREAKPOINT);
        let sidebar_t = material::animate_for(ui.ctx(), egui::Id::unique("sidebar_panel_anim"), sidebar_visible, material::GLIDE);

        if sidebar_t > 0.001 {
            let theme = self.theme;
            chrome::sidebar(ui, "sidebar_places", chrome::SIDEBAR_WIDTH * sidebar_t, &theme, |ui| {
                ui.set_opacity(sidebar_t);
                self.render_sidebar(ui);
            });
        }

        let theme = self.theme;
        chrome::header(ui, "top_navigation", &theme, |ui| self.render_top_bar(ui, sidebar_visible));
        self.render_tab_bar(ui);

        self.render_chooser_bar(ui);

        let central = chrome::content(ui, &theme, |ui| {
            let background = ui.interact(ui.max_rect(), ui.make_persistent_id("list_background"), egui::Sense::click_and_drag());
            if background.secondary_clicked() && self.search_query.trim().is_empty() && !self.in_recent()
                && let Some(pos) = background.interact_pointer_pos() {
                    self.open_menu(ui.ctx(), pos, MenuTarget::Folder);
                }
            if background.clicked() && self.drag_select.is_none() && !self.selection.is_empty() {
                self.selection.clear();
                self.selected_index = None;
                self.anchor = None;
                self.last_cursor = None;
            }

            let pinch = ui.input(|i| i.zoom_delta());
            if pinch != 1.0 && ui.rect_contains_pointer(ui.max_rect()) {
                self.zoom_accum += pinch.ln();
                if self.zoom_accum.abs() >= 0.12 {
                    let delta = if self.zoom_accum > 0.0 { 1 } else { -1 };
                    self.zoom_accum = 0.0;
                    self.zoom_icons(delta);
                }
            }

            let show_filter_bar = !self.search_query.trim().is_empty() || self.type_filter != TypeFilter::All;
            material::collapsible(ui, "filter_bar_collapse", show_filter_bar, |ui| {
                self.render_filter_bar(ui);
            });

            if self.settings.swipe_navigation && self.chooser.is_none() {
                let (scroll, now) = ui.input(|i| (i.smooth_scroll_delta, i.time));
                // Over the listing, below the filter bar, and not while files are being dragged or selected
                let over = ui.rect_contains_pointer(ui.available_rect_before_wrap()) && self.dnd.is_none() && self.drag_select.is_none();
                match self.swipe.feed(if over { scroll } else { egui::Vec2::ZERO }, now) {
                    Some(Swipe::Back) => self.go_back(),
                    Some(Swipe::Forward) => self.go_forward(),
                    None => {}
                }
            }

            if let Some(err) = &self.error_message {
                material::empty_state(ui, &self.theme, icons::INFO, tr("This folder can't be opened"), Some(err));
            } else if self.items.is_empty() {
                // An empty folder draws no listing, which is what sets the area that takes drops
                self.dnd_view = ui.available_rect_before_wrap();
                let (icon, title, hint) = if self.loading {
                    (icons::FOLDER, tr("Loading…"), None)
                } else if !self.search_query.trim().is_empty() {
                    if self.search.is_running() {
                        (icons::SEARCH, tr("Searching…"), None)
                    } else {
                        (icons::SEARCH_OFF, tr("No results"), Some(if self.type_filter == TypeFilter::All { tr("Try a different name") } else { tr("Try a different name or file type") }))
                    }
                } else if self.in_bookmarks() {
                    (icons::HEART, tr("No bookmarks yet"), Some(tr("Mark files and folders with a heart to find them here")))
                } else if self.in_recent() {
                    (icons::RECENT, tr("Nothing recent yet"), Some(tr("Files you open show up here")))
                } else if self.in_trash() {
                    (icons::TRASH, tr("The trash is empty"), Some(tr("Deleted files end up here")))
                } else if self.type_filter != TypeFilter::All {
                    (icons::SEARCH_OFF, tr("Nothing matches"), Some(tr("Try another file type in the view options")))
                } else {
                    (icons::FOLDER, tr("This folder is empty"), Some(tr("Right-click to create a file or folder")))
                };
                material::empty_state(ui, &self.theme, icon, title, hint);
            } else {
                match self.view_mode {
                    ViewMode::List => self.render_list_view(ui),
                    ViewMode::Grid => self.render_grid_view(ui),
                }
            }
        });
        self.render_selection_pill(&ctx, central.response.rect);

        // Menus, dialogs and popovers stay solid however see-through the window is
        let window_theme = std::mem::replace(&mut self.theme, self.popup_theme);
        self.render_settings(&ctx);
        self.render_jobs_popover(&ctx);
        self.render_menu(&ctx);
        self.render_dialog(&ctx);
        self.render_toast(&ctx);
        self.render_glyph_picker(&ctx);
        self.render_color_picker(&ctx);
        self.theme = window_theme;
        self.render_picker(&ctx);
        self.render_settings_window(&ctx);
        self.render_drop_overlay(&ctx);
        self.update_system_dnd(&ctx);
        if let Some(x11) = &mut self.x11_dnd
            && x11.poll()
        {
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        }
        self.update_item_drag(&ctx);
        Self::window_resize_edges(&ctx);
        self.copy_text_out(&ctx);
    }
}

impl SkiApp {
    /// Sends the text copied this frame in the window of `ctx` to the system clipboard, since
    /// egui's own clipboard is left out of the build (see wayland_dnd.rs).
    fn copy_text_out(&mut self, ctx: &egui::Context) {
        let copied: Vec<String> = ctx.output_mut(|o| {
            let mut copied = Vec::new();
            o.commands.retain_mut(|command| match command {
                egui::OutputCommand::CopyText(text) => {
                    copied.push(std::mem::take(text));
                    false
                }
                _ => true,
            });
            copied
        });
        if let Some(text) = copied.into_iter().last() {
            if !self.wl_dnd.as_mut().is_some_and(|wl| wl.set_text(text.clone())) {
                crate::clipboard::set_text(text);
            }
        }
    }

    fn system_text(&mut self) -> Option<String> {
        match &mut self.wl_dnd {
            Some(wl) => wl.text(),
            None => crate::clipboard::get_text(),
        }
    }
}

impl SkiApp {
    /// The window has no frame of its own, so its outer few pixels resize it, like Nautilus's.
    fn window_resize_edges(ctx: &egui::Context) {
        use egui::viewport::ResizeDirection as D;
        const EDGE: f32 = 5.0;
        let (viewport, pos, pressed, screen) = ctx.input(|i| (i.viewport().clone(), i.pointer.hover_pos(), i.pointer.primary_pressed(), i.content_rect()));
        if viewport.maximized == Some(true) || viewport.fullscreen == Some(true) {
            return;
        }
        // The edges are a band inside the window; a drag carried over other windows (x11_dnd.rs)
        // still reports the pointer out there
        let Some(pos) = pos.filter(|p| screen.contains(*p)) else { return };
        let (west, east) = (pos.x < screen.left() + EDGE, pos.x > screen.right() - EDGE);
        let (north, south) = (pos.y < screen.top() + EDGE, pos.y > screen.bottom() - EDGE);
        let (dir, cursor) = match (north, south, west, east) {
            (true, _, true, _) => (D::NorthWest, egui::CursorIcon::ResizeNwSe),
            (true, _, _, true) => (D::NorthEast, egui::CursorIcon::ResizeNeSw),
            (_, true, true, _) => (D::SouthWest, egui::CursorIcon::ResizeNeSw),
            (_, true, _, true) => (D::SouthEast, egui::CursorIcon::ResizeNwSe),
            (true, ..) => (D::North, egui::CursorIcon::ResizeVertical),
            (_, true, ..) => (D::South, egui::CursorIcon::ResizeVertical),
            (_, _, true, _) => (D::West, egui::CursorIcon::ResizeHorizontal),
            (_, _, _, true) => (D::East, egui::CursorIcon::ResizeHorizontal),
            _ => return,
        };
        ctx.set_cursor_icon(cursor);
        if pressed {
            ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(dir));
        }
    }

    /// One fixed-height row: every control is `CONTROL_HEIGHT` tall and centered on the same axis.
    fn render_top_bar(&mut self, ui: &mut egui::Ui, sidebar_visible: bool) {
        let gap = 6.0;

        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), CONTROL_HEIGHT),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                // Every gap is spelled out below, so nothing depends on the layout's own spacing
                ui.spacing_mut().item_spacing.x = 0.0;

                // Controls leave one by one as the window narrows, like in Nautilus: the view button first,
                // then search, then back / forward. The path and the main menu stay.
                let nav_w = 2.0 * CONTROL_HEIGHT + TITLE_GAP;
                let button_w = CONTROL_HEIGHT + gap;
                let (mut show_view, mut show_search_btn, mut show_nav) = (true, !sidebar_visible, true);
                let needed = |view: bool, search: bool, nav: bool| {
                    let menu = if sidebar_visible { 0.0 } else { button_w };
                    TITLE_MIN + TITLE_GAP + menu + if view { material::SPLIT_BUTTON_W + gap } else { 0.0 } + if search { button_w } else { 0.0 } + if nav { nav_w } else { 0.0 }
                };
                let room = ui.available_width();
                if needed(show_view, show_search_btn, show_nav) > room {
                    show_view = false;
                }
                if needed(show_view, show_search_btn, show_nav) > room {
                    show_search_btn = false;
                }
                if needed(show_view, show_search_btn, show_nav) > room {
                    show_nav = false;
                }

                if show_nav {
                    let (back, forward) = material::nav_pair(ui, &self.theme, !self.back_history.is_empty(), !self.forward_history.is_empty());
                    if back.clicked() {
                        self.go_back();
                    }
                    if forward.clicked() {
                        self.go_forward();
                    }
                    // The address pill breathes: a wider gap on both sides than between the icon buttons
                    ui.add_space(TITLE_GAP);
                }

                // Search lives in the sidebar; without a sidebar it becomes a header button.
                let show_jobs = !self.engine.jobs.is_empty();
                let jobs_w = if show_jobs { button_w } else { 0.0 };
                let right_w = CLOSE_GAP + 24.0 + jobs_w + if sidebar_visible { 0.0 } else { button_w } + if show_search_btn { button_w } else { 0.0 } + if show_view { material::SPLIT_BUTTON_W } else { 0.0 };
                // The pill fills the room between the controls while the window is small; once that room
                // exceeds TITLE_MAX it stops growing and stays centered, apart from the controls on both sides
                let left_x = ui.cursor().left();
                let right_limit = ui.max_rect().right() - right_w - TITLE_GAP;
                let room = (right_limit - left_x).max(40.0);
                let title_width = room.min(TITLE_MAX);
                let pill_left = (ui.max_rect().center().x - title_width / 2.0).clamp(left_x, left_x + room - title_width);
                ui.add_space(pill_left - left_x);

                let (title_rect, title_resp) =
                    ui.allocate_exact_size(egui::vec2(title_width, CONTROL_HEIGHT), egui::Sense::click_and_drag());
                // The window has no title bar of its own, so the header carries it: drag to move, double-click to maximize
                if title_resp.drag_started_by(egui::PointerButton::Primary) {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
                }
                // The path stops growing at TITLE_MAX; the buttons gather at the right edge beside the window button
                ui.add_space(TITLE_GAP + (ui.available_width() - TITLE_GAP - right_w).max(0.0));

                let editing_top_pill = self.show_search || self.is_editing_path;
                let pill_hover = material::animate(ui.ctx(), title_resp.id.with("hover"), !editing_top_pill && title_resp.hovered());
                let pill_edit = material::animate(ui.ctx(), egui::Id::unique("top_pill_edit"), editing_top_pill);
                let pill_fill = material::lerp_color(
                    material::lerp_color(self.theme.mantle, self.theme.surface0, pill_hover * 0.5),
                    self.theme.surface0,
                    pill_edit,
                );
                let pill_radius = if self.show_search { egui::CornerRadius::same(material::radius_md()) } else { material::pill(title_rect) };
                ui.painter().rect_filled(material::snap(ui.painter(), title_rect), pill_radius, pill_fill);

                let mode = (self.show_search, self.is_editing_path);
                let come = material::animate_enter(ui.ctx(), egui::Id::unique("top_pill_mode").with(mode), material::GLIDE).min(1.0);
                let rise = egui::vec2(0.0, (1.0 - come) * if editing_top_pill { 8.0 } else { -8.0 });
                material::displaced(ui, rise, title_rect.center(), 1.0, come, |ui| {
                    if self.show_search {
                        self.render_search_field(ui, title_rect);
                    } else if self.is_editing_path {
                        self.render_path_field(ui, title_rect);
                    } else {
                        self.render_title(ui, title_rect, &title_resp);
                    }
                });

                if show_search_btn {
                    let icon = if self.show_search { icons::CLOSE } else { icons::SEARCH };
                    if icon_button(ui, "btn_search", icon, &self.theme, true, tr("Search (/)")).clicked() {
                        if self.show_search {
                            self.close_search();
                        } else {
                            self.show_search = true;
                            self.focus_search = true;
                            self.is_editing_path = false;
                        }
                    }
                    ui.add_space(gap);
                }
                if !sidebar_visible {
                    let menu = icon_button(ui, "btn_main_menu", icons::MENU, &self.theme, true, tr("Main menu"));
                    self.main_button_rect = menu.rect;
                    if menu.clicked() {
                        self.toggle_main_menu(ui.ctx());
                    }
                    ui.add_space(gap);
                }

                if show_jobs {
                    self.jobs_button(ui);
                    ui.add_space(gap);
                }
                if show_view {
                    // Like Nautilus: the button switches the view at once and shows the one it switches to;
                    // the small arrow beside it opens the rest of the view options.
                    let view_icon = match self.view_mode {
                        ViewMode::List => icons::GRID_VIEW,
                        ViewMode::Grid => icons::VIEW_LIST,
                    };
                    let switch_tip = match self.view_mode {
                        ViewMode::List => tr("Grid view"),
                        ViewMode::Grid => tr("List view"),
                    };
                    let (switch, more) = material::split_icon_button(ui, "btn_view_switch", view_icon, icons::CHEVRON_DOWN, &self.theme, switch_tip, tr("View options"));
                    self.settings_button_rect = switch.rect.union(more.rect);
                    let filter_dot_t = material::animate(ui.ctx(), egui::Id::unique("view_filter_dot"), self.type_filter != TypeFilter::All);
                    if filter_dot_t > 0.01 {
                        let dot = egui::pos2(more.rect.right() - 6.0, more.rect.top() + 7.0);
                        ui.painter().circle_filled(dot, 4.0 * filter_dot_t, self.theme.mauve.gamma_multiply(filter_dot_t));
                    }
                    if switch.clicked() {
                        self.view_mode = if self.view_mode == ViewMode::List { ViewMode::Grid } else { ViewMode::List };
                    }
                    if more.clicked() {
                        self.show_settings = !self.show_settings;
                    }
                }
                ui.add_space(CLOSE_GAP);
                // Small and round like Nautilus's: the header's own buttons are bigger than a window button should be
                let close_size = material::CLOSE_BUTTON;
                if material::filled_icon_button(ui, "btn_close_window", icons::CLOSE, &self.theme, close_size, tr("Close"), None).clicked() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            },
        );
    }

    fn render_search_field(&mut self, ui: &mut egui::Ui, rect: egui::Rect) {
        material::paint_icon(
            ui.painter(),
            egui::pos2(rect.left() + material::INSET_ICON, rect.center().y),
            icons::SEARCH,
            material::ICON_MD,
            self.theme.subtext1,
        );
        let edit_rect = egui::Rect::from_min_max(
            egui::pos2(rect.left() + material::INSET_LABEL, rect.top()),
            egui::pos2(rect.right() - 40.0, rect.bottom()),
        );
        let clear_rect = egui::Rect::from_center_size(egui::pos2(rect.right() - 20.0, rect.center().y), egui::vec2(26.0, 26.0));
        let clear_id = ui.make_persistent_id("search_clear");
        let clear = ui.interact(clear_rect, clear_id, egui::Sense::click());
        let fx = material::fx(ui, clear_id, &clear, true, &material::FxSpec::ICON);
        let r = material::scaled(clear_rect, fx.scale);
        material::paint_fill(ui.painter(), r, material::pill(r), material::row_layer(&self.theme, &fx), &fx);
        material::paint_icon(
            ui.painter(),
            clear_rect.center(),
            icons::CLOSE,
            material::ICON_XS,
            material::lerp_color(self.theme.subtext1, self.theme.text, fx.hover.max(fx.press)),
        );
        if clear.clicked() {
            self.close_search();
            return;
        }
        let resp = material::put_over(
            ui,
            edit_rect,
            egui::TextEdit::singleline(&mut self.search_query)
                .frame(egui::Frame::NONE)
                .align(egui::Align2::LEFT_CENTER)
                .font(egui::FontId::proportional(material::FONT_BODY))
                .hint_text(tr("Search files")),
        );
        if self.focus_search {
            resp.request_focus();
            self.focus_search = false;
        }
        if resp.changed() {
            let ctx = ui.ctx().clone();
            self.on_query_changed(&ctx);
        }
    }

    fn render_path_field(&mut self, ui: &mut egui::Ui, rect: egui::Rect) {
        let edit_rect = egui::Rect::from_min_max(
            egui::pos2(rect.left() + 16.0, rect.top()),
            egui::pos2(rect.right() - 12.0, rect.bottom()),
        );
        // Taken before the field sees them: Tab would move focus and the arrows would move the cursor
        let mut accepted = None;
        if !self.path_suggestions.is_empty() {
            let (tab, down, up) = ui.input_mut(|i| {
                let none = egui::Modifiers::NONE;
                (i.consume_key(none, egui::Key::Tab), i.consume_key(none, egui::Key::ArrowDown), i.consume_key(none, egui::Key::ArrowUp))
            });
            let n = self.path_suggestions.len();
            if down {
                self.path_suggestion_sel = Some(self.path_suggestion_sel.map_or(0, |i| (i + 1) % n));
            } else if up {
                self.path_suggestion_sel = Some(self.path_suggestion_sel.map_or(n - 1, |i| (i + n - 1) % n));
            } else if tab {
                accepted = match self.path_suggestion_sel {
                    Some(i) => Some(format!("{}/", self.path_suggestions[i])),
                    None => crate::fs::complete::extend(&self.path_input, &self.path_suggestions),
                };
            }
        }
        let builder = egui::UiBuilder::new().max_rect(edit_rect).layout(egui::Layout::centered_and_justified(egui::Direction::TopDown));
        let output = egui::TextEdit::singleline(&mut self.path_input)
            .frame(egui::Frame::NONE)
            .align(egui::Align2::LEFT_CENTER)
            .font(egui::FontId::proportional(material::FONT_BODY))
            .hint_text(tr("Type a path and press Enter"))
            .show(&mut ui.new_child(builder));
        let resp = output.response.clone();
        if let Some(clicked) = self.path_suggestion_popup(ui.ctx(), rect) {
            accepted = Some(format!("{clicked}/"));
        }
        if let Some(text) = accepted {
            self.path_input = text;
            self.path_suggestion_sel = None;
            if let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), resp.id) {
                let end = egui::text::CCursor::new(self.path_input.chars().count());
                state.cursor.set_char_range(Some(egui::text::CCursorRange::one(end)));
                state.store(ui.ctx(), resp.id);
            }
            resp.request_focus();
        }
        if self.path_suggestions_for != self.path_input {
            self.path_suggestions_for.clone_from(&self.path_input);
            self.path_suggestions = network::completions(&self.path_input).unwrap_or_else(|| crate::fs::complete::dir_completions(&self.path_input));
            // Nothing left to complete once the typed folder is the only match
            if self.path_suggestions.len() == 1 && self.path_suggestions[0] == self.path_input {
                self.path_suggestions.clear();
            }
            self.path_suggestion_sel = None;
        }
        // What Tab would fill in, shown faintly after the cursor
        let at_end = output.cursor_range.is_some_and(|c| c.is_empty() && c.primary.index.0 == self.path_input.chars().count());
        let completion = match self.path_suggestion_sel {
            Some(i) => self.path_suggestions.get(i).map(|s| format!("{s}/")),
            None => crate::fs::complete::extend(&self.path_input, &self.path_suggestions),
        };
        if let Some(rest) = completion.filter(|_| at_end && resp.has_focus()).and_then(|c| {
            let rest: String = c.chars().skip(self.path_input.chars().count()).collect();
            (c.to_lowercase().starts_with(&self.path_input.to_lowercase()) && !rest.is_empty()).then_some(rest)
        }) {
            let pos = output.galley_pos + egui::vec2(output.galley.rect.right(), 0.0);
            ui.painter().with_clip_rect(edit_rect).text(
                pos,
                egui::Align2::LEFT_TOP,
                rest,
                egui::FontId::proportional(material::FONT_BODY),
                self.theme.surface2,
            );
        }
        if !resp.has_focus() && !resp.lost_focus() {
            resp.request_focus();
        }
        // The whole path is selected when editing starts, so typing replaces it
        if !self.path_field_open {
            self.path_field_open = true;
            if let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), resp.id) {
                let end = self.path_input.chars().count();
                state.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(end))));
                state.store(ui.ctx(), resp.id);
            }
        }
        if resp.lost_focus() {
            let on_popup = self.path_popup_rect.zip(ui.input(|i| i.pointer.interact_pos())).is_some_and(|(r, p)| r.contains(p));
            if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                let target = match self.path_suggestion_sel {
                    Some(i) => PathBuf::from(crate::fs::complete::expand_tilde(&self.path_suggestions[i])),
                    None => PathBuf::from(crate::fs::complete::expand_tilde(&self.path_input)),
                };
                self.is_editing_path = false;
                self.navigate_to(target);
            } else if !on_popup {
                self.is_editing_path = false;
            }
        }
        if !self.is_editing_path {
            self.path_suggestions.clear();
            self.path_suggestions_for.clear();
            self.path_suggestion_sel = None;
            self.path_popup_rect = None;
        }
    }

    /// The list of folders under the path field; returns the one clicked.
    fn path_suggestion_popup(&mut self, ctx: &egui::Context, field: egui::Rect) -> Option<String> {
        if self.path_suggestions.is_empty() {
            self.path_popup_rect = None;
            return None;
        }
        let theme = self.popup_theme;
        let mut clicked = None;
        let area = egui::Area::new(egui::Id::unique("path_suggestions"))
            .order(egui::Order::Foreground)
            .fixed_pos(egui::pos2(field.left(), field.bottom() + 8.0))
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(theme.surface1)
                    .corner_radius(egui::CornerRadius::same(material::radius_md()))
                    .shadow(ctx.global_style().visuals.popup_shadow)
                    .inner_margin(egui::Margin::symmetric(6, 6))
                    .show(ui, |ui| {
                        ui.set_width(field.width() - 12.0);
                        egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                            for (i, full) in self.path_suggestions.iter().enumerate() {
                                let name = full.rsplit('/').next().unwrap_or(full);
                                let selected = self.path_suggestion_sel == Some(i);
                                let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 28.0), egui::Sense::click());
                                let lit = material::animate_for(ui.ctx(), resp.id.with("lit"), selected || resp.hovered(), material::ANIM_FAST);
                                ui.painter().rect_filled(rect, egui::CornerRadius::same(material::radius_md()), theme.surface2.gamma_multiply(lit));
                                if selected {
                                    resp.scroll_to_me(None);
                                }
                                ui.painter().text(
                                    rect.left_center() + egui::vec2(10.0, 0.0),
                                    egui::Align2::LEFT_CENTER,
                                    name,
                                    egui::FontId::proportional(material::FONT_BODY),
                                    theme.text,
                                );
                                if resp.clicked() {
                                    clicked = Some(full.clone());
                                }
                            }
                        });
                    });
            });
        material::popout(ctx, area.response.layer_id, area.response.rect.center_top(), 0.94, true);
        self.path_popup_rect = Some(area.response.rect);
        clicked
    }

    fn render_title(&mut self, ui: &mut egui::Ui, rect: egui::Rect, field: &egui::Response) {
        self.path_field_open = false;
        let theme = self.theme;
        let cy = rect.center().y;

        let searching = !self.search_query.trim().is_empty();
        if searching || self.in_recent() {
            let (icon, text) = if searching {
                (icons::SEARCH, trf("Results for “{}”", &[&self.search_query.trim()]))
            } else if self.in_bookmarks() {
                (icons::HEART, tr("Bookmarks").to_owned())
            } else {
                (icons::RECENT, tr("Recent").to_owned())
            };
            material::paint_icon(ui.painter(), egui::pos2(rect.left() + material::INSET_ICON, cy), icon, material::ICON_MD, theme.subtext1);
            let mut job = egui::text::LayoutJob::simple_singleline(text, egui::FontId::proportional(material::FONT_SUBTITLE), theme.text);
            job.wrap = egui::text::TextWrapping::truncate_at_width((rect.width() - material::INSET_LABEL - 16.0).max(10.0));
            let galley = ui.painter().layout_job(job);
            ui.painter().galley(egui::pos2(rect.left() + material::INSET_LABEL, cy - galley.size().y / 2.0), galley, theme.text);
            return;
        }

        // Breadcrumbs: every folder on the way is a button; leading ones fold into an ellipsis when short on room
        let mut crumbs = self.crumbs();
        let font = egui::FontId::proportional(material::FONT_SUBTITLE);
        let measure = |ui: &egui::Ui, c: &Crumb| {
            let text_w = ui.painter().layout_no_wrap(c.label.clone(), font.clone(), theme.text).size().x;
            text_w + if c.icon.is_some() { CRUMB_ICON_STEP } else { 0.0 } + 20.0
        };
        let mut widths: Vec<f32> = crumbs.iter().map(|c| measure(ui, c)).collect();
        let (sep, avail) = (20.0, rect.width() - 2.0 * CRUMB_INSET);
        let total = |w: &[f32], folded: bool| w.iter().sum::<f32>() + sep * w.len().saturating_sub(1) as f32 + if folded { 32.0 + sep } else { 0.0 };
        let mut folded_to: Option<std::path::PathBuf> = None;
        while crumbs.len() > 1 && total(&widths, folded_to.is_some()) > avail {
            let gone = crumbs.remove(0);
            widths.remove(0);
            folded_to = Some(gone.path);
        }
        if let Some(last) = widths.last_mut() {
            *last = last.min(avail - if folded_to.is_some() { 32.0 + sep } else { 0.0 }).max(24.0);
        }

        let mut x = rect.left() + CRUMB_INSET;
        let mut go: Option<std::path::PathBuf> = None;
        let mut edit = false;
        let crumb_button = |ui: &mut egui::Ui, id: egui::Id, cell: egui::Rect, current: bool| {
            let resp = ui.interact(cell, id, egui::Sense::click());
            let fx = material::fx(ui, id, &resp, true, &material::FxSpec::CLICK);
            let r = material::scaled(cell, fx.scale);
            material::paint_fill(ui.painter(), r, material::pill(r), material::row_layer(&theme, &fx), &fx);
            let current = material::animate(ui.ctx(), id.with("current"), current);
            (resp, material::lerp_color(theme.subtext1, theme.text, current.max(fx.hover).max(fx.press)))
        };
        let chevron = |ui: &egui::Ui, x: f32| {
            material::paint_icon(ui.painter(), egui::pos2(x + sep / 2.0, cy), icons::CHEVRON_RIGHT, material::ICON_XS, theme.with_alpha(theme.subtext1, 140));
        };

        if let Some(target) = folded_to {
            let cell = egui::Rect::from_min_size(egui::pos2(x, cy - CRUMB_HEIGHT / 2.0), egui::vec2(32.0, CRUMB_HEIGHT));
            let (resp, color) = crumb_button(ui, ui.make_persistent_id("crumb_fold"), cell, false);
            ui.painter().text(cell.center(), egui::Align2::CENTER_CENTER, "…", font.clone(), color);
            if resp.clicked() {
                go = Some(target);
            }
            x += 32.0 + sep;
        }
        let last = crumbs.len().saturating_sub(1);
        let mut crumb_zones = Vec::new();
        let mut shown = Vec::new();
        let tx_of = |cell: egui::Rect| cell.left() + 10.0;
        let painted_folded = x > rect.left() + CRUMB_INSET;
        for (i, (crumb, w)) in crumbs.iter().zip(&widths).enumerate() {
            // A folder just entered joins the path from the left
            let come = material::animate_enter(ui.ctx(), egui::Id::unique("crumb_enter").with(&crumb.path), material::GLIDE).min(1.0);
            let opacity = ui.opacity();
            ui.set_opacity(opacity * come);
            let slide = egui::vec2((come - 1.0) * 14.0, 0.0);
            if i > 0 || painted_folded {
                chevron(ui, x - sep + slide.x);
            }
            let cell = egui::Rect::from_min_size(egui::pos2(x, cy - CRUMB_HEIGHT / 2.0), egui::vec2(*w, CRUMB_HEIGHT));
            let (resp, color) = crumb_button(ui, ui.make_persistent_id(("crumb", &crumb.path)), cell, i == last);
            shown.push(ShownCrumb { path: crumb.path.clone(), label: crumb.label.clone(), x: tx_of(cell), left: 0.0 });
            crumb_zones.push(dnd::DropZone { rect: cell, dest: crumb.path.clone() });
            let mut tx = tx_of(cell);
            if let Some(icon) = crumb.icon {
                material::paint_icon(ui.painter(), egui::pos2(tx + 8.0 + slide.x, cy), icon, material::ICON_MD, color);
                tx += CRUMB_ICON_STEP;
            }
            let mut job = egui::text::LayoutJob::simple_singleline(crumb.label.clone(), font.clone(), color);
            job.wrap = egui::text::TextWrapping::truncate_at_width((cell.right() - 10.0 - tx).max(10.0));
            let galley = ui.painter().layout_job(job);
            ui.painter().galley(egui::pos2(tx, cy - galley.size().y / 2.0) + slide, galley, color);
            ui.set_opacity(opacity);
            if resp.clicked() {
                if i == last { edit = true } else { go = Some(crumb.path.clone()) }
            }
            x += w + sep;
        }

        // Folders just left go the way they came
        let now = ui.input(|i| i.time);
        for mut crumb in std::mem::replace(&mut self.crumbs_shown, shown) {
            if crumb.path != self.current_path && crumb.path.starts_with(&self.current_path) && material::animations_enabled() {
                crumb.left = now;
                self.crumbs_leaving.push(crumb);
            }
        }
        self.crumbs_leaving.retain(|c| c.x > x && now - c.left < CRUMB_FADE);
        for crumb in &self.crumbs_leaving {
            let left = 1.0 - ((now - crumb.left) / CRUMB_FADE) as f32;
            let at = crumb.x - (1.0 - left) * 10.0;
            let color = theme.text.gamma_multiply(left * left);
            material::paint_icon(ui.painter(), egui::pos2(at - 10.0 - sep / 2.0, cy), icons::CHEVRON_RIGHT, material::ICON_XS, theme.with_alpha(theme.subtext1, (140.0 * left * left) as u8));
            let galley = material::truncated(ui, &crumb.label, material::FONT_SUBTITLE, color, (rect.right() - 16.0 - at).max(10.0));
            ui.painter().galley(egui::pos2(at, cy - galley.size().y / 2.0), galley, color);
            ui.ctx().request_repaint();
        }

        self.drop_zones.extend(crumb_zones);
        if let Some(path) = go {
            self.navigate_to(path);
        } else if edit || field.clicked() {
            self.is_editing_path = true;
            self.path_input = Self::path_text(&self.current_path);
        }
    }

    /// File-type chips above the results: they narrow a search, a folder or the recent files.
    fn render_filter_bar(&mut self, ui: &mut egui::Ui) {
        let theme = self.theme;
        let mut picked = None;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
            ui.add_space(HEADER_INSET);
            for filter in TypeFilter::ALL {
                if chip(ui, ("bar_type", filter.label()), None, filter.label(), &theme, self.type_filter == filter).clicked() {
                    picked = Some(filter);
                }
            }
        });
        let mut options_changed = false;
        if !self.search_query.trim().is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                ui.add_space(HEADER_INSET);
                for (scope, label) in [(SearchScope::ThisFolder, tr("This folder")), (SearchScope::Everywhere, tr("Everywhere"))] {
                    if chip(ui, ("bar_scope", label), None, label, &theme, self.settings.search_scope == scope).clicked() && self.settings.search_scope != scope {
                        self.settings.search_scope = scope;
                        options_changed = true;
                    }
                }
                if chip(ui, "bar_case", None, tr("Match case"), &theme, self.settings.search_case).clicked() {
                    self.settings.search_case = !self.settings.search_case;
                    options_changed = true;
                }
                if chip(ui, "bar_contents", None, tr("File contents"), &theme, self.settings.search_contents).clicked() {
                    self.settings.search_contents = !self.settings.search_contents;
                    options_changed = true;
                }
            });
        }
        ui.add_space(2.0);
        if options_changed && picked.is_none() {
            let ctx = ui.ctx().clone();
            self.on_query_changed(&ctx);
        }
        if let Some(filter) = picked {
            self.type_filter = filter;
            if self.search_query.trim().is_empty() {
                self.reread_items();
            } else {
                let ctx = ui.ctx().clone();
                self.on_query_changed(&ctx);
            }
        }
    }

    /// The folders leading to the current one, starting at Home, the trash or the root.
    fn crumbs(&self) -> Vec<Crumb> {
        let canon = |p: PathBuf| p.canonicalize().unwrap_or(p);
        let path = &self.current_path;
        let trash_root = trash::files_dir().map(canon);
        let home = dirs::home_dir().map(canon);
        let server = network::mount_of(path).map(|m| (if m.is_device() { icons::CELLPHONE } else { icons::SERVER_NETWORK }, self.server_label(&m), m.local));
        let (root, icon, name) = if let Some(t) = trash_root.filter(|t| path.starts_with(t)) {
            (t, icons::TRASH, tr("Trash").to_owned())
        } else if let Some((icon, name, local)) = server {
            // A server starts its own trail, named after it rather than after the folder it is mounted in
            (local, icon, name)
        } else if let Some(h) = home.filter(|h| path.starts_with(h)) {
            (h, icons::HOME, tr("Home").to_owned())
        } else {
            (PathBuf::from("/"), icons::STORAGE, tr("Computer").to_owned())
        };
        let mut crumbs = vec![Crumb { icon: Some(icon), label: name, path: root.clone() }];
        let mut acc = root.clone();
        if let Ok(rel) = path.strip_prefix(&root) {
            for part in rel.components() {
                acc.push(part);
                crumbs.push(Crumb { icon: None, label: part.as_os_str().to_string_lossy().into_owned(), path: acc.clone() });
            }
        }
        crumbs
    }

    fn render_sidebar(&mut self, ui: &mut egui::Ui) {
        self.render_sidebar_search(ui);
        // The search row is followed by the usual item spacing, which counts towards the 8px
        ui.add_space(8.0 - ui.spacing().item_spacing.y);

        let browsing = self.search_query.trim().is_empty();
        let mut destination: Option<PathBuf> = None;
        let mut new_tab_at: Option<PathBuf> = None;
        let mut mount: Option<(String, String)> = None;
        let mut zones: Vec<dnd::DropZone> = Vec::new();
        let mut open_pinned: Option<PathBuf> = None;
        let mut reorder: Option<(usize, usize)> = None;
        let mut eject: Option<(String, String, PathBuf)> = None;
        let mut menu_at: Option<(egui::Pos2, MenuTarget)> = None;
        let plugin_rows = self.plugins.sidebar();
        let mut plugin_click: Option<(&'static str, String)> = None;
        let mut plugin_edit: Option<(&'static str, String)> = None;
        let mut net_events = Vec::new();
        let editing = self.sidebar_editing;
        let mut place_shown: Option<(SidebarPlace, bool)> = None;
        let mut done_editing = false;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            let mut first = true;
            // Sections: Main, user folders, pinned folders, devices; a divider sits between them
            for section in 0..4 {
                let places: Vec<(usize, &Place)> = match section {
                    0 => self.places.iter().enumerate().filter(|(_, p)| p.group == PlaceGroup::Main && self.place_listed(p)).collect(),
                    1 => self.places.iter().enumerate().filter(|(_, p)| p.group == PlaceGroup::Folders && self.place_listed(p)).collect(),
                    3 => self.places.iter().enumerate().filter(|(_, p)| p.group == PlaceGroup::Devices && self.place_listed(p)).collect(),
                    _ => Vec::new(),
                };
                if section == 2 && self.pins.is_empty() || section != 2 && places.is_empty() {
                    continue;
                }
                if !first {
                    material::divider(ui, &self.theme);
                }
                first = false;

                if section == 2 {
                    let mut rects = Vec::with_capacity(self.pins.len());
                    for (idx, pin) in self.pins.iter().enumerate() {
                        // A pinned folder on a server that is not connected is still a folder: opening it connects
                        let is_dir = pin.is_dir() || network::is_remote(pin) && network::is_disconnected(pin);
                        let selected = browsing && is_dir && self.current_path == *pin;
                        let name = pin.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| pin.display().to_string());
                        let own = crate::fs::places::folder_glyph(pin).map(String::from);
                        let icon = match &own {
                            Some(glyph) if is_dir => glyph.as_str(),
                            _ if is_dir => icons::FOLDER,
                            _ => FileItem::from_path(pin).map_or(icons::FILE, |i| i.file_type.icon()),
                        };
                        let tint = is_dir.then(|| crate::fs::places::folder_color(pin)).flatten().map(|[r, g, b]| egui::Color32::from_rgb(r, g, b));
                        // Dragged to another place in the list, the others make way
                        let at = material::animate_value(ui.ctx(), egui::Id::unique("pin_place").with(pin), idx as f32, material::GLIDE);
                        let way = egui::vec2(0.0, (at - idx as f32) * (material::ENTRY_HEIGHT + ui.spacing().item_spacing.y));
                        let resp = material::displaced(ui, way, egui::Pos2::ZERO, 1.0, 1.0, |ui| material::nav_item_tinted(ui, ("pin", pin), icon, tint, &name, &self.theme, selected));
                        rects.push(resp.rect);
                        if is_dir {
                            zones.push(dnd::DropZone { rect: resp.rect, dest: pin.clone() });
                        }
                        if resp.clicked() {
                            if is_dir { destination = Some(pin.clone()) } else { open_pinned = Some(pin.clone()) }
                        }
                        if resp.middle_clicked() && is_dir {
                            new_tab_at = Some(pin.clone());
                        }
                        if resp.dragged() {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                            if let Some(p) = resp.interact_pointer_pos()
                                && let Some(over) = self.pin_rects.iter().position(|r| p.y >= r.top() && p.y < r.bottom())
                                && over != idx {
                                    reorder = Some((idx, over));
                                }
                        }
                        if resp.secondary_clicked()
                            && let Some(pos) = resp.interact_pointer_pos() {
                                menu_at = Some((pos, MenuTarget::Pin(pin.clone())));
                            }
                    }
                    self.pin_rects = rects;
                    continue;
                }
                for (idx, place) in places {
                    let here = match place.kind {
                        PlaceKind::Recent => self.in_recent() && !self.in_bookmarks(),
                        PlaceKind::Bookmarks => self.in_bookmarks(),
                        PlaceKind::Folder => place.drive.as_ref().is_none_or(|d| d.mounted) && self.current_path == place.path,
                    };
                    // Removable drives keep room for the eject button, and built-in places for their tick box
                    // while the hidden ones are shown, so the name does not run under it
                    let ticking = editing && place.builtin.is_some();
                    let reserve = if ticking || place.drive.as_ref().is_some_and(|d| d.mounted && d.removable) { material::NAV_TRAILING } else { 0.0 };
                    let hidden = place.builtin.is_some_and(|b| !self.place_shown(b));
                    // A glyph or accent color chosen for the folder applies to the place's icon too
                    let own = crate::fs::places::folder_glyph(&place.path).map(String::from);
                    let place_icon = own.as_deref().unwrap_or(place.icon);
                    let place_tint = (place.kind == PlaceKind::Folder).then(|| crate::fs::places::folder_color(&place.path)).flatten().map(|[r, g, b]| egui::Color32::from_rgb(r, g, b));
                    // Mounted drives and the computer's own disk show how full they are
                    let shows_space = place.drive.as_ref().map_or(place.builtin == Some(SidebarPlace::Computer), |d| d.mounted);
                    let space = shows_space.then(|| drives_ui::space_hint(&self.drive_state.spaces, &place.path, self.settings.decimal_units)).flatten();
                    let resp = ui
                        .scope(|ui| {
                            if hidden {
                                ui.multiply_opacity(0.45);
                            }
                            let usage = space.as_ref().map(|(used, _)| *used);
                            material::nav_item_usage(ui, ("place", idx), place_icon, place_tint, &tr_dyn(&place.name), &self.theme, browsing && here, reserve, usage)
                        })
                        .inner;
                    let resp = match space {
                        Some((_, words)) => resp.on_hover_text(words),
                        None => resp,
                    };
                    if ticking && let Some(builtin) = place.builtin {
                        let tick = egui::Rect::from_center_size(egui::pos2(resp.rect.right() - 22.0, resp.rect.center().y), egui::Vec2::splat(30.0));
                        let ticked = ui.scope_builder(egui::UiBuilder::new().max_rect(tick), |ui| material::checkbox(ui, ("place_tick", builtin), !hidden, true, &self.theme)).inner;
                        if ticked.on_hover_text(if hidden { tr("Show in sidebar") } else { tr("Hide from sidebar") }).clicked() {
                            place_shown = Some((builtin, hidden));
                            continue;
                        }
                    }
                    if place.kind == PlaceKind::Folder && place.drive.as_ref().is_none_or(|d| d.mounted) {
                        zones.push(dnd::DropZone { rect: resp.rect, dest: place.path.clone() });
                    }
                    if let Some(drive) = &place.drive {
                        let busy = self.drive_state.busy.contains(&drive.dev);
                        if busy {
                            ui.ctx().request_repaint();
                        }
                        if drive.mounted && drive.removable && !busy
                            && drives_ui::row_button(ui, resp.rect, resp.hovered(), ("eject", idx), icons::EJECT, tr("Eject"), &self.theme) {
                            eject = Some((drive.dev.clone(), place.name.clone(), place.path.clone()));
                            continue;
                        }
                        if resp.clicked() {
                            if drive.mounted {
                                destination = Some(place.path.clone());
                            } else if !busy {
                                mount = Some((drive.dev.clone(), place.name.clone()));
                            }
                        }
                        if resp.middle_clicked() && drive.mounted {
                            new_tab_at = Some(place.path.clone());
                        }
                        if resp.secondary_clicked()
                            && let Some(pos) = resp.interact_pointer_pos() {
                                menu_at = Some((pos, MenuTarget::Drive(drive.clone(), place.name.clone(), place.path.clone())));
                            }
                        continue;
                    }
                    if resp.clicked() {
                        destination = Some(place.path.clone());
                    }
                    if resp.middle_clicked() && place.kind == PlaceKind::Folder {
                        new_tab_at = Some(place.path.clone());
                    }
                    if resp.secondary_clicked()
                        && let Some(pos) = resp.interact_pointer_pos() {
                            menu_at = Some((pos, match place.builtin {
                                Some(SidebarPlace::Trash) => MenuTarget::TrashPlace(place.path.clone()),
                                Some(view @ (SidebarPlace::Recent | SidebarPlace::Bookmarks)) => MenuTarget::View(view, place.path.clone()),
                                builtin => MenuTarget::Place(place.path.clone(), builtin),
                            }));
                        }
                }
            }
            // Servers, after the drives
            if self.network_listed() {
                if !first {
                    material::divider(ui, &self.theme);
                }
                net_events = self.network_sidebar(ui, browsing, &mut zones);
            }
            if !plugin_rows.is_empty() {
                material::divider(ui, &self.theme);
                for (plugin, entry) in &plugin_rows {
                    let selected = self.search_query.trim() == entry.id;
                    let reserve = if entry.button.is_some() { material::NAV_TRAILING } else { 0.0 };
                    let resp = material::nav_item_with(ui, ("plugin_row", plugin, &entry.id), entry.icon, &entry.label, &self.theme, selected, reserve);
                    if let Some((icon, tip)) = entry.button
                        && drives_ui::row_button(ui, resp.rect, resp.hovered(), ("plugin_edit", plugin, &entry.id), icon, tip, &self.theme)
                    {
                        plugin_edit = Some((plugin, entry.id.clone()));
                    } else if resp.clicked() {
                        plugin_click = Some((plugin, entry.id.clone()));
                    }
                }
            }
            if editing {
                ui.add_space(8.0);
                ui.vertical_centered(|ui| {
                    done_editing = material::button(ui, "sidebar_done", Some(icons::CHECK), tr("Done"), &self.theme, material::ButtonKind::Tonal, true).clicked();
                });
            }
            // The rest of the column answers a right click with the sidebar's own menu
            let rest = (ui.clip_rect().bottom() - ui.cursor().top()).max(0.0);
            let blank = ui.allocate_response(egui::vec2(ui.available_width(), rest), egui::Sense::click());
            if blank.secondary_clicked()
                && let Some(pos) = blank.interact_pointer_pos() {
                    menu_at = Some((pos, MenuTarget::Sidebar));
                }
        });
        if let Some((place, shown)) = place_shown {
            self.show_place(place, shown, false);
        }
        if done_editing {
            self.sidebar_editing = false;
        }
        if let Some((plugin, id)) = plugin_edit {
            self.plugins.sidebar_edit(plugin, &id);
        }
        if let Some((plugin, id)) = plugin_click {
            let reaction = self.plugins.sidebar_click(plugin, &id);
            self.apply_reaction(ui.ctx(), reaction);
        }

        self.drop_zones.extend(zones);
        self.apply_network_events(ui.ctx(), net_events);
        if let Some((from, to)) = reorder
            && from < self.pins.len()
            && to < self.pins.len()
        {
            let pin = self.pins.remove(from);
            self.pins.insert(to, pin);
            Place::save_pins(&self.pins);
        }
        if let Some(path) = open_pinned {
            self.open_file(&path);
        }
        if let Some((pos, target)) = menu_at {
            self.open_menu(ui.ctx(), pos, target);
        }
        if let Some(dest) = destination {
            self.close_search();
            self.navigate_to(dest);
        }
        if let Some(path) = new_tab_at {
            self.new_tab(path);
        }
        if let Some((dev, name)) = mount {
            self.mount_drive(ui.ctx(), dev, name, true);
        }
        if let Some((dev, name, path)) = eject {
            self.unmount_drive(ui.ctx(), dev, name, path, true);
        }
    }

    /// Search button (the field itself lives in the header) with the main menu button at the right.
    fn render_sidebar_search(&mut self, ui: &mut egui::Ui) {
        let (row, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), CONTROL_HEIGHT), egui::Sense::hover());
        // Both buttons sit the same 8px from the sidebar's edges, as far from the top as the window button is from the right
        let edge = 8.0 - PAGE_MARGIN as f32;
        let menu_rect = egui::Rect::from_min_size(egui::pos2(row.right() - edge - CONTROL_HEIGHT, row.top()), egui::vec2(CONTROL_HEIGHT, CONTROL_HEIGHT));
        let menu = ui.scope_builder(egui::UiBuilder::new().max_rect(menu_rect), |ui| {
            icon_button(ui, "sidebar_main_menu", icons::MENU, &self.theme, true, tr("Main menu"))
        });
        self.main_button_rect = menu.inner.rect;
        if menu.inner.clicked() {
            self.toggle_main_menu(ui.ctx());
        }

        let search_rect = egui::Rect::from_min_size(egui::pos2(row.left() + edge, row.top()), egui::vec2(CONTROL_HEIGHT, CONTROL_HEIGHT));
        let button = ui.scope_builder(egui::UiBuilder::new().max_rect(search_rect), |ui| {
            icon_button(ui, "sidebar_search_btn", icons::SEARCH, &self.theme, true, tr("Search (/)"))
        });
        if button.inner.clicked() {
            if self.show_search {
                self.close_search();
            } else {
                self.show_search = true;
                self.focus_search = true;
                self.is_editing_path = false;
            }
        }
    }

    fn open_item(&mut self, item: FileItem) {
        if self.chooser.is_some() && !item.is_dir {
            self.chooser_activate(&item);
            return;
        }
        if item.is_dir {
            if self.settings.open_in_new_window && self.chooser.is_none() {
                let started = crate::instance::exe()
                    .and_then(|exe| std::process::Command::new(exe).arg(&item.path).spawn());
                if let Err(err) = started {
                    self.set_toast(trf("Could not open a new window: {}", &[&err]));
                }
            } else {
                self.navigate_to(item.path);
            }
        } else {
            // The program takes a moment to show up, so the file itself answers first
            self.motion.pulse(&item.path);
            self.open_file(&item.path);
        }
    }

    fn path_hint(&self, item: &FileItem) -> Option<String> {
        if !self.is_mixed_listing() {
            return None;
        }
        let parent = item.path.parent()?;
        let home = dirs::home_dir();
        Some(match home.as_ref().and_then(|h| parent.strip_prefix(h).ok()) {
            Some(rel) if rel.as_os_str().is_empty() => "~".to_owned(),
            Some(rel) => format!("~/{}", rel.display()),
            None => parent.display().to_string(),
        })
    }

    /// Which listing is on show, so its motion can tell a new one from a change to the same.
    fn listing_place(&self) -> listing_motion::Place {
        (self.tabs[self.active_tab].id, self.current_path.clone(), !self.search_query.trim().is_empty())
    }

    /// The tint of the selected file while it follows the keyboard from one file to the next.
    /// Returns whether it stands in for the file's own.
    fn paint_gliding_tint(&self, ui: &egui::Ui, motion: &mut listing_motion::ListingMotion, slot_of: impl Fn(usize) -> egui::Rect) -> bool {
        let one = self.selected_index.filter(|i| self.selection.len() == 1 && self.selection.contains(i));
        let tint = motion.gliding(ui.ctx(), one.map(|i| (i, slot_of(i))));
        if let Some(rect) = tint {
            ui.painter().rect_filled(rect, egui::CornerRadius::same(material::radius_md()), self.theme.tint(material::ALPHA_SEL_BG));
        }
        tint.is_some()
    }

    fn render_list_view(&mut self, ui: &mut egui::Ui) {
        let mut opened: Option<FileItem> = None;
        let should_scroll = std::mem::take(&mut self.scroll_to_selected);
        let landing = self.landing.take();
        let place = self.listing_place();
        let mut motion = std::mem::take(&mut self.motion);
        let row_height = material::animate_value(ui.ctx(), egui::Id::unique("list_row_height"), self.settings.density.row_height(), material::DRIFT);
        let show_thumbs = self.settings.show_thumbnails;

        if !self.in_recent()
            && let Some(key) = material::list_header(ui, &self.theme, &self.columns, &mut self.settings.column_widths, self.sort_by, self.sort_order) {
                if key == self.sort_by {
                    self.sort_order = if self.sort_order == SortOrder::Ascending { SortOrder::Descending } else { SortOrder::Ascending };
                } else {
                    self.sort_by = key;
                    // Dates read newest-first; everything else starts A to Z / small to large
                    self.sort_order = if matches!(key, SortBy::Modified | SortBy::Created | SortBy::Accessed) { SortOrder::Descending } else { SortOrder::Ascending };
                }
                self.apply_sort();
            }

        let cut: &[PathBuf] = match &self.clipboard {
            Some((paths, true)) => paths,
            _ => &[],
        };
        let mut clicked: Option<(usize, egui::Modifiers)> = None;
        let mut new_tab_at: Option<PathBuf> = None;
        let mut menu_at: Option<(egui::Pos2, MenuTarget)> = None;
        let mut item_rects: Vec<(usize, egui::Rect)> = Vec::with_capacity(self.items.len());
        let mut scroll_delta = 0.0;
        let tab_scroll_id = ("files_scroll", self.tabs[self.active_tab].id);
        let mut scroll = egui::ScrollArea::vertical().id_salt(tab_scroll_id).auto_shrink([false, false]);
        let step = row_height + 1.0;
        let pill_room = self.pill_room();
        let focus = self.selected_index.map(|i| egui::Rangef::new(i as f32 * step, i as f32 * step + row_height + pill_room));
        if let Some(landing) = landing {
            // The scroll area still goes by the length of the last folder, and would spring back to its end
            egui::scroll_area::State::default().store(ui.ctx(), ui.make_persistent_id(egui::IdSalt::new(tab_scroll_id)));
            scroll = scroll.vertical_scroll_offset(landing_offset(landing, focus, self.items.len() as f32 * step - 1.0 + pill_room, ui.available_height()));
        }
        let scroll_out = scroll.show(ui, |ui| {
            let gap = 1.0;
            let width = ui.available_width();
            // The whole column is taken at once and every row sits at a position computed from its index,
            // so rows out of view cost nothing: a big folder no longer walks the layout once per row each frame
            let total = (self.items.len() as f32 * (row_height + gap) - gap).max(0.0);
            let (_, area) = ui.allocate_space(egui::vec2(width, total + pill_room));
            let clip = ui.clip_rect();
            item_rects.extend((0..self.items.len()).map(|idx| {
                (idx, egui::Rect::from_min_size(egui::pos2(area.left(), area.top() + idx as f32 * (row_height + gap)), egui::vec2(width, row_height)))
            }));
            let first = (((clip.top() - area.top()) / (row_height + gap)).floor().max(0.0) as usize).min(self.items.len());
            let last = (((clip.bottom() - area.top()) / (row_height + gap)).ceil().max(0.0) as usize).min(self.items.len());
            let slot_of = |idx: usize| item_rects[idx].1;
            motion.begin(ui.ctx(), place, (ViewMode::List, 1, egui::Vec2::ZERO), area.min, &self.items, slot_of);
            let carried = self.paint_gliding_tint(ui, &mut motion, slot_of);
            for (item, slot, pose) in motion.leaving() {
                let mut ghost = ui.new_child(egui::UiBuilder::new().max_rect(slot).id_salt(("gone", &item.path)).disabled());
                let thumb = thumb_for(&self.thumbs, &self.folder_icons, item, show_thumbs);
                material::displaced(&mut ghost, pose.offset, slot.center(), 1.0, pose.alpha, |ui| {
                    file_row(ui, 0, item, &self.theme, false, false, false, false, thumb, None, &self.columns, &self.settings.column_widths, slot.height())
                });
            }
            // A selected row the view must scroll to is built even out of view, so it can ask for the scroll
            let wanted: Vec<usize> = if should_scroll { self.selection.iter().copied().filter(|i| !(first..last).contains(i) && *i < self.items.len()).collect() } else { Vec::new() };
            for idx in (first..last).chain(wanted) {
                let item = &self.items[idx];
                let slot = item_rects[idx].1;
                let selected = self.selection.contains(&idx);
                let is_cut = cut.contains(&item.path);
                let hint = self.path_hint(item);
                let thumb = thumb_for(&self.thumbs, &self.folder_icons, item, show_thumbs);
                let icon = slot.left_center() + egui::vec2(material::ROW_ICON_X, 0.0);
                let pose = motion.pose(item, idx, slot, icon, idx.saturating_sub(first));
                // Rows keep their size: on something this wide, growing would push the columns sideways
                let resp = material::displaced(ui, pose.offset, icon, 1.0, pose.alpha, |ui| {
                    let resp = ui
                        .scope_builder(egui::UiBuilder::new().max_rect(slot), |ui| {
                            file_row(ui, idx, item, &self.theme, selected, !carried, is_cut, should_scroll, thumb, hint.as_deref(), &self.columns, &self.settings.column_widths, row_height)
                        })
                        .inner;
                    plugin_ui::paint_marks(ui, &self.theme, &self.plugins.marks(item), egui::pos2(resp.rect.left() + 38.0, resp.rect.center().y + 9.0), egui::pos2(resp.rect.left() + 13.0, resp.rect.center().y + 12.0));
                    resp
                });
                let resp = item_tooltip(resp, item, &self.popup_theme, thumb);
                let mods = ui.input(|i| i.modifiers);
                if resp.clicked() {
                    if self.settings.single_click_open && !mods.command && !mods.shift {
                        opened = Some(item.clone());
                    } else {
                        clicked = Some((idx, mods));
                    }
                } else if resp.secondary_clicked() && !selected {
                    clicked = Some((idx, egui::Modifiers::NONE));
                }
                if resp.double_clicked() {
                    opened = Some(item.clone());
                }
                if resp.middle_clicked() && item.is_dir {
                    new_tab_at = Some(item.path.clone());
                }
                if resp.secondary_clicked()
                    && let Some(pos) = resp.interact_pointer_pos() {
                        menu_at = Some((pos, MenuTarget::Item(item.clone())));
                    }
            }
            if let Some(drag) = &self.drag_select
                && drag.active
            {
                scroll_delta = Self::drag_auto_scroll(ui, ui.clip_rect(), drag.current_screen.y);
            }
        });

        motion.end(ui.ctx());
        self.motion = motion;
        self.scrolled = scroll_out.state.clamped_offset().y;
        self.visible_rows = folder_sizes::visible_rows(&item_rects, scroll_out.inner_rect);
        self.prioritize_previews();
        let drag_consumed = self.handle_drag_select(ui, scroll_out.inner_rect, scroll_out.state.clamped_offset().y, scroll_delta, &item_rects);
        self.last_item_rects = item_rects;

        if !drag_consumed {
            if let Some((idx, modifiers)) = clicked {
                self.click_select(idx, modifiers);
            }
            if let Some(item) = opened {
                self.open_item(item);
            }
        }
        if let Some((pos, target)) = menu_at {
            self.open_menu(ui.ctx(), pos, target);
        }
        if let Some(path) = new_tab_at {
            self.new_tab(path);
        }
    }

    fn render_grid_view(&mut self, ui: &mut egui::Ui) {
        let mut opened: Option<FileItem> = None;
        let should_scroll = std::mem::take(&mut self.scroll_to_selected);
        let landing = self.landing.take();
        let place = self.listing_place();
        let mut motion = std::mem::take(&mut self.motion);
        // Cells follow the setting at once, and `motion` carries the tiles over: animating the cells
        // themselves would reflow every tile on every frame
        let (cell_w, cell_h) = self.settings.grid_size.cell_size();
        let cell = egui::vec2(cell_w, cell_h);
        let grid_size = self.settings.grid_size;
        let grid_lines = self.settings.grid_name_lines as usize;
        let show_thumbs = self.settings.show_thumbnails;

        let cut: &[PathBuf] = match &self.clipboard {
            Some((paths, true)) => paths,
            _ => &[],
        };
        let mut clicked: Option<(usize, egui::Modifiers)> = None;
        let mut new_tab_at: Option<PathBuf> = None;
        let mut menu_at: Option<(egui::Pos2, MenuTarget)> = None;
        let mut item_rects: Vec<(usize, egui::Rect)> = Vec::with_capacity(self.items.len());
        let mut scroll_delta = 0.0;
        let tab_scroll_id = ("files_scroll", self.tabs[self.active_tab].id);
        let mut scroll = egui::ScrollArea::vertical().id_salt(tab_scroll_id).auto_shrink([false, false]);
        let spacing = 4.0;
        let cols_in = |width: f32| ((width + spacing) / (cell.x + spacing)).floor().max(1.0) as usize;
        let cols = cols_in(ui.available_width());
        let step = cell.y + spacing;
        let pill_room = self.pill_room();
        let focus = self.selected_index.map(|i| (i / cols) as f32 * step).map(|top| egui::Rangef::new(top, top + cell.y + pill_room));
        if let Some(landing) = landing {
            // The scroll area still goes by the length of the last folder, and would spring back to its end
            egui::scroll_area::State::default().store(ui.ctx(), ui.make_persistent_id(egui::IdSalt::new(tab_scroll_id)));
            scroll = scroll.vertical_scroll_offset(landing_offset(landing, focus, self.items.len().div_ceil(cols) as f32 * step + pill_room, ui.available_height()));
        }
        let scroll_out = scroll.show(ui, |ui| {
            let cols = cols_in(ui.available_width());
            // Leftover width is shared between the columns, so the grid fills the view like Nautilus does
            let gap = ((ui.available_width() - cols as f32 * cell.x) / cols as f32).max(spacing);
            // Every tile sits at a position computed from its row and column, never from its neighbours
            let rows = self.items.len().div_ceil(cols);
            let (_, area) = ui.allocate_space(egui::vec2(ui.available_width(), rows as f32 * (cell.y + spacing) + pill_room));
            let clip = ui.clip_rect();
            let slot_of = |idx: usize| {
                let (row, col) = (idx / cols, idx % cols);
                let origin = egui::pos2(area.left() + gap / 2.0 + col as f32 * (cell.x + gap), area.top() + row as f32 * (cell.y + spacing));
                egui::Rect::from_min_size(origin, cell)
            };
            motion.begin(ui.ctx(), place, (ViewMode::Grid, cols, cell), area.min, &self.items, slot_of);
            let carried = self.paint_gliding_tint(ui, &mut motion, slot_of);
            for (item, slot, pose) in motion.leaving() {
                let mut ghost = ui.new_child(egui::UiBuilder::new().max_rect(slot).id_salt(("gone", &item.path)).disabled());
                let thumb = thumb_for(&self.thumbs, &self.folder_icons, item, show_thumbs);
                material::displaced(&mut ghost, pose.offset, slot.center(), pose.scale, pose.alpha, |ui| {
                    file_tile(ui, 0, item, &self.theme, false, false, false, false, thumb, grid_size, grid_lines)
                });
            }
            let first_row = ((clip.top() - area.top()) / (cell.y + spacing)).max(0.0) as usize;

            for (row_idx, row) in self.items.chunks(cols).enumerate() {
                for (col_idx, item) in row.iter().enumerate() {
                    let idx = row_idx * cols + col_idx;
                    let slot = slot_of(idx);
                    let selected = self.selection.contains(&idx);
                    // Tiles out of view only keep their place; building every tile of a big folder each frame is what made it lag
                    if !slot.intersects(clip) && !(selected && should_scroll) {
                        item_rects.push((idx, slot));
                        continue;
                    }
                    let is_cut = cut.contains(&item.path);
                    let thumb = thumb_for(&self.thumbs, &self.folder_icons, item, show_thumbs);
                    let picture = slot.center_top() + egui::vec2(0.0, 12.0 + grid_size.picture_size() * 0.5);
                    let pose = motion.pose(item, idx, slot, picture, row_idx.saturating_sub(first_row) + col_idx);
                    let resp = material::displaced(ui, pose.offset, picture, pose.scale, pose.alpha, |ui| {
                        let resp = ui
                            .scope_builder(egui::UiBuilder::new().max_rect(slot), |ui| {
                                file_tile(ui, idx, item, &self.theme, selected, !carried, is_cut, should_scroll, thumb, grid_size, grid_lines)
                            })
                            .inner;
                        plugin_ui::paint_marks(ui, &self.theme, &self.plugins.marks(item), egui::pos2(resp.rect.right() - 12.0, resp.rect.top() + 12.0), egui::pos2(resp.rect.left() + 14.0, resp.rect.top() + 12.0));
                        resp
                    });
                    let resp = item_tooltip(resp, item, &self.popup_theme, thumb);
                    item_rects.push((idx, resp.rect));
                    let mods = ui.input(|i| i.modifiers);
                    if resp.clicked() {
                        if self.settings.single_click_open && !mods.command && !mods.shift {
                            opened = Some(item.clone());
                        } else {
                            clicked = Some((idx, mods));
                        }
                    } else if resp.secondary_clicked() && !selected {
                        clicked = Some((idx, egui::Modifiers::NONE));
                    }
                    if resp.double_clicked() {
                        opened = Some(item.clone());
                    }
                    if resp.middle_clicked() && item.is_dir {
                        new_tab_at = Some(item.path.clone());
                    }
                    if resp.secondary_clicked()
                        && let Some(pos) = resp.interact_pointer_pos() {
                            menu_at = Some((pos, MenuTarget::Item(item.clone())));
                        }
                }
        }
            if let Some(drag) = &self.drag_select
                && drag.active
            {
                scroll_delta = Self::drag_auto_scroll(ui, ui.clip_rect(), drag.current_screen.y);
            }
            cols
        });

        self.grid_cols = scroll_out.inner;
        motion.end(ui.ctx());
        self.motion = motion;
        self.scrolled = scroll_out.state.clamped_offset().y;
        self.visible_rows = folder_sizes::visible_rows(&item_rects, scroll_out.inner_rect);
        self.prioritize_previews();
        let drag_consumed = self.handle_drag_select(ui, scroll_out.inner_rect, scroll_out.state.clamped_offset().y, scroll_delta, &item_rects);
        self.last_item_rects = item_rects;

        if !drag_consumed {
            if let Some((idx, modifiers)) = clicked {
                self.click_select(idx, modifiers);
            }
            if let Some(item) = opened {
                self.open_item(item);
            }
        }
        if let Some((pos, target)) = menu_at {
            self.open_menu(ui.ctx(), pos, target);
        }
        if let Some(path) = new_tab_at {
            self.new_tab(path);
        }
    }

    fn drag_auto_scroll(ui: &mut egui::Ui, viewport: egui::Rect, pointer_y: f32) -> f32 {
        let edge_zone = 36.0;
        let dt = ui.input(|i| i.stable_dt).min(0.1);
        let max_speed = 650.0;
        let dy = if pointer_y < viewport.top() + edge_zone {
            let t = ((viewport.top() + edge_zone - pointer_y) / edge_zone).clamp(0.0, 2.5);
            t * max_speed * dt
        } else if pointer_y > viewport.bottom() - edge_zone {
            let t = ((pointer_y - (viewport.bottom() - edge_zone)) / edge_zone).clamp(0.0, 2.5);
            -t * max_speed * dt
        } else {
            0.0
        };
        if dy != 0.0 {
            ui.scroll_with_delta_animation(
                egui::vec2(0.0, dy),
                egui::style::ScrollAnimation::none(),
            );
            ui.ctx().request_repaint();
        }
        dy
    }

    /// Rubber-band drag selection from any point inside the file listing (empty space or item).
    /// Returns `true` when an active drag just finished or is in progress, so single clicks on the
    /// starting item are suppressed.
    fn handle_drag_select(
        &mut self,
        ui: &mut egui::Ui,
        viewport: egui::Rect,
        scroll_y: f32,
        _scroll_delta: f32,
        item_rects: &[(usize, egui::Rect)],
    ) -> bool {
        if self.dialog.is_some() || self.menu.is_some() || self.show_settings {
            self.drag_select = None;
            self.last_rubberband = None;
            self.dnd = None;
            return false;
        }
        self.dnd_view = viewport;

        let (pressed, down, released, pos, mods) = ui.input(|i| {
            (
                i.pointer.button_pressed(egui::PointerButton::Primary),
                i.pointer.button_down(egui::PointerButton::Primary),
                i.pointer.button_released(egui::PointerButton::Primary),
                i.pointer.latest_pos(),
                i.modifiers,
            )
        });

        // Leave room at the right edge so dragging the scrollbar thumb never starts a rubberband
        let interactive_viewport = egui::Rect::from_min_max(
            viewport.min,
            egui::pos2((viewport.right() - 12.0).max(viewport.left()), viewport.bottom()),
        );

        if pressed
            && let Some(p) = pos
            && interactive_viewport.contains(p)
            && !mods.command
            && !mods.shift
            && self.begin_item_drag(ui, p, item_rects)
        {
            self.drag_select = None;
        } else if pressed
            && let Some(p) = pos
            && interactive_viewport.contains(p)
        {
            let base_selection = if mods.command || mods.shift {
                self.selection.clone()
            } else {
                BTreeSet::new()
            };
            self.drag_select = Some(DragSelect {
                start_content: egui::pos2(p.x, p.y + scroll_y),
                current_screen: p,
                base_selection,
                active: false,
            });
        }

        let mut is_active = false;
        let mut was_active = false;

        if let Some(mut drag) = self.drag_select.take() {
            if let Some(p) = pos {
                drag.current_screen = p;
            }

            let start_screen = egui::pos2(drag.start_content.x, drag.start_content.y - scroll_y);
            if !drag.active && drag.current_screen.distance(start_screen) >= 5.0 {
                drag.active = true;
            }

            if drag.active {
                let box_screen = egui::Rect::from_two_pos(start_screen, drag.current_screen);
                let mut next_selection = drag.base_selection.clone();
                let mut first_hit = None;
                let mut last_hit = None;

                for &(idx, rect) in item_rects {
                    if box_screen.intersects(rect) {
                        if first_hit.is_none() {
                            first_hit = Some(idx);
                        }
                        last_hit = Some(idx);
                        if mods.command && drag.base_selection.contains(&idx) {
                            next_selection.remove(&idx);
                        } else {
                            next_selection.insert(idx);
                        }
                    }
                }

                self.selection = next_selection;
                self.selected_index = last_hit.or_else(|| self.selection.iter().next_back().copied());
                self.anchor = first_hit.or(self.selected_index);
                self.last_cursor = self.selected_index;

                let clipped = box_screen.intersect(viewport);
                if clipped.is_positive() {
                    self.last_rubberband = Some(clipped);
                }
            }

            was_active = drag.active;
            // A plain click on empty space (no drag, no modifiers) deselects
            if released && !drag.active && !mods.command && !mods.shift && !self.selection.is_empty() {
                self.selection.clear();
                self.selected_index = None;
                self.anchor = None;
                self.last_cursor = None;
            }
            if down && !released {
                is_active = drag.active;
                self.drag_select = Some(drag);
            }
        }

        let rb_t = material::animate_for(ui.ctx(), egui::Id::unique("rubberband_fade"), is_active, material::ANIM_FAST);
        if rb_t > 0.01
            && let Some(rect) = self.last_rubberband
        {
            let painter = ui.ctx().layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::unique("rubberband_overlay"),
            ));
            material::paint_rubberband_faded(&painter, rect, &self.theme, rb_t);
        } else if !is_active {
            self.last_rubberband = None;
        }

        was_active || self.item_drag_active()
    }

    /// One quiet line under the listing: what is shown or selected, and what waits in the clipboard.
    /// What the selection holds, e.g. "2 folders, 5 files selected · 11.8 GB"; `None` when nothing is selected.
    fn selection_summary(&self) -> Option<String> {
        let selected: Vec<&FileItem> = self.selection.iter().filter_map(|i| self.items.get(*i)).collect();
        if selected.is_empty() {
            return None;
        }
        let folders = selected.iter().filter(|i| i.is_dir).count();
        let files = selected.len() - folders;
        let mut parts = Vec::new();
        if folders > 0 {
            parts.push(trn(folders, "{} folder", "{} folders"));
        }
        if files > 0 {
            parts.push(trn(files, "{} file", "{} files"));
        }
        let mut text = trf("{} selected", &[&parts.join(", ")]);
        let file_bytes: u64 = selected.iter().filter(|i| !i.is_dir).map(|i| i.size).sum();
        let folder_items: Vec<&FileItem> = selected.iter().copied().filter(|i| i.is_dir).collect();
        match self.selection_folder_bytes(&folder_items) {
            Some((folder_bytes, waiting, partial)) if folders > 0 => {
                let total = crate::fs::file_item::format_bytes(file_bytes + folder_bytes);
                let shown = if waiting { "…".to_owned() } else if partial { format!("≥ {total}") } else { total };
                text.push_str(&format!(" · {shown}"));
            }
            _ if files > 0 => text.push_str(&format!(" · {}", crate::fs::file_item::format_bytes(file_bytes))),
            _ => {}
        }
        Some(text)
    }

    /// Room kept free under the last item, so the listing scrolls clear of the pills floating over its
    /// bottom. The one for the selection counts even with nothing selected: a click must not move the end.
    fn pill_room(&self) -> f32 {
        let (left, statuses) = if self.settings.show_status_bar { (1, self.plugins.statuses().len()) } else { (0, 0) };
        match left.max(statuses + usize::from(self.clipboard.is_some())) {
            0 => 0.0,
            pills => pills as f32 * PILL_STEP + 8.0,
        }
    }

    /// Floating pill over the lower left of the listing, there only while something is selected;
    /// a second one on the right while files wait to be pasted. Clicks pass through both.
    fn render_selection_pill(&mut self, ctx: &egui::Context, area: egui::Rect) {
        let theme = self.theme;
        let summary = self.selection_summary().filter(|_| self.settings.show_status_bar);
        let pill = |id: egui::Id, pos: egui::Pos2, align: egui::Align2, icon: Option<&str>, text: &str| {
            let area = egui::Area::new(id)
                .order(egui::Order::Foreground)
                .pivot(align)
                .fixed_pos(pos)
                .interactable(false)
                .show(ctx, |ui| {
                    egui::Frame::new()
                        .fill(theme.surface1)
                        .corner_radius(egui::CornerRadius::same(material::radius_md()))
                        .shadow(ctx.global_style().visuals.popup_shadow)
                        .inner_margin(egui::Margin::symmetric(14, 6))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                if let Some(icon) = icon {
                                    material::inline_icon(ui, icon, material::ICON_XS, theme.subtext1);
                                }
                                ui.label(egui::RichText::new(text).size(material::FONT_CAPTION).color(theme.text));
                            });
                        });
                });
            material::popout(ctx, area.response.layer_id, pos, 0.85, true);
        };
        if let Some(text) = &summary {
            pill(egui::Id::unique("selection_pill_area"), area.left_bottom() + egui::vec2(14.0, -12.0), egui::Align2::LEFT_BOTTOM, None, text);
        }
        // Plugin status (the git branch) sits in the corner; the clipboard pill stacks above it
        let statuses = if self.settings.show_status_bar { self.plugins.statuses() } else { Vec::new() };
        for (i, status) in statuses.iter().enumerate() {
            let pos = area.right_bottom() + egui::vec2(-14.0, -12.0 - PILL_STEP * i as f32);
            pill(egui::Id::unique("plugin_status_area").with(i), pos, egui::Align2::RIGHT_BOTTOM, Some(status.icon), &status.text);
        }
        if let Some((paths, cut)) = &self.clipboard {
            let (label, icon) = if *cut { (trf("{} ready to move", &[&paths.len()]), icons::CUT) } else { (trf("{} ready to copy", &[&paths.len()]), icons::COPY) };
            let lift = PILL_STEP * statuses.len() as f32;
            let lift = material::animate_value(ctx, egui::Id::unique("clipboard_pill_lift"), lift, material::GLIDE);
            pill(egui::Id::unique("clipboard_pill_area"), area.right_bottom() + egui::vec2(-14.0, -12.0 - lift), egui::Align2::RIGHT_BOTTOM, Some(icon), &label);
        }
    }

    /// While files are dragged over the window: a tint and a hint about where they will land.
    fn render_drop_overlay(&self, ctx: &egui::Context) {
        let active = !ctx.input(|i| i.raw.hovered_files.is_empty()) && self.dialog.is_none();
        let t = material::animate(ctx, egui::Id::unique("drop_overlay_anim"), active);
        if t <= 0.0 {
            return;
        }
        let theme = self.theme;
        let screen = ctx.content_rect();
        let target = if self.can_modify_here() { trf("Drop to copy into “{}”", &[&self.location_name()]) } else { tr("Open a regular folder to drop files").to_owned() };
        egui::Area::new(egui::Id::unique("drop_overlay")).order(egui::Order::Foreground).fixed_pos(screen.min).interactable(false).show(ctx, |ui| {
            let (rect, _) = ui.allocate_exact_size(screen.size(), egui::Sense::hover());
            ui.painter().rect_filled(rect, 0, theme.tint((20.0 * t).round() as u8));
            let galley = ui.painter().layout_no_wrap(target, egui::FontId::proportional(material::FONT_SUBTITLE), theme.text.gamma_multiply(t));
            let scale = material::lerp(0.94, 1.0, t);
            let pill = egui::Rect::from_center_size(
                rect.center() + egui::vec2(0.0, (1.0 - t) * 8.0),
                (galley.size() + egui::vec2(48.0, 24.0)) * scale,
            );
            ui.painter().rect_filled(pill, material::pill(pill), theme.surface2.gamma_multiply(t));
            ui.painter().galley(pill.center() - galley.size() / 2.0, galley, theme.text.gamma_multiply(t));
        });
    }

    fn render_toast(&mut self, ctx: &egui::Context) {
        let open = self.status_toast.as_ref().is_some_and(|t| !t.leaving);
        let t = material::animate(ctx, egui::Id::unique("toast_anim"), open);
        let Some(toast) = &self.status_toast else { return };
        if toast.leaving && t <= 0.0 {
            self.status_toast = None;
            return;
        }
        let (message, has_action, since) = (toast.message.clone(), toast.action.is_some(), toast.since);
        let mut act = false;
        let theme = self.theme;
        let area = egui::Area::new(egui::Id::unique("toast"))
            .order(egui::Order::Tooltip)
            .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -40.0 + (1.0 - t) * 14.0))
            .interactable(has_action && !toast.leaving)
            .show(ctx, |ui| {
                ui.set_opacity(t);
                let right = if has_action { 8 } else { 20 };
                egui::Frame::new()
                    .fill(theme.surface2)
                    .corner_radius(egui::CornerRadius::same(material::radius_lg()))
                    .shadow(ctx.global_style().visuals.window_shadow)
                    .inner_margin(egui::Margin { left: 20, right, top: 6, bottom: 6 })
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.set_min_height(material::BUTTON_HEIGHT);
                            ui.label(egui::RichText::new(message).size(material::FONT_BODY).color(theme.text));
                            if has_action {
                                ui.add_space(8.0);
                                act = material::button(ui, "toast_action", None, tr("Undo"), &theme, ButtonKind::Text, true).clicked();
                            }
                        });
                    });
            });
        // One message right after another nods, or the change would go unnoticed
        let shown = egui::Id::unique("toast_shown");
        if ctx.data(|d| d.get_temp::<std::time::Instant>(shown)).is_some_and(|before| before != since) && t > 0.5 {
            material::push(ctx, area.response.layer_id.id.with("popout"), 6.0);
        }
        ctx.data_mut(|d| d.insert_temp(shown, since));
        material::popout(ctx, area.response.layer_id, area.response.rect.center_bottom(), 0.86, open);
        if act
            && let Some(toast) = self.status_toast.as_mut()
            && let Some(action) = toast.action.take() {
                toast.leaving = true;
                match action {
                    ToastAction::Undo => self.undo(),
                    ToastAction::ShowPlace(place) => self.show_place(place, true, false),
                }
            }
        ctx.request_repaint_after(std::time::Duration::from_millis(400));
    }

    fn render_settings(&mut self, ctx: &egui::Context) {
        let t = material::animate(ctx, egui::Id::unique("settings_anim"), self.show_settings);
        if t <= 0.0 {
            return;
        }

        let screen = ctx.content_rect();
        let width = (screen.width() - 24.0).clamp(240.0, 300.0);
        let max_height = (screen.height() - 80.0).max(160.0);
        let mut reload = false;

        // Fades in while growing out of the button; closing plays the same motion backwards.
        let area = egui::Area::new(egui::Id::unique("settings_popup"))
            .order(egui::Order::Foreground)
            // Pinned by its top-right corner at a known width, so the first frame (size not yet
            // measured) lands where the later ones do.
            .pivot(egui::Align2::RIGHT_TOP)
            .fixed_pos(self.settings_button_rect.right_bottom() + egui::vec2(0.0, POPUP_GAP))
            .interactable(self.show_settings)
            .show(ctx, |ui| {
                ui.set_opacity(t);
                egui::Frame::new()
                    .fill(self.theme.mantle)
                    .corner_radius(egui::CornerRadius::same(material::radius_container()))
                    .shadow(ctx.global_style().visuals.window_shadow)
                    .inner_margin(egui::Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_width(width - 20.0);
                        // An Area only offers the height it had last frame, which would pin scrolling content short
                        ui.set_max_height(max_height - 20.0);
                        egui::ScrollArea::vertical().max_height(max_height - 20.0).show(ui, |ui| {
                            reload = self.view_options_contents(ui);
                        });
                    });
            });

        // Click outside closes the popup (the settings button handles its own toggle).
        let rect = area.response.rect;
        material::popout(ctx, area.response.layer_id, rect.right_top(), 0.88, self.show_settings);
        let outside_press = self.show_settings
            && ctx.input(|i| {
                i.pointer.any_pressed()
                    && i.pointer
                        .interact_pos()
                        .is_some_and(|p| !rect.contains(p) && !self.settings_button_rect.contains(p))
            });
        if outside_press {
            self.show_settings = false;
        }
        if reload {
            if self.search_query.trim().is_empty() {
                self.reread_items();
            } else {
                self.on_query_changed(ctx);
            }
        }
    }

    /// Heading of a view options section, lined up with the row labels under it. Returns its rect
    /// so a control can sit at its right end.
    fn section_title(&self, ui: &mut egui::Ui, text: &str) -> egui::Rect {
        ui.add_space(10.0);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), CONTROL_HEIGHT), egui::Sense::hover());
        material::paint_label(ui, rect.left() + 12.0, rect.center().y, text, material::FONT_SECTION, self.theme.subtext1, rect.width() - 24.0 - CONTROL_HEIGHT);
        rect
    }

    fn file_options(&mut self, ui: &mut egui::Ui) -> bool {
        let theme = self.theme;
        // Chips and the view switch sit on the popup itself, not on a card
        let low = theme.lowered();
        let mut reload = false;
        let hidden_hint = crate::keymap::hint(&self.settings.keybinds, crate::keymap::Action::ToggleHidden, self.settings.vim_keys);
        ui.spacing_mut().item_spacing.y = 2.0;

        // View: the layout switch spans the popup, then what shapes the listing
        let glyphs = [icons::VIEW_LIST, icons::GRID_VIEW];
        let selected = usize::from(self.view_mode == ViewMode::Grid);
        let fill = Some(ui.available_width());
        if let Some(i) = material::segmented_sized(ui, "vo_view", &[tr("List view"), tr("Grid view")], selected, &low, None, fill, Some(&glyphs)) {
            self.view_mode = if i == 0 { ViewMode::List } else { ViewMode::Grid };
        }
        ui.add_space(4.0);
        match self.view_mode {
            ViewMode::Grid => {
                let size = self.settings.grid_size;
                let (less, more) = material::stepper_row(ui, "vo_icon_size", tr("Icon size"), &theme, &size.label(), size.can_step(-1), size.can_step(1));
                if less || more {
                    self.settings.grid_size = self.settings.grid_size.step(if more { 1 } else { -1 });
                }
            }
            ViewMode::List => {
                let at = Density::ALL.iter().position(|d| *d == self.settings.density).unwrap_or(1);
                let (less, more) = material::stepper_row(ui, "vo_row_height", tr("Row height"), &theme, self.settings.density.label(), at > 0, at + 1 < Density::ALL.len());
                if less || more {
                    self.settings.density = Density::ALL[if more { at + 1 } else { at - 1 }];
                }
            }
        }
        if material::toggle_row(ui, "vo_hidden", tr("Hidden files"), hidden_hint.as_deref(), &theme, self.show_hidden).clicked() {
            self.show_hidden = !self.show_hidden;
            reload = true;
        }
        let always = self.settings.folder_sizes == crate::settings::FolderSizeMode::Always;
        if material::toggle_row(ui, "vo_folder_sizes", tr("Folder sizes"), None, &theme, always).clicked() {
            if always {
                self.settings.folder_sizes = self.sizes_before_always;
            } else {
                self.sizes_before_always = self.settings.folder_sizes;
                self.settings.folder_sizes = crate::settings::FolderSizeMode::Always;
            }
            self.persist_settings();
        }
        if material::toggle_row(ui, "vo_folders_first", tr("Folders first"), None, &theme, self.folders_first).clicked() {
            self.folders_first = !self.folders_first;
            self.apply_sort();
        }

        // Sort: the fields as chips, the direction as one button beside the heading
        let head = self.section_title(ui, tr("Sort by"));
        let descending = self.sort_order == SortOrder::Descending;
        let order_icon = if descending { icons::SORT_DESC } else { icons::SORT_ASC };
        let button = egui::Rect::from_min_size(egui::pos2(head.right() - CONTROL_HEIGHT - 4.0, head.top()), egui::Vec2::splat(CONTROL_HEIGHT));
        if ui.scope_builder(egui::UiBuilder::new().max_rect(button), |ui| icon_button(ui, "vo_reverse", order_icon, &theme, true, tr("Reverse order"))).inner.clicked() {
            self.sort_order = if descending { SortOrder::Ascending } else { SortOrder::Descending };
            self.apply_sort();
        }
        let fields = [SortBy::Name, SortBy::Size, SortBy::Type, SortBy::Modified, SortBy::Created, SortBy::Accessed, SortBy::Owner, SortBy::Permissions];
        let labels = [tr("Name"), tr("Size"), tr("Type"), tr("Last modified"), tr("Created"), tr("Accessed"), tr("Owner"), tr("Permissions")];
        if let Some(field) = material::chip_rows(ui, "vo_sort", &labels, |i| self.sort_by == fields[i], &low).map(|i| fields[i]) {
            if field != self.sort_by {
                self.sort_by = field;
                self.apply_sort();
            }
        }

        material::collapsible(ui, "vo_list_columns", self.view_mode == ViewMode::List, |ui| {
            self.section_title(ui, tr("Columns"));
            let labels: Vec<&str> = Column::ALL.iter().map(|c| c.label()).collect();
            if let Some(i) = material::chip_rows(ui, "vo_col", &labels, |i| self.columns.contains(&Column::ALL[i]), &low) {
                let column = Column::ALL[i];
                self.columns = Column::ALL
                    .into_iter()
                    .filter(|c| (*c == column) != self.columns.contains(c))
                    .collect();
            }
        });

        self.section_title(ui, tr("File type"));
        let labels: Vec<&str> = TypeFilter::ALL.iter().map(|f| f.label()).collect();
        if let Some(i) = material::chip_rows(ui, "vo_type", &labels, |i| self.type_filter == TypeFilter::ALL[i], &low) {
            self.type_filter = TypeFilter::ALL[i];
            reload = true;
        }
        ui.add_space(4.0);

        reload
    }

    fn view_options_contents(&mut self, ui: &mut egui::Ui) -> bool {
        self.file_options(ui)
    }

    fn shortcuts_contents(&mut self, ui: &mut egui::Ui) -> bool {
        let theme = self.theme;
        let close = material::dialog_header(ui, tr("Keyboard shortcuts"), None, &theme, "sc_close");
        let max_height = (ui.ctx().content_rect().height() - 200.0).clamp(200.0, 540.0);
        egui::ScrollArea::vertical().max_height(max_height).auto_shrink([false, true]).show(ui, |ui| {
            for group in [tr("Navigation"), tr("Files"), tr("View")] {
                material::section_label(ui, group, &theme);
                material::group_card(ui, &theme, |ui| {
                    for action in crate::keymap::Action::ALL {
                        if action.group() != group {
                            continue;
                        }
                        let bindings: Vec<String> = crate::keymap::bindings(&self.settings.keybinds, action)
                            .into_iter()
                            .filter(|b| self.settings.vim_keys || !crate::keymap::is_bare_letter(b))
                            .collect();
                        if bindings.is_empty() {
                            continue;
                        }
                        ui.horizontal(|ui| {
                            ui.set_min_height(material::ENTRY_HEIGHT);
                            ui.add_space(8.0);
                            ui.label(egui::RichText::new(action.label()).size(material::FONT_BODY).color(theme.text));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.add_space(6.0);
                                for binding in bindings.iter().rev() {
                                    material::keycap(ui, &crate::keymap::display(binding), &theme);
                                }
                            });
                        });
                    }
                });
            }
        });
        close
    }
}

/// Context menu, pinning, file creation and the properties dialog.
impl SkiApp {
    fn toggle_pin(&mut self, path: PathBuf) {
        let path = path.canonicalize().unwrap_or(path);
        if let Some(idx) = self.pins.iter().position(|p| *p == path) {
            self.pins.remove(idx);
            self.set_toast(tr("Unpinned from sidebar"));
        } else if self.places.iter().any(|p| p.path == path) {
            self.set_toast(tr("Already in the sidebar"));
            return;
        } else {
            self.pins.push(path);
            self.set_toast(tr("Pinned to sidebar"));
        }
        Place::save_pins(&self.pins);
    }

    fn toggle_bookmark(&mut self, path: PathBuf) {
        if let Some(idx) = self.bookmarks.iter().position(|p| *p == path) {
            self.bookmarks.remove(idx);
            self.set_toast(tr("Removed from bookmarks"));
        } else {
            self.bookmarks.push(path);
            self.set_toast(tr("Added to bookmarks"));
        }
        Place::save_bookmarks(&self.bookmarks);
        if self.in_bookmarks() {
            self.reload_items();
        }
    }

    fn open_properties(&mut self, path: &Path) {
        match Properties::load(path) {
            Some(props) => {
                let scan = props.item.is_dir.then(|| FolderScan::start(path.to_path_buf()));
                self.dialog = Some(Dialog::Properties { props: Box::new(props), scan, tab: 0 });
            }
            None => self.set_toast(tr("Could not read properties")),
        }
    }

    fn open_create_dialog(&mut self, is_dir: bool) {
        if !self.can_modify_here() {
            self.set_toast(tr("Open a regular folder to create files in it"));
            return;
        }
        let templates = if is_dir { Vec::new() } else { templates::load(self.settings.templates_dir.as_deref()) };
        let base = if is_dir { tr("New Folder") } else { templates.first().map_or(tr("Untitled"), |t| t.file_name.as_str()) };
        let name = self.free_name(base);
        self.dialog = Some(Dialog::Create { is_dir, name, error: None, first_frame: true, templates, template: 0, edited: false });
    }

    /// `name` if nothing in the folder has it, otherwise `name 2`, `name 3`… (before the extension).
    fn free_name(&self, name: &str) -> String {
        let (stem, ext) = match name.rfind('.') {
            Some(i) if i > 0 => (&name[..i], &name[i..]),
            _ => (name, ""),
        };
        let mut candidate = name.to_owned();
        let mut n = 2;
        while self.current_path.join(&candidate).symlink_metadata().is_ok() {
            candidate = format!("{stem} {n}{ext}");
            n += 1;
        }
        candidate
    }

    fn create_entry(&mut self, is_dir: bool, name: &str, template: Option<&Template>) -> Result<(), String> {
        let name = name.trim();
        if name.is_empty() || name == "." || name == ".." || name.contains('/') {
            return Err(tr("Enter a valid name").to_owned());
        }
        let path = self.current_path.join(name);
        let result = if is_dir {
            std::fs::create_dir(&path)
        } else if let Some(template) = template {
            templates::create(template, &path)
        } else {
            std::fs::OpenOptions::new().write(true).create_new(true).open(&path).map(|_| ())
        };
        result.map_err(|err| match err.kind() {
            std::io::ErrorKind::AlreadyExists => trf("“{}” already exists", &[&name]),
            _ => err.to_string(),
        })?;

        self.add_listed(&path);
        if let Some(idx) = self.items.iter().position(|i| i.name == name) {
            self.selected_index = Some(idx);
            self.scroll_to_selected = true;
        }
        self.history.record(UndoEntry::new(trf("Creation of {}", &[&name]), vec![Edit::Trash(path)]));
        self.set_toast_action(trf("Created {}", &[&name]), ToastAction::Undo);
        Ok(())
    }

    fn open_rename(&mut self, path: PathBuf) {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        self.dialog = Some(Dialog::Rename { path, name, error: None, first_frame: true });
    }

    /// Rename `path` inside its folder and keep the renamed item selected.
    fn rename_entry(&mut self, path: &Path, new_name: &str) -> Result<(), String> {
        let new_name = new_name.trim();
        if new_name.is_empty() || new_name == "." || new_name == ".." || new_name.contains('/') {
            return Err(tr("Enter a valid name").to_owned());
        }
        if path.file_name().is_some_and(|n| n.to_string_lossy() == new_name) {
            return Ok(());
        }
        let target = path.with_file_name(new_name);
        if target.symlink_metadata().is_ok() {
            return Err(trf("“{}” already exists", &[&new_name]));
        }
        std::fs::rename(path, &target).map_err(|err| err.to_string())?;

        self.retarget_path(path, &target);

        if self.is_mixed_listing() {
            if let Some(idx) = self.items.iter().position(|i| i.path == path)
                && let Some(item) = FileItem::from_path(&target) {
                    self.items[idx] = item;
                }
        } else {
            self.motion.rename(path, &target);
            self.items.retain(|i| i.path != path);
            self.add_listed(&target);
        }
        if let Some(idx) = self.items.iter().position(|i| i.path == target) {
            self.selected_index = Some(idx);
            self.sync_selection(true);
            self.scroll_to_selected = true;
        }
        self.history.record(UndoEntry::new(trf("Renaming of {}", &[&path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()]), vec![Edit::Move { from: target.clone(), to: path.to_path_buf() }]));
        self.set_toast_action(trf("Renamed to “{}”", &[&new_name]), ToastAction::Undo);
        Ok(())
    }

    /// Move to the trash, with an Undo in the toast.
    fn trash_paths(&mut self, paths: Vec<PathBuf>) {
        // Servers have no trash: what is on one is deleted for good, after asking, as Nautilus does
        let (remote, paths): (Vec<PathBuf>, Vec<PathBuf>) = paths.into_iter().partition(|p| network::is_remote(p));
        if !remote.is_empty() {
            self.dialog = Some(Dialog::Confirm {
                title: tr("Delete permanently?").to_owned(),
                body: trf("Files on a server can't be moved to the trash. {} will be deleted for good.", &[&Self::describe_count(&remote)]),
                confirm: tr("Delete").to_owned(),
                action: ConfirmAction::DeleteForever(remote),
            });
        }
        if paths.is_empty() {
            return;
        }
        let label = Self::describe_count(&paths);
        let (mut trashed, mut failed, mut removed) = (Vec::new(), Vec::new(), Vec::new());
        for path in &paths {
            match trash::trash(path) {
                Ok(t) => {
                    trashed.push(t);
                    removed.push(path.clone());
                }
                Err(err) => failed.push(format!("{}: {err}", path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())),
            }
        }
        let next = self.items.iter().position(|i| removed.contains(&i.path));
        if self.is_mixed_listing() {
            self.selected_index = None;
            self.refresh_listing();
        } else {
            self.remove_listed(&removed);
        }
        // Keep the keyboard going, as Nautilus does: the item that slid into the gap, or the last one.
        if let Some(at) = next.filter(|_| !removed.is_empty() && !self.items.is_empty()) {
            let idx = at.min(self.items.len() - 1);
            self.selected_index = Some(idx);
            self.sync_selection(true);
            self.scroll_to_selected = true;
        }
        self.forget_sizes(&removed);
        self.plugins.file_op_done(&crate::plugins::FileOpEvent::Removed(removed));
        if trashed.is_empty() {
            self.set_toast(trf("Could not move to trash: {}", &[&failed.join(" · ")]));
            return;
        }
        let mut message = trf("Moved {} to trash", &[&label]);
        if !failed.is_empty() {
            message.push_str(&format!(" · {}", trf("{} failed", &[&failed.len()])));
        }
        self.history.record(UndoEntry::new(trf("Move of {} to trash", &[&label]), trashed.into_iter().map(Edit::Restore).collect()));
        self.set_toast_action(message, ToastAction::Undo);
    }

    fn restore_paths(&mut self, paths: Vec<PathBuf>) {
        let label = Self::describe_count(&paths);
        let mut failed = Vec::new();
        let mut restored = Vec::new();
        for path in &paths {
            match trash::restore(path) {
                Ok(back) => restored.push(back),
                Err(err) => failed.push(err.to_string()),
            }
        }
        self.selected_index = None;
        self.refresh_listing();
        if !restored.is_empty() {
            self.history.record(UndoEntry::new(trf("Restoring {}", &[&label]), restored.into_iter().map(Edit::Trash).collect()));
        }
        if failed.is_empty() {
            self.set_toast(trf("Restored {}", &[&label]));
        } else {
            self.set_toast(trf("Could not restore: {}", &[&failed.join(" · ")]));
        }
    }

    /// Ask before deleting for good (unless the setting turned the question off).
    fn request_delete_forever(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        if !self.settings.confirm_delete {
            self.delete_forever(paths);
            return;
        }
        self.dialog = Some(Dialog::Confirm {
            title: tr("Delete permanently?").to_owned(),
            body: trf("{} will be deleted for good. This can't be undone.", &[&Self::describe_count(&paths)]),
            confirm: tr("Delete").to_owned(),
            action: ConfirmAction::DeleteForever(paths),
        });
    }

    fn request_empty_trash(&mut self) {
        if trash::is_empty() {
            self.set_toast(tr("The trash is already empty"));
        } else if self.settings.confirm_delete {
            self.dialog = Some(Dialog::Confirm {
                title: tr("Empty the trash?").to_owned(),
                body: tr("Everything in the trash will be deleted for good. This can't be undone.").to_owned(),
                confirm: tr("Empty trash").to_owned(),
                action: ConfirmAction::EmptyTrash,
            });
        } else {
            self.empty_trash();
        }
    }

    fn delete_forever(&mut self, paths: Vec<PathBuf>) {
        self.plugins.file_op_done(&crate::plugins::FileOpEvent::Removed(paths.clone()));
        self.forget_sizes(&paths);
        let label = Self::describe_count(&paths);
        self.selected_index = None;
        let title = trf("Deleting {}", &[&label]);
        self.engine.spawn(JobKind::Delete, title, String::new(), move |w| engine::delete_forever(w, paths));
    }

    fn empty_trash(&mut self) {
        self.selected_index = None;
        let title = tr("Emptying the trash").to_owned();
        self.engine.spawn(JobKind::Delete, title, String::new(), |_| match trash::empty() {
            Ok(()) => Outcome::done(tr("The trash is empty").to_owned()),
            Err(err) => Outcome::failed(err.to_string()),
        });
    }

    fn run_action(&mut self, ctx: &egui::Context, action: MenuAction) {
        if !self.allows(&action) {
            return;
        }
        match action {
            MenuAction::Unavailable(_) => {}
            MenuAction::Open(item) => self.open_item(item),
            MenuAction::OpenPath(path) => self.navigate_to(path),
            MenuAction::OpenInNewTab(path) => self.new_tab(path),
            MenuAction::OpenInNewWindow(path) => self.open_window(&path),
            MenuAction::CopyPath(path) => {
                ctx.copy_text(path.to_string_lossy().to_string());
                self.set_toast(tr("Copied path"));
            }
            MenuAction::Properties(path) => self.open_properties(&path),
            MenuAction::OpenWith(path) => self.open_open_with(path),
            MenuAction::SetIcon(folder) => self.open_icon_dialog(folder),
            MenuAction::SetGlyph(folder) => self.open_glyph_picker(folder),
            MenuAction::SetColor(folder) => self.open_color_picker(folder),
            MenuAction::UseAsIcon(image) => {
                if let Some(folder) = image.parent().map(Path::to_path_buf) {
                    self.apply_folder_icon(&folder, Some(&image));
                }
            }
            MenuAction::Rename(path) => self.open_rename(path),
            MenuAction::RenameMany(paths) => self.open_batch_rename(paths),
            MenuAction::Trash(paths) => self.trash_paths(paths),
            MenuAction::DeleteForever(paths) => self.request_delete_forever(paths),
            MenuAction::Restore(paths) => self.restore_paths(paths),
            MenuAction::EmptyTrash => self.request_empty_trash(),
            MenuAction::Pin(path) | MenuAction::Unpin(path) => self.toggle_pin(path),
            MenuAction::Bookmark(path) | MenuAction::Unbookmark(path) => self.toggle_bookmark(path),
            MenuAction::ShowPlace(place, shown) => self.show_place(place, shown, true),
            MenuAction::EditSidebar(on) => self.sidebar_editing = on,
            MenuAction::SidebarSettings => self.open_settings_at(crate::settings_ui::SIDEBAR_TAB),
            MenuAction::Submenu(_) => {}
            MenuAction::NewFile => self.open_create_dialog(false),
            MenuAction::NewFolder => self.open_create_dialog(true),
            MenuAction::Refresh => self.refresh(),
            MenuAction::NewWindow => self.new_window(),
            MenuAction::NewTab => {
                let here = self.current_path.clone();
                self.new_tab(here);
            }
            MenuAction::Undo => self.undo(),
            MenuAction::Duplicate(paths) => self.duplicate(paths),
            MenuAction::MakeLink(paths) => self.make_links(paths),
            MenuAction::OpenTerminal(path) => self.open_terminal(&path),
            MenuAction::OpenAsAdmin(path) => self.open_as_admin(&path),
            MenuAction::InvertSelection => self.invert_selection(),
            MenuAction::SelectPattern => self.open_select_pattern(),
            MenuAction::Mount(dev, name) => self.mount_drive(ctx, dev, name, true),
            MenuAction::Unmount(dev, name, mount) => self.unmount_drive(ctx, dev, name, mount, false),
            MenuAction::Eject(dev, name, mount) => self.unmount_drive(ctx, dev, name, mount, true),
            MenuAction::Plugin(plugin, id, paths, confirm) => self.run_plugin_entry(ctx, plugin, id, paths, confirm),
            MenuAction::CalcSize(paths) => self.calculate_sizes(&paths),
            MenuAction::ConnectToServer => self.open_connect_dialog(),
            MenuAction::Connect(address, open) => self.open_address(address, None, open),
            MenuAction::Disconnect(local) => {
                if let Some(mount) = self.net.mounts.iter().find(|m| m.local == local).cloned() {
                    self.disconnect(ctx, mount);
                }
            }
            MenuAction::SaveServer(address) => self.save_server(address),
            MenuAction::EditServer(index) => self.open_edit_server(index),
            MenuAction::RemoveServer(index) => self.remove_server(index),
            MenuAction::ForgetPassword(address) => self.forget_password(address),
            MenuAction::Redo => self.redo(),
            MenuAction::OpenSettings => self.open_settings_dialog(),
            MenuAction::Shortcuts => self.dialog = Some(Dialog::Shortcuts),
            MenuAction::Copy(paths) => self.set_clipboard(ctx, paths, false),
            MenuAction::Cut(paths) => self.set_clipboard(ctx, paths, true),
            MenuAction::Paste => self.paste(),
            MenuAction::SelectAll => self.select_all(),
            MenuAction::CopyTo(paths) => self.open_pick_folder(TransferOp::Copy, paths),
            MenuAction::MoveTo(paths) => self.open_pick_folder(TransferOp::Move, paths),
            MenuAction::Compress(paths) => self.open_compress_dialog(paths),
            MenuAction::ExtractHere(paths) => self.extract_beside(paths),
            MenuAction::ExtractTo(paths) => {
                let archives: Vec<PathBuf> = paths.into_iter().filter(|p| ops::is_archive(p)).collect();
                self.open_pick_folder(TransferOp::Extract, archives);
            }
        }
    }

    /// Whether this is the system file dialog, which only browses and chooses: no moving, renaming or deleting.
    fn picking(&self) -> bool {
        self.chooser.is_some()
    }

    /// Folders can be made in a dialog that saves or picks a folder, as in GTK, but not in one that opens files.
    fn may_create_folder(&self) -> bool {
        self.chooser.as_ref().is_none_or(|c| c.spec.mode != crate::chooser::Mode::Open)
    }

    fn allows(&self, action: &MenuAction) -> bool {
        if !self.picking() {
            return true;
        }
        match action {
            MenuAction::NewFolder => self.may_create_folder(),
            _ => matches!(
                action,
                MenuAction::Open(_)
                    | MenuAction::OpenPath(_)
                    | MenuAction::OpenInNewTab(_)
                    | MenuAction::CopyPath(_)
                    | MenuAction::Properties(_)
                    | MenuAction::Pin(_)
                    | MenuAction::Unpin(_)
                    | MenuAction::Bookmark(_)
                    | MenuAction::Unbookmark(_)
                    | MenuAction::ShowPlace(..)
                    | MenuAction::EditSidebar(_)
                    | MenuAction::SidebarSettings
                    | MenuAction::SelectAll
                    | MenuAction::InvertSelection
                    | MenuAction::SelectPattern
                    | MenuAction::Refresh
                    | MenuAction::NewTab
                    | MenuAction::OpenSettings
                    | MenuAction::Shortcuts
                    | MenuAction::Mount(..)
                    | MenuAction::Unmount(..)
                    | MenuAction::Eject(..)
                    | MenuAction::ConnectToServer
                    | MenuAction::Connect(..)
                    | MenuAction::Disconnect(_)
                    | MenuAction::SaveServer(_)
                    | MenuAction::EditServer(_)
                    | MenuAction::RemoveServer(_)
                    | MenuAction::ForgetPassword(_)
            ),
        }
    }

    /// Drops the entries a picking dialog does not allow, also inside submenus; emptied submenus go too.
    fn retain_allowed(&self, entries: &mut Vec<MenuEntry>) {
        for (_, _, action) in entries.iter_mut() {
            if let MenuAction::Submenu(sub) = action {
                self.retain_allowed(sub);
            }
        }
        entries.retain(|(_, _, action)| match action {
            MenuAction::Submenu(sub) => !sub.is_empty(),
            _ => self.allows(action),
        });
    }

    fn menu_entries(&self, target: &MenuTarget) -> Vec<Vec<MenuEntry>> {
        let mut groups = self.menu_entries_all(target);
        if let MenuTarget::Item(item) = target
            && !self.in_trash()
            && let Some(group) = self.plugin_menu_group(item)
        {
            // Above the closing group of path and properties
            groups.insert(groups.len().saturating_sub(1), group);
        }
        for group in &mut groups {
            self.retain_allowed(group);
        }
        let item_kind = |is_dir: bool| if is_dir { MenuKind::Folder } else { MenuKind::File };
        // The trash's own menus are not customized; the sidebar's are, wherever the tab is
        let kind = match target {
            MenuTarget::Item(item) if !self.in_trash() => Some(item_kind(item.is_dir)),
            MenuTarget::Folder if !self.in_trash() => Some(MenuKind::Background),
            // What is gone from disk gets only its fallback entries
            MenuTarget::Place(path, _) | MenuTarget::Pin(path) => FileItem::from_path(path).map(|i| item_kind(i.is_dir)),
            _ => None,
        };
        let Some(kind) = kind else { return groups };
        // A built-in place's sidebar entries close its menu, outside the file or folder layout
        let sidebar = matches!(target, MenuTarget::Place(_, Some(_))).then(|| groups.pop()).flatten();
        let mut config = std::borrow::Cow::Borrowed(self.settings.context_menus.get(kind));
        if matches!(target, MenuTarget::Pin(_)) {
            // A pin's menu is the only way to unpin it, so hiding Pin cannot take that away
            config.to_mut().hidden.retain(|k| *k != MenuKey::Pin);
        }
        customize_menu(&mut groups, &config, kind);
        groups.extend(sidebar.filter(|g| !g.is_empty()));
        groups
    }

    /// The entries plugins add for the files the menu acts on; entries sharing a group fold into a submenu.
    fn plugin_menu_group(&self, item: &FileItem) -> Option<Vec<MenuEntry>> {
        let selection = self.menu_group(item);
        let paths: Vec<PathBuf> = selection.iter().map(|i| i.path.clone()).collect();
        let mut entries: Vec<MenuEntry> = Vec::new();
        let mut folded: Vec<(&'static str, &'static str, Vec<MenuEntry>)> = Vec::new();
        for (plugin, entry) in self.plugins.menu_items(&selection) {
            let action = MenuAction::Plugin(plugin, entry.id, paths.clone(), entry.confirm);
            match entry.group {
                Some(group) => match folded.iter_mut().find(|(g, ..)| *g == group) {
                    Some((.., list)) => list.push((entry.icon, entry.label, action)),
                    None => folded.push((group, entry.icon, vec![(entry.icon, entry.label, action)])),
                },
                None => entries.push((entry.icon, entry.label, action)),
            }
        }
        for (group, icon, mut list) in folded {
            if list.len() == 1 {
                entries.push(list.remove(0));
            } else {
                entries.push((icon, group, MenuAction::Submenu(list)));
            }
        }
        (!entries.is_empty()).then_some(entries)
    }

    fn menu_entries_all(&self, target: &MenuTarget) -> Vec<Vec<MenuEntry>> {
        // Folders that already sit in the sidebar cannot be pinned again
        let pin_entry = |path: &PathBuf| -> Option<MenuEntry> {
            if self.pins.contains(path) {
                Some((icons::PIN_OFF, tr("Unpin from sidebar"), MenuAction::Unpin(path.clone())))
            } else if self.places.iter().any(|p| p.path == *path) {
                None
            } else {
                Some((icons::PIN, tr("Pin to sidebar"), MenuAction::Pin(path.clone())))
            }
        };
        let bookmark_entry = |path: &PathBuf| -> MenuEntry {
            if self.bookmarks.contains(path) {
                (icons::HEART, tr("Remove from bookmarks"), MenuAction::Unbookmark(path.clone()))
            } else {
                (icons::HEART_OUTLINE, tr("Add to bookmarks"), MenuAction::Bookmark(path.clone()))
            }
        };
        let icon_entry = |path: &PathBuf| -> MenuEntry {
            (icons::IMAGE, tr("Custom icon"), MenuAction::Submenu(vec![
                (icons::IMAGE, tr("Image…"), MenuAction::SetIcon(path.clone())),
                (icons::SHAPE, tr("Glyph…"), MenuAction::SetGlyph(path.clone())),
                (icons::PALETTE, tr("Accent color…"), MenuAction::SetColor(path.clone())),
            ]))
        };
        // Several entries fold into a submenu; a lone one stays where it is
        let fold = |icon: &'static str, label: &'static str, entries: Vec<MenuEntry>| -> Vec<MenuEntry> {
            match entries.len() {
                0 | 1 => entries,
                _ => vec![(icon, label, MenuAction::Submenu(entries))],
            }
        };
        let (in_trash, mixed) = (self.in_trash(), self.is_mixed_listing());
        let calc_size = self.settings.folder_sizes == crate::settings::FolderSizeMode::OnDemand;
        // Clipboard / transfer / archive entries shared by every selection; `keep` leaves out
        // everything that would move or remove the items themselves
        let file_groups = |paths: Vec<PathBuf>, archives: bool, keep: bool| {
            let mut clipboard = vec![(icons::COPY, tr("Copy"), MenuAction::Copy(paths.clone()))];
            let mut manage = Vec::new();
            let mut transfer = vec![(icons::FOLDER_COPY, tr("Copy to…"), MenuAction::CopyTo(paths.clone()))];
            if !keep {
                clipboard.push((icons::CUT, tr("Cut"), MenuAction::Cut(paths.clone())));
                transfer.push((icons::FOLDER_MOVE, tr("Move to…"), MenuAction::MoveTo(paths.clone())));
                match paths.as_slice() {
                    [one] => manage.push((icons::RENAME, tr("Rename"), MenuAction::Rename(one.clone()))),
                    many => manage.push((icons::RENAME, tr("Rename…"), MenuAction::RenameMany(many.to_vec()))),
                }
                manage.push((icons::TRASH, tr("Move to trash"), MenuAction::Trash(paths.clone())));
                manage.push((icons::DELETE_FOREVER, tr("Delete permanently"), MenuAction::DeleteForever(paths.clone())));
            }
            let mut more = vec![
                (icons::DUPLICATE, tr("Duplicate"), MenuAction::Duplicate(paths.clone())),
                (icons::LINK, tr("Create link"), MenuAction::MakeLink(paths.clone())),
                (icons::COMPRESS, tr("Compress…"), MenuAction::Compress(paths.clone())),
            ];
            if archives {
                more.push((icons::EXTRACT, tr("Extract here"), MenuAction::ExtractHere(paths.clone())));
                more.push((icons::EXTRACT, tr("Extract to…"), MenuAction::ExtractTo(paths)));
            }
            manage.extend(transfer);
            manage.extend(fold(icons::MORE, tr("More actions"), more));
            vec![clipboard, manage]
        };
        // Results and Recent items live in many folders: offer a way to the one that holds them
        let open_group = |item: &FileItem, show_parent: bool| {
            let mut group = vec![(icons::OPEN, tr("Open"), MenuAction::Open(item.clone()))];
            if item.is_dir {
                group.extend(fold(icons::NEW_TAB, tr("Open in"), vec![
                    (icons::NEW_TAB, tr("New tab"), MenuAction::OpenInNewTab(item.path.clone())),
                    (icons::NEW_WINDOW, tr("New window"), MenuAction::OpenInNewWindow(item.path.clone())),
                    (icons::TERMINAL, tr("Terminal"), MenuAction::OpenTerminal(item.path.clone())),
                ].into_iter().chain(admin_entry(&item.path)).collect()));
            }
            group.push((icons::APPS, tr("Open with…"), MenuAction::OpenWith(item.path.clone())));
            if (mixed || show_parent) && let Some(parent) = item.path.parent() {
                group.push((icons::FOLDER, tr("Show in folder"), MenuAction::OpenPath(parent.to_path_buf())));
            }
            group
        };
        // The menu of one file or folder. `keep` is for sidebar places, which must not be moved or removed from here.
        let single_groups = |item: &FileItem, show_parent: bool, keep: bool| {
            let mut groups = vec![open_group(item, show_parent)];
            let mut mark = vec![bookmark_entry(&item.path)];
            if item.is_dir {
                // A submenu cannot hold another, so these sit in the group itself
                mark.extend(pin_entry(&item.path));
                mark.push(icon_entry(&item.path));
            } else {
                mark.extend(pin_entry(&item.path));
                if crate::thumbs::is_image(&item.path) {
                    mark.push((icons::IMAGE, tr("Use as folder icon"), MenuAction::UseAsIcon(item.path.clone())));
                }
            }
            groups.push(mark);
            groups.extend(file_groups(vec![item.path.clone()], !item.is_dir && ops::is_archive(&item.path), keep));
            let mut info = Vec::new();
            if item.is_dir && calc_size {
                info.push((icons::STORAGE, tr("Calculate size"), MenuAction::CalcSize(vec![item.path.clone()])));
            }
            info.push((icons::COPY, tr("Copy path"), MenuAction::CopyPath(item.path.clone())));
            info.push((icons::INFO, tr("Properties"), MenuAction::Properties(item.path.clone())));
            groups.push(info);
            groups
        };
        match target {
            MenuTarget::Item(item) if in_trash => {
                let paths: Vec<PathBuf> = self.menu_group(item).into_iter().map(|i| i.path).collect();
                // The trash keeps a record only for what was deleted directly; search results can be inside those
                let restore = if paths.iter().all(|p| trash::is_top_level(p)) {
                    MenuAction::Restore(paths.clone())
                } else {
                    MenuAction::Unavailable(tr("Only items deleted directly can be restored. Restore the folder this is in instead."))
                };
                vec![
                    vec![
                        (icons::RESTORE, tr("Restore"), restore),
                        (icons::DELETE_FOREVER, tr("Delete permanently"), MenuAction::DeleteForever(paths)),
                    ],
                    vec![(icons::INFO, tr("Properties"), MenuAction::Properties(item.path.clone()))],
                ]
            }
            MenuTarget::Item(item) if self.menu_group(item).len() > 1 => {
                let group = self.menu_group(item);
                let paths: Vec<PathBuf> = group.iter().map(|i| i.path.clone()).collect();
                let archives = group.iter().any(|i| !i.is_dir && ops::is_archive(&i.path));
                let folders: Vec<PathBuf> = group.iter().filter(|i| i.is_dir).map(|i| i.path.clone()).collect();
                let mut groups = file_groups(paths, archives, false);
                let mut info = Vec::new();
                if !folders.is_empty() && calc_size {
                    info.push((icons::STORAGE, tr("Calculate size"), MenuAction::CalcSize(folders)));
                }
                info.push((icons::INFO, tr("Properties"), MenuAction::Properties(item.path.clone())));
                groups.push(info);
                groups
            }
            MenuTarget::Item(item) => single_groups(item, false, false),
            MenuTarget::Folder if in_trash => vec![
                vec![(icons::DELETE_FOREVER, tr("Empty trash"), MenuAction::EmptyTrash)],
                vec![(icons::SELECT_ALL, tr("Select all"), MenuAction::SelectAll)],
                vec![(icons::REFRESH, tr("Refresh"), MenuAction::Refresh)],
            ],
            MenuTarget::Folder => vec![
                vec![
                    (icons::FILE_PLUS, tr("New file"), MenuAction::NewFile),
                    (icons::FOLDER_PLUS, tr("New folder"), MenuAction::NewFolder),
                ],
                self.plugin_folder_group().unwrap_or_default(),
                self.history_entries(),
                {
                    let mut edit = Vec::new();
                    if self.clipboard.is_some() {
                        edit.push((icons::PASTE, tr("Paste"), MenuAction::Paste));
                    }
                    edit.extend(fold(icons::SELECT_ALL, tr("Select"), vec![
                        (icons::SELECT_ALL, tr("Select all"), MenuAction::SelectAll),
                        (icons::SELECT_INVERSE, tr("Invert selection"), MenuAction::InvertSelection),
                        (icons::SELECT_PATTERN, tr("Select matching…"), MenuAction::SelectPattern),
                    ]));
                    edit
                },
                {
                    let here = &self.current_path;
                    let mut mark = vec![bookmark_entry(here)];
                    mark.extend(pin_entry(here));
                    mark.push(icon_entry(here));
                    mark.push((icons::TERMINAL, tr("Open in terminal"), MenuAction::OpenTerminal(here.clone())));
                    mark.push((icons::APPS, tr("Open with…"), MenuAction::OpenWith(here.clone())));
                    mark.extend(admin_entry(here));
                    mark
                },
                vec![(icons::REFRESH, tr("Refresh"), MenuAction::Refresh)],
                vec![
                    (icons::COPY, tr("Copy path"), MenuAction::CopyPath(self.current_path.clone())),
                    (icons::INFO, tr("Properties"), MenuAction::Properties(self.current_path.clone())),
                ],
            ],
            MenuTarget::Main => vec![
                vec![(icons::NEW_WINDOW, tr("New window"), MenuAction::NewWindow), (icons::NEW_TAB, tr("New tab"), MenuAction::NewTab)],
                vec![(icons::LAN_CONNECT, tr("Connect to server…"), MenuAction::ConnectToServer)],
                self.history_entries(),
                self.plugin_folder_group().filter(|_| !self.in_recent() && !self.in_trash() && !self.in_bookmarks()).unwrap_or_default(),
                vec![
                    (icons::REFRESH, tr("Refresh"), MenuAction::Refresh),
                    (icons::COG, tr("Settings"), MenuAction::OpenSettings),
                ],
                {
                    let mut tools = vec![(icons::KEYBOARD, tr("Keyboard shortcuts"), MenuAction::Shortcuts)];
                    tools.extend(admin_entry(&self.current_path));
                    tools
                },
            ],
            MenuTarget::TrashPlace(path) => vec![
                vec![(icons::OPEN, tr("Open"), MenuAction::OpenPath(path.clone()))],
                vec![(icons::DELETE_FOREVER, tr("Empty trash"), MenuAction::EmptyTrash)],
                self.sidebar_entries(Some(SidebarPlace::Trash)),
            ],
            MenuTarget::View(place, path) => vec![
                vec![(icons::OPEN, tr("Open"), MenuAction::OpenPath(path.clone()))],
                self.sidebar_entries(Some(*place)),
            ],
            MenuTarget::Sidebar => vec![self.sidebar_entries(None)],
            MenuTarget::Place(path, place) => {
                let mut groups = match FileItem::from_path(path) {
                    Some(item) => single_groups(&item, false, true),
                    None => vec![vec![(icons::OPEN, tr("Open"), MenuAction::OpenPath(path.clone()))]],
                };
                if place.is_some() {
                    groups.push(self.sidebar_entries(*place));
                }
                groups
            }
            MenuTarget::Drive(drive, name, mount) => {
                let (dev, name) = (drive.dev.clone(), name.clone());
                if !drive.mounted {
                    vec![vec![(icons::USB, tr("Mount"), MenuAction::Mount(dev, name))]]
                } else {
                    // What the system mounted (`/boot`, `/home`...) it also unmounts
                    let mut leave = Vec::new();
                    if !drive.system {
                        leave.push((icons::UNMOUNT, tr("Unmount"), MenuAction::Unmount(dev.clone(), name.clone(), mount.clone())));
                    }
                    if drive.removable && !drive.system {
                        leave.push((icons::EJECT, tr("Eject"), MenuAction::Eject(dev, name, mount.clone())));
                    }
                    let groups = vec![
                        vec![
                            (icons::OPEN, tr("Open"), MenuAction::OpenPath(mount.clone())),
                            (icons::NEW_TAB, tr("Open in new tab"), MenuAction::OpenInNewTab(mount.clone())),
                            (icons::NEW_WINDOW, tr("Open in new window"), MenuAction::OpenInNewWindow(mount.clone())),
                        ],
                        leave,
                        vec![(icons::INFO, tr("Properties"), MenuAction::Properties(mount.clone()))],
                    ];
                    groups.into_iter().filter(|g| !g.is_empty()).collect()
                }
            }
            MenuTarget::Server(row) => self.server_menu(row),
            MenuTarget::ConnectEntry => vec![
                vec![(icons::LAN_CONNECT, tr("Connect to server…"), MenuAction::ConnectToServer)],
                self.sidebar_entries(Some(SidebarPlace::ConnectToServer)),
            ],
            MenuTarget::Pin(path) => match FileItem::from_path(path) {
                Some(item) => single_groups(&item, true, false),
                None => vec![vec![(icons::PIN_OFF, tr("Unpin from sidebar"), MenuAction::Unpin(path.clone()))]],
            },
        }
    }

    /// The sidebar's own entries of a menu opened on it: hiding (or, while the hidden places are
    /// listed, showing) the place right-clicked, listing the hidden places, and its settings.
    fn sidebar_entries(&self, clicked: Option<SidebarPlace>) -> Vec<MenuEntry> {
        let mut entries = Vec::new();
        if let Some(place) = clicked {
            if self.place_shown(place) {
                entries.push((icons::VISIBILITY_OFF, tr("Hide from sidebar"), MenuAction::ShowPlace(place, false)));
            } else {
                entries.push((icons::VISIBILITY, tr("Show in sidebar"), MenuAction::ShowPlace(place, true)));
            }
        }
        if self.sidebar_editing {
            entries.push((icons::CHECK, tr("Stop showing hidden places"), MenuAction::EditSidebar(false)));
        } else if self.places.iter().filter_map(|p| p.builtin).chain([SidebarPlace::ConnectToServer]).any(|b| !self.place_shown(b)) {
            entries.push((icons::VISIBILITY, tr("Show hidden places"), MenuAction::EditSidebar(true)));
        }
        entries.push((icons::SIDEBAR, tr("Sidebar settings…"), MenuAction::SidebarSettings));
        entries
    }

    pub(crate) fn place_shown(&self, place: SidebarPlace) -> bool {
        if place.opt_in() { self.settings.shown_places.contains(&place) } else { !self.settings.hidden_places.contains(&place) }
    }

    /// The name a built-in place goes by in the sidebar.
    pub(crate) fn place_name(&self, place: SidebarPlace) -> String {
        if place == SidebarPlace::ConnectToServer {
            return tr("Connect to server…").to_owned();
        }
        self.places.iter().find(|p| p.builtin == Some(place)).map(|p| tr_dyn(&p.name).to_owned()).unwrap_or_default()
    }

    /// Whether the sidebar lists `place`: always, unless it is a hidden built-in one and the hidden
    /// places are not being shown.
    fn place_listed(&self, place: &Place) -> bool {
        place.builtin.is_none_or(|b| self.sidebar_editing || self.place_shown(b))
    }

    /// Show or hide a built-in place. Hiding it from its menu offers to put it back at once.
    pub(crate) fn show_place(&mut self, place: SidebarPlace, shown: bool, offer_undo: bool) {
        if shown == self.place_shown(place) {
            return;
        }
        // An opt-in place is listed when shown, any other when hidden
        let (list, listed) = if place.opt_in() { (&mut self.settings.shown_places, shown) } else { (&mut self.settings.hidden_places, !shown) };
        if listed {
            list.push(place);
        } else {
            list.retain(|p| *p != place);
        }
        // Hiding it from its menu offers to put it back at once
        if !shown && offer_undo && !self.sidebar_editing {
            let name = self.place_name(place);
            self.set_toast_action(trf("{} hidden from sidebar", &[&name]), ToastAction::ShowPlace(place));
        }
        self.persist_settings();
    }

    /// Undo and redo entries of the menus: only those that have something to do.
    fn history_entries(&self) -> Vec<MenuEntry> {
        let mut entries = Vec::new();
        if self.history.undo_label().is_some() {
            entries.push((icons::UNDO, tr("Undo"), MenuAction::Undo));
        }
        if self.history.redo_label().is_some() {
            entries.push((icons::REDO, tr("Redo"), MenuAction::Redo));
        }
        entries
    }

    /// Keyboard shortcut to show next to a menu entry.
    fn menu_hint(&self, action: &MenuAction) -> Option<String> {
        use crate::keymap::Action as A;
        let act = match action {
            MenuAction::Open(_) => A::Open,
            MenuAction::Copy(_) => A::Copy,
            MenuAction::Cut(_) => A::Cut,
            MenuAction::Paste => A::Paste,
            MenuAction::SelectAll => A::SelectAll,
            MenuAction::Properties(_) => A::Properties,
            MenuAction::NewFolder => A::NewFolder,
            MenuAction::NewFile => A::NewFile,
            MenuAction::Refresh => A::Refresh,
            MenuAction::NewWindow => A::NewWindow,
            MenuAction::NewTab => A::NewTab,
            MenuAction::Duplicate(_) => A::Duplicate,
            MenuAction::MakeLink(_) => A::MakeLink,
            MenuAction::OpenTerminal(_) => A::OpenTerminal,
            MenuAction::OpenAsAdmin(_) => A::OpenAsAdmin,
            MenuAction::InvertSelection => A::InvertSelection,
            MenuAction::SelectPattern => A::SelectPattern,
            MenuAction::Undo => A::Undo,
            MenuAction::Redo => A::Redo,
            MenuAction::OpenSettings => A::Settings,
            MenuAction::Shortcuts => A::ShowShortcuts,
            MenuAction::Rename(_) | MenuAction::RenameMany(_) => A::Rename,
            MenuAction::Trash(_) => A::Trash,
            MenuAction::DeleteForever(_) => A::DeleteForever,
            MenuAction::CopyPath(_) => A::CopyPath,
            MenuAction::Pin(_) | MenuAction::Unpin(_) => A::PinFolder,
            MenuAction::ConnectToServer => A::ConnectToServer,
            _ => return None,
        };
        crate::keymap::hint(&self.settings.keybinds, act, self.settings.vim_keys)
    }

    fn render_menu(&mut self, ctx: &egui::Context) {
        if let Some(menu) = self.menu.as_mut()
            && let Some(Ok(label)) = menu.label_rx.as_ref().map(|rx| rx.try_recv()) {
                menu.open_label = label;
                menu.label_rx = None;
            }

        // A closed menu fades out from the snapshot taken while it was open
        let t = material::animate(ctx, egui::Id::unique("context_menu_anim"), self.menu.is_some());
        let live = self.menu.as_ref().map(|m| (m.pos, m.target.clone(), m.open_label.clone()));
        let interactive = live.is_some();
        let (origin, from, groups, open_label) = if let Some((pos, target, open_label)) = live {
            let mut groups = self.menu_entries(&target);
            groups.retain(|g| !g.is_empty());
            let count: usize = groups.iter().map(Vec::len).sum();
            let dividers = groups.len().saturating_sub(1);
            let gaps = (count + dividers).saturating_sub(1);
            let screen = ctx.content_rect();
            let height = (count as f32 * material::ENTRY_HEIGHT + dividers as f32 * 9.0 + gaps as f32 * 2.0 + 16.0).min(screen.height() - 16.0);
            let origin = egui::pos2(
                pos.x.min(screen.right() - MENU_WIDTH - 8.0).max(8.0),
                pos.y.min(screen.bottom() - height - 8.0).max(8.0),
            );
            self.menu_ghost = Some(MenuGhost { origin, from: pos, groups: groups.clone(), open_label: open_label.clone() });
            (origin, pos, groups, open_label)
        } else if let Some(ghost) = self.menu_ghost.as_ref().filter(|_| t > 0.0) {
            (ghost.origin, ghost.from, ghost.groups.clone(), ghost.open_label.clone())
        } else {
            self.menu_ghost = None;
            return;
        };

        let hints: Vec<Vec<Option<String>>> =
            groups.iter().map(|g| g.iter().map(|(_, _, action)| self.menu_hint(action)).collect()).collect();
        let mut chosen = None;
        let mut item_ids = Vec::new();
        // While the keyboard is in use, a pointer left lying on the menu opens and closes nothing
        let keys = material::focus_visible(ctx);
        let (left, right, escape) = ctx.input(|i| (i.key_pressed(egui::Key::ArrowLeft), i.key_pressed(egui::Key::ArrowRight), i.key_pressed(egui::Key::Escape)));
        // Whether a key moves the focus into the flyout, and the entry it goes back to
        let mut enter_flyout = false;
        let mut sub_row = None;
        // What the pointer or the focus is on: a submenu entry to open (with its row), another entry, or nothing yet
        let mut sub_hover: Option<Option<(usize, usize, egui::Rect)>> = None;
        let area = egui::Area::new(egui::Id::unique("context_menu"))
            .order(egui::Order::Foreground)
            .fixed_pos(origin)
            .interactable(interactive)
            .show(ctx, |ui| {
                ui.set_opacity(t);
                egui::Frame::new()
                    .fill(self.theme.mantle)
                    .corner_radius(egui::CornerRadius::same(material::radius_container()))
                    .shadow(ctx.global_style().visuals.window_shadow)
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        ui.set_width(MENU_WIDTH - 16.0);
                        ui.spacing_mut().item_spacing.y = 2.0;
                        // Fits the entries, or the window when they don't, then scrolls; the
                        // minimum keeps the area from staying at the size it had last frame
                        let max_height = ctx.content_rect().height() - 32.0;
                        egui::ScrollArea::vertical().max_height(max_height).min_scrolled_height(max_height).auto_shrink([false, true]).show(ui, |ui| {
                            for (g, group) in groups.iter().enumerate() {
                                if g > 0 {
                                    material::divider(ui, &self.theme);
                                }
                                for (idx, (icon, label, action)) in group.iter().enumerate() {
                                    if matches!(action, MenuAction::Submenu(_)) {
                                        let open = self.menu_sub == Some((g, idx));
                                        let resp = material::menu_submenu_item(ui, ("menu", g, idx), icon, label, open, &self.theme);
                                        item_ids.push(resp.id);
                                        let entered = keys && (resp.clicked() || right && resp.has_focus());
                                        if interactive && (entered || !keys && (resp.hovered() || resp.clicked())) {
                                            sub_hover = Some(Some((g, idx, resp.rect)));
                                            enter_flyout = entered;
                                        } else if interactive && keys && resp.has_focus() && !open {
                                            sub_hover = Some(None);
                                        }
                                        if open || entered {
                                            sub_row = Some(resp.id);
                                        }
                                        continue;
                                    }
                                    let shown = match action {
                                        MenuAction::Open(item) if !item.is_dir => open_label.as_deref().unwrap_or(label),
                                        _ => label,
                                    };
                                    if let MenuAction::Unavailable(reason) = action {
                                        let resp = ui.add_enabled_ui(false, |ui| menu_item(ui, ("menu", g, idx), icon, shown, None, &self.theme)).inner;
                                        resp.on_disabled_hover_text(*reason);
                                        continue;
                                    }
                                    let resp = menu_item(ui, ("menu", g, idx), icon, shown, hints[g][idx].as_deref(), &self.theme);
                                    item_ids.push(resp.id);
                                    let on = if keys { resp.has_focus() } else { resp.hovered() };
                                    if on && interactive && sub_hover.is_none() {
                                        sub_hover = Some(None);
                                    }
                                    if resp.clicked() && interactive {
                                        chosen = Some(action.clone());
                                    }
                                }
                            }
                        });
                    });
            });

        let rect = area.response.rect;
        // Grows out of the spot that was clicked
        material::popout(ctx, area.response.layer_id, rect.clamp(from), 0.88, interactive);

        // The pointer resting on a submenu entry opens its flyout; moving to another entry closes it,
        // unless the pointer is already inside the flyout
        let pointer = ctx.input(|i| i.pointer.hover_pos());
        let in_flyout = !keys && pointer.is_some_and(|p| self.menu_sub_rect.is_some_and(|r| r.expand(2.0).contains(p)));
        let mut sub_anchor = None;
        if !interactive {
            self.menu_sub = None;
        } else {
            match sub_hover {
                Some(Some((g, idx, row))) => {
                    self.menu_sub = Some((g, idx));
                    sub_anchor = Some(row);
                }
                Some(None) if !in_flyout => self.menu_sub = None,
                _ => {}
            }
        }
        // Left and Escape go back from the flyout to its entry
        if interactive && self.menu_sub.is_some() && (left || escape) {
            self.menu_sub = None;
            if let Some(id) = sub_row {
                ctx.memory_mut(|m| m.request_focus(id));
            }
        }
        let mut flyout_rect = None;
        let mut sub_ids = Vec::new();
        if let Some((g, idx)) = self.menu_sub
            && let Some((_, _, MenuAction::Submenu(entries))) = groups.get(g).and_then(|grp| grp.get(idx))
        {
            // The row to line up with: the hovered one now, or where the flyout sat before
            let row_top = sub_anchor.map(|r| r.top()).or_else(|| self.menu_sub_rect.map(|r| r.top() + 8.0));
            if let Some(row_top) = row_top {
                let screen = ctx.content_rect();
                let height = (entries.len() as f32 * material::ENTRY_HEIGHT + (entries.len() as f32 - 1.0) * 2.0 + 16.0).min(screen.height() - 16.0);
                let right_x = rect.right() + 2.0;
                let x = if right_x + MENU_WIDTH <= screen.right() - 8.0 { right_x } else { (rect.left() - 2.0 - MENU_WIDTH).max(8.0) };
                let y = (row_top - 8.0).min(screen.bottom() - height - 8.0).max(8.0);
                let hints: Vec<Option<String>> = entries.iter().map(|(_, _, a)| self.menu_hint(a)).collect();
                let fly = egui::Area::new(egui::Id::unique("context_submenu").with(g).with(idx))
                    .order(egui::Order::Foreground)
                    .fixed_pos(egui::pos2(x, y))
                    .show(ctx, |ui| {
                        egui::Frame::new()
                            .fill(self.theme.mantle)
                            .corner_radius(egui::CornerRadius::same(material::radius_container()))
                            .shadow(ctx.global_style().visuals.window_shadow)
                            .inner_margin(egui::Margin::same(8))
                            .show(ui, |ui| {
                                ui.set_width(MENU_WIDTH - 16.0);
                                ui.spacing_mut().item_spacing.y = 2.0;
                                egui::ScrollArea::vertical().max_height(screen.height() - 32.0).min_scrolled_height(screen.height() - 32.0).auto_shrink([false, true]).show(ui, |ui| {
                                    for (i, (icon, label, action)) in entries.iter().enumerate() {
                                        let resp = material::menu_item(ui, ("submenu", g, idx, i), icon, label, hints[i].as_deref(), &self.theme);
                                        sub_ids.push(resp.id);
                                        if keys && resp.has_focus() {
                                            resp.scroll_to_me(None);
                                        }
                                        if resp.clicked() {
                                            chosen = Some(action.clone());
                                        }
                                    }
                                });
                            });
                    });
                // A click on the menu brings it to the front, and the flyout has to stay above it to take any input
                ctx.set_sublayer(area.response.layer_id, fly.response.layer_id);
                let side = fly.response.rect;
                let hinge = egui::pos2(if side.left() >= rect.right() { side.left() } else { side.right() }, row_top);
                material::popout(ctx, fly.response.layer_id, side.clamp(hinge), 0.88, true);
                flyout_rect = Some(side);
            }
        }
        self.menu_sub_rect = flyout_rect;

        if interactive {
            // Keyboard: the first arrow press lands on the first (or last) entry, Home and End jump
            ctx.memory_mut(|m| m.set_modal_layer(area.response.layer_id));
            let focused = ctx.memory(|m| m.focused());
            let sub_at = focused.and_then(|f| sub_ids.iter().position(|id| *id == f));
            if left || right {
                // Sideways only goes into and out of a flyout
                ctx.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
            }
            if let Some(last) = sub_ids.len().checked_sub(1).filter(|_| sub_at.is_some() || enter_flyout || right) {
                let to = ctx.input(|i| match sub_at {
                    None => Some(0),
                    Some(at) if i.key_pressed(egui::Key::ArrowDown) => Some((at + 1).min(last)),
                    Some(at) if i.key_pressed(egui::Key::ArrowUp) => Some(at.saturating_sub(1)),
                    Some(_) if i.key_pressed(egui::Key::Home) => Some(0),
                    Some(_) if i.key_pressed(egui::Key::End) => Some(last),
                    Some(_) => None,
                });
                if let Some(to) = to {
                    ctx.memory_mut(|m| {
                        m.request_focus(sub_ids[to]);
                        m.move_focus(egui::FocusDirection::None);
                    });
                }
            } else if !focused.is_some_and(|f| item_ids.contains(&f)) {
                let key = ctx.input(|i| {
                    [egui::Key::ArrowDown, egui::Key::Home, egui::Key::ArrowUp, egui::Key::End].into_iter().find(|k| i.key_pressed(*k))
                });
                let target = match key {
                    Some(egui::Key::ArrowDown | egui::Key::Home) => item_ids.first(),
                    Some(_) => item_ids.last(),
                    None => None,
                };
                if let Some(id) = target {
                    // The arrow that picked the entry must not also move on from it in this frame
                    ctx.memory_mut(|m| {
                        m.request_focus(*id);
                        m.move_focus(egui::FocusDirection::None);
                    });
                }
            } else if let Some(key) = ctx.input(|i| [egui::Key::Home, egui::Key::End].into_iter().find(|k| i.key_pressed(*k))) {
                let target = if key == egui::Key::Home { item_ids.first() } else { item_ids.last() };
                if let Some(id) = target {
                    ctx.memory_mut(|m| m.request_focus(*id));
                }
            }
        }
        let in_flyout = ctx.memory(|m| m.focused()).is_some_and(|f| sub_ids.contains(&f));
        if let Some(menu) = self.menu.as_mut() {
            menu.in_flyout = in_flyout;
        }
        // The modal layer swallows presses on the header button, so a press there just closes the menu
        let outside_press = interactive
            && ctx.input(|i| {
                i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !rect.contains(p) && !flyout_rect.is_some_and(|f| f.contains(p)))
            });
        if chosen.is_some() || outside_press {
            self.menu = None;
            self.menu_sub = None;
            self.menu_sub_rect = None;
        }
        if let Some(action) = chosen {
            self.menu_click_consumed = true;
            self.run_action(ctx, action);
        }
    }

    fn render_dialog(&mut self, ctx: &egui::Context) {
        let click_consumed = std::mem::take(&mut self.menu_click_consumed);
        let is_open = self.dialog.is_some();
        let t = material::animate(ctx, egui::Id::unique("dialog_anim"), is_open);

        if !is_open && t <= 0.0 {
            self.closing_dialog = None;
            self.dialog_kind = None;
            return;
        }

        let mut dialog = if let Some(d) = self.dialog.take() {
            d
        } else if let Some(d) = self.closing_dialog.take() {
            d
        } else {
            return;
        };

        let kind = std::mem::discriminant(&dialog);
        let fresh = is_open && self.dialog_kind != Some(kind);
        self.dialog_kind = is_open.then_some(kind);
        material::set_dialog_fresh(ctx, fresh);
        if fresh {
            // Out of the menu entry or button that was clicked, if that is what opened it
            self.dialog_from = ctx.input(|i| i.pointer.interact_pos().filter(|_| i.pointer.time_since_last_click() < 0.3));
        }
        if let Dialog::QuickLook { item, .. } = &dialog {
            self.dialog_from = self.motion.place_of(&item.path).map(|slot| slot.left_center() + egui::vec2(material::ROW_ICON_X, 0.0));
        }

        // The fields in dialogs are single-line, so Up and Down leave them for the next row
        // instead of just jumping the caret to either end of the text
        if is_open && !self.capturing_key && ctx.text_edit_focused() {
            let direction = ctx.input_mut(|i| {
                if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown) {
                    Some(egui::FocusDirection::Down)
                } else if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp) {
                    Some(egui::FocusDirection::Up)
                } else {
                    None
                }
            });
            if let Some(direction) = direction {
                ctx.memory_mut(|m| m.move_focus(direction));
            }
        }

        let screen = ctx.content_rect();
        let mut close = false;

        // Dimmed backdrop lives strictly in Order::Middle, preventing clicks from passing to the background
        // while never covering or stealing clicks from the dialog in Order::Foreground.
        let _scrim_area = egui::Area::new(egui::Id::unique("dialog_scrim"))
            .order(egui::Order::Middle)
            .fixed_pos(screen.min)
            .interactable(is_open)
            .show(ctx, |ui| {
                let (rect, resp) = ui.allocate_exact_size(screen.size(), egui::Sense::click());
                ui.painter().rect_filled(rect, 0, egui::Color32::from_black_alpha((110.0 * t) as u8));
                resp
            });

        let preferred = match &dialog {
            Dialog::OpenWith { .. } => 480.0,
            Dialog::BatchRename { .. } => 560.0,
            Dialog::QuickLook { .. } => 720.0,
            Dialog::Plugin(id) => self.plugins.window_width(id),
            Dialog::Confirm { .. } | Dialog::Alert { .. } | Dialog::RunScript { .. } => 400.0,
            Dialog::Connect { .. } => 480.0,
            Dialog::Login { .. } | Dialog::NetQuestion { .. } => 420.0,
            Dialog::Update => 400.0,
            _ => 440.0,
        };
        let width = (screen.width() - 32.0).clamp(240.0, preferred);

        // Dialog card sits in Order::Foreground, always above the backdrop scrim
        let dialog_area = egui::Area::new(egui::Id::unique("dialog_window"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, (1.0 - t) * 14.0))
            .interactable(is_open)
            .show(ctx, |ui| {
                ui.set_opacity(t);
                egui::Frame::new()
                    .fill(self.theme.mantle)
                    .corner_radius(egui::CornerRadius::same(material::radius_window()))
                    .shadow(ctx.global_style().visuals.window_shadow)
                    .inner_margin(egui::Margin::same(20))
                    .show(ui, |ui| {
                        ui.set_width(width - 40.0);
                        // An Area only offers the height it had last frame; let content grow again (search filters, folder scans)
                        ui.set_max_height(screen.height() - 40.0);
                        ui.spacing_mut().item_spacing = egui::vec2(6.0, 8.0);
                        close |= material::gliding_height(ui, "dialog_height", |ui| match &mut dialog {
                            Dialog::Create { .. } => self.create_dialog_contents(ui, &mut dialog),
                            Dialog::Rename { .. } => self.rename_dialog_contents(ui, &mut dialog),
                            Dialog::Confirm { .. } => self.confirm_dialog_contents(ui, &mut dialog),
                            Dialog::Alert { .. } => self.alert_dialog_contents(ui, &mut dialog),
                            Dialog::RunScript { .. } => self.run_script_contents(ui, &mut dialog),
                            Dialog::Properties { .. } => self.properties_contents(ui, &mut dialog),
                            Dialog::OpenWith { .. } => self.open_with_contents(ui, &mut dialog),
                            Dialog::BatchRename { .. } => self.batch_rename_contents(ui, &mut dialog),
                            Dialog::Compress { .. } => self.compress_contents(ui, &mut dialog),
                            Dialog::Shortcuts => self.shortcuts_contents(ui),
                            Dialog::Conflict { .. } => self.conflict_dialog_contents(ui, &mut dialog),
                            Dialog::ArchivePassword { .. } => self.archive_password_contents(ui, &mut dialog),
                            Dialog::SelectPattern { .. } => self.select_pattern_contents(ui, &mut dialog),
                            Dialog::QuickLook { .. } => self.quick_look_contents(ui, &mut dialog),
                            Dialog::Plugin(_) => self.plugin_dialog_contents(ui, &mut dialog),
                            Dialog::Connect { .. } => self.connect_dialog_contents(ui, &mut dialog),
                            Dialog::Login { .. } => self.login_dialog_contents(ui, &mut dialog),
                            Dialog::NetQuestion { .. } => self.net_question_contents(ui, &mut dialog),
                            Dialog::EditServer { .. } => self.edit_server_contents(ui, &mut dialog),
                            Dialog::Update => self.update_dialog_contents(ui),
                        });
                    });
            });

        let card = dialog_area.response.rect;
        material::popout(ctx, dialog_area.response.layer_id, self.dialog_from.map_or(card.center(), |from| card.clamp(from)), 0.92, is_open);

        // Tab and the arrow keys stay inside the dialog
        if is_open {
            ctx.memory_mut(|m| m.set_modal_layer(dialog_area.response.layer_id));
        }

        // Click outside the dialog card dismisses it, unless it is the click that just opened the dialog
        let dialog_rect = dialog_area.response.rect;
        let outside_click = is_open
            && !fresh
            && !matches!(dialog, Dialog::Conflict { .. })
            && !click_consumed
            && ctx.input(|i| {
                i.pointer.primary_clicked()
                    && i.pointer.interact_pos().is_some_and(|p| !dialog_rect.contains(p))
            });

        if outside_click {
            close = true;
        }

        if is_open {
            if close {
                if let Dialog::Plugin(id) = &dialog {
                    self.plugins.close_window(id);
                }
                self.closing_dialog = Some(dialog);
                self.dialog = None;
            } else if self.dialog.is_none() {
                // A child dialog opened inside this one replaces it
                self.dialog = Some(dialog);
            }
        } else {
            self.closing_dialog = Some(dialog);
        }
    }

    fn create_dialog_contents(&mut self, ui: &mut egui::Ui, dialog: &mut Dialog) -> bool {
        let Dialog::Create { is_dir, name, error, first_frame, templates, template, edited } = dialog else { return false };
        let theme = self.theme;
        let mut close = material::dialog_header(ui, if *is_dir { tr("New folder") } else { tr("New file") }, None, &theme, "create_close");

        let (changed, mut submit) = name_field(ui, &theme, name, first_frame, !*is_dir);
        if changed {
            *error = None;
            *edited = true;
        }
        if let Some(err) = error.as_ref() {
            ui.label(egui::RichText::new(err).size(material::FONT_CAPTION).color(theme.red));
        }

        // Starting points for a file: nothing, a built-in skeleton, or a file from the templates folder
        if !*is_dir && templates.len() > 1 {
            material::section_label(ui, tr("Template"), &theme);
            let mut picked = None;
            material::group_card(ui, &theme, |ui| {
                egui::ScrollArea::vertical().max_height(material::ENTRY_HEIGHT * 5.0 + 8.0).auto_shrink([false, true]).id_salt("create_templates").show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    for (i, t) in templates.iter().enumerate() {
                        if nav_item(ui, ("create_tpl", i), t.icon, &t.name, &theme, *template == i).clicked() {
                            picked = Some(i);
                        }
                    }
                });
            });
            if let Some(i) = picked {
                // What the template picked before put at the end of the name, which the new one replaces
                let old_ext = templates.get(*template).and_then(|t| t.extension()).map(str::to_owned);
                *template = i;
                let chosen = &templates[i];
                let stem_of = |n: &str| match n.rfind('.') {
                    Some(at) if at > 0 => n[..at].to_owned(),
                    _ => n.to_owned(),
                };
                // A name nobody has typed follows the template; a typed one only changes its extension
                let base = if *edited {
                    let without_old = old_ext.filter(|e| name.ends_with(&format!(".{e}"))).map(|e| name[..name.len() - e.len() - 1].to_owned());
                    match chosen.extension() {
                        Some(ext) => format!("{}.{ext}", without_old.unwrap_or_else(|| stem_of(name))),
                        None => without_old.unwrap_or_else(|| name.clone()),
                    }
                } else {
                    chosen.file_name.clone()
                };
                *name = if *edited { base } else { self.free_name(&base) };
                *first_frame = true;
            }
        }

        let footer = material::dialog_footer(ui, &theme, FooterSpec::new("create", icons::CHECK, tr("Create")));
        submit |= footer.primary;
        close |= footer.cancel;
        if submit {
            match self.create_entry(*is_dir, name, templates.get(*template)) {
                Ok(()) => close = true,
                Err(err) => *error = Some(err),
            }
        }
        close
    }

    fn rename_dialog_contents(&mut self, ui: &mut egui::Ui, dialog: &mut Dialog) -> bool {
        let Dialog::Rename { path, name, error, first_frame } = dialog else { return false };
        let theme = self.theme;
        let mut close = material::dialog_header(ui, tr("Rename"), None, &theme, "rename_close");

        let (changed, mut submit) = name_field(ui, &theme, name, first_frame, !path.is_dir());
        if changed {
            *error = None;
        }
        if let Some(err) = error.as_ref() {
            ui.label(egui::RichText::new(err).size(material::FONT_CAPTION).color(theme.red));
        }

        let footer = material::dialog_footer(ui, &theme, FooterSpec::new("rename", icons::CHECK, tr("Rename")));
        submit |= footer.primary;
        close |= footer.cancel;
        if submit {
            match self.rename_entry(path, name) {
                Ok(()) => close = true,
                Err(err) => *error = Some(err),
            }
        }
        close
    }

    fn confirm_dialog_contents(&mut self, ui: &mut egui::Ui, dialog: &mut Dialog) -> bool {
        let Dialog::Confirm { title, body, confirm, action } = dialog else { return false };
        let theme = self.theme;
        let mut close = material::dialog_header(ui, title, None, &theme, "confirm_close");
        ui.label(egui::RichText::new(body.as_str()).size(material::FONT_BODY).color(theme.subtext0));

        let replacing = matches!(action, ConfirmAction::ReplaceFile { .. });
        let icon = if replacing { icons::CHECK } else { icons::DELETE_FOREVER };
        let footer = material::dialog_footer(ui, &theme, FooterSpec { danger: true, ..FooterSpec::new("confirm", icon, confirm) });
        close |= footer.cancel;
        if footer.primary {
            match std::mem::replace(action, ConfirmAction::EmptyTrash) {
                ConfirmAction::DeleteForever(paths) => self.delete_forever(paths),
                ConfirmAction::EmptyTrash => self.empty_trash(),
                ConfirmAction::Plugin(plugin, id, paths) => self.run_plugin_confirmed(ui.ctx(), plugin, &id, &paths),
                ConfirmAction::ReplaceFile { mut queue, answer } => {
                    if queue.is_empty() {
                        self.chooser_answer_with(&answer);
                    }
                    let (next_title, next_body) = Self::replace_question(&queue.remove(0));
                    (*title, *body) = (next_title, next_body);
                    *action = ConfirmAction::ReplaceFile { queue, answer };
                    return false;
                }
            }
            close = true;
        }
        close
    }

    fn alert_dialog_contents(&mut self, ui: &mut egui::Ui, dialog: &mut Dialog) -> bool {
        let Dialog::Alert { title, body } = dialog else { return false };
        let theme = self.theme;
        let mut close = material::dialog_header(ui, title, None, &theme, "alert_close");
        ui.label(egui::RichText::new(body.as_str()).size(material::FONT_BODY).color(theme.subtext0));

        ui.add_space(8.0);
        // Fixed height: a bare right-to-left layout would claim all remaining height and stretch the card
        ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), 36.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
            close |= material::button(ui, "alert_ok", Some(icons::CHECK), tr("Got it"), &theme, ButtonKind::Filled, true).clicked();
        });
        close |= ui.input(|i| i.key_pressed(egui::Key::Enter));
        if close {
            // Dismissing the "can't move over itself" notice drops the pending cut, like Nautilus
            self.clipboard = None;
        }
        close
    }

    /// Dolphin's question for an executable script: run it, or open it to read.
    fn run_script_contents(&mut self, ui: &mut egui::Ui, dialog: &mut Dialog) -> bool {
        let Dialog::RunScript { path } = dialog else { return false };
        let theme = self.theme;
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let mut close = material::dialog_header(ui, &trf("Run “{}”?", &[&name]), None, &theme, "run_script_close");
        ui.label(egui::RichText::new(tr("This file is an executable script. Run it as a program, or open it to see what it does.")).size(material::FONT_BODY).color(theme.subtext0));

        let footer = material::dialog_footer(ui, &theme, FooterSpec { extra: Some(tr("Open")), ..FooterSpec::new("run_script", icons::PLAY, tr("Run")) });
        close |= footer.cancel;
        if footer.primary {
            if let Err(err) = apps::run_program(path) {
                self.set_toast(trf("Failed to open file: {}", &[&err]));
            }
            close = true;
        } else if footer.extra {
            let path = path.clone();
            self.open_script_as_text(&path);
            // The Open with dialog, when it asks for the app, takes this one's place
            close = self.dialog.is_none();
        }
        close
    }

    /// Open a script in the app set for its type, else in the one for plain text (a script is
    /// text, but the MIME database no longer says so for every kind); with neither, ask which.
    fn open_script_as_text(&mut self, path: &Path) {
        let installed = self.installed_apps();
        let mime = apps::mime_of(path);
        let app = [mime.as_str(), "text/plain"]
            .into_iter()
            .filter_map(apps::default_for)
            .find_map(|id| installed.iter().find(|a| a.id == id).cloned());
        match app {
            Some(app) => {
                if let Err(err) = apps::launch(&app, path) {
                    self.set_toast(trf("Failed to start {}: {}", &[&app.name, &err]));
                }
            }
            None => self.open_open_with(path.to_path_buf()),
        }
    }

    fn open_batch_rename(&mut self, paths: Vec<PathBuf>) {
        let entries = paths
            .into_iter()
            .map(|path| {
                let modified = path.symlink_metadata().ok().and_then(|m| m.modified().ok());
                let stamp = crate::fs::props::format_datetime(modified);
                let date = stamp.get(..10).filter(|d| d.as_bytes().get(4) == Some(&b'-')).unwrap_or("").to_owned();
                RenameEntry { is_dir: path.is_dir(), path, date }
            })
            .collect();
        self.dialog = Some(Dialog::BatchRename { entries, rules: RenameRules::new(), first_frame: true });
    }

    /// Pins, folder icons and default apps follow a path that was renamed.
    fn retarget_path(&mut self, old: &Path, target: &Path) {
        self.plugins.file_op_done(&crate::plugins::FileOpEvent::Moved(vec![(old.to_path_buf(), target.to_path_buf())]));
        self.forget_sizes([old, target]);
        if let Some(idx) = self.pins.iter().position(|p| p.as_path() == old) {
            self.pins[idx] = target.to_path_buf();
            Place::save_pins(&self.pins);
        }
        if let Some(idx) = self.bookmarks.iter().position(|p| p.as_path() == old) {
            self.bookmarks[idx] = target.to_path_buf();
            Place::save_bookmarks(&self.bookmarks);
        }
        if let Some(icon) = self.folder_icons.remove(old) {
            self.folder_icons.insert(target.to_path_buf(), icon);
            save_folder_icons(&self.folder_icons);
        }
        crate::fs::places::move_folder_glyph(old, target);
        crate::fs::places::move_folder_color(old, target);
        if let Some(app) = self.open_overrides.remove(old) {
            self.open_overrides.insert(target.to_path_buf(), app);
            apps::save_overrides(&self.open_overrides);
        }
    }

    /// Refresh the listing after a batch rename and keep the renamed items selected.
    fn finish_batch_rename(&mut self, done: &[(PathBuf, PathBuf)]) {
        for (old, new) in done {
            self.retarget_path(old, new);
        }
        if !done.is_empty() {
            let back = done.iter().map(|(old, new)| (new.clone(), old.clone())).collect();
            self.history.record(UndoEntry::new(trn(done.len(), "Renaming of {} item", "Renaming of {} items"), vec![Edit::Renames(back)]));
        }
        if self.is_mixed_listing() {
            for (old, new) in done {
                if let Some(idx) = self.items.iter().position(|i| &i.path == old)
                    && let Some(item) = FileItem::from_path(new) {
                        self.items[idx] = item;
                    }
            }
        } else {
            self.reload_items();
        }
        self.selection = done.iter().filter_map(|(_, new)| self.items.iter().position(|i| &i.path == new)).collect();
        self.selected_index = self.selection.iter().next().copied();
        self.anchor = self.selected_index;
        self.last_cursor = self.selected_index;
    }

    fn batch_rename_contents(&mut self, ui: &mut egui::Ui, dialog: &mut Dialog) -> bool {
        let Dialog::BatchRename { entries, rules, first_frame } = dialog else { return false };
        let theme = self.theme;
        let names = batch_rename::preview(entries, rules);
        let problem = batch_rename::problem(entries, &names);
        let old_name = |e: &RenameEntry| e.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let changed = entries.iter().zip(&names).any(|(e, n)| old_name(e) != *n);
        let (mut close, mut submit) = (false, false);

        // Cancel and Rename at the corners, the title between them
        let (row, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), material::BUTTON_HEIGHT), egui::Sense::hover());
        ui.painter().text(
            row.center(),
            egui::Align2::CENTER_CENTER,
            trf("Rename {} items", &[&entries.len()]),
            egui::FontId::proportional(material::FONT_TITLE),
            theme.text,
        );
        ui.scope_builder(egui::UiBuilder::new().max_rect(row).layout(egui::Layout::left_to_right(egui::Align::Center)), |ui| {
            close |= material::button(ui, "br_cancel", None, tr("Cancel"), &theme, ButtonKind::Tonal, true).clicked();
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let ready = problem.is_none() && changed;
                submit |= material::button(ui, "br_go", None, tr("Rename"), &theme, ButtonKind::Filled, ready).clicked() && ready;
            });
        });

        ui.vertical_centered(|ui| {
            let current = usize::from(rules.mode == RenameMode::Replace);
            if let Some(i) = segmented(ui, "br_mode", &[tr("Use a template"), tr("Find and replace")], current, &theme) {
                rules.mode = if i == 0 { RenameMode::Template } else { RenameMode::Replace };
                *first_frame = true;
            }
        });

        let font = egui::FontId::proportional(material::FONT_SUBTITLE);
        let field = |ui: &mut egui::Ui, text: &mut String, hint: &str, focus: bool| {
            let mut enter = false;
            material::input_frame(&theme).show(ui, |ui| {
                let out = egui::TextEdit::singleline(text)
                    .frame(egui::Frame::NONE)
                    .desired_width(f32::INFINITY)
                    .hint_text(hint)
                    .font(font.clone())
                    .show(ui);
                if focus {
                    out.response.request_focus();
                }
                enter = out.response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            });
            enter
        };
        let focus = std::mem::take(first_frame);
        match rules.mode {
            RenameMode::Template => {
                submit |= field(ui, &mut rules.template, tr("Template"), focus);
                ui.horizontal_wrapped(|ui| {
                    for (token, label) in batch_rename::TOKENS {
                        if chip(ui, ("br_token", label), None, &format!("+ {}", tr(label)), &theme, false).clicked() {
                            rules.template.push_str(token);
                        }
                    }
                });
            }
            RenameMode::Replace => {
                submit |= field(ui, &mut rules.find, tr("Text to find"), focus);
                submit |= field(ui, &mut rules.replace, tr("Replace with"), false);
            }
        }

        egui::CollapsingHeader::new(egui::RichText::new(tr("More options")).size(material::FONT_CAPTION).color(theme.subtext1))
            .id_salt("br_more")
            .show(ui, |ui| {
                if rules.mode == RenameMode::Replace {
                    ui.horizontal_wrapped(|ui| {
                        if chip(ui, "br_match_case", None, tr("Match case"), &theme, rules.match_case).clicked() {
                            rules.match_case = !rules.match_case;
                        }
                    });
                }
                ui.columns(2, |cols| {
                    field(&mut cols[0], &mut rules.prefix, tr("Add at start"), false);
                    field(&mut cols[1], &mut rules.suffix, tr("Add at end"), false);
                });
                ui.columns(2, |cols| {
                    field(&mut cols[0], &mut rules.trim_start, tr("Remove first N characters"), false);
                    field(&mut cols[1], &mut rules.trim_end, tr("Remove last N characters"), false);
                });
                material::section_label(ui, tr("Letter case"), &theme);
                ui.horizontal_wrapped(|ui| {
                    for (case, label) in batch_rename::Case::ALL {
                        if chip(ui, ("br_case", label), None, tr(label), &theme, rules.case == case).clicked() {
                            rules.case = case;
                        }
                    }
                });
                material::section_label(ui, tr("Spaces"), &theme);
                ui.horizontal_wrapped(|ui| {
                    for (spaces, label) in batch_rename::Spaces::ALL {
                        if chip(ui, ("br_spaces", label), None, tr(label), &theme, rules.spaces == spaces).clicked() {
                            rules.spaces = spaces;
                        }
                    }
                    if chip(ui, "br_lower_ext", None, tr("Lowercase extension"), &theme, rules.lowercase_ext).clicked() {
                        rules.lowercase_ext = !rules.lowercase_ext;
                    }
                });
                if rules.mode == RenameMode::Template {
                    material::section_label(ui, tr("Numbering"), &theme);
                    ui.horizontal_wrapped(|ui| {
                        for (order, label) in batch_rename::Order::ALL {
                            if chip(ui, ("br_order", label), None, tr(label), &theme, rules.order == order).clicked() {
                                rules.order = order;
                            }
                        }
                    });
                    ui.columns(2, |cols| {
                        field(&mut cols[0], &mut rules.start, tr("Start at"), false);
                        field(&mut cols[1], &mut rules.step, tr("Step"), false);
                    });
                }
            });

        // Old name → new name for every file
        let max_height = (ui.ctx().content_rect().height() - 380.0).clamp(120.0, 320.0);
        material::group_card(ui, &theme, |ui| {
            egui::ScrollArea::vertical().max_height(max_height).auto_shrink([false, true]).id_salt("br_scroll").show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for (entry, new) in entries.iter().zip(&names) {
                    let old = old_name(entry);
                    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 32.0), egui::Sense::hover());
                    let half = (rect.width() - 36.0) / 2.0;
                    let paint = |x: f32, text: &str, color: egui::Color32| {
                        let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), egui::FontId::proportional(material::FONT_BODY), color);
                        job.wrap = egui::text::TextWrapping::truncate_at_width(half.max(10.0));
                        let galley = ui.painter().layout_job(job);
                        ui.painter().galley(egui::pos2(x, rect.center().y - galley.size().y / 2.0), galley, color);
                    };
                    paint(rect.left() + 10.0, &old, theme.subtext1);
                    material::paint_icon(ui.painter(), egui::pos2(rect.left() + 10.0 + half + 14.0, rect.center().y), icons::ARROW_FORWARD, material::ICON_XS, theme.subtext1);
                    paint(rect.left() + 10.0 + half + 28.0, new, if old_name(entry) == *new { theme.subtext1 } else { theme.text });
                }
            });
        });
        if let Some(err) = &problem {
            ui.label(egui::RichText::new(err).size(material::FONT_CAPTION).color(theme.red));
        }

        if submit && problem.is_none() && changed {
            let (done, error) = batch_rename::apply(entries, &names);
            let count = done.len();
            self.finish_batch_rename(&done);
            match error {
                None => self.set_toast(trn(count, "Renamed {} item", "Renamed {} items")),
                Some(err) => self.set_toast(trf("Renamed {} items, then: {}", &[&count, &err])),
            }
            close = true;
        }
        close
    }

    /// Copy to / Move to / Extract to: a window of its own with the places on the left, a path
    /// bar on top and the subfolders of the current folder to browse.
    ///
    /// Declared each frame of the main window; its contents are drawn by its own redraws, so it
    /// keeps up when the main window is out of sight.
    fn render_picker(&mut self, ctx: &egui::Context) {
        let Some(picker) = self.picker.as_ref() else {
            chrome::reap_closed_viewport(ctx, egui::ViewportId::from_hash_of("ski_folder_picker"));
            return;
        };
        let title = match picker.op {
            _ if picker.icon_for.is_some() => tr("Folder icon"),
            TransferOp::Copy => tr("Copy to"),
            TransferOp::Move => tr("Move to"),
            TransferOp::Extract => tr("Extract to"),
        };
        let what = match &picker.icon_for {
            Some(f) => format!("“{}”", f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()),
            None => Self::describe_count(&picker.items),
        };
        let builder = chrome::viewport(format!("{title} — {what}"))
            .with_inner_size([880.0, 600.0])
            .with_min_inner_size([560.0, 380.0]);
        let app = settings_window::AppPtr::new(self);
        ctx.show_viewport_deferred(egui::ViewportId::from_hash_of("ski_folder_picker"), builder, move |ui, _class| {
            // SAFETY: see `AppPtr`; the app outlives every window
            let app = unsafe { &mut *app.get() };
            app.picker_ui(ui);
            app.copy_text_out(ui.ctx());
        });
    }

    fn picker_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let Some(mut picker) = self.picker.take() else {
            chrome::close_own_viewport(&ctx);
            return;
        };
        let theme = self.theme;
        let icon_for = picker.icon_for.clone();
        let verb = match picker.op {
            _ if icon_for.is_some() => tr("Set icon"),
            TransferOp::Copy => tr("Copy"),
            TransferOp::Move => tr("Move"),
            TransferOp::Extract => tr("Extract"),
        };
        let what = match &icon_for {
            Some(f) => format!("“{}”", f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()),
            None => Self::describe_count(&picker.items),
        };
        let has_icon = icon_for.as_ref().is_some_and(|f| self.folder_icons.contains_key(f));
        let mut reset = false;

        let mut confirmed = false;
        let mut cancelled = false;
        let mut goto: Option<PathBuf> = None;
        let places = &self.places;
        let pins = &self.pins;
        if ctx.input(|i| i.viewport().close_requested() || i.key_pressed(egui::Key::Escape)) {
            cancelled = true;
        }
        Self::window_resize_edges(&ctx);

        chrome::sidebar(ui, "pk_places", chrome::SIDEBAR_WIDTH, &theme, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                for (idx, place) in places.iter().enumerate() {
                    if place.kind != PlaceKind::Folder || trash::contains(&place.path) {
                        continue;
                    }
                    if nav_item(ui, ("pk_place", idx), place.icon, &tr_dyn(&place.name), &theme, picker.dir == place.path).clicked() {
                        goto = Some(place.path.clone());
                    }
                }
                if !pins.is_empty() {
                    material::divider(ui, &theme);
                }
                for pin in pins {
                    let name = pin.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| pin.display().to_string());
                    if nav_item(ui, ("pk_pin", pin), icons::FOLDER, &name, &theme, picker.dir == *pin).clicked() {
                        goto = Some(pin.clone());
                    }
                }
            });
        });

        chrome::header(ui, "pk_path", &theme, |ui| {
            // No title bar of its own: the empty parts of the header drag the window
            chrome::drag_area(ui, ui.max_rect().expand2(egui::vec2(HEADER_MARGIN as f32, 4.0)), ui.scope_id().with("pk_drag"));
            ui.allocate_ui_with_layout(
                egui::vec2(ui.available_width(), CONTROL_HEIGHT),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.spacing_mut().item_spacing.x = TITLE_GAP;
                    let can_up = picker.dir.parent().is_some();
                    if icon_button(ui, "pk_up", icons::ARROW_UP, &theme, can_up, tr("Parent folder")).clicked()
                        && let Some(parent) = picker.dir.parent() {
                            goto = Some(parent.to_path_buf());
                        }
                    let (rect, _) = ui.allocate_exact_size(egui::vec2((ui.available_width() - CLOSE_GAP - 24.0).max(40.0), CONTROL_HEIGHT), egui::Sense::hover());
                    // The main header's address pill while it is being edited
                    ui.painter().rect_filled(rect, material::pill(rect), theme.surface0);
                    let edit_rect = egui::Rect::from_min_max(egui::pos2(rect.left() + 16.0, rect.top()), egui::pos2(rect.right() - 12.0, rect.bottom()));
                    let resp = material::put_over(
                        ui,
                        edit_rect,
                        egui::TextEdit::singleline(&mut picker.path_input)
                            .frame(egui::Frame::NONE)
                            .align(egui::Align2::LEFT_CENTER)
                            .font(egui::FontId::proportional(material::FONT_BODY))
                            .hint_text(tr("Type a folder path and press Enter")),
                    );
                    if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        let typed = PathBuf::from(picker.path_input.trim());
                        if typed.is_dir() {
                            goto = Some(typed.canonicalize().unwrap_or(typed));
                        } else {
                            picker.path_input = picker.dir.to_string_lossy().into_owned();
                        }
                    }
                    ui.add_space(CLOSE_GAP - TITLE_GAP);
                    if material::filled_icon_button(ui, "pk_close", icons::CLOSE, &theme, material::CLOSE_BUTTON, tr("Close"), None).clicked() {
                        cancelled = true;
                    }
                },
            );
        });

        chrome::footer(ui, "pk_footer", &theme, |ui| {
            let dest = picker.chosen.as_ref().unwrap_or(&picker.dir);
            let name = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| dest.display().to_string());
            // Choosing an icon needs an image; a destination can always be the open folder
            let ready = icon_for.is_none() || picker.chosen.as_ref().is_some_and(|c| !c.is_dir());
            // The buttons first, so a long name or a narrow window (a tiled one) shortens the text, never them
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                confirmed |= material::button(ui, "pk_go", Some(icons::CHECK), verb, &theme, ButtonKind::Filled, ready).clicked() && ready;
                cancelled |= material::button(ui, "pk_cancel", None, tr("Cancel"), &theme, ButtonKind::Text, true).clicked();
                if has_icon {
                    reset |= material::button(ui, "pk_reset", None, tr("Reset"), &theme, ButtonKind::Text, true).clicked();
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    if icon_for.is_some() {
                        let text = if ready { trf("Icon for {}: “{}”", &[&what, &name]) } else { trf("Choose an image for {}", &[&what]) };
                        ui.add(egui::Label::new(egui::RichText::new(text).size(material::FONT_BODY).color(theme.text)).truncate());
                    } else {
                        // The destination keeps at least half of the room; what is moved gets the rest
                        let room = ui.available_width();
                        let dest = egui::RichText::new(format!("“{name}”")).size(material::FONT_BODY).color(theme.text);
                        let dest_width = egui::WidgetText::from(dest.clone()).into_galley(ui, Some(egui::TextWrapMode::Extend), f32::INFINITY, egui::TextStyle::Body).size().x;
                        let caption_room = (room - dest_width.min(room / 2.0) - ui.spacing().item_spacing.x).max(0.0);
                        ui.scope(|ui| {
                            ui.set_max_width(caption_room);
                            ui.add(egui::Label::new(egui::RichText::new(trf("{} {} to", &[&verb, &what])).size(material::FONT_CAPTION).color(theme.subtext1)).truncate());
                        });
                        ui.add(egui::Label::new(dest).truncate());
                    }
                });
            });
        });

        chrome::content(ui, &theme, |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).id_salt("pk_scroll").show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                let mut pick = None;
                for folder in &picker.folders {
                    let label = folder.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let resp = nav_item(ui, ("pk_folder", folder), icons::FOLDER, &label, &theme, picker.chosen.as_ref() == Some(folder));
                    if resp.double_clicked() {
                        goto = Some(folder.clone());
                    } else if resp.clicked() {
                        pick = Some(folder.clone());
                    }
                }
                // A folder of thousands of pictures: rows out of view only take their place
                let clip = ui.clip_rect();
                let mut row_h: Option<f32> = None;
                for image in &picker.images {
                    if let Some(h) = row_h {
                        let slot = egui::Rect::from_min_size(ui.cursor().min, egui::vec2(ui.available_width(), h));
                        if !slot.intersects(clip) && picker.chosen.as_ref() != Some(image) {
                            ui.allocate_space(slot.size());
                            continue;
                        }
                    }
                    let label = image.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let resp = nav_item(ui, ("pk_image", image), icons::IMAGE, &label, &theme, picker.chosen.as_ref() == Some(image));
                    row_h = Some(resp.rect.height());
                    if resp.double_clicked() {
                        picker.chosen = Some(image.clone());
                        confirmed = true;
                    } else if resp.clicked() {
                        pick = Some(image.clone());
                    }
                }
                if pick.is_some() {
                    picker.chosen = pick;
                }
                if picker.folders.is_empty() && picker.images.is_empty() {
                    material::empty_state(ui, &theme, icons::FOLDER, tr("No subfolders"), Some(tr("Choose this folder with the button below")));
                }
            });
        });

        if let Some(target) = goto {
            picker.enter(target);
        }
        if let Some(folder) = icon_for {
            if reset {
                self.apply_folder_icon(&folder, None);
            } else if confirmed && let Some(image) = picker.chosen.as_ref().filter(|c| !c.is_dir()) {
                self.apply_folder_icon(&folder, Some(image));
            } else if !cancelled {
                self.picker = Some(picker);
            }
        } else if confirmed {
            let dest = picker.chosen.clone().unwrap_or_else(|| picker.dir.clone());
            self.transfer(picker.op, picker.items, dest);
        } else if !cancelled {
            self.picker = Some(picker);
        }
        if self.picker.is_none() {
            chrome::close_own_viewport(&ctx);
            // What was done here is drawn by the main window, which gets its turn when it can
            ctx.request_repaint_of(egui::ViewportId::ROOT);
        }
    }

    fn compress_contents(&mut self, ui: &mut egui::Ui, dialog: &mut Dialog) -> bool {
        let Dialog::Compress { sources, name, format, first_frame } = dialog else { return false };
        let theme = self.theme;
        let mut close = material::dialog_header(ui, tr("Compress"), Some(&Self::describe_count(sources)), &theme, "cz_close");

        let mut submit = false;
        material::input_frame(&theme).show(ui, |ui| {
            ui.horizontal(|ui| {
                let font = egui::FontId::proportional(material::FONT_SUBTITLE);
                let ext_w = ui.painter().layout_no_wrap(format.extension().to_owned(), font.clone(), theme.subtext1).size().x;
                let output = egui::TextEdit::singleline(name)
                    .frame(egui::Frame::NONE)
                    .desired_width(ui.available_width() - ext_w - ui.spacing().item_spacing.x)
                    .font(font)
                    .show(ui);
                if *first_frame {
                    output.response.request_focus();
                    *first_frame = false;
                }
                if output.response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    submit = true;
                }
                ui.label(egui::RichText::new(format.extension()).size(material::FONT_SUBTITLE).color(theme.subtext1));
            });
        });
        ui.horizontal_wrapped(|ui| {
            for candidate in ArchiveFormat::ALL {
                if !candidate.available() {
                    continue;
                }
                if chip(ui, ("cz_format", candidate.extension()), None, candidate.extension(), &theme, *format == candidate).clicked() {
                    *format = candidate;
                }
            }
        });

        let footer = material::dialog_footer(ui, &theme, FooterSpec { enabled: !name.trim().is_empty(), ..FooterSpec::new("cz", icons::COMPRESS, tr("Compress")) });
        submit |= footer.primary;
        close |= footer.cancel;

        if submit && !name.trim().is_empty() {
            let file_name = format!("{}{}", name.trim().replace('/', "_"), format.extension());
            let out = ops::unique_path(&self.current_path, std::ffi::OsStr::new(&file_name), "copy");
            let (sources, format) = (sources.clone(), *format);
            let shown = out.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let title = trf("Compressing into {}", &[&shown]);
            self.engine.spawn(JobKind::Compress, title, String::new(), move |w| match ops::compress(&sources, &out, format, &w.shared) {
                Ok(()) => Outcome::done(trf("Created “{}”", &[&shown])).with(Effect::Record(UndoEntry::new(trf("Compression into {}", &[&shown]), vec![Edit::Trash(out)]))),
                Err(err) if engine::is_cancel(&err) => Outcome::done(tr("Cancelled").to_owned()),
                Err(err) => Outcome::failed(err.to_string()),
            });
            close = true;
        }
        close
    }

    fn open_open_with(&mut self, path: PathBuf) {
        let is_dir = path.is_dir();
        let mime = if is_dir { apps::FOLDER_MIME.to_owned() } else { apps::mime_of(&path) };
        let mut installed: Vec<AppEntry> = self.installed_apps().to_vec();
        // Ski opens folders itself, and the system default for folders is a file manager (often Ski):
        // a folder lists the other programs that take one, such as code editors, with the last one
        // picked for a folder first and preselected
        let current = if is_dir {
            installed.retain(|a| a.id != apps::OWN_DESKTOP_ID);
            apps::last_folder_app()
        } else {
            self.open_overrides.get(&path).cloned().or_else(|| apps::default_for(&mime))
        };
        let default = current.as_deref().and_then(|id| installed.iter().position(|a| a.id == id));
        let recommended: Vec<usize> = apps::apps_for(&installed, &mime, None)
            .into_iter()
            .filter_map(|a| installed.iter().position(|b| b.id == a.id))
            .filter(|i| Some(*i) != default)
            .collect();
        let others: Vec<usize> = (0..installed.len()).filter(|i| Some(*i) != default && !recommended.contains(i)).collect();
        self.dialog = Some(Dialog::OpenWith {
            path,
            mime,
            apps: installed,
            default,
            recommended,
            others,
            selected: default,
            query: String::new(),
            first_frame: true,
            for_file: false,
            for_type: false,
        });
    }

    fn open_with_contents(&mut self, ui: &mut egui::Ui, dialog: &mut Dialog) -> bool {
        let Dialog::OpenWith { path, mime, apps: listed, default, recommended, others, selected, query, first_frame, for_file, for_type } = dialog else { return false };
        let theme = self.theme;
        let is_dir = mime.as_str() == apps::FOLDER_MIME;
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.to_string_lossy().into_owned());
        let kind = if is_dir { tr("Folder") } else { mime.as_str() };
        let mut close = material::dialog_header(ui, tr("Open with"), Some(&format!("{name} · {kind}")), &theme, "ow_close");

        // Search over every installed application
        material::input_frame(&theme).show(ui, |ui| {
            ui.horizontal(|ui| {
                material::input_icon(ui, icons::SEARCH, material::ICON_SM, theme.subtext1);
                let resp = ui.add(
                    egui::TextEdit::singleline(query)
                        .frame(egui::Frame::NONE)
                        .desired_width(f32::INFINITY)
                        .hint_text(tr("Search applications"))
                        .font(egui::FontId::proportional(material::FONT_BODY)),
                );
                if *first_frame {
                    resp.request_focus();
                    *first_frame = false;
                }
            });
        });

        let needle = query.trim().to_lowercase();
        let matches = |i: &usize| needle.is_empty() || listed[*i].name.to_lowercase().contains(&needle);
        let sections: [(&str, Vec<usize>); 3] = [
            (if is_dir { tr("Last used") } else { tr("Default") }, default.iter().copied().filter(matches).collect()),
            (tr("Recommended"), recommended.iter().copied().filter(matches).collect()),
            (tr("Other applications"), others.iter().copied().filter(matches).collect()),
        ];

        let max_height = (ui.ctx().content_rect().height() - 330.0).clamp(160.0, 380.0);
        let mut launch = false;
        // The application list sits in a box of its own
        material::group_card(ui, &theme, |ui| {
            if sections.iter().all(|(_, rows)| rows.is_empty()) {
                ui.add_space(6.0);
                material::hint_label(ui, tr("No applications found"), &theme);
                ui.add_space(6.0);
            }
            egui::ScrollArea::vertical().max_height(max_height).auto_shrink([false, true]).id_salt("ow_scroll").show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                for (title, rows) in &sections {
                    if rows.is_empty() {
                        continue;
                    }
                    material::section_label(ui, title, &theme);
                    for &idx in rows {
                        let app = &listed[idx];
                        let is_pinned = self.open_overrides.get(path.as_path()) == Some(&app.id);
                        let label = if is_pinned { trf("{}  ·  this file", &[&app.name]) } else { app.name.clone() };
                        // Icons are only resolved and decoded for rows that are actually on screen
                        let probe = egui::Rect::from_min_size(ui.cursor().min, egui::vec2(ui.available_width(), 44.0));
                        let tex = if ui.is_rect_visible(probe) { self.app_icon(ui.ctx(), app) } else { None };
                        let resp = app_row(ui, ("open_with_app", idx), tex.as_ref(), &label, &theme, *selected == Some(idx));
                        if resp.clicked() {
                            *selected = Some(idx);
                        }
                        if resp.double_clicked() {
                            launch = true;
                        }
                    }
                }
            });
        });

        // Opening a folder in Ski never goes through these, so they would do nothing for one
        if !is_dir {
            material::group_card(ui, &theme, |ui| {
                if material::switch_row(ui, "ow_file", icons::FILE, tr("Always for this file"), &theme, *for_file).clicked() {
                    *for_file = !*for_file;
                }
                if material::switch_row(ui, "ow_type", icons::APPS, tr("Always for this file type"), &theme, *for_type).clicked() {
                    *for_type = !*for_type;
                }
            });
        }

        let has_choice = self.open_overrides.contains_key(path.as_path());
        let footer = material::dialog_footer(
            ui,
            &theme,
            FooterSpec { enabled: selected.is_some(), extra: has_choice.then_some(tr("Forget file choice")), ..FooterSpec::new("ow", icons::OPEN, tr("Open")) },
        );
        close |= footer.cancel;
        launch |= footer.primary;
        if footer.extra {
            self.open_overrides.remove(path.as_path());
            apps::save_overrides(&self.open_overrides);
            self.set_toast(tr("File choice removed"));
            close = true;
        }

        if launch
            && let Some(app) = selected.and_then(|i| listed.get(i)) {
                match apps::launch(app, path) {
                    Ok(()) => {
                        if is_dir {
                            apps::save_last_folder_app(&app.id);
                        } else {
                            recent::record(path);
                        }
                        if *for_file {
                            self.open_overrides.insert(path.clone(), app.id.clone());
                            apps::save_overrides(&self.open_overrides);
                        }
                        if *for_type {
                            if apps::set_default(mime, &app.id) {
                                self.set_toast(trf("{} is now the default for {}", &[&app.name, &mime]));
                            } else {
                                self.set_toast(tr("Could not change the default application"));
                            }
                        }
                        close = true;
                    }
                    Err(err) => self.set_toast(trf("Failed to start {}: {}", &[&app.name, &err])),
                }
            }
        close
    }

    /// Pick an image for a folder in the same window as Move to.
    fn open_icon_dialog(&mut self, folder: PathBuf) {
        let start = self
            .folder_icons
            .get(&folder)
            .and_then(|p| p.parent())
            .filter(|p| p.is_dir())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| if folder.is_dir() { folder.clone() } else { self.current_path.clone() });
        let mut picker = Picker {
            op: TransferOp::Copy,
            items: Vec::new(),
            dir: PathBuf::new(),
            path_input: String::new(),
            chosen: None,
            folders: Vec::new(),
            icon_for: Some(folder),
            images: Vec::new(),
        };
        picker.enter(start);
        self.picker = Some(picker);
    }

    /// Set (or with `None` remove) the custom icon of a folder.
    fn apply_folder_icon(&mut self, folder: &Path, image: Option<&Path>) {
        match image {
            Some(img) => {
                self.thumbs.ensure(img);
                crate::fs::places::set_folder_glyph(folder, None);
                crate::fs::places::set_folder_color(folder, None);
                self.folder_icons.insert(folder.to_path_buf(), img.to_path_buf());
                self.set_toast(tr("Folder icon set"));
            }
            None => {
                self.folder_icons.remove(folder);
                self.set_toast(tr("Folder icon reset"));
            }
        }
        save_folder_icons(&self.folder_icons);
    }

    /// Nautilus-style properties: a centered header, then grouped cards of label / value rows.
    /// Returns true when the dialog should close.
    fn properties_contents(&mut self, ui: &mut egui::Ui, dialog: &mut Dialog) -> bool {
        let Dialog::Properties { props, scan, tab } = dialog else { return false };
        let ctx = ui.ctx().clone();
        let item = &props.item;
        let theme = self.theme;
        let mut groups = props.groups();

        // Folder totals come from the background scan
        let mut subtitle = props.kind.clone();
        if let Some(scan) = scan.as_ref() {
            use std::sync::atomic::Ordering::Relaxed;
            let s = &scan.state;
            let (size, files, folders, done) = (s.size.load(Relaxed), s.files.load(Relaxed), s.folders.load(Relaxed), s.done.load(Relaxed));
            let totals = s.totals();
            let at_least = if totals.partial { "≥ " } else { "" };
            let total = format!("{at_least}{}{}", crate::fs::file_item::format_bytes(size), if done { "" } else { tr(" so far…") });
            groups[0].1.push((tr("Total size"), format!("{total} · {} · {}", trn(files as usize, "{} file", "{} files"), trn(folders as usize, "{} folder", "{} folders"))));
            groups[0].1.push((tr("Size on disk"), format!("{at_least}{}", crate::fs::file_item::format_bytes(totals.disk))));
            if totals.partial {
                groups[0].1.push((tr("Note"), tr("Some folders couldn't be read, so the real size is larger").to_owned()));
            }
            subtitle = format!("{} · {total}", props.kind);
            if !done {
                ctx.request_repaint();
            }
        } else if !item.is_dir {
            subtitle = format!("{} · {}", props.kind, item.formatted_size());
        }
        if let Some(address) = network::display_path(&item.path) {
            groups[0].1.push((tr("Server address"), address));
        }
        for group in self.plugins.properties(item) {
            groups.push((group.title, group.rows));
        }

        let mut copied: Option<String> = None;
        let mut perm_action = perms::PermAction::default();
        let mut change_icon = false;
        let mut change_glyph = false;
        let mut change_color = false;
        let mut reset_icon = false;
        let mut toggle_bookmark_path: Option<PathBuf> = None;
        let mut close = false;

        let bookmarked = self.bookmarks.contains(&item.path);
        let (closed, heart) = material::dialog_header_with_heart(ui, tr("Properties"), None, &theme, "dlg_close", Some(bookmarked));
        close |= closed;
        if heart {
            toggle_bookmark_path = Some(item.path.clone());
        }
        if !ctx.egui_wants_keyboard_input() {
            ctx.input(|i| {
                if i.key_pressed(egui::Key::ArrowRight) {
                    *tab = 1;
                }
                if i.key_pressed(egui::Key::ArrowLeft) {
                    *tab = 0;
                }
            });
        }
        ui.add_space(2.0);

        let full = ui.available_width();
        ui.spacing_mut().item_spacing.y = 4.0;

        // Header: icon tile, name, one-line summary
        ui.vertical_centered(|ui| {
            let (tile, _) = ui.allocate_exact_size(egui::vec2(88.0, 88.0), egui::Sense::hover());
            ui.painter().rect_filled(tile, egui::CornerRadius::same(material::radius_window()), theme.surface1);
            match thumb_for(&self.thumbs, &self.folder_icons, item, self.settings.show_thumbnails) {
                Some(tex) => {
                    let size = tex.size_vec2();
                    let shown = size * (64.0 / size.x).min(64.0 / size.y);
                    egui::Image::from_texture(egui::load::SizedTexture::new(tex.id(), shown))
                        .corner_radius(egui::CornerRadius::same(material::radius_md()))
                        .paint_at(ui, egui::Rect::from_center_size(tile.center(), shown));
                }
                None => {
                    // The same drawing as in the list
                    let (glyph, color) = material::item_icon_animated(item, &theme, 0.0);
                    material::paint_item_icon(ui.painter(), item, tile.center(), 44.0, (glyph, color), 1.0);
                }
            }
            ui.add_space(6.0);
            // The name and the summary can be selected and copied; a long name wraps instead of being cut off
            ui.scope(|ui| {
                ui.set_max_width(full - 16.0);
                ui.add(egui::Label::new(egui::RichText::new(&item.name).size(17.0).color(theme.text)).wrap().selectable(true));
                ui.add(egui::Label::new(egui::RichText::new(subtitle).size(material::FONT_CAPTION).color(theme.subtext1)).wrap().selectable(true));
            });
            if item.is_dir {
                ui.add_space(6.0);
                // The three ways to customize a folder's icon, centered on one row when they fit
                // or split cleanly onto two centered rows for longer translations
                let btn_w = |label: &str| {
                    ui.painter().layout_no_wrap(label.to_owned(), egui::FontId::proportional(material::FONT_BODY), theme.text).size().x + 56.0
                };
                let gap = ui.spacing().item_spacing.x;
                let (l_icon, l_glyph, l_color) = (tr("Custom icon…"), tr("Glyph…"), tr("Accent color…"));
                let (w_icon, w_glyph, w_color) = (btn_w(l_icon), btn_w(l_glyph), btn_w(l_color));
                let all_w = w_icon + w_glyph + w_color + 2.0 * gap;
                if all_w <= full {
                    ui.horizontal(|ui| {
                        ui.add_space(((full - all_w) / 2.0).max(0.0));
                        change_icon |= material::button(ui, "props_icon", Some(icons::IMAGE), l_icon, &theme, ButtonKind::Tonal, true).clicked();
                        change_glyph |= material::button(ui, "props_glyph", Some(icons::SHAPE), l_glyph, &theme, ButtonKind::Tonal, true).clicked();
                        change_color |= material::button(ui, "props_color", Some(icons::PALETTE), l_color, &theme, ButtonKind::Tonal, true).clicked();
                    });
                } else {
                    let row1_w = w_icon + w_glyph + gap;
                    ui.horizontal(|ui| {
                        ui.add_space(((full - row1_w) / 2.0).max(0.0));
                        change_icon |= material::button(ui, "props_icon", Some(icons::IMAGE), l_icon, &theme, ButtonKind::Tonal, true).clicked();
                        change_glyph |= material::button(ui, "props_glyph", Some(icons::SHAPE), l_glyph, &theme, ButtonKind::Tonal, true).clicked();
                    });
                    ui.horizontal(|ui| {
                        ui.add_space(((full - w_color) / 2.0).max(0.0));
                        change_color |= material::button(ui, "props_color", Some(icons::PALETTE), l_color, &theme, ButtonKind::Tonal, true).clicked();
                    });
                }
                if (self.folder_icons.contains_key(&item.path)
                    || crate::fs::places::folder_glyph(&item.path).is_some()
                    || crate::fs::places::folder_color(&item.path).is_some())
                    && material::button(ui, "props_icon_reset", Some(icons::TRASH), tr("Reset icon"), &theme, ButtonKind::Text, true).clicked()
                {
                    reset_icon = true;
                }
            }
        });
        ui.add_space(6.0);
        ui.vertical_centered(|ui| {
            if let Some(i) = segmented(ui, "props_tab", &[tr("Details"), tr("Permissions")], *tab, &theme) {
                *tab = i;
            }
        });
        ui.add_space(4.0);

        // The header stays put; only the cards scroll, with the same height on both tabs so the dialog does not jump
        let body_height = (ctx.content_rect().height() - 150.0 - 224.0).clamp(160.0, 440.0);
        egui::ScrollArea::vertical()
            .min_scrolled_height(body_height)
            .max_height(body_height)
            .auto_shrink([true, false])
            .show(ui, |ui| {
                let full = ui.available_width();
                ui.spacing_mut().item_spacing.y = 4.0;

                // The labels take the room the longest one needs (translations run longer than English), up
                // to a share of the card; past that a label wraps instead of running into its value
                let label_font = egui::FontId::proportional(12.5);
                let widest = groups
                    .iter()
                    .flat_map(|(_, rows)| rows.iter())
                    .map(|(label, _)| ui.painter().layout_no_wrap(label.to_string(), label_font.clone(), theme.subtext1).size().x)
                    .fold(0.0, f32::max);
                let label_w = (widest + 14.0).clamp(102.0, ((full - 32.0) * 0.45).max(102.0));
                // A one-line label sits centred on the value's first line, as it did in its 18px slot
                let label_drop = ((18.0 - ui.painter().layout_no_wrap("A".into(), label_font.clone(), theme.subtext1).size().y) / 2.0).max(0.0);
                // Ownership belongs to the permissions tab, everything else to the details
                let ownership = tr("Ownership");
                for (title, rows) in groups.iter().filter(|(title, _)| (*title == ownership) == (*tab == 1)) {
                    material::section_label(ui, title, &theme);
                    egui::Frame::new().fill(theme.surface1).corner_radius(egui::CornerRadius::same(material::radius_container())).show(ui, |ui| {
                        ui.set_width(full);
                        ui.spacing_mut().item_spacing.y = 0.0;
                        // Each value is selectable text and wraps in full, so any part of it can be copied
                        for (idx, (label, value)) in rows.iter().enumerate() {
                            let top = ui.cursor().top();
                            if idx > 0 {
                                let line = egui::Rect::from_min_size(egui::pos2(ui.min_rect().left() + 16.0, top), egui::vec2(full - 32.0, 1.0));
                                ui.painter().rect_filled(material::snap(ui.painter(), line), 0, theme.with_alpha(theme.text, 14));
                            }
                            egui::Frame::new().inner_margin(egui::Margin { left: 16, right: 16, top: 10, bottom: 10 }).show(ui, |ui| {
                                ui.set_width(full - 32.0);
                                ui.horizontal_top(|ui| {
                                    ui.spacing_mut().item_spacing.x = 0.0;
                                    ui.allocate_ui_with_layout(egui::vec2(label_w, 18.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                                        ui.set_width(label_w - 10.0);
                                        ui.add_space(label_drop);
                                        ui.add(egui::Label::new(egui::RichText::new(*label).font(label_font.clone()).color(theme.subtext1)).wrap());
                                    });
                                    ui.add_space(10.0);
                                    ui.add(egui::Label::new(egui::RichText::new(value).size(material::FONT_BODY).color(theme.text)).wrap().selectable(true));
                                });
                            });
                        }
                    });
                    ui.add_space(6.0);
                }
                if *tab == 1 && !item.is_symlink {
                    perm_action = perms::permission_card(ui, &theme, full, item.mode, item.is_dir, perms::can_change(item));
                }
            });

        ui.add_space(6.0);
        ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), material::BUTTON_HEIGHT), egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if material::button(ui, "dlg_copy_path", Some(icons::COPY), tr("Copy path"), &theme, ButtonKind::Tonal, true).clicked() {
                copied = Some(props.item.path.to_string_lossy().into_owned());
            }
        });

        let folder = props.item.path.clone();
        if let Some(mode) = perm_action.new_mode {
            self.set_mode(props, mode);
        }
        if perm_action.apply_to_contents {
            self.apply_mode_to_contents(folder.clone(), props.item.mode & 0o7777);
            self.set_toast(tr("Changing permissions…"));
        }
        if let Some(text) = copied {
            ctx.copy_text(text);
            self.set_toast(tr("Copied to clipboard"));
        }
        if let Some(path) = toggle_bookmark_path {
            self.toggle_bookmark(path);
        }
        if reset_icon {
            self.apply_folder_icon(&folder, None);
            crate::fs::places::set_folder_glyph(&folder, None);
            crate::fs::places::set_folder_color(&folder, None);
        }
        if change_glyph {
            self.open_glyph_picker(folder);
            return false;
        }
        if change_color {
            self.open_color_picker(folder);
            return false;
        }
        if change_icon {
            self.open_icon_dialog(folder);
            return false;
        }
        close
    }
}

/// A plugin's badge: a small coloured disc with a letter, on the corner of a file's icon.
fn paint_badge(ui: &egui::Ui, theme: &SerpantinumTheme, badge: Badge, center: egui::Pos2) {
    let color = match badge.tone {
        Tone::Good => theme.green,
        Tone::Warn => theme.yellow,
        Tone::Bad => theme.red,
    };
    let painter = ui.painter();
    painter.circle_filled(center, 8.0, theme.base);
    painter.circle_filled(center, 6.5, color);
    painter.text(center, egui::Align2::CENTER_CENTER, badge.letter, egui::FontId::proportional(9.5), theme.base);
}

/// Resting on a file or folder shows a small card with its preview or icon, its full name, which a
/// tile or row may have cut short, its type, size and when it was last changed. The card grows out
/// of the spot where the pointer rests and shrinks back into it.
fn item_tooltip(resp: egui::Response, item: &FileItem, theme: &SerpantinumTheme, thumb: Option<&egui::TextureHandle>) -> egui::Response {
    const ICON: f32 = 40.0;
    const WIDTH: f32 = 300.0;
    /// Clear of the pointer itself.
    const GAP: f32 = 16.0;
    // It stays where the pointer came to rest, also when that moves on along the row
    let spot = resp.id.with("tooltip_spot");
    if resp.hovered() && !resp.is_tooltip_open() && let Some(pos) = resp.ctx.input(|i| i.pointer.hover_pos()) {
        resp.ctx.data_mut(|d| d.insert_temp(spot, pos));
    }
    let at = resp.ctx.data(|d| d.get_temp::<egui::Pos2>(spot)).unwrap_or(resp.rect.center());
    let mut tooltip = egui::Tooltip::for_enabled(&resp).gap(GAP).width(WIDTH);
    tooltip.popup = tooltip.popup.at_position(at).frame(
        egui::Frame::new()
            .fill(theme.surface0)
            .corner_radius(egui::CornerRadius::same(material::radius_container()))
            .shadow(resp.ctx.global_style().visuals.popup_shadow)
            .inner_margin(egui::Margin::same(12)),
    );
    let shown = tooltip.show(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(12.0, 4.0);
        let text = |text: &str, size: f32, color: egui::Color32| egui::RichText::new(text).size(size).color(color);
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(egui::Vec2::splat(ICON), egui::Sense::hover());
            match thumb {
                Some(tex) => material::paint_thumb(ui, tex, rect, material::radius_sm()),
                None => material::paint_item_icon(ui.painter(), item, rect.center(), ICON * 0.8, material::item_icon_animated(item, theme, 0.0), 1.0),
            }
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.add(egui::Label::new(text(&item.name, material::FONT_BODY, theme.text).strong()).wrap());
                ui.add(egui::Label::new(text(&crate::fs::props::describe(item), material::FONT_CAPTION, theme.subtext1)).wrap());
            });
        });
        ui.add_space(4.0);
        egui::Grid::new("item_tooltip").num_columns(2).spacing([12.0, 4.0]).min_col_width(ICON).show(ui, |ui| {
            for (label, value) in [(tr("Size"), item.formatted_size()), (tr("Modified"), crate::fs::props::format_datetime(item.modified))] {
                ui.label(text(label, material::FONT_CAPTION, theme.subtext0));
                ui.label(text(&value, material::FONT_CAPTION, theme.text));
                ui.end_row();
            }
        });
    });
    if let Some(card) = shown.map(|s| s.response) {
        material::popout(&resp.ctx, card.layer_id, card.rect.clamp(at), 0.88, true);
    }
    resp
}

/// Thumbnail for a row: the image itself, or a folder's custom icon.
fn thumb_for<'a>(
    thumbs: &'a Thumbnails,
    icons: &HashMap<PathBuf, PathBuf>,
    item: &FileItem,
    show_thumbnails: bool,
) -> Option<&'a egui::TextureHandle> {
    if item.is_dir {
        icons.get(&item.path).and_then(|img| thumbs.get(img))
    } else if show_thumbnails {
        thumbs.get(&item.path)
    } else {
        None
    }
}

pub(crate) fn app_row(
    ui: &mut egui::Ui,
    id_source: impl std::hash::Hash + std::fmt::Debug,
    icon: Option<&egui::TextureHandle>,
    label: &str,
    theme: &SerpantinumTheme,
    selected: bool,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 44.0), egui::Sense::click());
    let id = ui.make_persistent_id(id_source);
    let fx = material::fx(ui, id, &resp, true, &material::FxSpec::ROW);
    let sel = material::animate(ui.ctx(), id.with("sel"), selected);
    let icon_t = material::animate(ui.ctx(), id.with("ico"), icon.is_some());
    let bg = material::selectable_bg(theme, &fx, sel);
    material::paint_fill(ui.painter(), rect, material::pill(rect), bg, &fx);

    let icon_rect = egui::Rect::from_center_size(egui::pos2(rect.left() + 26.0, rect.center().y), egui::vec2(28.0, 28.0));
    if icon_t < 0.99 {
        material::paint_icon(ui.painter(), icon_rect.center(), icons::EXECUTABLE, 22.0, theme.subtext0.gamma_multiply(1.0 - icon_t));
    }
    if let Some(tex) = icon {
        ui.scope(|ui| {
            ui.set_opacity(ui.opacity() * icon_t);
            egui::Image::from_texture(egui::load::SizedTexture::new(tex.id(), icon_rect.size())).paint_at(ui, icon_rect);
        });
    }
    let color = material::lerp_color(material::lerp_color(theme.text, theme.text, fx.hover), theme.mauve, sel);
    let mut job = egui::text::LayoutJob::simple_singleline(label.to_owned(), egui::FontId::proportional(material::FONT_BODY), color);
    job.wrap = egui::text::TextWrapping::truncate_at_width((rect.width() - 64.0).max(20.0));
    let galley = ui.painter().layout_job(job);
    ui.painter().galley(egui::pos2(rect.left() + 48.0, rect.center().y - galley.size().y / 2.0), galley, color);
    resp
}

/// Single-line name entry shared by the new-item and rename dialogs. On the first frame it takes
/// focus and selects the name (without its extension when `stem_only`). Returns (changed, submitted).
fn name_field(ui: &mut egui::Ui, theme: &SerpantinumTheme, text: &mut String, first_frame: &mut bool, stem_only: bool) -> (bool, bool) {
    let (mut changed, mut submitted) = (false, false);
    material::input_frame(theme).show(ui, |ui| {
        let output = egui::TextEdit::singleline(text)
            .frame(egui::Frame::NONE)
            .desired_width(f32::INFINITY)
            .font(egui::FontId::proportional(material::FONT_SUBTITLE))
            .show(ui);
        if *first_frame {
            output.response.request_focus();
            let stem_end = match text.rfind('.') {
                Some(i) if stem_only && i > 0 => text[..i].chars().count(),
                _ => text.chars().count(),
            };
            let mut state = output.state.clone();
            state.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(stem_end))));
            state.store(ui.ctx(), output.response.id);
            *first_frame = false;
        }
        changed = output.response.changed();
        submitted = output.response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
    });
    (changed, submitted)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(groups: &[Vec<MenuEntry>]) -> Vec<Vec<String>> {
        groups
            .iter()
            .map(|g| {
                g.iter()
                    .map(|(_, label, action)| match action {
                        MenuAction::Submenu(sub) => format!("{label}[{}]", sub.iter().map(|e| e.1).collect::<Vec<_>>().join(",")),
                        _ => (*label).to_owned(),
                    })
                    .collect()
            })
            .collect()
    }

    #[test]
    fn plugin_entries_can_be_moved_hidden_and_keep_their_submenu() {
        use crate::settings::{plugin_menu_key, MenuConfig, MenuNode, SubmenuId};
        let plugin = |id: &str, label: &'static str| (icons::ADD, label, MenuAction::Plugin("git", id.to_owned(), vec![], None));
        let build = || {
            vec![
                vec![(icons::COPY, "Copy", MenuAction::Copy(vec![]))],
                vec![(icons::ADD, "Versionskontrolle", MenuAction::Submenu(vec![plugin("stage", "Stage"), plugin("diff", "Diff"), plugin("new", "Fresh")]))],
            ]
        };
        let stage = plugin_menu_key("git", "stage");
        let diff = plugin_menu_key("git", "diff");
        let git = SubmenuId::Group(crate::settings::PluginKey("git"));
        let mut groups = build();
        let config = MenuConfig {
            hidden: vec![diff],
            layout: vec![vec![MenuNode::Entry(stage)], vec![MenuNode::Submenu(git, vec![diff]), MenuNode::Entry(crate::settings::MenuKey::Copy)]],
            ..Default::default()
        };
        customize_menu(&mut groups, &config, MenuKind::File);
        // Stage moved out on its own; the hidden Diff is gone; Fresh, which the layout does not
        // know, stays in the plugin's submenu
        assert_eq!(labels(&groups), vec![vec!["Stage"], vec!["Fresh", "Copy"]]);
    }

    #[test]
    fn a_rearranged_menu_is_built_from_the_layout_and_loses_nothing() {
        use crate::settings::{MenuConfig, MenuNode, SubmenuId};
        let p = || vec![PathBuf::from("/x")];
        let build = || {
            vec![
                vec![(icons::COPY, "Copy", MenuAction::Copy(p())), (icons::CUT, "Cut", MenuAction::Cut(p()))],
                vec![(icons::MORE, "More", MenuAction::Submenu(vec![
                    (icons::DUPLICATE, "Duplicate", MenuAction::Duplicate(p())),
                    (icons::LINK, "Link", MenuAction::MakeLink(p())),
                    (icons::COMPRESS, "Compress", MenuAction::Compress(p())),
                ]))],
                // A group of plugin entries keeps its place whatever the layout says
                vec![(icons::COG, "Plugin", MenuAction::Plugin("p", "id".into(), p(), None))],
                vec![(icons::INFO, "Properties", MenuAction::Properties(PathBuf::from("/x")))],
            ]
        };
        use crate::settings::MenuKey as K;
        let config = MenuConfig {
            hidden: vec![K::Compress],
            layout: vec![
                // Duplicate out of its submenu to the top, Properties into it, Cut before Copy
                vec![MenuNode::Entry(K::Duplicate), MenuNode::Entry(K::Cut), MenuNode::Entry(K::Copy)],
                vec![MenuNode::Submenu(SubmenuId::MoreActions, vec![K::CreateLink, K::Compress, K::Properties])],
            ],
            ..Default::default()
        };
        let mut groups = build();
        customize_menu(&mut groups, &config, MenuKind::File);
        assert_eq!(
            labels(&groups),
            vec![
                vec!["Duplicate", "Cut", "Copy"],
                vec!["Plugin"],
                vec!["More actions[Link,Properties]"],
            ]
        );
        // An entry the layout does not mention stays in the menu
        let mut groups = build();
        let config = MenuConfig { layout: vec![vec![MenuNode::Entry(K::Copy)]], ..Default::default() };
        customize_menu(&mut groups, &config, MenuKind::File);
        // A group the user made keeps its name, and stays a submenu with a single entry
        let mut groups = build();
        let config = MenuConfig {
            layout: vec![vec![MenuNode::Submenu(SubmenuId::Custom(7), vec![K::Copy]), MenuNode::Entry(K::Cut)]],
            custom_groups: vec![crate::settings::CustomGroup { id: 7, name: "Mine".into(), icon: icons::MORE.into() }],
            ..Default::default()
        };
        customize_menu(&mut groups, &config, MenuKind::File);
        assert_eq!(labels(&groups)[1][..2], ["Mine[Copy]", "Cut"]);
        let all: Vec<String> = labels(&groups).concat();
        for kept in ["Copy", "Cut", "Duplicate", "Link", "Compress", "Properties", "Plugin"] {
            assert!(all.iter().any(|l| l.contains(kept)), "{kept} lost: {all:?}");
        }
    }

    #[test]
    fn a_submenu_left_with_one_entry_gives_it_back_its_full_name() {
        use crate::settings::{MenuConfig, MenuKey as K};
        let mut groups = vec![vec![(icons::NEW_TAB, "Open in", MenuAction::Submenu(vec![
            (icons::NEW_TAB, "New tab", MenuAction::OpenInNewTab(PathBuf::from("/x"))),
            (icons::NEW_WINDOW, "New window", MenuAction::OpenInNewWindow(PathBuf::from("/x"))),
        ]))]];
        let config = MenuConfig { hidden: vec![K::OpenInNewWindow], ..Default::default() };
        customize_menu(&mut groups, &config, MenuKind::Folder);
        assert_eq!(labels(&groups), vec![vec!["Open in new tab"]]);
    }

    /// Every key of a menu's default layout, to hide all of it.
    fn every_key(kind: MenuKind) -> Vec<MenuKey> {
        use crate::settings::MenuNode;
        crate::settings::default_menu_layout(kind)
            .into_iter()
            .flatten()
            .flat_map(|node| match node {
                MenuNode::Entry(key) => vec![key],
                MenuNode::Submenu(_, keys) => keys,
            })
            .collect()
    }

    /// An app in a scratch folder holding a Downloads place, a pinned folder and a pinned file.
    fn sidebar_menu_app(name: &str, settings: Settings) -> (SkiApp, PathBuf) {
        let work = std::env::temp_dir().join(format!("ski_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&work);
        std::fs::create_dir_all(work.join("Downloads")).unwrap();
        std::fs::create_dir_all(work.join("pinned")).unwrap();
        std::fs::write(work.join("pinned.txt"), "note").unwrap();
        let ctx = egui::Context::default();
        let mut app = SkiApp::new(work.clone(), SerpantinumTheme::default(), settings, &ctx);
        app.pins = vec![work.join("pinned"), work.join("pinned.txt")];
        (app, work)
    }

    /// A sidebar place follows the folder menu's settings, and its sidebar entries stay last
    /// whatever the layout, even with every folder entry hidden.
    #[test]
    fn a_place_menu_follows_the_folder_settings() {
        use crate::settings::{MenuConfig, MenuKey as K, MenuNode, SubmenuId};
        let mut layout = crate::settings::default_menu_layout(MenuKind::Folder);
        for group in &mut layout {
            group.retain(|n| !matches!(n, MenuNode::Entry(K::Bookmark)));
            for node in group.iter_mut() {
                if let MenuNode::Submenu(SubmenuId::MoreActions, keys) = node {
                    keys.push(K::Bookmark);
                }
            }
        }
        let mut settings = Settings::default();
        settings.context_menus.folder = MenuConfig { hidden: vec![K::Copy, K::Properties], layout, ..Default::default() };
        let (mut app, work) = sidebar_menu_app("place_menu", settings);
        let place = MenuTarget::Place(work.join("Downloads"), Some(SidebarPlace::Downloads));

        let groups = labels(&app.menu_entries(&place));
        let all = groups.concat();
        assert!(!all.iter().any(|l| l == "Copy" || l == "Properties"), "{groups:?}");
        assert!(all.iter().any(|l| l.starts_with("More actions[") && l.contains("Add to bookmarks")), "{groups:?}");
        assert!(groups.last().unwrap().iter().any(|l| l == "Hide from sidebar"), "{groups:?}");
        assert!(groups.last().unwrap().iter().any(|l| l == "Sidebar settings…"), "{groups:?}");

        app.settings.context_menus.folder = MenuConfig { hidden: every_key(MenuKind::Folder), ..Default::default() };
        let groups: Vec<_> = labels(&app.menu_entries(&place)).into_iter().filter(|g| !g.is_empty()).collect();
        assert_eq!(groups.len(), 1, "{groups:?}");
        assert!(groups[0].iter().any(|l| l == "Hide from sidebar"), "{groups:?}");
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn folder_custom_icon_menu_offers_accent_color_beside_glyph() {
        let (app, work) = sidebar_menu_app("folder_accent_menu", Settings::default());
        let folder = FileItem::from_path(&work.join("Downloads")).unwrap();
        let all = labels(&app.menu_entries(&MenuTarget::Item(folder))).concat();
        assert!(all.iter().any(|l| l == "Custom icon[Image…,Glyph…,Accent color…]"), "{all:?}");
        let _ = std::fs::remove_dir_all(&work);
    }

    /// A pin follows the file or folder menu's settings, but hiding Pin keeps its Unpin: there is
    /// no other way to take it off the sidebar.
    #[test]
    fn a_pin_menu_follows_the_settings_but_keeps_unpin() {
        use crate::settings::{MenuConfig, MenuKey as K};
        let mut settings = Settings::default();
        settings.context_menus.file = MenuConfig { hidden: vec![K::Copy, K::Cut, K::Pin], ..Default::default() };
        settings.context_menus.folder = MenuConfig { hidden: every_key(MenuKind::Folder), ..Default::default() };
        let (app, work) = sidebar_menu_app("pin_menu", settings);

        let file = labels(&app.menu_entries(&MenuTarget::Pin(work.join("pinned.txt")))).concat();
        assert!(!file.iter().any(|l| l == "Copy" || l == "Cut"), "{file:?}");
        assert!(file.iter().any(|l| l == "Show in folder"), "{file:?}");
        assert!(file.iter().any(|l| l == "Unpin from sidebar"), "{file:?}");

        let folder = labels(&app.menu_entries(&MenuTarget::Pin(work.join("pinned")))).concat();
        assert_eq!(folder, vec!["Unpin from sidebar"]);
        let _ = std::fs::remove_dir_all(&work);
    }

    /// Held by the test that moves the data folder and by those that need it to stay where it is.
    static DATA_HOME: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// The trash's own menus are left alone, but the sidebar's are customized while a tab is in it.
    #[test]
    fn sidebar_menus_are_customized_from_the_trash() {
        let _data_home = DATA_HOME.lock().unwrap_or_else(|e| e.into_inner());
        use crate::settings::{MenuConfig, MenuKey as K};
        let Some(trash_dir) = trash::files_dir() else { return };
        let mut settings = Settings::default();
        settings.context_menus.folder = MenuConfig { hidden: vec![K::Copy], ..Default::default() };
        let (mut app, work) = sidebar_menu_app("trash_menu", settings);
        app.current_path = trash_dir;
        assert!(app.in_trash());
        let pin = labels(&app.menu_entries(&MenuTarget::Pin(work.join("pinned")))).concat();
        assert!(!pin.iter().any(|l| l == "Copy"), "{pin:?}");
        let place = labels(&app.menu_entries(&MenuTarget::Place(work.join("Downloads"), Some(SidebarPlace::Downloads))));
        assert!(!place.concat().iter().any(|l| l == "Copy"), "{place:?}");
        assert!(place.last().unwrap().iter().any(|l| l == "Hide from sidebar"), "{place:?}");
        let _ = std::fs::remove_dir_all(&work);
    }

    /// "Always" measures the folders of the listing, the selection's status line adds them up, and
    /// changing a folder from inside Ski makes its total (and its parents') stale.
    #[test]
    fn folder_sizes_are_measured_shown_and_invalidated() {
        let work = std::env::temp_dir().join(format!("ski_app_sizes_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&work);
        std::fs::create_dir_all(work.join("big")).unwrap();
        std::fs::create_dir_all(work.join("empty")).unwrap();
        std::fs::write(work.join("big/data.bin"), vec![0u8; 5000]).unwrap();
        std::fs::write(work.join("note.txt"), "12345").unwrap();

        let ctx = egui::Context::default();
        let settings = Settings { folder_sizes: crate::settings::FolderSizeMode::Always, ..Settings::default() };
        let mut app = SkiApp::new(work.clone(), SerpantinumTheme::default(), settings, &ctx);
        let big = work.join("big");
        for _ in 0..300 {
            app.tick_folder_sizes(&ctx);
            if crate::fs::dirsize::totals(&big).is_some() && crate::fs::dirsize::totals(&work.join("empty")).is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let item = app.items.iter().find(|i| i.name == "big").unwrap().clone();
        assert_eq!(item.formatted_size(), crate::fs::file_item::format_bytes(5000));

        // The status line adds the folder to the files that are selected with it
        app.selection = app.items.iter().enumerate().filter(|(_, i)| i.name == "big" || i.name == "note.txt").map(|(n, _)| n).collect();
        let summary = app.selection_summary().unwrap();
        assert!(summary.ends_with(&crate::fs::file_item::format_bytes(5005)), "{summary}");

        // Something changed inside: the folder and its parent must be measured again
        app.rename_entry(&big.join("data.bin"), "renamed.bin").unwrap();
        assert!(crate::fs::dirsize::totals(&big).is_none());
        assert!(crate::fs::dirsize::totals(&work).is_none());
        std::fs::remove_dir_all(&work).unwrap();
    }

    /// "Calculate size" says it started, keeps measuring a folder that is not in the listing after
    /// leaving for another folder, and tells the total in a toast.
    #[test]
    fn calculate_size_reports_in_a_toast() {
        let work = std::env::temp_dir().join(format!("ski_app_calcsize_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&work);
        std::fs::create_dir_all(work.join("place/inner")).unwrap();
        std::fs::create_dir_all(work.join("elsewhere")).unwrap();
        std::fs::write(work.join("place/inner/data.bin"), vec![0u8; 3000]).unwrap();

        let ctx = egui::Context::default();
        let mut app = SkiApp::new(work.join("elsewhere"), SerpantinumTheme::default(), Settings::default(), &ctx);
        let place = work.join("place");
        app.calculate_sizes(std::slice::from_ref(&place));
        let toast = |app: &SkiApp| app.status_toast.as_ref().map(|t| t.message.clone()).unwrap_or_default();
        assert_eq!(toast(&app), "Calculating the size of “place”…");
        app.sizes.cancel_all();
        for _ in 0..300 {
            app.tick_folder_sizes(&ctx);
            if app.sizes.asked.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(toast(&app), format!("“place” takes {}", crate::fs::file_item::format_bytes(3000)));
        std::fs::remove_dir_all(&work).unwrap();
    }

    /// Sorting by size orders folders by how many items they hold, not by their bytes.
    #[test]
    fn sorting_by_size_orders_folders_by_item_count() {
        let work = std::env::temp_dir().join(format!("ski_app_sortsize_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&work);
        // The fewest items hold the most bytes, so a sort by bytes would come out the other way
        for (name, files, bytes) in [("a-small", 1, 9000), ("b-big", 5, 1), ("c-mid", 3, 10)] {
            for n in 0..files {
                std::fs::create_dir_all(work.join(name)).unwrap();
                std::fs::write(work.join(name).join(format!("{n}.bin")), vec![0u8; bytes]).unwrap();
            }
        }

        let ctx = egui::Context::default();
        let settings = Settings { folder_sizes: crate::settings::FolderSizeMode::Always, ..Settings::default() };
        let mut app = SkiApp::new(work.clone(), SerpantinumTheme::default(), settings, &ctx);
        app.sort_by = SortBy::Size;
        app.sort_order = SortOrder::Descending;
        app.apply_sort();
        let names = |app: &SkiApp| app.items.iter().map(|i| i.name.clone()).collect::<Vec<_>>();
        for _ in 0..300 {
            app.tick_folder_sizes(&ctx);
            if names(&app) == ["b-big", "c-mid", "a-small"] {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(names(&app), ["b-big", "c-mid", "a-small"]);
        std::fs::remove_dir_all(&work).unwrap();
    }

    /// Drives rename, trash, undo and permanent delete through the app, in a sandboxed data folder.
    #[test]
    fn rename_trash_restore_delete() {
        let _data_home = DATA_HOME.lock().unwrap_or_else(|e| e.into_inner());
        let base = std::env::temp_dir().join(format!("ski_app_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let work = base.join("work");
        std::fs::create_dir_all(work.join("sub")).unwrap();
        std::fs::write(work.join("a.txt"), "a").unwrap();
        std::fs::write(work.join("taken.txt"), "t").unwrap();
        // The trash and the settings live under these folders, never in the real home
        unsafe {
            std::env::set_var("XDG_DATA_HOME", base.join("data"));
            std::env::set_var("XDG_CONFIG_HOME", base.join("config"));
        }

        let ctx = egui::Context::default();
        let mut app = SkiApp::new(work.clone(), SerpantinumTheme::default(), Settings::default(), &ctx);
        let names = |app: &SkiApp| app.items.iter().map(|i| i.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&app), ["sub", "a.txt", "taken.txt"]);

        // Rename keeps the item selected, refuses clashes and bad names
        let a = app.current_path.join("a.txt");
        assert!(app.rename_entry(&a, "taken.txt").is_err());
        assert!(app.rename_entry(&a, "x/y").is_err());
        assert!(app.rename_entry(&a, "  ").is_err());
        app.rename_entry(&a, "b.txt").unwrap();
        assert_eq!(names(&app), ["sub", "b.txt", "taken.txt"]);
        assert_eq!(app.selected_index.map(|i| app.items[i].name.as_str()), Some("b.txt"));
        assert!(app.rename_entry(&app.current_path.join("b.txt"), "b.txt").is_ok(), "same name is a no-op");

        let settle = |app: &mut SkiApp| {
            for _ in 0..200 {
                app.poll_jobs();
                if !app.engine.running() { break; }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            app.poll_jobs();
            while app.poll_reload() {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };

        // Trash removes it from the listing, offers Undo, and Undo brings it back
        let b = app.current_path.join("b.txt");
        app.trash_paths(vec![b.clone()]);
        assert_eq!(names(&app), ["sub", "taken.txt"]);
        assert!(!b.exists());
        assert!(matches!(app.status_toast.take(), Some(Toast { action: Some(ToastAction::Undo), .. })), "no undo offered");
        app.undo();
        settle(&mut app);
        assert_eq!(names(&app), ["sub", "b.txt", "taken.txt"]);
        assert_eq!(std::fs::read_to_string(&b).unwrap(), "a");

        // Redo trashes it again; rename can be undone too
        app.redo();
        settle(&mut app);
        assert_eq!(names(&app), ["sub", "taken.txt"]);
        app.undo();
        settle(&mut app);
        app.rename_entry(&b, "c.txt").unwrap();
        app.undo();
        settle(&mut app);
        assert_eq!(names(&app), ["sub", "b.txt", "taken.txt"]);

        // Delete forever runs as a job; the trash record goes with the file
        app.trash_paths(vec![b.clone()]);
        let trashed: Vec<PathBuf> = std::fs::read_dir(trash::files_dir().unwrap()).unwrap().flatten().map(|e| e.path()).collect();
        assert_eq!(trashed.len(), 1);
        app.delete_forever(trashed.clone());
        settle(&mut app);
        assert!(!trashed[0].exists());
        assert!(trash::is_empty());

        // The Recent view is a place of its own, and going back returns to the folder
        app.navigate_to(PathBuf::from(RECENT_PATH));
        assert!(app.in_recent() && !app.can_modify_here());
        app.go_back();
        assert_eq!(app.current_path, work.canonicalize().unwrap());
        assert!(app.can_modify_here());

        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn typing_a_name_jumps_to_it_and_a_pause_starts_over() {
        let base = std::env::temp_dir().join(format!("ski_typeahead_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        for name in ["alpha.txt", "beta.txt", "bravo.txt", "Charlie.txt"] {
            std::fs::write(base.join(name), "x").unwrap();
        }
        let ctx = egui::Context::default();
        let mut app = SkiApp::new(base.clone(), SerpantinumTheme::default(), Settings::default(), &ctx);
        let selected = |app: &SkiApp| app.selected_index.map(|i| app.items[i].name.clone());

        app.type_ahead("b");
        assert_eq!(selected(&app).as_deref(), Some("beta.txt"));
        app.type_ahead("r");
        assert_eq!(selected(&app).as_deref(), Some("bravo.txt"));
        app.type_ahead("x");
        assert_eq!(selected(&app).as_deref(), Some("bravo.txt"), "no match keeps the selection");
        app.type_ahead.1 -= TYPE_AHEAD_TIMEOUT;
        assert!(!app.type_ahead_active());
        app.type_ahead("C");
        assert_eq!(selected(&app).as_deref(), Some("Charlie.txt"), "a pause starts a new word, case is ignored");
        assert_eq!(app.selection.len(), 1);
        app.type_ahead.1 -= TYPE_AHEAD_TIMEOUT;
        app.type_ahead("b");
        assert_eq!(selected(&app).as_deref(), Some("beta.txt"));
        app.type_ahead("b");
        assert_eq!(selected(&app).as_deref(), Some("bravo.txt"), "the same letter again steps to the next match");
        app.type_ahead("b");
        assert_eq!(selected(&app).as_deref(), Some("beta.txt"), "and wraps around");
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn plugin_entries_follow_their_switch() {
        let base = std::env::temp_dir().join(format!("ski_plugin_menu_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("a.txt"), "x").unwrap();
        let ctx = egui::Context::default();
        let mut settings = Settings::default();
        settings.plugins = [("quick_look", true), ("git", true), ("actions", true)].map(|(id, on)| (id.to_owned(), on)).into();
        let mut app = SkiApp::new(base.clone(), SerpantinumTheme::default(), settings, &ctx);
        assert!(app.plugins.is_enabled("quick_look") && app.plugins.is_enabled("git"));
        app.plugins.set_enabled("git", false);
        assert!(!app.plugins.is_enabled("git"));
        let item = app.items[0].clone();
        // No action definitions in the test's config folder: the menu gains nothing
        let count = |app: &SkiApp| app.menu_entries(&MenuTarget::Item(item.clone())).len();
        let before = count(&app);
        app.plugins.set_enabled("actions", false);
        assert_eq!(count(&app), before);
        app.selected_index = Some(0);
        app.open_quick_look();
        assert!(matches!(app.dialog, Some(Dialog::QuickLook { .. })));
        app.dialog = None;
        std::fs::create_dir(base.join("0dir")).unwrap();
        app.reload_items();
        app.selected_index = app.items.iter().position(|i| i.is_dir);
        assert!(app.selected_index.is_some());
        app.open_quick_look();
        assert!(app.dialog.is_none(), "folders are not previewed");
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn tabs_keep_their_own_folder_history_and_selection() {
        let base = std::env::temp_dir().join(format!("ski_tabs_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (one, two) = (base.join("one"), base.join("two"));
        std::fs::create_dir_all(one.join("inner")).unwrap();
        std::fs::create_dir_all(&two).unwrap();
        std::fs::write(one.join("a.txt"), "a").unwrap();
        std::fs::write(one.join("b.txt"), "b").unwrap();
        std::fs::write(two.join("c.txt"), "c").unwrap();

        let ctx = egui::Context::default();
        let mut app = SkiApp::new(one.clone(), SerpantinumTheme::default(), Settings::default(), &ctx);
        app.selection = BTreeSet::from([1, 2]);
        app.selected_index = Some(1);
        app.last_cursor = Some(1);

        app.new_tab(two.clone());
        assert_eq!((app.tabs.len(), app.active_tab), (2, 1));
        assert_eq!(app.current_path, two.canonicalize().unwrap());
        assert_eq!(app.items.len(), 1);
        assert!(app.selection.is_empty() && app.back_history.is_empty());

        app.switch_tab(0);
        assert_eq!(app.current_path, one.canonicalize().unwrap());
        assert_eq!(app.selected_paths().len(), 2, "selection survives a round trip");

        app.navigate_to(one.join("inner"));
        assert_eq!(app.back_history.len(), 1);
        app.switch_tab(1);
        assert!(app.back_history.is_empty(), "history belongs to the tab");
        app.switch_tab(0);
        assert_eq!(app.back_history.len(), 1);

        app.close_tab(&ctx, 0);
        assert_eq!((app.tabs.len(), app.active_tab), (1, 0));
        assert_eq!(app.current_path, two.canonicalize().unwrap());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn tabs_are_saved_restored_and_reopened() {
        let base = std::env::temp_dir().join(format!("ski_session_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (a, b, c) = (base.join("a"), base.join("b"), base.join("c"));
        for d in [&a, &b, &c] {
            std::fs::create_dir_all(d).unwrap();
        }
        let ctx = egui::Context::default();
        let mut app = SkiApp::new(a.clone(), SerpantinumTheme::default(), Settings::default(), &ctx);
        app.new_tab(b.clone());
        app.new_tab(c.clone());
        app.switch_tab(1);
        let (paths, active) = app.session();
        let canon = |p: &PathBuf| p.canonicalize().unwrap();
        assert_eq!(paths, vec![canon(&a), canon(&b), canon(&c)]);
        assert_eq!(active, 1);

        // A new run: one folder is gone, the active tab moves with the others
        std::fs::remove_dir_all(&a).unwrap();
        let settings = Settings { session_tabs: paths, session_active: active, ..Settings::default() };
        let (kept, shown) = settings.restorable_session();
        assert_eq!(kept, vec![canon(&b), canon(&c)]);
        assert_eq!(shown, 0);
        let mut again = SkiApp::new(kept[0].clone(), SerpantinumTheme::default(), Settings::default(), &ctx);
        again.restore_tabs(&kept, shown);
        assert_eq!((again.tabs.len(), again.active_tab), (2, 0));
        assert_eq!(again.session().0, kept);

        // Closing a tab can be undone, once per tab, and a folder that vanished is skipped
        again.close_tab(&ctx, 1);
        assert_eq!(again.tabs.len(), 1);
        again.reopen_tab();
        assert_eq!((again.tabs.len(), again.current_path.clone()), (2, canon(&c)));
        again.close_tab(&ctx, 1);
        std::fs::remove_dir_all(&c).unwrap();
        again.reopen_tab();
        assert_eq!(again.tabs.len(), 1, "a folder that is gone is not reopened");
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// Connect to server is off until turned on; hiding other places does not touch it.
    #[test]
    fn connect_to_server_is_opt_in() {
        let ctx = egui::Context::default();
        let mut app = SkiApp::new(std::env::temp_dir(), SerpantinumTheme::default(), Settings::default(), &ctx);
        assert!(!app.place_shown(SidebarPlace::ConnectToServer));
        assert!(app.place_shown(SidebarPlace::Home));
        app.settings.hidden_places.push(SidebarPlace::ConnectToServer);
        app.settings.hidden_places.push(SidebarPlace::Home);
        assert!(!app.place_shown(SidebarPlace::ConnectToServer) && !app.place_shown(SidebarPlace::Home));
        app.settings.shown_places.push(SidebarPlace::ConnectToServer);
        assert!(app.place_shown(SidebarPlace::ConnectToServer));
    }

    #[test]
    fn a_reopened_tab_keeps_its_place_history_and_selection() {
        let base = std::env::temp_dir().join(format!("ski_reopen_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (a, b, c) = (base.join("a"), base.join("b"), base.join("c"));
        std::fs::create_dir_all(b.join("inner")).unwrap();
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&c).unwrap();
        std::fs::write(b.join("x.txt"), "x").unwrap();
        std::fs::write(b.join("y.txt"), "y").unwrap();

        let ctx = egui::Context::default();
        let mut app = SkiApp::new(a.clone(), SerpantinumTheme::default(), Settings::default(), &ctx);
        app.new_tab(b.clone());
        app.new_tab(c.clone());
        app.switch_tab(1);
        app.navigate_to(b.join("inner"));
        app.navigate_to(b.clone());
        let selected = app.items.iter().position(|i| i.path.ends_with("y.txt")).unwrap();
        app.selection = BTreeSet::from([selected]);
        app.selected_index = Some(selected);
        let history = app.back_history.len();
        assert!(history > 0);

        app.close_tab(&ctx, 1);
        assert_eq!(app.tabs.len(), 2);
        app.reopen_tab();
        assert_eq!((app.tabs.len(), app.active_tab), (3, 1), "back in its slot, not after the active tab");
        assert_eq!(app.current_path, b.canonicalize().unwrap());
        assert_eq!(app.back_history.len(), history);
        assert!(app.selected_paths().iter().any(|p| p.ends_with("y.txt")));
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn rubberband_drag_selects_from_any_point() {
        let base = std::env::temp_dir().join(format!("ski_drag_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        for name in ["alpha.txt", "beta.txt", "gamma.txt", "delta.txt"] {
            std::fs::write(base.join(name), name).unwrap();
        }

        let ctx = egui::Context::default();
        let mut app = SkiApp::new(base.clone(), SerpantinumTheme::default(), Settings::default(), &ctx);
        app.view_mode = ViewMode::Grid;

        let viewport = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(800.0, 600.0));
        let item_rects = vec![
            (0, egui::Rect::from_min_size(egui::pos2(20.0, 20.0), egui::vec2(100.0, 100.0))),
            (1, egui::Rect::from_min_size(egui::pos2(140.0, 20.0), egui::vec2(100.0, 100.0))),
            (2, egui::Rect::from_min_size(egui::pos2(260.0, 20.0), egui::vec2(100.0, 100.0))),
            (3, egui::Rect::from_min_size(egui::pos2(380.0, 20.0), egui::vec2(100.0, 100.0))),
        ];

        // Start dragging in the gap above item 0 (a press on an item itself picks the item up
        // instead, see app/dnd.rs) and drag across to item 2
        let mut raw = egui::RawInput::default();
        raw.events.push(egui::Event::PointerMoved(egui::pos2(10.0, 10.0)));
        raw.events.push(egui::Event::PointerButton {
            pos: egui::pos2(10.0, 10.0),
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        });
        let mut out = ctx.run_ui(raw, |ui| {
            assert!(!app.handle_drag_select(ui, viewport, 0.0, 0.0, &item_rects));
        });
        out.textures_delta.clear();

        let mut raw = egui::RawInput::default();
        raw.events.push(egui::Event::PointerMoved(egui::pos2(300.0, 90.0)));
        let mut out = ctx.run_ui(raw, |ui| {
            assert!(app.handle_drag_select(ui, viewport, 0.0, 0.0, &item_rects));
        });
        out.textures_delta.clear();
        assert_eq!(app.selection, BTreeSet::from([0, 1, 2]));
        assert_eq!(app.selected_index, Some(2));

        // Release ends the drag while keeping the selection and suppressing click-select
        let mut raw = egui::RawInput::default();
        raw.events.push(egui::Event::PointerButton {
            pos: egui::pos2(300.0, 90.0),
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        });
        let mut out = ctx.run_ui(raw, |ui| {
            assert!(app.handle_drag_select(ui, viewport, 0.0, 0.0, &item_rects));
        });
        out.textures_delta.clear();
        assert!(app.drag_select.is_none());
        assert_eq!(app.selection, BTreeSet::from([0, 1, 2]));

        std::fs::remove_dir_all(&base).unwrap();
    }
    #[test]
    fn the_last_item_scrolls_clear_of_the_selection_pill() {
        use eframe::App;
        let base = std::env::temp_dir().join(format!("ski_pill_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        for i in 0..200 {
            std::fs::write(base.join(format!("{i:03}.txt")), "x").unwrap();
        }
        for view in [ViewMode::List, ViewMode::Grid] {
            let ctx = egui::Context::default();
            let mut app = SkiApp::new(base.clone(), SerpantinumTheme::default(), Settings::default(), &ctx);
            // Whole frames save the settings and follow the file, which here would be the user's own
            app.settings_unreadable = true;
            app.settings_watch = None;
            app.reload_items();
            app.view_mode = view;
            app.select_path(&base.join("199.txt"));
            let mut frame = eframe::Frame::_new_kittest();
            for i in 0..60 {
                let raw = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 600.0))),
                    time: Some(i as f64 / 10.0),
                    ..Default::default()
                };
                let mut out = ctx.run_ui(raw, |ui| app.ui(ui, &mut frame));
                out.textures_delta.clear();
            }
            let pill = ctx.memory(|m| m.area_rect(egui::Id::unique("selection_pill_area"))).unwrap();
            let last = app.last_item_rects.last().unwrap().1;
            assert!(last.bottom() <= pill.top(), "{view:?}: {last:?} is under {pill:?}");
            assert!(last.bottom() > pill.top() - 20.0, "{view:?}: {last:?} is far above {pill:?}");
        }
        std::fs::remove_dir_all(&base).unwrap();
    }
    #[test]
    fn submenus_open_and_close_from_the_keyboard() {
        use eframe::App;
        let base = std::env::temp_dir().join(format!("ski_submenu_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("sub")).unwrap();
        let ctx = egui::Context::default();
        let mut app = SkiApp::new(base.clone(), SerpantinumTheme::default(), Settings::default(), &ctx);
        // Whole frames save the settings and follow the file, which here would be the user's own
        app.settings_unreadable = true;
        app.settings_watch = None;
        app.reload_items();
        let target = MenuTarget::Folder;
        let mut entries = app.menu_entries(&target);
        entries.retain(|g| !g.is_empty());
        let (g, idx) = entries.iter().enumerate()
            .find_map(|(g, group)| group.iter().position(|e| matches!(&e.2, MenuAction::Submenu(sub) if matches!(sub[0].2, MenuAction::SelectAll))).map(|i| (g, i)))
            .unwrap();
        let row = entries[..g].iter().flatten().chain(&entries[g][..idx]).filter(|e| !matches!(e.2, MenuAction::Unavailable(_))).count();
        assert!(row > 0, "the pointer rests on the first entry, which must be another one");

        let mut frame = eframe::Frame::_new_kittest();
        let mut time = 0.0;
        let height = std::cell::Cell::new(900.0);
        // One event, then a few frames for the pointer at rest to interfere
        let mut send = |app: &mut SkiApp, event: egui::Event| {
            for i in 0..4 {
                time += 0.1;
                let raw = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1100.0, height.get()))),
                    time: Some(time),
                    events: if i == 0 { vec![event.clone()] } else { Vec::new() },
                    ..Default::default()
                };
                let mut out = ctx.run_ui(raw, |ui| app.ui(ui, &mut frame));
                out.textures_delta.clear();
            }
        };
        let key = |key| egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
        use egui::Key::*;

        let pos = egui::pos2(300.0, 100.0);
        send(&mut app, egui::Event::PointerMoved(pos + egui::vec2(40.0, 24.0)));
        app.open_menu(&egui::Context::default(), pos, target);
        for _ in 0..=row {
            send(&mut app, key(ArrowDown));
        }
        assert_eq!(app.menu_sub, None);
        for (open, close) in [(ArrowRight, ArrowLeft), (Enter, Escape)] {
            send(&mut app, key(open));
            assert_eq!(app.menu_sub, Some((g, idx)), "{open:?}");
            for inside in [ArrowDown, ArrowUp, ArrowUp, End, ArrowDown, ArrowRight, Home] {
                send(&mut app, key(inside));
                assert_eq!(app.menu_sub, Some((g, idx)), "{inside:?}");
            }
            send(&mut app, key(close));
            assert_eq!(app.menu_sub, None, "{close:?}");
            assert!(app.menu.is_some(), "{close:?} closed the whole menu");
        }
        // The pointer takes over again once it moves
        send(&mut app, key(ArrowRight));
        send(&mut app, egui::Event::PointerMoved(pos + egui::vec2(41.0, 24.0)));
        assert_eq!(app.menu_sub, None);
        // The focus went with the flyout: back to the entry, in, and run the first one
        for _ in 0..=row {
            send(&mut app, key(ArrowDown));
        }
        send(&mut app, key(ArrowRight));
        assert!(app.selection.is_empty());
        send(&mut app, key(Enter));
        assert!(app.menu.is_none());
        assert_eq!(app.selection.len(), 1);

        // Clicking the entry brings the menu in front of its flyout, which must still take the keys
        app.selection.clear();
        app.open_menu(&egui::Context::default(), pos, MenuTarget::Folder);
        for _ in 0..=row {
            send(&mut app, key(ArrowDown));
        }
        send(&mut app, key(ArrowRight));
        let on_row = egui::pos2(pos.x + 40.0, app.menu_sub_rect.unwrap().top() + 8.0 + material::ENTRY_HEIGHT / 2.0);
        send(&mut app, egui::Event::PointerMoved(on_row));
        for pressed in [true, false] {
            send(&mut app, egui::Event::PointerButton { pos: on_row, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
        }
        assert_eq!(app.menu_sub, Some((g, idx)));
        send(&mut app, key(ArrowRight));
        send(&mut app, key(Enter));
        assert!(app.menu.is_none(), "the flyout is dead behind the menu");
        assert_eq!(app.selection.len(), 1);

        // In a window too low for the flyout, the focused entry scrolls into view
        height.set(110.0);
        app.open_menu(&egui::Context::default(), pos, MenuTarget::Folder);
        for _ in 0..=row {
            send(&mut app, key(ArrowDown));
        }
        send(&mut app, key(ArrowRight));
        // Twice, as scrolling there takes a moment
        send(&mut app, key(End));
        send(&mut app, key(End));
        let last = ctx.memory(|m| m.focused()).and_then(|id| ctx.read_response(id)).unwrap();
        assert_eq!(last.interact_rect, last.rect, "the focused entry is cut off");
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn type_to_filter_takes_the_first_letter_even_when_it_is_a_vim_key() {
        use eframe::App;
        let base = std::env::temp_dir().join(format!("ski_ttf_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("jam.txt"), "x").unwrap();
        let ctx = egui::Context::default();
        let mut settings = Settings::default();
        settings.type_to_filter = true;
        settings.vim_keys = true;
        let mut app = SkiApp::new(base.clone(), SerpantinumTheme::default(), settings, &ctx);
        let mut frame = |app: &mut SkiApp, key: Option<&str>| {
            let mut raw = egui::RawInput::default();
            raw.screen_rect = Some(egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(900.0, 600.0)));
            if let Some(k) = key {
                raw.events.push(egui::Event::Key {
                    key: egui::Key::J,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                });
                raw.events.push(egui::Event::Text(k.to_owned()));
            }
            let mut out = ctx.run_ui(raw, |ui| {
                // SAFETY: the frame is never read by `ui`
                let mut f = unsafe { std::mem::zeroed::<eframe::Frame>() };
                app.ui(ui, &mut f);
                std::mem::forget(f);
            });
            out.textures_delta.clear();
        };
        frame(&mut app, None);
        frame(&mut app, Some("j"));
        assert_eq!(app.search_query, "j");
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// Files changed by another program show up without a refresh: new ones appear, edits update the
    /// size, deletions go, and the selection stays on the same file.
    #[test]
    fn changes_made_outside_reach_the_listing() {
        let work = std::env::temp_dir().join(format!("ski_app_watch_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&work);
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("a.txt"), "1").unwrap();
        std::fs::write(work.join("c.txt"), "1").unwrap();
        let ctx = egui::Context::default();
        let mut app = SkiApp::new(work.clone(), SerpantinumTheme::default(), Settings::default(), &ctx);
        app.selected_index = app.items.iter().position(|i| i.name == "c.txt");
        app.sync_selection(true);
        let names = |app: &SkiApp| app.items.iter().map(|i| i.name.clone()).collect::<Vec<_>>();
        let settle = |app: &mut SkiApp, done: &dyn Fn(&SkiApp) -> bool| {
            for _ in 0..200 {
                app.poll_watch(&ctx);
                app.poll_reload();
                if done(app) {
                    return true;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            false
        };

        std::fs::write(work.join("b.txt"), "22").unwrap();
        assert!(settle(&mut app, &|a| names(a).contains(&"b.txt".to_owned())), "{:?}", names(&app));
        assert_eq!(app.selected_index.map(|i| app.items[i].name.as_str()), Some("c.txt"), "the selection follows its file");

        std::fs::write(work.join("b.txt"), "333333").unwrap();
        assert!(settle(&mut app, &|a| a.items.iter().any(|i| i.name == "b.txt" && i.size == 6)));

        std::fs::remove_file(work.join("a.txt")).unwrap();
        assert!(settle(&mut app, &|a| !names(a).contains(&"a.txt".to_owned())));
        assert_eq!(app.selected_index.map(|i| app.items[i].name.as_str()), Some("c.txt"));

        // The open folder going away takes the window to the nearest one that is left
        let inner = work.join("inner");
        std::fs::create_dir_all(&inner).unwrap();
        app.navigate_to(inner.clone());
        std::fs::remove_dir_all(&inner).unwrap();
        assert!(settle(&mut app, &|a| a.current_path == work.canonicalize().unwrap()));
        std::fs::remove_dir_all(&work).unwrap();
    }

    /// Going into a folder starts at its top, and coming back finds the listing where it was left,
    /// with the folder selected, also when the inner one is too short to be scrolled that far.
    #[test]
    fn coming_back_from_a_folder_finds_it_where_it_was() {
        let base = std::env::temp_dir().join(format!("ski_app_back_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        for n in 0..100 {
            std::fs::create_dir_all(base.join(format!("d{n:02}"))).unwrap();
        }
        let base = base.canonicalize().unwrap();
        let inner = base.join("d90");
        for n in 0..30 {
            std::fs::write(inner.join(format!("{n}.txt")), "x").unwrap();
        }
        let ctx = egui::Context::default();
        let mut app = SkiApp::new(base.clone(), SerpantinumTheme::default(), Settings::default(), &ctx);
        crate::ui::fonts::install(&ctx, None);
        let mut time = 0.0;
        let mut frames = |app: &mut SkiApp| {
            for _ in 0..60 {
                time += 0.016;
                let raw = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 500.0))),
                    time: Some(time),
                    ..Default::default()
                };
                let mut out = ctx.run_ui(raw, |ui| match app.view_mode {
                    ViewMode::List => app.render_list_view(ui),
                    ViewMode::Grid => app.render_grid_view(ui),
                });
                out.textures_delta.clear();
            }
        };
        for mode in [ViewMode::List, ViewMode::Grid] {
            app.view_mode = mode;
            app.select_path(&inner);
            frames(&mut app);
            let left = app.scrolled;
            assert!(left > 500.0);
            app.navigate_to(inner.clone());
            frames(&mut app);
            assert_eq!(app.scrolled, 0.0);
            assert!(app.selected_paths().is_empty());
            app.go_back();
            frames(&mut app);
            assert!((app.scrolled - left).abs() < 1.0, "{} was {left}", app.scrolled);
            assert_eq!(app.selected_paths(), vec![inner.clone()]);
        }
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// A parked tab keeps following its folder, so switching back shows the current files at once,
    /// with the selection where it was; a search follows the files it found.
    #[test]
    fn parked_tabs_and_search_results_follow_the_disk() {
        let base = std::env::temp_dir().join(format!("ski_app_tabwatch_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (a, b) = (base.join("a"), base.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        for n in ["one.txt", "two.txt", "three.txt"] {
            std::fs::write(a.join(n), "x").unwrap();
        }
        let ctx = egui::Context::default();
        let mut app = SkiApp::new(a.clone(), SerpantinumTheme::default(), Settings::default(), &ctx);
        app.new_tab(b.clone());
        app.switch_tab(0);
        app.selection = app.items.iter().enumerate().filter(|(_, i)| i.name != "one.txt").map(|(n, _)| n).collect();
        app.selected_index = app.selection.iter().next().copied();
        app.switch_tab(1);
        let pump = |app: &mut SkiApp, done: &dyn Fn(&SkiApp) -> bool| {
            for _ in 0..200 {
                app.poll_watch(&ctx);
                app.poll_reload();
                if done(app) {
                    return true;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            false
        };

        // Changed while tab 0 is parked: its listing is patched without anyone looking at it
        std::fs::write(a.join("zed.txt"), "x").unwrap();
        std::fs::remove_file(a.join("one.txt")).unwrap();
        let parked = |app: &SkiApp| app.tabs[0].saved.as_ref().and_then(|s| s.items.as_ref()).map(|v| v.iter().map(|i| i.name.clone()).collect::<Vec<_>>());
        assert!(pump(&mut app, &|a| parked(a).is_some_and(|n| n.contains(&"zed.txt".to_owned()) && !n.contains(&"one.txt".to_owned()))), "{:?}", parked(&app));
        app.switch_tab(0);
        assert!(!app.loading && app.pending_reload.is_none(), "switching back reads nothing");
        let names: Vec<_> = app.items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["three.txt", "two.txt", "zed.txt"]);
        let selected: Vec<_> = app.selection.iter().map(|&i| app.items[i].name.as_str()).collect();
        assert_eq!(selected, ["three.txt", "two.txt"], "the selection is where it was");

        // Search results: a file that goes disappears, one that changes is read again, and new files do not join
        app.search_query = "txt".to_owned();
        app.items = ["three.txt", "two.txt"].iter().map(|n| FileItem::from_path(&a.join(n)).unwrap()).collect();
        app.resync_watch();
        std::fs::remove_file(a.join("two.txt")).unwrap();
        std::fs::write(a.join("three.txt"), "longer").unwrap();
        std::fs::write(a.join("extra.txt"), "x").unwrap();
        assert!(pump(&mut app, &|x| x.items.len() == 1 && x.items[0].size == 6));
        assert_eq!(app.items[0].name, "three.txt");
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn reloading_pins_preserves_state_on_error_and_syncs_external_changes() {
        let (mut app, work) = sidebar_menu_app("pins_reload", Settings::default());
        let initial = app.pins.clone();
        let sentinel_rect = vec![egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(100.0, 24.0))];
        app.pin_rects = sentinel_rect.clone();

        // Invalid JSON / temporary read failure must keep current pins and rects untouched
        app.apply_reloaded_pins_result(Some(Err("parse error".into())));
        assert_eq!(app.pins, initial);
        assert_eq!(app.pin_rects, sentinel_rect);

        // Identical list avoids unnecessary churn
        app.apply_reloaded_pins_result(Some(Ok(initial.clone())));
        assert_eq!(app.pins, initial);
        assert_eq!(app.pin_rects, sentinel_rect);

        // New external list updates pins and invalidates stale drag hit-rects
        let added = work.join("extra");
        std::fs::create_dir_all(&added).unwrap();
        let next = vec![initial[0].clone(), added];
        app.apply_reloaded_pins_result(Some(Ok(next.clone())));
        assert_eq!(app.pins, next);
        assert!(app.pin_rects.is_empty());

        // Removed pins file clears the list cleanly
        app.apply_reloaded_pins_result(None);
        assert!(app.pins.is_empty());

        let _ = std::fs::remove_dir_all(&work);
    }

}
