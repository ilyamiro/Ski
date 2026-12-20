//! Keeps the listings in step with the disk, the way Nautilus does: every folder on show has a
//! monitor, the open tab's and each parked tab's, and the items of a search or Recent view are
//! followed by watching the folders they sit in. `fs::watch` reports what changed; a save or a copy
//! is a burst of those, so they are collected until things go quiet and then applied together:
//! changed files are read again, new ones appear, removed ones go, and a preview that no longer
//! matches its file is drawn again.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};

use super::*;
use crate::fs::scanner::sort_items;
use crate::fs::watch::{self, Event, Watcher};

/// Events are applied once nothing new came for this long...
const QUIET: Duration = Duration::from_millis(150);
/// ...or, under a steady flow (a big copy), this long after the first.
const LONGEST: Duration = Duration::from_secs(1);
/// More changed names than this and the folder is read again instead.
const BURST: usize = 300;
/// A search or Recent view follows at most this many folders; items elsewhere are not followed.
const MIXED_FOLDERS: usize = 100;
/// The folders of a growing list of results are re-registered at most this often.
const MIXED_EVERY: Duration = Duration::from_millis(400);
/// A remote lookup that failed is tried again after this, doubling each time it fails again...
const RETRY: Duration = Duration::from_secs(2);
const RETRY_MAX: Duration = Duration::from_secs(60);
/// ...and given up after this many failures in a row, until the file changes again.
const RETRIES: u32 = 8;

type Changes = BTreeMap<PathBuf, bool>;
/// What a background read found: the changes to apply, the entries it read, and the changes whose
/// lookup failed for a reason other than the file being gone.
type RemoteBatch = (Changes, HashMap<PathBuf, FileItem>, Changes);
type Lookup<'a> = &'a dyn Fn(&Path) -> Option<FileItem>;

pub(super) struct Watching {
    watcher: Option<Watcher>,
    /// The folders the open listing follows: its own, the trash folders of drives in the trash
    /// view, or the folders of a search's results.
    active: Vec<PathBuf>,
    /// Changed paths, and whether any change to each one finished writing it.
    pending: Changes,
    /// Remote lookups, by the mount they are on.
    remote: HashMap<PathBuf, RemoteShare>,
    overflow: bool,
    gone: Vec<PathBuf>,
    first: Option<Instant>,
    last: Option<Instant>,
    /// What the folders of a mixed listing were made from, to notice when results arrive.
    mixed_sig: (usize, Option<PathBuf>),
    mixed_at: Instant,
}

/// One batch of lookups at a time per mount: a stalled share must not pile up threads, hold up
/// local events or hold up another share.
#[derive(Default)]
struct RemoteShare {
    queue: Changes,
    read: Option<mpsc::Receiver<RemoteBatch>>,
    /// Batches in a row that had a failed lookup, and when the next try is due.
    failures: u32,
    retry_at: Option<Instant>,
}

impl Watching {
    pub(super) fn new(ctx: &egui::Context) -> Self {
        Self {
            watcher: Watcher::new(ctx),
            active: Vec::new(),
            pending: BTreeMap::new(),
            remote: HashMap::new(),
            overflow: false,
            gone: Vec::new(),
            first: None,
            last: None,
            mixed_sig: (0, None),
            mixed_at: Instant::now(),
        }
    }

    /// Watch these folders now: the open listing's and the parked tabs'. This comes before a folder
    /// is read, so a change between the read and the next frame is not lost.
    fn follow(&mut self, active: Vec<PathBuf>, parked: Vec<PathBuf>) {
        if let Some(watcher) = self.watcher.as_mut() {
            let mut all = active.clone();
            for dir in parked {
                if !all.contains(&dir) {
                    all.push(dir);
                }
            }
            watcher.set(&all);
        }
        self.active = active;
    }

    fn queue_remote(&mut self, path: PathBuf, settled: bool) {
        let share = self.remote.entry(network::mount_root(&path).unwrap_or_default()).or_default();
        *share.queue.entry(path).or_default() |= settled;
    }

