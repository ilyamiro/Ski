//! How things move. Everything follows a spring, as in Material 3 Expressive: a change halfway
//! through carries the speed it had into the new direction instead of starting over. The springs
//! are Material's own model, tuned calmer: colors and fades never bounce, large things settle
//! without a wobble, and only small controls overshoot a little.

use std::sync::atomic::{AtomicBool, Ordering};
use eframe::egui;
use egui::emath::TSTransform;
use egui::{Pos2, Vec2};

/// `damping` 1 settles without overshoot, less bounces; `stiffness` is how fast it gets there.
#[derive(Clone, Copy, Debug)]
pub struct Spring {
    pub damping: f32,
    pub stiffness: f32,
}

/// Colors and fades.
pub const ANIM: Spring = Spring { damping: 1.0, stiffness: 1600.0 };
pub const ANIM_FAST: Spring = Spring { damping: 1.0, stiffness: 3800.0 };
/// Things that travel or change size: tabs, panels, indicators.
pub const GLIDE: Spring = Spring { damping: 0.9, stiffness: 700.0 };
/// The files of the listing, which move many at a time.
pub const DRIFT: Spring = Spring { damping: 0.92, stiffness: 420.0 };
/// Menus, dialogs and popovers growing into place.
pub const POP: Spring = Spring { damping: 0.72, stiffness: 700.0 };
/// Small controls: button presses, switch knobs, ticks.
pub const BOUNCE: Spring = Spring { damping: 0.62, stiffness: 900.0 };

impl Spring {
    /// Moves `value`, `x` away from rest with speed `v`, on by `dt` seconds. This is the exact
    /// solution, so it lands on the same place at any frame rate.
    pub fn step(&self, x: f32, v: f32, dt: f32) -> (f32, f32) {
        let omega = self.stiffness.sqrt();
        if self.damping >= 1.0 {
            let decay = (-omega * dt).exp();
            let c = v + omega * x;
            return ((x + c * dt) * decay, (v - omega * c * dt) * decay);
        }
        let zeta = self.damping;
        let damped = omega * (1.0 - zeta * zeta).sqrt();
        let decay = (-zeta * omega * dt).exp();
        let (sin, cos) = (damped * dt).sin_cos();
        (
            decay * (x * cos + (v + zeta * omega * x) / damped * sin),
            decay * (v * cos - (omega * omega * x + zeta * omega * v) / damped * sin),
        )
    }
}

/// Longest a single frame may move things on, so a stall doesn't make them jump.
pub const MAX_STEP: f32 = 0.05;

/// Seconds the whole window takes to fade between two themes, and egui's own popups to appear.
pub const FADE_SECONDS: f32 = 0.25;

static ANIMATIONS: AtomicBool = AtomicBool::new(true);

pub fn set_animations(on: bool) {
    ANIMATIONS.store(on, Ordering::Relaxed);
}

pub fn animations_enabled() -> bool {
    ANIMATIONS.load(Ordering::Relaxed)
}

/// Duration after the "animations" preference: `d` seconds, or an instant jump.
pub fn dur(d: f32) -> f32 {
    if animations_enabled() { d } else { 0.0 }
}

#[derive(Clone, Copy, Debug)]
struct Moving {
    value: f32,
    speed: f32,
    target: f32,
    /// How far this move goes, which decides when it is close enough to be over.
    span: f32,
    time: f64,
    last_pass: u64,
}

impl Moving {
    fn at_rest(ctx: &egui::Context, value: f32) -> Self {
        Self { value, speed: 0.0, target: value, span: 0.0, time: ctx.input(|i| i.time), last_pass: ctx.cumulative_pass_nr() }
    }

    /// The state of `id`, unless it was not drawn lately: what comes back on screen starts afresh.
    fn recent(ctx: &egui::Context, id: egui::Id) -> Option<Self> {
        let pass = ctx.cumulative_pass_nr();
        ctx.data(|d| d.get_temp::<Self>(id)).filter(|s| pass <= s.last_pass.saturating_add(2))
    }
}

