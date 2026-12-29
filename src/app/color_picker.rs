//! A card for choosing an individual folder's accent color, opened over Properties or the main
//! window like the glyph picker.
use eframe::egui::ecolor::Hsva;

use super::*;
use crate::ui::{icon_style, theme};

const CARD_WIDTH: f32 = 400.0;
const CARD_HEIGHT: f32 = 434.0;
const CARD_MARGIN: f32 = 18.0;
/// Above the title row, which is as tall as the close button: the title's own text then sits
/// `CARD_MARGIN` from the top, as far as it does from the left.
const TOP_MARGIN: f32 = 12.0;
const TITLE_ROW: f32 = material::CLOSE_BUTTON;

/// The folder being given an accent color, and the color picked so far.
pub(crate) struct ColorPicker {
    pub folder: PathBuf,
    pub chosen: Option<[u8; 3]>,
    pub hsva: Hsva,
    pub hex: String,
}

impl SkiApp {
    pub(super) fn open_color_picker(&mut self, folder: PathBuf) {
        let current = crate::fs::places::folder_color(&folder);
        let initial = current.unwrap_or([self.theme.blue.r(), self.theme.blue.g(), self.theme.blue.b()]);
        let hex = theme::to_hex(egui::Color32::from_rgb(initial[0], initial[1], initial[2]));
        self.color_picker = Some(ColorPicker {
            folder,
            chosen: current,
            hsva: Hsva::from_srgb(initial),
            hex,
        });
    }

    /// Set (or with `None` remove) the accent color of a folder; a custom image set before it goes
    /// so the colored folder icon is shown.
    fn apply_folder_color(&mut self, folder: &Path, color: Option<[u8; 3]>) {
        if color.is_some() && self.folder_icons.remove(folder).is_some() {
            save_folder_icons(&self.folder_icons);
        }
        crate::fs::places::set_folder_color(folder, color);
        self.set_toast(if color.is_some() { tr("Folder color set") } else { tr("Folder color reset") });
    }

