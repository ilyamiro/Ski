//! Motion of the file listing. A folder slides in from the side it lies on, files glide to their
//! new places when the order, the view or their size changes, new ones fade in and those that are
//! gone fade out. The rows and tiles themselves are always laid out at their final place, so what
//! is clicked or dragged never depends on an animation; only the picture is moved (`displaced`).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use eframe::egui;
use egui::{Pos2, Rect, Vec2};

use crate::fs::file_item::FileItem;
use crate::ui::motion::{animations_enabled, DRIFT, MAX_STEP};
use super::ViewMode;

/// Seconds a file takes to fade in or out.
const FADE: f64 = 0.16;
/// Seconds between one row and the next as a folder comes in, and the row after which all are in.
const STAGGER: f64 = 0.005;
const STAGGER_ROWS: usize = 10;
/// How far a folder comes in from the side, or from below when it is not beside the last one.
const SLIDE: f32 = 14.0;
const RISE: f32 = 16.0;
/// How far a file comes in when the order changes.
const NUDGE: f32 = 20.0;
/// The size new files grow from and gone ones shrink to.
const SMALL: f32 = 0.92;

/// What the listing shows: the tab, the folder, and whether it is search results.
pub(super) type Place = (u64, PathBuf, bool);

/// How the listing is laid out: the view, its columns and the size of a cell in the grid.
pub(super) type Arrangement = (ViewMode, usize, Vec2);

#[derive(Default)]
pub(super) struct ListingMotion {
    /// The files on screen, by path.
    seen: HashMap<egui::Id, Seen>,
    leaving: Vec<Leaving>,
    place: Option<Place>,
    arrangement: Option<Arrangement>,
    count: usize,
    /// Where the content began last frame.
    origin: Pos2,
    /// Side the next folder comes in from: 1 right (deeper), -1 left (back), 0 below.
    toward: f32,
    entering: bool,
    /// The files listed are not the ones of the last frame.
    changed: bool,
    /// The same files in another order. They would pass through each other on their way, so each
    /// only nudges in at its new place.
    shuffled: bool,
    rearranged: bool,
    switched_view: bool,
    /// Search results change with every letter typed, and would push each other around without end.
    quiet: bool,
    now: f64,
    step: f32,
    pass: u64,
    active: bool,
}

struct Seen {
    item: FileItem,
    idx: usize,
    slot: Rect,
    /// The point the file moves by: the middle of its icon.
    anchor: Pos2,
    offset: Vec2,
    speed: Vec2,
    scale: f32,
    scale_speed: f32,
    /// When it began to fade in.
    born: f64,
    pass: u64,
}

struct Leaving {
    item: FileItem,
    /// Relative to the start of the content, so it scrolls along.
    slot: Rect,
    since: f64,
}

/// How a file is drawn this frame.
pub(super) struct Pose {
    pub offset: Vec2,
    pub scale: f32,
    pub alpha: f32,
}

impl ListingMotion {
    /// The folder on show is about to change; the next one comes in from that side.
    pub(super) fn go(&mut self, toward: f32) {
        self.toward = toward;
    }

    /// Call before the files are drawn. `origin` is where the content begins on screen.
    pub(super) fn begin(&mut self, ctx: &egui::Context, place: Place, arrangement: Arrangement, origin: Pos2, items: &[FileItem], quiet: bool) {
        let pass = ctx.cumulative_pass_nr();
        let now = ctx.input(|i| i.time);
        let first = self.place.is_none();
        // A listing that was off screen for a while (an empty folder in between) comes in anew as well
        self.entering = !first && (self.place.as_ref() != Some(&place) || pass > self.pass.saturating_add(2));
        self.rearranged = self.arrangement.is_some_and(|a| a != arrangement);
        self.switched_view = self.arrangement.is_some_and(|a| a.0 != arrangement.0);
        self.quiet = quiet;
        self.step = ((now - self.now) as f32).clamp(0.0, MAX_STEP);
        self.active = false;
        if self.entering || !animations_enabled() {
            self.seen.clear();
            self.leaving.clear();
        }
        let elsewhere = |s: &Seen| items.get(s.idx).is_none_or(|i| i.path.as_os_str() != s.item.path.as_os_str());
        self.changed = !first && !self.entering && (self.count != items.len() || self.seen.values().any(elsewhere));
        self.shuffled = self.changed && self.count == items.len();
        if self.changed && !quiet {
            let mut gone: HashSet<_> = self.seen.values().filter(|s| elsewhere(s)).map(|s| s.item.path.as_os_str()).collect();
            for item in items {
                if gone.is_empty() {
                    break;
                }
                gone.remove(item.path.as_os_str());
            }
            let gone: Vec<egui::Id> = gone.into_iter().map(|p| key(p.as_ref())).collect();
            for id in gone {
                if let Some(s) = self.seen.remove(&id) {
                    self.shuffled = false;
                    self.leaving.push(Leaving { item: s.item, slot: s.slot.translate(s.offset - self.origin.to_vec2()), since: now });
                }
            }
        }
        self.leaving.retain(|l| now - l.since < FADE);
        self.place = Some(place);
        self.arrangement = Some(arrangement);
        self.count = items.len();
        self.origin = origin;
        self.now = now;
        self.pass = pass;
    }