/// 0 -> 1 (or back) for a color or a fade; always within that range.
pub fn animate(ctx: &egui::Context, id: egui::Id, target: bool) -> f32 {
    animate_for(ctx, id, target, ANIM)
}

pub fn animate_for(ctx: &egui::Context, id: egui::Id, target: bool, spring: Spring) -> f32 {
    animate_value(ctx, id, f32::from(u8::from(target)), spring).clamp(0.0, 1.0)
}

/// 0 -> 1 (or back) for the shape of a small control. Goes a little past either end on the way,
/// so clamp it before fading anything with it.
pub fn bounce(ctx: &egui::Context, id: egui::Id, target: bool) -> f32 {
    animate_value(ctx, id, f32::from(u8::from(target)), BOUNCE)
}

/// Moves an `f32` toward `target` on `spring`. Widgets that were off-screen or inside a closed
/// container are at the target at once when they re-appear.
pub fn animate_value(ctx: &egui::Context, id: egui::Id, target: f32, spring: Spring) -> f32 {
    let mut state = match Moving::recent(ctx, id) {
        Some(state) if animations_enabled() && target.is_finite() => state,
        _ => Moving::at_rest(ctx, target),
    };
    let (now, predicted) = ctx.input(|i| (i.time, i.predicted_dt));
    let resting = state.value == state.target && state.speed == 0.0;
    if state.target != target {
        state.target = target;
        state.span = (target - state.value).abs();
    }
    if state.value != target || state.speed != 0.0 {
        // The first frame already moves, by half a frame
        let dt = if resting { predicted * 0.5 } else { (now - state.time) as f32 };
        let (x, v) = spring.step(state.value - target, state.speed, dt.clamp(0.0, MAX_STEP));
        let near = (state.span * 0.002).clamp(0.001, 0.1);
        if x.abs() <= near && v.abs() <= near * 20.0 {
            (state.value, state.speed) = (target, 0.0);
        } else {
            (state.value, state.speed) = (target + x, v);
            ctx.request_repaint();
        }
    }
    state.time = now;
    state.last_pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| d.insert_temp(id, state));
    state.value
}

/// `animate_value` that starts from `from` when it newly appears.
pub fn animate_from(ctx: &egui::Context, id: egui::Id, from: f32, target: f32, spring: Spring) -> f32 {
    if Moving::recent(ctx, id).is_none() {
        reset_anim(ctx, id, from);
    }
    animate_value(ctx, id, target, spring)
}

/// Puts an animation at `value` on this pass, so the next `animate` call moves on from there.
pub fn reset_anim(ctx: &egui::Context, id: egui::Id, value: f32) {
    let state = Moving::at_rest(ctx, value);
    ctx.data_mut(|d| d.insert_temp(id, state));
}

/// Gives a moving value a push, in units per second, that its spring then brings back.
pub fn push(ctx: &egui::Context, id: egui::Id, speed: f32) {
    if !animations_enabled() {
        return;
    }
    if let Some(mut state) = Moving::recent(ctx, id) {
        state.speed += speed;
        state.span = state.span.max(0.05);
        ctx.data_mut(|d| d.insert_temp(id, state));
        ctx.request_repaint();
    }
}

/// 0 -> 1 entrance progress whenever `id` newly appears on screen (was not rendered in the
/// previous frame), used for view/tab/empty-state transitions. What the window opens with is just there.
pub fn animate_enter(ctx: &egui::Context, id: egui::Id, spring: Spring) -> f32 {
    let from = if ctx.cumulative_pass_nr() <= 1 { 1.0 } else { 0.0 };
    animate_from(ctx, id, from, 1.0, spring)
}