    /// Escape closes the card before anything under it sees the key.
    pub(super) fn color_picker_escape(&mut self, ctx: &egui::Context) {
        if self.color_picker.is_some() && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            self.color_picker = None;
        }
    }

    pub(super) fn render_color_picker(&mut self, ctx: &egui::Context) {
        let Some(mut picker) = self.color_picker.take() else { return };
        let theme = self.theme;
        let screen = ctx.content_rect();
        let name = picker.folder.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let has_color = crate::fs::places::folder_color(&picker.folder).is_some();
        let folder_glyph = crate::fs::places::folder_glyph(&picker.folder);
        let (mut confirmed, mut cancelled, mut reset) = (false, false, false);

        // Dims what is behind the card; a click on it closes the card
        let scrim = egui::Area::new(egui::Id::unique("color_picker_scrim"))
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

        let width = (screen.width() - 32.0).clamp(260.0, CARD_WIDTH);
        let height = (screen.height() - 48.0).clamp(320.0, CARD_HEIGHT);
        let card = egui::Area::new(egui::Id::unique("color_picker_card"))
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
                        ui.spacing_mut().item_spacing = egui::vec2(8.0, 12.0);

                        // Title and close button
                        let (row, _) = ui.allocate_exact_size(egui::vec2(inner.x, TITLE_ROW), egui::Sense::hover());
                        material::paint_label(ui, row.left(), row.center().y, &trf("Accent color for “{}”", &[&name]), material::FONT_TITLE, theme.text, row.width() - 48.0);
                        let close_rect = egui::Rect::from_center_size(egui::pos2(row.right() - material::CLOSE_BUTTON / 2.0, row.center().y), egui::vec2(material::CLOSE_BUTTON, material::CLOSE_BUTTON));
                        cancelled |= ui.scope_builder(egui::UiBuilder::new().max_rect(close_rect), |ui| {
                            material::filled_icon_button(ui, "cp_close", icons::CLOSE, &theme, material::CLOSE_BUTTON, tr("Close"), None).clicked()
                        }).inner;

                        // Live folder preview beside the hex code field
                        let preview_color = picker.chosen.map(|[r, g, b]| egui::Color32::from_rgb(r, g, b)).unwrap_or(theme.blue);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 14.0;
                            let (tile, _) = ui.allocate_exact_size(egui::vec2(56.0, 56.0), egui::Sense::hover());
                            ui.painter().rect_filled(tile, egui::CornerRadius::same(material::radius_lg()), theme.surface1);
                            let style = icon_style::current();
                            if let Some(glyph) = folder_glyph {
                                icon_style::paint_glyph(style, ui.painter(), tile.center(), glyph.encode_utf8(&mut [0; 4]), 32.0, preview_color);
                            } else {
                                let folder_style = if style == icon_style::IconStyle::System { icon_style::IconStyle::Classic } else { style };
                                icon_style::paint_folder(folder_style, ui.painter(), tile.center(), 32.0, preview_color);
                            }

                            ui.vertical(|ui| {
                                ui.add_space(4.0);
                                ui.spacing_mut().item_spacing.y = 4.0;
                                material::input_frame(&theme).show(ui, |ui| {
                                    ui.set_width(110.0);
                                    let resp = ui.add(
                                        egui::TextEdit::singleline(&mut picker.hex)
                                            .frame(egui::Frame::NONE)
                                            .desired_width(f32::INFINITY)
                                            .char_limit(7)
                                            .hint_text("#rrggbb")
                                            .font(egui::FontId::monospace(material::FONT_BODY)),
                                    );
                                    if resp.changed() {
                                        let text = picker.hex.trim();
                                        if text.len() == 7 && let Some(c) = theme::parse_hex(text) {
                                            let rgb = [c.r(), c.g(), c.b()];
                                            picker.chosen = Some(rgb);
                                            picker.hsva = Hsva::from_srgb(rgb);
                                        }
                                    }
                                    if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && picker.chosen.is_some() {
                                        confirmed = true;
                                    }
                                });
                                ui.label(egui::RichText::new(tr("Custom hex color")).size(material::FONT_CAPTION).color(theme.subtext1));
                            });
                        });

                        // Quick accent choices (same swatches as Settings -> Accent color)
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
                            for color in theme::ACCENTS {
                                let c = theme::parse_hex(color).unwrap_or(egui::Color32::GRAY);
                                let rgb = [c.r(), c.g(), c.b()];
                                let on = picker.chosen == Some(rgb);
                                let resp = material::swatch(ui, ("folder_accent", color), c, &theme, on);
                                if resp.double_clicked() {
                                    picker.chosen = Some(rgb);
                                    picker.hsva = Hsva::from_srgb(rgb);
                                    picker.hex = color.to_owned();
                                    confirmed = true;
                                } else if resp.clicked() {
                                    picker.chosen = Some(rgb);
                                    picker.hsva = Hsva::from_srgb(rgb);
                                    picker.hex = color.to_owned();
                                }
                            }
                        });

                        // Full HSV color picker (saturation/brightness square + hue bar)
                        let square_h = (inner.y - TITLE_ROW - 56.0 - 30.0 - 16.0 - material::BUTTON_HEIGHT - 6.0 * 12.0).clamp(80.0, 152.0);
                        let mut picked = theme_editor::saturation_square(ui, &mut picker.hsva, egui::vec2(inner.x, square_h), theme.mantle);
                        picked |= theme_editor::hue_bar(ui, &mut picker.hsva, egui::vec2(inner.x, 16.0), theme.mantle);
                        if picked {
                            let rgb = picker.hsva.to_srgb();
                            picker.chosen = Some(rgb);
                            picker.hex = theme::to_hex(egui::Color32::from_rgb(rgb[0], rgb[1], rgb[2]));
                        }

                        // The buttons sit on the card's bottom edge, inside its margin
                        let foot = egui::Rect::from_min_max(egui::pos2(origin.x, origin.y + inner.y - material::BUTTON_HEIGHT), origin + inner);
                        ui.scope_builder(egui::UiBuilder::new().max_rect(foot).layout(egui::Layout::right_to_left(egui::Align::Center)), |ui| {
                            ui.spacing_mut().item_spacing = egui::vec2(6.0, 8.0);
                            let ready = picker.chosen.is_some();
                            confirmed |= material::button(ui, "cp_go", Some(icons::CHECK), tr("Set color"), &theme, ButtonKind::Filled, ready).clicked() && ready;
                            if has_color {
                                reset |= material::button(ui, "cp_reset", None, tr("Reset"), &theme, ButtonKind::Text, true).clicked();
                            }
                            if let Some([r, g, b]) = picker.chosen {
                                let c = egui::Color32::from_rgb(r, g, b);
                                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                    let (chip, _) = ui.allocate_exact_size(egui::vec2(24.0, 24.0), egui::Sense::hover());
                                    ui.painter().circle_filled(chip.center(), 10.0, c);
                                    ui.painter().circle_stroke(chip.center(), 10.0, egui::Stroke::new(1.0, theme.text.gamma_multiply(0.18)));
                                    ui.label(egui::RichText::new(theme::to_hex(c)).font(egui::FontId::monospace(material::FONT_BODY)).color(theme.subtext0));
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
            self.apply_folder_color(&picker.folder, None);
        } else if confirmed && let Some(c) = picker.chosen {
            self.apply_folder_color(&picker.folder, Some(c));
        } else if !cancelled {
            self.color_picker = Some(picker);
        }
    }
}
