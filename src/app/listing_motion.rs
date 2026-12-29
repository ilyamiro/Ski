//! Motion of the file listing. A folder opens out of the row or tile it was, and closes back into it
//! on the way out; files glide to their new places when the order, the view or their size changes,
//! new ones come in with a glow and those that are gone fade out. The rows and tiles themselves are always laid out at their final place, so what
//! is clicked or dragged never depends on an animation; only the picture is moved (`displaced`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use eframe::egui;
use egui::{Pos2, Rect, Vec2};

use crate::fs::file_item::FileItem;
use crate::ui::material::pulse_icon;
use crate::ui::motion::{animate_value, animations_enabled, reset_anim, ANIM, DRIFT, GLIDE, MAX_STEP};
use super::{TypeFilter, ViewMode};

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
/// A folder that opens out of its row spreads by this share of the way, up to so many points.
const SPREAD: f32 = 0.05;
const SPREAD_MAX: f32 = 14.0;
/// Seconds the row that was opened keeps its name, and until the first file of the folder shows.
const HANDOVER: f64 = 0.07;
const AFTER_HANDOVER: f64 = 0.03;
/// Seconds the tint takes between a row and the whole listing.
const UNFOLD: f64 = 0.32;
/// Seconds a file that just turned up glows.
const GLOW: f64 = 0.9;
/// A listing that took longer than this to read has lost touch with the click that opened it.
const STALE: f64 = 0.4;

/// What the listing shows: the tab, the folder, and whether it is search results.
pub(super) type Place = (u64, PathBuf, bool);

/// How the listing is laid out: the view, its columns and the size of a cell in the grid.
pub(super) type Arrangement = (ViewMode, usize, Vec2);

/// Where the next listing comes from.
#[derive(Default)]
enum Way {
    /// It has nothing to do with the last one: from below.
    #[default]
    Apart,
    /// From that side: 1 right, -1 left.
    Side(f32),
    /// Out of the folder that was opened, as it was on screen.
    Out(Box<Seen>),
    /// Back from this folder, which closes into its row.
    Into(PathBuf),
}

/// The tint that spreads from an opened row over the listing, or gathers in the row of a closed one.
struct Unfold {
    row: Rect,
    opening: bool,
    since: f64,
}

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
    way: Way,
    /// The middle of the row the listing opens out of or closes into.
    hinge: Option<Pos2>,
    unfold: Option<Unfold>,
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
    /// What the listing is limited to. Files that turn up because that changed are not news.
    filter: Option<Filter>,
    news: bool,
    renamed: bool,
    /// Icons to spring as soon as the files are drawn.
    pulses: Vec<PathBuf>,
    /// The one selected file, and whether the keyboard stepped to it from the one before.
    cursor: Option<(usize, Pos2)>,
    stepped: bool,
    stepped_at: f64,
    now: f64,
    step: f32,
    pass: u64,
    active: bool,
}

/// Hidden files shown, and the file type.
pub(super) type Filter = (bool, TypeFilter);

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
    /// It just turned up in a folder that was on show.
    new: bool,
    pass: u64,
}

struct Leaving {
    item: FileItem,
    /// It was opened, rather than gone.
    opened: bool,
    /// Relative to the start of the content, so it scrolls along.
    slot: Rect,
    since: f64,
}

/// How a file is drawn this frame.
pub(super) struct Pose {
    pub offset: Vec2,
    pub scale: f32,
    pub alpha: f32,
    /// How much a file that just turned up glows.
    pub glow: f32,
}

impl ListingMotion {
    /// The next listing comes in from that side: 1 right, -1 left, 0 below.
    pub(super) fn go(&mut self, toward: f32) {
        self.way = if toward == 0.0 { Way::Apart } else { Way::Side(toward) };
    }

    /// The folder at `path` is opened. False when it is not on screen to open out of.
    pub(super) fn open(&mut self, path: &Path) -> bool {
        let id = Some(key(path)).filter(|id| self.seen.contains_key(id)).or_else(|| {
            // Opened through a link, whose name is not that of the folder
            self.seen.iter().find(|(_, s)| s.item.is_live_symlink() && s.item.path.canonicalize().is_ok_and(|p| p == path)).map(|(id, _)| *id)
        });
        let Some(seen) = id.and_then(|id| self.seen.remove(&id)) else { return false };
        self.way = Way::Out(Box::new(seen));
        true
    }