/// Size (1 at rest) of an icon that may be exchanged for another: the new one springs into place.
pub fn icon_swap(ctx: &egui::Context, id: egui::Id, icon: &str) -> f32 {
    let (shown, swap) = (id.with("glyph"), id.with("swap"));
    let glyph = egui::Id::unique(icon);
    let before = ctx.data_mut(|d| {
        let before = d.get_temp::<egui::Id>(shown);
        d.insert_temp(shown, glyph);
        before
    });
    if before.is_some_and(|b| b != glyph) {
        reset_anim(ctx, swap, 0.5);
    }
    animate_value(ctx, swap, 1.0, BOUNCE)
}

pub fn quint_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(5)
}

pub(super) fn quad_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t) * (1.0 - t)
}

fn scaling_about(center: Pos2, scale: f32) -> TSTransform {
    TSTransform::from_translation(center.to_vec2()) * TSTransform::from_scaling(scale) * TSTransform::from_translation(-center.to_vec2())
}

/// Draws `add` moved by `offset`, scaled about `center` and faded. Only the picture moves: what can
/// be clicked, the clipping and the layout stay where they are.
pub fn displaced<R>(ui: &mut egui::Ui, offset: Vec2, center: Pos2, scale: f32, alpha: f32, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    if offset == Vec2::ZERO && scale == 1.0 && alpha >= 1.0 {
        return add(ui);
    }
    let transform = TSTransform::from_translation(offset) * scaling_about(center, scale);
    let end = |ui: &egui::Ui| ui.ctx().graphics(|g| g.get(ui.layer_id()).map_or(0, |list| list.next_idx().0));
    let first = end(ui);
    let opacity = ui.opacity();
    ui.set_opacity(opacity * alpha);
    let result = add(ui);
    ui.set_opacity(opacity);
    let last = end(ui);
    ui.ctx().graphics_mut(|g| {
        let list = g.entry(ui.layer_id());
        for i in first..last {
            list.mutate_shape(egui::layers::ShapeIdx(i), |s| s.transform_after_tessellation = transform * s.transform_after_tessellation);
        }
    });
    result
}

/// Keeps the last picture of every open popout, and plays it out when the popout is gone: most of
/// them simply stop being drawn when they close.
#[derive(Default)]
pub struct Popouts(Vec<Popout>);

struct Popout {
    layer: egui::LayerId,
    viewport: egui::ViewportId,
    origin: Pos2,
    from: f32,
    shapes: Vec<egui::epaint::ClippedShape>,
    pass: u64,
    leaving: bool,
}

/// Grows a popout from `from` of its size out of `origin`, the spot it belongs to. Called every
/// frame right after its area was shown; when that stops, it shrinks back and fades by itself.
/// `open` is false for one that is still drawn by its owner while it fades out.
pub fn popout(ctx: &egui::Context, layer: egui::LayerId, origin: Pos2, from: f32, open: bool) {
    if !animations_enabled() {
        return;
    }
    let grown = animate_from(ctx, layer.id.with("popout"), 0.0, f32::from(u8::from(open)), if open { POP } else { ANIM });
    let shapes = if open { ctx.graphics(|g| g.get(layer).map(|list| list.all_entries().cloned().collect())).unwrap_or_default() } else { Vec::new() };
    let viewport = ctx.viewport_id();
    ctx.with_plugin(|popouts: &mut Popouts| {
        popouts.0.retain(|p| p.layer != layer || p.viewport != viewport);
        if open {
            popouts.0.push(Popout { layer, viewport, origin, from, shapes, pass: ctx.cumulative_pass_nr(), leaving: false });
        }
    });
    ctx.transform_layer_shapes_after_rounding(layer, scaling_about(origin, from + (1.0 - from) * grown));
}