    /// The batches that finished since the last frame. A failed lookup is queued again, to be tried
    /// once its share has had time to recover.
    fn finished_remote_reads(&mut self) -> Vec<(Changes, HashMap<PathBuf, FileItem>)> {
        let mut done = Vec::new();
        for share in self.remote.values_mut() {
            let Some(rx) = &share.read else { continue };
            match rx.try_recv() {
                Ok((changes, items, failed)) => {
                    share.read = None;
                    if failed.is_empty() {
                        share.failures = 0;
                    } else {
                        share.failures += 1;
                        if share.failures < RETRIES {
                            let wait = RETRY.saturating_mul(1 << (share.failures - 1).min(5)).min(RETRY_MAX);
                            share.retry_at = Some(Instant::now() + wait);
                            for (path, settled) in failed {
                                *share.queue.entry(path).or_default() |= settled;
                            }
                        } else {
                            share.failures = 0;
                        }
                    }
                    done.push((changes, items));
                }
                Err(mpsc::TryRecvError::Disconnected) => share.read = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        done
    }

    fn start_remote_reads(&mut self, ctx: &egui::Context) {
        self.remote.retain(|_, share| share.read.is_some() || !share.queue.is_empty());
        for share in self.remote.values_mut() {
            if share.read.is_some() || share.queue.is_empty() {
                continue;
            }
            if let Some(due) = share.retry_at {
                let now = Instant::now();
                if now < due {
                    ctx.request_repaint_after(due - now);
                    continue;
                }
                share.retry_at = None;
            }
            let queued = std::mem::take(&mut share.queue);
            let (tx, rx) = mpsc::channel();
            share.read = Some(rx);
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let (mut changes, mut items, mut failed) = (Changes::new(), HashMap::new(), Changes::new());
                for (path, settled) in queued {
                    match FileItem::from_watched_path(&path) {
                        Ok(found) => {
                            if let Some(item) = found {
                                items.insert(path.clone(), item);
                            }
                            changes.insert(path, settled);
                        }
                        // A temporary server error does not mean the file was deleted.
                        Err(_) => {
                            failed.insert(path, settled);
                        }
                    }
                }
                if tx.send((changes, items, failed)).is_ok() {
                    ctx.request_repaint();
                }
            });
        }
    }

    fn clear(&mut self) {
        self.pending.clear();
        self.overflow = false;
        self.gone.clear();
        self.first = None;
        self.last = None;
    }
}

impl SkiApp {
    /// The folders whose changes the open listing follows.
    fn watch_targets(&self) -> Vec<PathBuf> {
        if self.is_mixed_listing() {
            // A search or Recent: the folders the items are in
            let mut dirs: Vec<PathBuf> = Vec::new();
            // Recent also follows the lists it is made from, so another window's or app's use shows up
            if self.showing_recent_list() {
                dirs.extend(recent::sources().iter().filter_map(|f| f.parent().map(Path::to_path_buf)));
                dirs.dedup();
            }
            let mut seen = HashSet::new();
            for parent in self.items.iter().filter_map(|i| i.path.parent()) {
                if dirs.len() >= MIXED_FOLDERS {
                    break;
                }
                if seen.insert(parent) {
                    dirs.push(parent.to_path_buf());
                }
            }
            return dirs;
        }
        let mut dirs = vec![self.current_path.clone()];
        if trash::is_trash_folder(&self.current_path) {
            dirs.extend(trash::drive_files_dirs());
        }
        dirs
    }

    /// The Recent view itself (not Bookmarks, and not a search in it).
    fn showing_recent_list(&self) -> bool {
        self.current_path.as_os_str() == RECENT_PATH && self.search_query.trim().is_empty()
    }