    /// Files that are gone from the listing but still fading, with where and how to draw them.
    pub(super) fn leaving(&self) -> impl Iterator<Item = (&FileItem, Rect, Pose)> {
        self.leaving.iter().map(|l| {
            let left = 1.0 - ((self.now - l.since) / FADE) as f32;
            (&l.item, l.slot.translate(self.origin.to_vec2()), Pose { offset: Vec2::ZERO, scale: SMALL + (1.0 - SMALL) * left, alpha: left })
        })
    }

    /// Where to draw the file at `idx`, laid out in `slot`. `rank` is its row (or diagonal) on
    /// screen, by which a folder comes in one after the other.
    pub(super) fn pose(&mut self, item: &FileItem, idx: usize, slot: Rect, anchor: Pos2, rank: usize) -> Pose {
        if !animations_enabled() {
            return Pose { offset: Vec2::ZERO, scale: 1.0, alpha: 1.0 };
        }
        let (now, step, pass) = (self.now, self.step, self.pass);
        let seen = self.seen.entry(key(&item.path)).and_modify(|s| {
            if s.pass != pass && now >= s.born {
                (s.offset.x, s.speed.x) = DRIFT.step(s.offset.x, s.speed.x, step);
                (s.offset.y, s.speed.y) = DRIFT.step(s.offset.y, s.speed.y, step);
                let (x, v) = DRIFT.step(s.scale - 1.0, s.scale_speed, step);
                (s.scale, s.scale_speed) = (1.0 + x, v);
            }
            if (s.idx != idx && !self.quiet) || self.rearranged {
                let way = s.anchor - anchor;
                s.offset += if self.shuffled { way * (NUDGE / way.length().max(NUDGE)) } else { shorten(way) };
                if self.switched_view || self.shuffled || way.length() > FAR {
                    s.born = now;
                } else if self.rearranged {
                    s.scale *= s.slot.height() / slot.height();
                }
            }
        }).or_insert_with(|| {
            let (offset, scale, born) = if self.entering {
                let from = if self.toward == 0.0 { Vec2::new(0.0, RISE) } else { Vec2::new(self.toward * SLIDE, 0.0) };
                (from, 1.0, now + rank.min(STAGGER_ROWS) as f64 * STAGGER)
            } else if self.changed || self.rearranged {
                (Vec2::ZERO, SMALL, now)
            } else {
                // Only scrolled into view
                (Vec2::ZERO, 1.0, now - FADE)
            };
            Seen { item: item.clone(), idx, slot, anchor, offset, speed: Vec2::ZERO, scale, scale_speed: 0.0, born, pass }
        });
        (seen.idx, seen.slot, seen.anchor, seen.pass) = (idx, slot, anchor, pass);
        let alpha = 1.0 - (1.0 - ((now - seen.born) / FADE).clamp(0.0, 1.0) as f32).powi(2);
        if seen.offset.length() < 0.1 && seen.speed.length() < 2.0 {
            (seen.offset, seen.speed) = (Vec2::ZERO, Vec2::ZERO);
        }
        if (seen.scale - 1.0).abs() < 0.001 && seen.scale_speed.abs() < 0.02 {
            (seen.scale, seen.scale_speed) = (1.0, 0.0);
        }
        self.active |= alpha < 1.0 || seen.offset != Vec2::ZERO || seen.scale != 1.0;
        Pose { offset: seen.offset, scale: seen.scale, alpha }
    }

    /// Call after the files are drawn.
    pub(super) fn end(&mut self, ctx: &egui::Context) {
        let pass = self.pass;
        self.seen.retain(|_, s| s.pass == pass);
        self.toward = 0.0;
        if self.active || !self.leaving.is_empty() {
            ctx.request_repaint();
        }
    }
}

fn key(path: &std::path::Path) -> egui::Id {
    egui::Id::unique(path.as_os_str())
}

/// Farther than this, a file fades in near its new place instead of crossing the window.
const FAR: f32 = 160.0;