    /// The next listing holds the folder `child`, which was on show.
    pub(super) fn close(&mut self, child: PathBuf) {
        self.way = Way::Into(child);
    }

    /// Springs the icon of a file, to answer something done with it.
    pub(super) fn pulse(&mut self, path: &Path) {
        self.pulses.push(path.to_path_buf());
    }

    /// The same file under another name: it moves to its new place instead of being replaced.
    pub(super) fn rename(&mut self, old: &Path, new: &Path) {
        if let Some(mut seen) = self.seen.remove(&key(old)) {
            seen.item.path = new.to_path_buf();
            self.seen.insert(key(new), seen);
            self.renamed = true;
        }
    }

    /// The keyboard moves the selection to the neighbouring file.
    pub(super) fn step(&mut self) {
        self.stepped = true;
    }

    /// Where a file is on screen, if it is.
    pub(super) fn place_of(&self, path: &Path) -> Option<Rect> {
        self.seen.get(&key(path)).map(|s| s.slot)
    }

    /// Call before the files are drawn. `origin` is where the content begins on screen, and `slot_of`
    /// the place of a file by its index.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn begin(&mut self, ctx: &egui::Context, place: Place, arrangement: Arrangement, origin: Pos2, items: &[FileItem], filter: Filter, slot_of: impl Fn(usize) -> Rect) {
        let quiet = place.2;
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
        for path in self.pulses.drain(..) {
            pulse_icon(ctx, &path);
        }
        if self.entering || !animations_enabled() {
            self.seen.clear();
            self.leaving.clear();
            self.unfold = None;
            self.hinge = None;
        }
        let way = std::mem::take(&mut self.way);
        if self.entering && animations_enabled() {
            // Stands for the row while the listing was read on a slow drive, so it is no longer there
            let prompt = now - self.now < STALE;
            match way {
                Way::Out(seen) if prompt => {
                    self.hinge = Some(seen.anchor);
                    self.unfold = Some(Unfold { row: seen.slot, opening: true, since: now });
                    self.leaving.push(Leaving { item: seen.item, opened: true, slot: seen.slot.translate(-origin.to_vec2()), since: now });
                    self.way = Way::Apart;
                }
                Way::Into(child) => {
                    let row = items.iter().position(|i| i.path == child).map(&slot_of);
                    self.hinge = row.map(|r| r.center());
                    self.unfold = row.map(|row| Unfold { row, opening: false, since: now });
                    self.way = Way::Side(-1.0);
                }
                Way::Out(_) => self.way = Way::Side(1.0),
                way => self.way = way,
            }
        }
        let elsewhere = |s: &Seen| items.get(s.idx).is_none_or(|i| i.path.as_os_str() != s.item.path.as_os_str());
        self.changed = !first && !self.entering && (self.count != items.len() || self.seen.values().any(elsewhere));
        self.shuffled = self.changed && self.count == items.len() && !std::mem::take(&mut self.renamed);
        self.news = self.filter == Some(filter);
        if self.changed || self.entering || first {
            self.filter = Some(filter);
        }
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
                    self.leaving.push(Leaving { item: s.item, opened: false, slot: s.slot.translate(s.offset - self.origin.to_vec2()), since: now });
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
            let left = (1.0 - (self.now - l.since) / if l.opened { HANDOVER } else { FADE }).max(0.0) as f32;
            let scale = if l.opened { 2.0 - SMALL + (SMALL - 1.0) * left } else { SMALL + (1.0 - SMALL) * left };
            (&l.item, l.slot.translate(self.origin.to_vec2()), Pose { offset: Vec2::ZERO, scale, alpha: left, glow: 0.0 })
        })
    }

    /// The tint between an opened or closed folder's row and the whole listing, `view`: its place
    /// and strength. Drawn under the files.
    pub(super) fn unfolding(&self, view: Rect) -> Option<(Rect, f32)> {
        let Unfold { row, opening, since } = self.unfold.as_ref()?;
        let left = GLIDE.step(1.0, 0.0, (self.now - since) as f32).0.clamp(0.0, 1.0);
        let row = row.intersect(view);
        if !row.is_positive() {
            return None;
        }
        let (from, to) = if *opening { (row, view) } else { (view, row) };
        // Gathering starts from nothing, so the listing doesn't light up before there are files in it
        Some((from.lerp_towards(&to, 1.0 - left), if *opening { left } else { left * (1.0 - left) * 2.0 }))
    }

    /// The tint of the one selected file while it moves there from the one the keyboard was on.
    /// `slot` is that file's index and place.
    pub(super) fn gliding(&mut self, ctx: &egui::Context, slot: Option<(usize, Rect)>) -> Option<Rect> {
        let stepped = std::mem::take(&mut self.stepped);
        if stepped {
            self.stepped_at = self.now;
        }
        let home = slot.map(|(idx, slot)| (idx, slot.min - self.origin.to_vec2()));
        let before = std::mem::replace(&mut self.cursor, home);
        let slot = slot?.1.translate(-self.origin.to_vec2());
        let (x, y) = (egui::Id::unique("listing_cursor_x"), egui::Id::unique("listing_cursor_y"));
        if before.map(|b| b.0) != home.map(|h| h.0) {
            // With the key held down the tint would trail behind, so then it is there at once
            let at = ctx.data(|d| d.get_temp::<Pos2>(x.with("at")));
            let near = at.zip(before).is_some_and(|(at, (_, from))| {
                let step = (slot.min - from).length();
                step < 1.5 * FAR && (slot.min - at).length() < 1.4 * step
            });
            if !stepped || !near || self.entering || self.changed || self.rearranged {
                reset_anim(ctx, x, slot.min.x);
                reset_anim(ctx, y, slot.min.y);
            }
        }
        let at = Pos2::new(animate_value(ctx, x, slot.min.x, ANIM), animate_value(ctx, y, slot.min.y, ANIM));
        ctx.data_mut(|d| d.insert_temp(x.with("at"), at));
        // Until the file's own tint has faded in, so it stays solid with the key held down as well
        let carry = animations_enabled() && (at != slot.min || self.now - self.stepped_at < FADE);
        carry.then(|| Rect::from_min_size(at + self.origin.to_vec2(), slot.size()))
    }

    /// Where to draw the file at `idx`, laid out in `slot`. `rank` is its row (or diagonal) on
    /// screen, by which a folder comes in one after the other.
    pub(super) fn pose(&mut self, item: &FileItem, idx: usize, slot: Rect, anchor: Pos2, rank: usize) -> Pose {
        if !animations_enabled() {
            return Pose { offset: Vec2::ZERO, scale: 1.0, alpha: 1.0, glow: 0.0 };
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
            let (offset, scale, born) = if self.entering && let Some(hinge) = self.hinge {
                // Spreads out of the opened row, or gathers around the closed one
                let mut away = anchor - hinge;
                if self.arrangement.is_some_and(|a| a.0 == ViewMode::List) {
                    away.x = 0.0;
                }
                let opening = self.unfold.as_ref().is_some_and(|u| u.opening);
                let way = away * (SPREAD_MAX / away.length().max(SPREAD_MAX / SPREAD));
                let rank = (away.length() / slot.height()) as usize;
                let after = if opening { AFTER_HANDOVER } else { 0.0 };
                (if opening { -way } else { way }, 1.0, now + after + rank.min(STAGGER_ROWS) as f64 * STAGGER)
            } else if self.entering {
                let from = if let Way::Side(toward) = self.way { Vec2::new(toward * SLIDE, 0.0) } else { Vec2::new(0.0, RISE) };
                (from, 1.0, now + rank.min(STAGGER_ROWS) as f64 * STAGGER)
            } else if self.changed || self.rearranged {
                (Vec2::ZERO, SMALL, now)
            } else {
                // Only scrolled into view
                (Vec2::ZERO, 1.0, now - FADE)
            };
            let new = self.changed && self.news && !self.quiet;
            Seen { item: item.clone(), idx, slot, anchor, offset, speed: Vec2::ZERO, scale, scale_speed: 0.0, born, new, pass }
        });
        (seen.idx, seen.slot, seen.anchor, seen.pass) = (idx, slot, anchor, pass);
        let alpha = 1.0 - (1.0 - ((now - seen.born) / FADE).clamp(0.0, 1.0) as f32).powi(2);
        if seen.offset.length() < 0.1 && seen.speed.length() < 2.0 {
            (seen.offset, seen.speed) = (Vec2::ZERO, Vec2::ZERO);
        }
        if (seen.scale - 1.0).abs() < 0.001 && seen.scale_speed.abs() < 0.02 {
            (seen.scale, seen.scale_speed) = (1.0, 0.0);
        }
        let glow = if seen.new { (1.0 - (now - seen.born) / GLOW).clamp(0.0, 1.0) as f32 } else { 0.0 };
        seen.new = glow > 0.0;
        self.active |= alpha < 1.0 || seen.offset != Vec2::ZERO || seen.scale != 1.0 || seen.new;
        Pose { offset: seen.offset, scale: seen.scale, alpha, glow }
    }

    /// Call after the files are drawn.
    pub(super) fn end(&mut self, ctx: &egui::Context) {
        let pass = self.pass;
        self.seen.retain(|_, s| s.pass == pass);
        self.way = Way::Apart;
        self.unfold.take_if(|u| self.now - u.since > UNFOLD);
        if self.active || !self.leaving.is_empty() || self.unfold.is_some() {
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
            let slot_of = |i: usize| Rect::from_min_size(Pos2::new(0.0, i as f32 * ROW), Vec2::new(300.0, ROW));
            self.time += 0.016;
            let raw = egui::RawInput { time: Some(self.time), ..Default::default() };
            let mut poses = Vec::new();
            let motion = &mut self.motion;
            let mut out = self.ctx.run_ui(raw, |ui| {
                poses.clear();
                motion.begin(ui.ctx(), (0, folder.into(), quiet), (ViewMode::List, 1, Vec2::ZERO), Pos2::ZERO, items, (false, TypeFilter::All), slot_of);
                for (i, item) in items.iter().enumerate() {
                    let slot = slot_of(i);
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
    fn an_opened_folder_spreads_out_of_its_row_and_closes_back_into_it() {
        let (dir, items) = files(&["a", "b", "c"]);
        let folder = dir.0.to_str().unwrap();
        let mut bench = Bench::new();
        bench.frame(folder, &items, false);
        assert!(bench.motion.open(&items[1].path));
        assert!(!bench.motion.open(&dir.0), "not on screen");
        let poses = bench.frame("/inside", &items, false);
        assert!(poses[0].offset.y > 0.0 && poses[1].offset.y == 0.0 && poses[2].offset.y < 0.0);
        assert!(poses.iter().all(|p| p.offset.x == 0.0), "nothing moves sideways");
        assert_eq!(bench.motion.leaving().count(), 1, "the row hands over to the folder");
        let view = Rect::from_min_size(Pos2::ZERO, Vec2::new(300.0, 400.0));
        assert_eq!(bench.motion.unfolding(view).unwrap().0.height(), ROW);
        for _ in 0..60 {
            bench.frame("/inside", &items, false);
        }
        assert!(bench.motion.unfolding(view).is_none());

        bench.motion.close(items[1].path.clone());
        let poses = bench.frame(folder, &items, false);
        assert!(poses[0].offset.y < 0.0 && poses[2].offset.y > 0.0);
        assert_eq!(bench.motion.unfolding(view).unwrap().0, view);
    }

    #[test]
    fn only_files_that_turned_up_glow() {
        let (_dir, items) = files(&["a", "b"]);
        let mut bench = Bench::new();
        bench.frame("/x", &items[..1], false);
        let poses = bench.frame("/x", &items, false);
        assert!(poses[0].glow == 0.0 && poses[1].glow > 0.9);
        assert!(bench.frame("/y", &items, false).iter().all(|p| p.glow == 0.0));
    }

    #[test]
    fn a_renamed_file_moves_instead_of_being_replaced() {
        let (_dir, items) = files(&["a", "b", "c"]);
        let mut bench = Bench::new();
        bench.frame("/x", &items[..2], false);
        bench.motion.rename(&items[0].path, &items[2].path);
        let poses = bench.frame("/x", &items[1..], false);
        assert_eq!(bench.motion.leaving().count(), 0);
        assert_eq!((poses[0].offset.y, poses[1].offset.y), (ROW, -ROW));
        assert_eq!(poses[1].glow, 0.0);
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