    /// Point the monitors at what is on show: the open listing and every parked tab's folder.
    pub(super) fn resync_watch(&mut self) {
        let active = self.watch_targets();
        let parked = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != self.active_tab)
            .filter_map(|(_, slot)| slot.saved.as_ref()?.watched().map(Path::to_path_buf))
            .collect();
        self.watching.follow(active, parked);
    }

    /// Select the same files again once the listing that is about to be read arrives.
    pub(super) fn keep_selection_through_reload(&mut self) {
        let focus = self.selected_index.and_then(|i| self.items.get(i)).map(|i| i.path.clone());
        self.restore_selection = Some((self.selected_paths(), focus, false));
    }

    /// Once per frame: collect what the monitors report and, when it has gone quiet, apply it.
    pub(super) fn poll_watch(&mut self, ctx: &egui::Context) {
        for (changes, items) in self.watching.finished_remote_reads() {
            if self.pending_reload.is_some() {
                // The listing may have been read before the event. Recheck just these
                // paths after it lands rather than restarting the whole scan.
                for (path, settled) in changes {
                    self.watching.queue_remote(path, settled);
                }
            } else if !changes.is_empty() {
                self.apply_disk_changes(changes, false, Vec::new(), &|p| items.get(p).cloned());
            }
        }
        self.collect_watch_events(ctx);
        if self.pending_reload.is_none() {
            self.watching.start_remote_reads(ctx);
        }
    }

    fn collect_watch_events(&mut self, ctx: &egui::Context) {
        let w = &mut self.watching;
        let Some(watcher) = w.watcher.as_mut() else { return };
        for event in watcher.events() {
            match event {
                Event::Path { path, settled } => *w.pending.entry(path).or_insert(false) |= settled,
                Event::Overflow => w.overflow = true,
                Event::Gone(dir) => w.gone.push(dir),
            }
            let now = Instant::now();
            w.first.get_or_insert(now);
            w.last = Some(now);
        }
        // Results keep arriving in a search: follow the folders they are in
        if self.is_mixed_listing() && self.watching.mixed_at.elapsed() >= MIXED_EVERY {
            let sig = (self.items.len(), self.items.first().map(|i| i.path.clone()));
            if sig != self.watching.mixed_sig {
                self.watching.mixed_sig = sig;
                self.watching.mixed_at = Instant::now();
                self.resync_watch();
            }
        }
        let (Some(first), Some(last)) = (self.watching.first, self.watching.last) else { return };
        if last.elapsed() < QUIET && first.elapsed() < LONGEST {
            ctx.request_repaint_after(QUIET.saturating_sub(last.elapsed()).max(Duration::from_millis(10)));
            return;
        }
        let (changed, overflow, gone) = (std::mem::take(&mut self.watching.pending), self.watching.overflow, std::mem::take(&mut self.watching.gone));
        self.watching.clear();
        let mut local = Changes::new();
        for (path, settled) in changed {
            if network::is_remote(&path) {
                self.watching.queue_remote(path, settled);
            } else {
                local.insert(path, settled);
            }
        }
        if overflow || !gone.is_empty() || !local.is_empty() {
            self.apply_disk_changes(local, overflow, gone, &|p| FileItem::from_watched_path(p).ok().flatten());
        }
    }

    fn apply_disk_changes(&mut self, changed: Changes, overflow: bool, gone: Vec<PathBuf>, lookup: Lookup<'_>) {
        self.patch_parked_tabs(&changed, overflow, &gone, lookup);
        let inside: Vec<&PathBuf> = changed.keys().filter(|p| watch::is_inside(p, &self.watching.active)).collect();
        self.forget_sizes(inside);
        if self.is_mixed_listing() {
            self.patch_mixed(&changed, lookup);
            return;
        }
        if gone.contains(&self.current_path) && !self.current_path.is_dir() {
            // The open folder was deleted, moved or unmounted: go to the nearest one that is left
            let mut up = self.current_path.clone();
            while !up.is_dir() && let Some(parent) = up.parent() {
                up = parent.to_path_buf();
            }
            self.navigate_to(up);
            return;
        }
        let ours = changed.keys().filter(|p| watch::is_inside(p, &self.watching.active)).count();
        // A read that is under way may have missed these, and a flood is cheaper to read than to patch
        if overflow || ours > BURST || (ours > 0 && self.pending_reload.is_some()) || gone.iter().any(|g| self.watching.active.contains(g)) {
            self.keep_selection_through_reload();
            self.reload_items_later();
            return;
        }
        let mut fresh = Vec::new();
        let mut touched = Vec::new();
        for (path, settled) in &changed {
            if !watch::is_inside(path, &self.watching.active) {
                continue;
            }
            touched.push(path.clone());
            if let Some(item) = lookup(path).filter(|item| self.listed(item)) {
                // A file still being written is read again once it is closed
                if *settled && self.settings.show_thumbnails {
                    self.thumbs.refresh(path, (item.modified, item.size));
                }
                fresh.push(item);
            }
        }
        if touched.is_empty() {
            return;
        }
        let refresh_plugins = !network::is_remote(&self.current_path)
            || touched.iter().any(|p| changed[p])
            || fresh.len() != touched.len()
            || fresh.iter().any(|item| item.is_dir);
        let touched: HashSet<PathBuf> = touched.into_iter().collect();
        self.edit_listing(|items| {
            items.retain(|i| !touched.contains(&i.path));
            items.extend(fresh);
        });
        // Avoid re-scanning the whole share for tags on each write to a growing file.
        if refresh_plugins {
            self.plugins.directory_changed(&self.current_path);
        }
    }

    /// Search results, Recent and Bookmarks: only the items already listed follow the disk. A changed
    /// file is read again, a removed one goes; nothing new is added, since it was not asked for.
    fn patch_mixed(&mut self, changed: &Changes, lookup: Lookup<'_>) {
        // Another window or app used a file: Recent is made again. Ski's own click on a file does not
        // reorder the list under the pointer.
        if self.showing_recent_list() && recent::sources().iter().any(|s| changed.contains_key(s)) {
            if !recent::written_here_lately() {
                self.keep_selection_through_reload();
                self.reload_items();
            }
            return;
        }
        let listed: HashSet<&Path> = self.items.iter().map(|i| i.path.as_path()).collect();
        let mine: Vec<&PathBuf> = changed.keys().filter(|p| listed.contains(p.as_path())).collect();
        if mine.is_empty() {
            return;
        }
        let mut fresh = Vec::new();
        let mut gone = Vec::new();
        for path in mine {
            if let Some(item) = lookup(path) {
                if changed[path] && self.settings.show_thumbnails {
                    self.thumbs.refresh(path, (item.modified, item.size));
                }
                fresh.push(item);
            } else {
                gone.push(path.clone());
            }
        }
        // Recent and Bookmarks have an order of their own; search results are sorted
        let sort = !self.in_recent();
        self.edit_listing_sorted(sort, |items| {
            let mut fresh: HashMap<PathBuf, FileItem> = fresh.into_iter().map(|i| (i.path.clone(), i)).collect();
            for slot in items.iter_mut() {
                if let Some(item) = fresh.remove(&slot.path) {
                    *slot = item;
                }
            }
            let gone: HashSet<&PathBuf> = gone.iter().collect();
            items.retain(|i| !gone.contains(&i.path));
        });
    }

    /// The tabs that are not on show keep their listing current from the same events, so switching
    /// to one needs no read. One that may have missed something (lost events, a flood) is marked
    /// to be read again when it comes back.
    fn patch_parked_tabs(&mut self, changed: &Changes, overflow: bool, gone: &[PathBuf], lookup: Lookup<'_>) {
        let (show_hidden, folders_first) = (self.show_hidden, self.folders_first);
        for idx in 0..self.tabs.len() {
            if idx == self.active_tab {
                continue;
            }
            let Some((dir, type_filter, sort_by, sort_order)) =
                self.tabs[idx].saved.as_ref().and_then(|s| Some((s.watched()?.to_path_buf(), s.type_filter, s.sort_by, s.sort_order)))
            else {
                continue;
            };
            if gone.contains(&dir) && !dir.is_dir() {
                // Its folder is gone: it will show the nearest one that is left
                let mut up = dir;
                while !up.is_dir() && let Some(parent) = up.parent() {
                    up = parent.to_path_buf();
                }
                if let Some(state) = self.tabs[idx].saved.as_mut() {
                    state.set_folder(up);
                }
                continue;
            }
            let mine: Vec<&PathBuf> = changed.keys().filter(|p| p.parent() == Some(dir.as_path())).collect();
            if overflow || mine.len() > BURST || gone.contains(&dir) {
                if let Some(state) = self.tabs[idx].saved.as_mut() {
                    state.stale = true;
                }
                continue;
            }
            if mine.is_empty() {
                continue;
            }
            let fresh: Vec<FileItem> = mine
                .iter()
                .filter_map(|p| lookup(p))
                .filter(|i| (show_hidden || !i.is_hidden) && type_filter.matches(i) && self.chooser_accepts(i))
                .collect();
            let opts = ListOptions { show_hidden, sort_by, sort_order, folders_first, type_filter };
            let mine: HashSet<&PathBuf> = mine.into_iter().collect();
            if let Some(items) = self.tabs[idx].saved.as_mut().and_then(|s| s.items.as_mut()) {
                items.retain(|i| !mine.contains(&i.path));
                items.extend(fresh);
                sort_items(items, &opts);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_watch_defers_removal_until_background_lookup_finishes() {
        let ctx = egui::Context::default();
        let mut app = SkiApp::new(std::env::temp_dir(), SerpantinumTheme::default(), Settings::default(), &ctx);
        // Model a deleted entry without mounting a share or writing into GVfs.
        let dir = network::gvfs_root().join(format!("ski-missing-{}", std::process::id()));
        let path = dir.join("missing.txt");
        let mut item = FileItem::sample("missing.txt", crate::fs::file_item::FileType::Other);
        item.path = path.clone();
        app.items = vec![item];
        app.current_path = dir.clone();
        app.watching.active = vec![dir];
        app.watching.pending.insert(path, true);
        let ready = Instant::now() - LONGEST;
        app.watching.first = Some(ready);
        app.watching.last = Some(ready);

        app.poll_watch(&ctx);
        assert_eq!(app.items.len(), 1, "the event frame must not resolve a remote path inline");
        wait_for_removal(&mut app, &ctx);
    }

    fn wait_for_removal(app: &mut SkiApp, ctx: &egui::Context) {
        let start = Instant::now();
        while !app.items.is_empty() && start.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(5));
            app.poll_watch(ctx);
        }
        assert!(app.items.is_empty(), "the missing file should disappear on a later frame");
    }

    #[test]
    fn remote_change_during_reload_does_not_replace_the_pending_read() {
        let ctx = egui::Context::default();
        let mut app = SkiApp::new(std::env::temp_dir(), SerpantinumTheme::default(), Settings::default(), &ctx);
        let dir = network::gvfs_root().join("ski-reload-test");
        app.current_path = dir.clone();
        app.watching.active = vec![dir.clone()];
        let (listing, rx) = mpsc::channel();
        app.pending_reload = Some((dir.clone(), rx));
        let path = dir.join("deleted.mp4");
        let batch = reading(&mut app, &path);
        batch.send((Changes::from([(path.clone(), true)]), HashMap::new(), Changes::new())).unwrap();
        app.poll_watch(&ctx);
        let mut old = FileItem::sample("deleted.mp4", crate::fs::file_item::FileType::Other);
        old.path = path;
        assert!(listing.send(Ok(vec![old])).is_ok(), "do not restart a slow listing for every write");
        app.poll_reload();
        assert_eq!(app.items.len(), 1);
        wait_for_removal(&mut app, &ctx);
    }

    #[test]
    fn writes_coalesce_while_a_share_is_slow_and_keep_the_close_event() {
        let ctx = egui::Context::default();
        let mut app = SkiApp::new(std::env::temp_dir(), SerpantinumTheme::default(), Settings::default(), &ctx);
        let file = network::gvfs_root().join("ski-busy-test/movie.mp4");
        let reader = reading(&mut app, &file);
        for settled in [false, true, false] {
            app.watching.pending.insert(file.clone(), settled);
            let ready = Instant::now() - LONGEST;
            app.watching.first = Some(ready);
            app.watching.last = Some(ready);
            app.poll_watch(&ctx);
        }
        assert_eq!(share(&mut app, &file).queue, Changes::from([(file, true)]));
        assert!(reader.send((Changes::new(), HashMap::new(), Changes::new())).is_ok(), "the in-flight read was replaced");
    }

    #[test]
    fn a_stalled_share_does_not_hold_up_another() {
        let ctx = egui::Context::default();
        let mut app = SkiApp::new(std::env::temp_dir(), SerpantinumTheme::default(), Settings::default(), &ctx);
        let stalled = network::gvfs_root().join(format!("ski-stalled-{}", std::process::id())).join("movie.mp4");
        let _never_answers = reading(&mut app, &stalled);
        let dir = network::gvfs_root().join(format!("ski-other-{}", std::process::id()));
        let path = dir.join("missing.txt");
        let mut item = FileItem::sample("missing.txt", crate::fs::file_item::FileType::Other);
        item.path = path.clone();
        app.items = vec![item];
        app.current_path = dir.clone();
        app.watching.active = vec![dir];
        app.watching.queue_remote(path, true);
        wait_for_removal(&mut app, &ctx);
        assert!(share(&mut app, &stalled).read.is_some());
    }

    #[test]
    fn a_failed_remote_lookup_is_tried_again_later() {
        let ctx = egui::Context::default();
        let mut app = SkiApp::new(std::env::temp_dir(), SerpantinumTheme::default(), Settings::default(), &ctx);
        let file = network::gvfs_root().join("ski-flaky-test/movie.mp4");
        let reader = reading(&mut app, &file);
        reader.send((Changes::new(), HashMap::new(), Changes::from([(file.clone(), true)]))).unwrap();
        app.poll_watch(&ctx);
        let share = share(&mut app, &file);
        assert_eq!(share.queue, Changes::from([(file, true)]), "the change is kept for another try");
        assert!(share.read.is_none() && share.retry_at.is_some_and(|due| due > Instant::now()), "the retry waits");
    }

    fn share<'a>(app: &'a mut SkiApp, path: &Path) -> &'a mut RemoteShare {
        app.watching.remote.entry(network::mount_root(path).unwrap()).or_default()
    }

    /// Mark a read as in flight on the share `path` is on; it ends with what is sent on the result.
    fn reading(app: &mut SkiApp, path: &Path) -> mpsc::Sender<RemoteBatch> {
        let (tx, rx) = mpsc::channel();
        share(app, path).read = Some(rx);
        tx
    }
}