/// Long ways are cut short, keeping their direction, so a new order doesn't send files flying.
fn shorten(way: Vec2) -> Vec2 {
    const FULL: f32 = 96.0;
    let length = way.length();
    if length <= FULL { way } else { way * ((FULL + (FAR - FULL) * (1.0 - (-(length - FULL) / (FAR - FULL)).exp())) / length) }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROW: f32 = 40.0;

    struct Bench {
        ctx: egui::Context,
        motion: ListingMotion,
        time: f64,
    }

    impl Bench {
        fn new() -> Self {
            Self { ctx: egui::Context::default(), motion: ListingMotion::default(), time: 0.0 }
        }

        /// One frame of a list, returning how each file was drawn.
        fn frame(&mut self, folder: &str, items: &[FileItem], quiet: bool) -> Vec<Pose> {
            self.time += 0.016;
            let raw = egui::RawInput { time: Some(self.time), ..Default::default() };
            let mut poses = Vec::new();
            let motion = &mut self.motion;
            let mut out = self.ctx.run_ui(raw, |ui| {
                poses.clear();
                motion.begin(ui.ctx(), (0, folder.into(), false), (ViewMode::List, 1, Vec2::ZERO), Pos2::ZERO, items, quiet);
                for (i, item) in items.iter().enumerate() {
                    let slot = Rect::from_min_size(Pos2::new(0.0, i as f32 * ROW), Vec2::new(300.0, ROW));
                    poses.push(motion.pose(item, i, slot, slot.left_center(), i));
                }
                motion.end(ui.ctx());
            });
            out.textures_delta.clear();
            poses
        }
    }

    fn files(names: &[&str]) -> (tempdir::Dir, Vec<FileItem>) {
        let dir = tempdir::Dir::new();
        let items = names.iter().map(|n| {
            let path = dir.0.join(n);
            std::fs::write(&path, "").unwrap();
            FileItem::from_path(&path).unwrap()
        }).collect();
        (dir, items)
    }

    mod tempdir {
        pub struct Dir(pub std::path::PathBuf);
        impl Dir {
            pub fn new() -> Self {
                static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let dir = std::env::temp_dir().join(format!("ski_motion_{}_{n}", std::process::id()));
                std::fs::create_dir_all(&dir).unwrap();
                Self(dir)
            }
        }
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    fn still(poses: &[Pose]) -> bool {
        poses.iter().all(|p| p.offset == Vec2::ZERO && p.scale == 1.0 && p.alpha == 1.0)
    }

    #[test]
    fn the_first_folder_is_just_there() {
        let (_dir, items) = files(&["a", "b"]);
        assert!(still(&Bench::new().frame("/x", &items, false)));
    }

    #[test]
    fn another_folder_slides_in_and_comes_to_rest() {
        let (_dir, items) = files(&["a", "b"]);
        let mut bench = Bench::new();
        bench.frame("/x", &items, false);
        bench.motion.go(1.0);
        let poses = bench.frame("/x/y", &items, false);
        assert!(poses[0].offset.x > 0.0 && poses[0].alpha < 1.0);
        for _ in 0..60 {
            bench.frame("/x/y", &items, false);
        }
        assert!(still(&bench.frame("/x/y", &items, false)));
    }

    #[test]
    fn a_new_order_nudges_files_in_from_where_they_were() {
        let (_dir, mut items) = files(&["a", "b", "c"]);
        let mut bench = Bench::new();
        bench.frame("/x", &items, false);
        items.swap(0, 1);
        let poses = bench.frame("/x", &items, false);
        assert_eq!(poses[0].offset.y, NUDGE, "came up from the row below");
        assert_eq!(poses[1].offset.y, -NUDGE);
        assert!(still(&poses[2..]), "one that stays put does not blink");
    }

    #[test]
    fn a_deleted_file_fades_out_and_the_rest_close_up() {
        let (_dir, mut items) = files(&["a", "b", "c"]);
        let mut bench = Bench::new();
        bench.frame("/x", &items, false);
        items.remove(0);
        let poses = bench.frame("/x", &items, false);
        assert_eq!(bench.motion.leaving().count(), 1);
        assert_eq!(poses[0].offset.y, ROW);
        for _ in 0..60 {
            bench.frame("/x", &items, false);
        }
        assert_eq!(bench.motion.leaving().count(), 0);
    }

    #[test]
    fn streaming_results_do_not_push_each_other_around() {
        let (_dir, mut items) = files(&["a", "b"]);
        let mut bench = Bench::new();
        bench.frame("/x", &items, true);
        items.swap(0, 1);
        assert!(still(&bench.frame("/x", &items, true)));
    }
}