impl egui::Plugin for Popouts {
    fn debug_name(&self) -> &'static str {
        "ski_popouts"
    }

    fn on_end_pass(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx();
        let (pass, viewport) = (ctx.cumulative_pass_nr(), ctx.viewport_id());
        self.0.retain_mut(|p| {
            if p.viewport != viewport || p.pass == pass {
                return true;
            }
            // Only one that was there a moment ago plays out, not one whose window was closed since
            if !p.leaving && pass != p.pass + 1 || !animations_enabled() {
                return false;
            }
            p.leaving = true;
            let left = animate_from(ctx, p.layer.id.with("popout_leave"), 1.0, 0.0, ANIM).clamp(0.0, 1.0);
            if left <= 0.0 {
                return false;
            }
            let mut painter = ctx.layer_painter(p.layer);
            painter.set_opacity(left);
            for shape in &p.shapes {
                painter.with_clip_rect(shape.clip_rect).add(shape.shape.clone());
            }
            ctx.transform_layer_shapes_after_rounding(p.layer, scaling_about(p.origin, p.from + (1.0 - p.from) * left));
            true
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(ctx: &egui::Context, time: f64, mut draw: impl FnMut(&egui::Context)) {
        let raw = egui::RawInput { time: Some(time), predicted_dt: 0.016, ..Default::default() };
        let mut out = ctx.run_ui(raw, |ui| draw(ui.ctx()));
        out.textures_delta.clear();
    }

    #[test]
    fn springs_land_on_the_same_place_at_any_frame_rate() {
        for spring in [ANIM, ANIM_FAST, GLIDE, DRIFT, POP, BOUNCE] {
            let once = spring.step(1.0, 0.0, 0.1);
            let many = (0..10).fold((1.0, 0.0), |(x, v), _| spring.step(x, v, 0.01));
            assert!((once.0 - many.0).abs() < 1e-3, "{spring:?}: {once:?} {many:?}");
            assert!(spring.step(1.0, 0.0, 1.0).0.abs() < 1e-3, "{spring:?} settles within a second");
        }
    }

    #[test]
    fn a_reversal_halfway_does_not_jump() {
        let ctx = egui::Context::default();
        let id = egui::Id::unique("test_reversal");
        let step = |time: f64, target: bool| {
            let mut val = 0.0;
            frame(&ctx, time, |ctx| val = animate(ctx, id, target));
            val
        };
        assert_eq!(step(0.0, false), 0.0);
        let v1 = step(0.016, true);
        let v2 = step(0.032, true);
        let v3 = step(0.050, true);
        assert!(v1 > 0.0 && v2 > v1 && v3 > v2);
        assert!(v3 > 0.4, "most of the way is covered early, got {v3}");

        // Turned around, it slows down and goes back from where it is
        let v4 = step(0.066, false);
        assert!((v4 - v3).abs() < 0.15, "continuous from {v3}, got {v4}");
        let v5 = step(0.100, false);
        assert!(v5 < v3);
        for i in 0..40 {
            step(0.116 + i as f64 * 0.016, false);
        }
        assert_eq!(step(0.8, false), 0.0, "comes to rest exactly");
    }

    #[test]
    fn a_popout_plays_out_after_it_stops_being_drawn() {
        let ctx = egui::Context::default();
        ctx.add_plugin(Popouts::default());
        let layer = egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("test_popout"));
        let left = || ctx.with_plugin(|p: &mut Popouts| p.0.len()).unwrap();
        for i in 0..3 {
            frame(&ctx, i as f64 * 0.016, |ctx| {
                ctx.layer_painter(layer).rect_filled(egui::Rect::from_min_size(Pos2::ZERO, Vec2::splat(20.0)), 0, egui::Color32::WHITE);
                popout(ctx, layer, Pos2::ZERO, 0.9, true);
            });
        }
        frame(&ctx, 0.048, |_| {});
        assert_eq!(left(), 1, "still fading");
        for i in 0..60 {
            frame(&ctx, 0.064 + i as f64 * 0.016, |_| {});
        }
        assert_eq!(left(), 0, "gone in the end");
    }
}
