//! A card for choosing a folder's icon from the glyphs of the bundled icon font, opened over
//! Properties or the main window like the theme editor is over Settings.
use super::*;
use crate::ui::icon_style::{self, Glyph};

const CELL: f32 = 48.0;
const CARD_WIDTH: f32 = 480.0;
const CARD_HEIGHT: f32 = 640.0;
/// The categories are left out of a card lower than this, which needs the room for glyphs.
const CATEGORIES_MIN_HEIGHT: f32 = 500.0;
const CARD_MARGIN: f32 = 18.0;
/// Above the title row, which is as tall as the close button: the title's own text then sits
/// `CARD_MARGIN` from the top, as far as it does from the left.
const TOP_MARGIN: f32 = 12.0;
const TITLE_ROW: f32 = material::CLOSE_BUTTON;

/// The kinds of glyphs that suit folders, each with the font's categories it takes in.
fn glyph_categories() -> [(&'static str, &'static [&'static str]); 15] {
    [
        (tr("People"), &["account / user", "people / family"]),
        (tr("House"), &["home automation"]),
        (tr("Music"), &["music", "audio"]),
        (tr("Pictures"), &["photography", "drawing / art"]),
        (tr("Videos"), &["video / movie"]),
        (tr("Games"), &["gaming / rpg"]),
        (tr("Code"), &["developer / languages", "database"]),
        (tr("Money"), &["banking", "currency", "shopping"]),
        (tr("Food"), &["food / drink"]),
        (tr("Travel"), &["places", "navigation", "transportation + flying", "transportation + other", "transportation + road", "transportation + water"]),
        (tr("Nature"), &["nature", "animal", "agriculture", "weather"]),
        (tr("Sport"), &["sport"]),
        (tr("Science"), &["science", "math"]),
        (tr("Health"), &["medical / hospital", "health / beauty"]),
        (tr("Brands"), &["brand / logo", "social media"]),
    ]
}

/// The folder being given a glyph, and the glyph picked so far.
pub(crate) struct GlyphPicker {
    pub folder: PathBuf,
    pub chosen: Option<char>,
    query: String,
    /// The index in `glyph_categories` of the one shown, if not all.
    category: Option<usize>,
    /// The glyphs `query` finds in the category.
    found: Vec<&'static Glyph>,
    first_frame: bool,
}

#[allow(deprecated)] // a stable id keeps the grid scrolled where it was
impl SkiApp {
    pub(super) fn open_glyph_picker(&mut self, folder: PathBuf) {
        let chosen = crate::fs::places::folder_glyph(&folder);
        self.glyph_picker = Some(GlyphPicker { folder, chosen, query: String::new(), category: None, found: icon_style::find_glyphs("", &[]), first_frame: true });
    }

    /// Set (or with `None` remove) the glyph of a folder; an image set before it goes.
    fn apply_folder_glyph(&mut self, folder: &Path, glyph: Option<char>) {
        if glyph.is_some() && self.folder_icons.remove(folder).is_some() {
            save_folder_icons(&self.folder_icons);
        }
        crate::fs::places::set_folder_glyph(folder, glyph);
        self.set_toast(if glyph.is_some() { tr("Folder icon set") } else { tr("Folder icon reset") });
    }

    /// Escape closes the card before anything under it sees the key.
    pub(super) fn glyph_picker_escape(&mut self, ctx: &egui::Context) {
        if self.glyph_picker.is_some() && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            self.glyph_picker = None;
        }
    }

    pub(super) fn render_glyph_picker(&mut self, ctx: &egui::Context) {
        let Some(mut picker) = self.glyph_picker.take() else { return };
        let theme = self.theme;
        let screen = ctx.content_rect();
        let name = picker.folder.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let has_glyph = crate::fs::places::folder_glyph(&picker.folder).is_some();
        let accent = crate::fs::places::folder_color(&picker.folder)
            .map(|[r, g, b]| egui::Color32::from_rgb(r, g, b))
            .unwrap_or(theme.mauve);
        let (mut confirmed, mut cancelled, mut reset) = (false, false, false);

        // Dims what is behind the card; a click on it closes the card
        let scrim = egui::Area::new(egui::Id::new("glyph_picker_scrim"))
            .order(egui::Order::Tooltip)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (rect, resp) = ui.allocate_exact_size(screen.size(), egui::Sense::click());
                ui.painter().rect_filled(rect, 0, egui::Color32::from_black_alpha(120));
                resp
            });
        cancelled |= scrim.inner.clicked();
        // Not scaled, only faded out with the card
        material::popout(ctx, scrim.response.layer_id, screen.center(), 1.0, true);

        let width = (screen.width() - 32.0).clamp(240.0, CARD_WIDTH);
        let height = (screen.height() - 48.0).clamp(300.0, CARD_HEIGHT);
        let card = egui::Area::new(egui::Id::new("glyph_picker_card"))
            .order(egui::Order::Tooltip)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(theme.mantle)
                    .corner_radius(egui::CornerRadius::same(material::radius_window()))
                    .shadow(ctx.global_style().visuals.window_shadow)
                    .inner_margin(egui::Margin { left: CARD_MARGIN as i8, right: CARD_MARGIN as i8, top: TOP_MARGIN as i8, bottom: CARD_MARGIN as i8 })
                    .show(ui, |ui| {
                        let inner = egui::vec2(width - 2.0 * CARD_MARGIN, height - TOP_MARGIN - CARD_MARGIN);
                        let origin = ui.cursor().min;
                        ui.set_width(inner.x);
                        ui.set_min_height(inner.y);
                        ui.spacing_mut().item_spacing = egui::vec2(6.0, 8.0);

                        // Title and close button
                        let (row, _) = ui.allocate_exact_size(egui::vec2(inner.x, TITLE_ROW), egui::Sense::hover());
                        material::paint_label(ui, row.left(), row.center().y, &trf("Glyph for “{}”", &[&name]), material::FONT_TITLE, theme.text, row.width() - 48.0);
                        let close_rect = egui::Rect::from_center_size(egui::pos2(row.right() - material::CLOSE_BUTTON / 2.0, row.center().y), egui::vec2(material::CLOSE_BUTTON, material::CLOSE_BUTTON));
                        cancelled |= ui.scope_builder(egui::UiBuilder::new().max_rect(close_rect), |ui| {
                            material::filled_icon_button(ui, "gp_close", icons::CLOSE, &theme, material::CLOSE_BUTTON, tr("Close"), None).clicked()
                        }).inner;

                        let search = material::input_frame(&theme).show(ui, |ui| {
                            ui.horizontal(|ui| {
                                material::input_icon(ui, icons::SEARCH, material::ICON_SM, theme.subtext1);
                                ui.add(
                                    egui::TextEdit::singleline(&mut picker.query)
                                        .frame(egui::Frame::NONE)
                                        .desired_width(f32::INFINITY)
                                        .hint_text(tr("Search glyphs"))
                                        .font(egui::FontId::proportional(material::FONT_BODY)),
                                )
                            }).inner
                        }).inner;
                        if std::mem::take(&mut picker.first_frame) {
                            search.request_focus();
                        }
                        let mut searched = search.changed();
                        let categories = glyph_categories();
                        if height >= CATEGORIES_MIN_HEIGHT {
                            // The rows keep 8 from the sides of the room they get; here they line up with the field
                            let room = ui.available_rect_before_wrap().expand2(egui::vec2(8.0, 0.0));
                            let clicked = ui.scope_builder(egui::UiBuilder::new().max_rect(room), |ui| {
                                material::chip_rows(ui, "gp_category", &categories.map(|(label, _)| label), |i| picker.category == Some(i), &theme)
                            }).inner;
                            if clicked.is_some() {
                                picker.category = if picker.category == clicked { None } else { clicked };
                                searched = true;
                            }
                        }
                        if searched {
                            picker.found = icon_style::find_glyphs(&picker.query, picker.category.map_or(&[], |i| categories[i].1));
                        }
                        let glyphs = &picker.found;
                        if glyphs.is_empty() {
                            material::hint_label(ui, tr("No matching glyphs"), &theme);
                        }

                        // The grid fills what the buttons below leave
                        let grid_h = origin.y + inner.y - material::BUTTON_HEIGHT - 8.0 - ui.cursor().top();
                        let per_row = ((inner.x / CELL).floor() as usize).max(1);
                        let rows = glyphs.len().div_ceil(per_row);
                        let pad = (inner.x - per_row as f32 * CELL) / 2.0;
                        ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
                        let mut scroll = egui::ScrollArea::vertical().max_height(grid_h).min_scrolled_height(grid_h).auto_shrink([false, false]).id_salt("gp_scroll");
                        if searched {
                            // The best matches are at the top
                            scroll = scroll.vertical_scroll_offset(0.0);
                        }
                        scroll.show_rows(ui, CELL, rows, |ui, range| {
                            for row in range {
                                ui.horizontal(|ui| {
                                    ui.add_space(pad);
                                    for &&Glyph { char: c, name, .. } in glyphs.iter().skip(row * per_row).take(per_row) {
                                        let (rect, resp) = ui.allocate_exact_size(egui::vec2(CELL, CELL), egui::Sense::click());
                                        let selected = picker.chosen == Some(c);
                                        let id = egui::Id::unique("gp_cell").with(c);
                                        let lit = material::animate_for(ui.ctx(), id, selected || resp.hovered(), material::ANIM_FAST);
                                        if lit > 0.0 {
                                            let on = material::bounce(ui.ctx(), id.with("on"), selected);
                                            let fill = material::lerp_color(theme.surface0, theme.surface2, on);
                                            ui.painter().rect_filled(rect.shrink(4.0 - on), egui::CornerRadius::same(material::radius_md()), fill.gamma_multiply(lit));
                                        }
                                        let color = if selected { accent } else { theme.text };
                                        ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, c, icons::font(22.0), color);
                                        let resp = resp.on_hover_text(name);
                                        if resp.double_clicked() {
                                            picker.chosen = Some(c);
                                            confirmed = true;
                                        } else if resp.clicked() {
                                            picker.chosen = Some(c);
                                        }
                                    }
                                });
                            }
                        });

                        // The buttons sit on the card's bottom edge, inside its margin
                        let foot = egui::Rect::from_min_max(egui::pos2(origin.x, origin.y + inner.y - material::BUTTON_HEIGHT), origin + inner);
                        ui.scope_builder(egui::UiBuilder::new().max_rect(foot).layout(egui::Layout::right_to_left(egui::Align::Center)), |ui| {
                            ui.spacing_mut().item_spacing = egui::vec2(6.0, 8.0);
                            let ready = picker.chosen.is_some();
                            confirmed |= material::button(ui, "gp_go", Some(icons::CHECK), tr("Set icon"), &theme, ButtonKind::Filled, ready).clicked() && ready;
                            if has_glyph {
                                reset |= material::button(ui, "gp_reset", None, tr("Reset"), &theme, ButtonKind::Text, true).clicked();
                            }
                            if let Some(c) = picker.chosen {
                                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                    ui.label(egui::RichText::new(c.to_string()).font(icons::font(24.0)).color(accent));
                                });
                            }
                        });
                    });
            });
        material::popout(ctx, card.response.layer_id, card.response.rect.center(), 0.92, true);
        // Tab and the arrow keys stay in the card
        ctx.memory_mut(|m| m.set_modal_layer(card.response.layer_id));
        ctx.move_to_top(card.response.layer_id);

        if reset {
            self.apply_folder_glyph(&picker.folder, None);
        } else if confirmed && let Some(c) = picker.chosen {
            self.apply_folder_glyph(&picker.folder, Some(c));
        } else if !cancelled {
            self.glyph_picker = Some(picker);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_glyph_category_has_glyphs() {
        for (label, tags) in glyph_categories() {
            for tag in tags {
                assert!(!icon_style::find_glyphs("", &[tag]).is_empty(), "{label}: {tag}");
            }
        }
    }
}
