//! Watches `settings.json`, `managed.json`, and `pins.json`, so an edit made by hand, another
//! open window, or a home-manager switch takes effect while Ski runs.
//!
//! inotify tells when a writer is finished: `IN_CLOSE_WRITE` for a file written in place and
//! `IN_MOVED_TO` for one renamed over the old, so the file is read once, complete, with no waiting.
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use eframe::egui;
use notify::event::{AccessKind, AccessMode, ModifyKind, RenameMode};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};

pub struct SettingsWatch {
    _watcher: RecommendedWatcher,
    settings: Arc<AtomicBool>,
    pins: Arc<AtomicBool>,
}

impl SettingsWatch {
    pub fn new(ctx: &egui::Context) -> Option<Self> {
        let file = crate::settings::file()?;
        let managed = crate::settings::managed_file()?;
        let pins = crate::fs::places::pins_file()?;
        Self::watch_files(ctx, &file, &managed, &pins)
    }

    pub(crate) fn watch_files(ctx: &egui::Context, settings_file: &Path, managed_file: &Path, pins_file: &Path) -> Option<Self> {
        let dir = settings_file.parent()?.to_path_buf();
        let settings_name = settings_file.file_name()?.to_owned();
        let managed_name = managed_file.file_name()?.to_owned();
        let pins_dir = pins_file.parent()?.to_path_buf();
        let pins_name = pins_file.file_name()?.to_owned();

        if !ensure_dir(&dir) || (pins_dir != dir && !ensure_dir(&pins_dir)) {
            return None;
        }

        let settings = Arc::new(AtomicBool::new(false));
        let pins = Arc::new(AtomicBool::new(false));
        let (settings_tx, pins_tx, repaint) = (Arc::clone(&settings), Arc::clone(&pins), ctx.clone());

        let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            let Ok(event) = event else { return };
            // home-manager puts a new link in place, which is a creation rather than a write
            let linked = matches!(event.kind, EventKind::Create(_) | EventKind::Remove(_));
            if !(finished_writing(&event.kind) || linked) {
                return;
            }
            let mut woke = false;
            for path in &event.paths {
                let Some(name) = path.file_name() else { continue };
                if name == settings_name.as_os_str() || name == managed_name.as_os_str() {
                    settings_tx.store(true, Ordering::Release);
                    woke = true;
                } else if name == pins_name.as_os_str() {
                    pins_tx.store(true, Ordering::Release);
                    woke = true;
                }
            }
            if woke {
                crate::app::wake_windows(&repaint);
            }
        })
        .ok()?;

        // The folder, not the file: writers replace a file by renaming a new one over it
        watcher.watch(&dir, RecursiveMode::NonRecursive).ok()?;
        if pins_dir != dir {
            watcher.watch(&pins_dir, RecursiveMode::NonRecursive).ok()?;
        }
        Some(Self { _watcher: watcher, settings, pins })
    }

    /// True when `settings.json` or `managed.json` was written since the last call.
    pub fn settings_changed(&self) -> bool {
        self.settings.swap(false, Ordering::AcqRel)
    }

    /// True when `pins.json` was changed since the last call.
    pub fn pins_changed(&self) -> bool {
        self.pins.swap(false, Ordering::AcqRel)
    }
}

fn ensure_dir(dir: &Path) -> bool {
    dir.is_dir() || (!crate::fs::admin::is_admin() && std::fs::create_dir_all(dir).is_ok())
}

fn finished_writing(kind: &EventKind) -> bool {
    matches!(
        kind,
        EventKind::Access(AccessKind::Close(AccessMode::Write))
            | EventKind::Modify(ModifyKind::Name(RenameMode::From | RenameMode::To | RenameMode::Both | RenameMode::Any))
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicU64;
    use std::time::Duration;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("ski_settings_watch_{name}_{}_{n}", std::process::id()));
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

    fn wait_for(pred: impl Fn() -> bool) -> bool {
        for _ in 0..100 {
            if pred() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    /// One write can raise several events (a new file is created, then closed), so let the
    /// late ones land and clear the flag they set before checking that the other flag stayed off.
    fn settle(changed: impl Fn() -> bool) {
        std::thread::sleep(Duration::from_millis(100));
        changed();
    }

    #[test]
    fn watches_settings_and_pins_independently() {
        let dir = TempDir::new("split");
        let settings = dir.0.join("settings.json");
        let managed = dir.0.join("managed.json");
        let pins = dir.0.join("pins.json");
        let watch = SettingsWatch::watch_files(&egui::Context::default(), &settings, &managed, &pins).expect("inotify");

        // Unrelated files in ~/.config/ski do not trigger either flag
        std::fs::write(dir.0.join("other.json"), "{}").unwrap();
        std::thread::sleep(Duration::from_millis(60));
        assert!(!watch.settings_changed());
        assert!(!watch.pins_changed());

        // Atomic rename of pins.json triggers only pins_changed()
        crate::fs::atomic::write(&pins, br#"["/tmp"]"#).unwrap();
        assert!(wait_for(|| watch.pins_changed()), "expected pins_changed after atomic write");
        settle(|| watch.pins_changed());
        assert!(!watch.pins_changed(), "flag should reset after read");
        assert!(!watch.settings_changed());

        // In-place write to settings.json triggers only settings_changed()
        std::fs::write(&settings, "{}").unwrap();
        assert!(wait_for(|| watch.settings_changed()), "expected settings_changed after write");
        settle(|| watch.settings_changed());
        assert!(!watch.pins_changed());

        // Removing pins.json triggers pins_changed() again
        std::fs::remove_file(&pins).unwrap();
        assert!(wait_for(|| watch.pins_changed()), "expected pins_changed after removal");
        settle(|| watch.pins_changed());
        assert!(!watch.settings_changed());
    }
}
