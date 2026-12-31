//! Chooser mode (`ski --chooser`): the open / save dialog behind the system file picker.
use super::*;
use crate::chooser::{self, Chooser, Mode};

impl SkiApp {
    /// The folder of `path` is already shown; this puts the cursor on the file itself.
    pub fn select_path(&mut self, path: &Path) {
        if let Some(idx) = self.items.iter().position(|i| i.path == path) {
            self.selected_index = Some(idx);
            self.selection = BTreeSet::from([idx]);
            self.anchor = Some(idx);
            self.scroll_to_selected = true;
        }
    }

    /// A double-click or Enter on a file: it is the answer when opening, the name when saving.
    pub(super) fn chooser_activate(&mut self, item: &FileItem) {
        let Some(ch) = self.chooser.as_ref() else { return };
        match ch.spec.mode {
            Mode::Open => match self.chooser_answer() {
                // Enter on several selected files answers with all of them
                Some(files) if ch.spec.multiple && files.len() > 1 && self.selection.len() > 1 => self.chooser_answer_with(&files),
                _ => self.chooser_answer_with(std::slice::from_ref(&item.path)),
            },
            Mode::Save => self.chooser_fill_name(item),
            Mode::Folder | Mode::SaveFiles => {}
        }
    }

    /// Hands the paths to the program that asked and ends the dialog.
    pub(super) fn chooser_answer_with(&self, paths: &[PathBuf]) -> ! {
        let ch = self.chooser.as_ref().expect("only a chooser answers");
        let real = !self.is_mixed_listing() && !self.in_trash();
        ch.answer(paths, if real { &self.current_path } else { paths.first().and_then(|p| p.parent()).unwrap_or(Path::new("/")) })
    }

    fn chooser_fill_name(&mut self, item: &FileItem) {
        if let Some(ch) = self.chooser.as_mut() {
            ch.name_input = item.name.clone();
            ch.filled = Some(item.path.clone());
        }
    }

    /// Selecting an existing file while saving copies its name into the field, like GTK does.
    fn chooser_follow_selection(&mut self) {
        let single = (self.selection.len() == 1).then(|| self.selection.iter().next().and_then(|i| self.items.get(*i))).flatten();
        let Some(item) = single.filter(|i| !i.is_dir).cloned() else { return };
        if self.chooser.as_ref().is_some_and(|c| c.takes_name() && c.filled.as_ref() != Some(&item.path)) {
            self.chooser_fill_name(&item);
        }
    }

    /// Where a typed name points: `~/x`, `/abs/x` and `sub/x` are all understood.
    fn chooser_typed(&self, name: &str) -> Option<PathBuf> {
        let name = name.trim();
        if name.is_empty() {
            return None;
        }
        let typed = match name.strip_prefix("~/") {
            Some(rest) => dirs::home_dir()?.join(rest),
            None => PathBuf::from(name),
        };
        Some(if typed.is_absolute() { typed } else { self.current_path.join(typed) })
    }

    fn chooser_target(&self, name: &str) -> Option<PathBuf> {
        let target = self.chooser_typed(name)?;
        (!name.trim().ends_with('/')).then_some(target).filter(|t| t.file_name().is_some())
    }

    /// A folder named in the save field: pressing Save goes into it instead of answering.
    fn chooser_typed_dir(&self) -> Option<PathBuf> {
        let ch = self.chooser.as_ref().filter(|c| c.spec.mode == Mode::Save)?;
        self.chooser_typed(&ch.name_input).filter(|p| p.is_dir())
    }

    pub(super) fn replace_question(target: &Path) -> (String, String) {
        let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let folder = target.parent().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        (trf("Replace “{}”?", &[&name]), trf("“{}” already exists in “{}”.", &[&name, &folder]))
    }

    /// The paths the Open / Save button would answer with, or `None` while it cannot answer yet.
    fn chooser_answer(&self) -> Option<Vec<PathBuf>> {
        let ch = self.chooser.as_ref()?;
        let selected = || self.selection.iter().filter_map(|i| self.items.get(*i));
        let browsing = !self.is_mixed_listing() && !self.in_trash();
        match ch.spec.mode {
            Mode::Open => {
                let files: Vec<PathBuf> = selected().filter(|i| !i.is_dir).map(|i| i.path.clone()).collect();
                let files = if ch.spec.multiple { files } else { files.into_iter().take(1).collect() };
                (!files.is_empty()).then_some(files)
            }
            Mode::Folder => {
                let dirs: Vec<PathBuf> = selected().filter(|i| i.is_dir).map(|i| i.path.clone()).collect();
                let dirs = if ch.spec.multiple { dirs } else { dirs.into_iter().take(1).collect() };
                if !dirs.is_empty() {
                    Some(dirs)
                } else {
                    browsing.then(|| vec![self.current_path.clone()])
                }
            }
            Mode::Save => {
                let target = self.chooser_target(&ch.name_input)?;
                // A path typed out in full doesn't depend on the folder that is open
                (browsing || target.is_absolute() && ch.name_input.trim().starts_with(['/', '~'])).then(|| vec![target])
            }
            Mode::SaveFiles => browsing.then(|| {
                if ch.spec.files.is_empty() {
                    vec![self.current_path.clone()]
                } else {
                    ch.spec.files.iter().map(|f| self.current_path.join(f)).collect()
                }
            }),
        }
    }

    fn chooser_accept(&mut self) {
        if let Some(dir) = self.chooser_typed_dir() {
            self.navigate_to(dir);
            if let Some(ch) = self.chooser.as_mut() {
                ch.name_input.clear();
            }
            return;
        }
        let Some(answer) = self.chooser_answer() else { return };
        let saving = self.chooser.as_ref().is_some_and(|c| matches!(c.spec.mode, Mode::Save | Mode::SaveFiles));
        if self.chooser.as_ref().is_some_and(|c| c.spec.mode == Mode::Save) && !answer[0].parent().is_some_and(|p| p.is_dir()) {
            self.set_toast(tr("That folder doesn't exist").to_owned());
            return;
        }
        // Every file the answer would replace is confirmed on its own
        let mut taken: Vec<PathBuf> = if saving { answer.iter().filter(|p| p.symlink_metadata().is_ok()).cloned().collect() } else { Vec::new() };
        if taken.is_empty() {
            self.chooser_answer_with(&answer);
        }
        let (title, body) = Self::replace_question(&taken.remove(0));
        self.dialog = Some(Dialog::Confirm { title, body, confirm: tr("Replace").to_owned(), action: ConfirmAction::ReplaceFile { queue: taken, answer } });
    }

    /// Esc leaves the dialog once it has nothing else to close.
    pub(super) fn chooser_escape(&self, ctx: &egui::Context, busy: bool) {
        if self.chooser.is_some() && !busy && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            chooser::cancel();
        }
    }

    pub(super) fn render_chooser_bar(&mut self, ui: &mut egui::Ui) {
        self.chooser_follow_selection();
        let ready = self.chooser_answer().is_some() || self.chooser_typed_dir().is_some();
        let Some(mut ch) = self.chooser.take() else { return };
        ch.remember_size(ui.ctx());
        let theme = self.theme;
        let (mut accept, mut cancel, mut filter_changed) = (false, false, false);
        let label = match (&ch.spec.accept_label, ch.spec.mode) {
            (Some(l), _) => l.replace('_', ""),
            (None, Mode::Save | Mode::SaveFiles) => tr("Save").to_owned(),
            (None, Mode::Folder) => tr("Select").to_owned(),
            (None, Mode::Open) => tr("Open").to_owned(),
        };
        super::chrome::footer(ui, "chooser_bar", &theme, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                // Items centre on the row's height, which is only as tall as the label until the
                // field and buttons widen it: fix it up front so the label lines up with the field
                ui.set_min_height(material::BUTTON_HEIGHT);
                // The buttons take their room first, so a long name or file type is fitted into
                // what is left rather than pushing under them
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    accept |= material::button(ui, "chooser_accept", Some(icons::CHECK), &label, &theme, ButtonKind::Filled, ready).clicked() && ready;
                    cancel |= material::button(ui, "chooser_cancel", None, tr("Cancel"), &theme, ButtonKind::Text, true).clicked();
                    ui.add_space(10.0);
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        if ch.takes_name() {
                            ui.label(egui::RichText::new(tr("File name")).size(material::FONT_CAPTION).color(theme.subtext1));
                            // A frame is placed at the row's top rather than centred, so give it the row's
                            // exact height through its margin instead of leaving it to the text's height
                            let text_h = ui.fonts_mut(|f| f.row_height(&egui::FontId::proportional(material::FONT_BODY)));
                            // Room is kept for the menus after the field, when there are any; 30 is the frame's margins
                            let menus = !ch.spec.filters.is_empty() || !ch.spec.choices.is_empty();
                            let (most, kept) = if menus { (240.0_f32, 160.0) } else { (360.0, 30.0) };
                            let field = material::input_frame_sized(&theme, material::BUTTON_HEIGHT, text_h)
                                .show(ui, |ui| {
                                    egui::TextEdit::singleline(&mut ch.name_input)
                                        .frame(egui::Frame::NONE)
                                        .desired_width(most.min(ui.available_width() - kept).max(80.0))
                                        .font(egui::FontId::proportional(material::FONT_BODY))
                                        .show(ui)
                                })
                                .inner;
                            if ch.focus_name {
                                // Ready to type: focus the field with the name up to its extension selected
                                field.response.request_focus();
                                let end = match ch.name_input.rfind('.') {
                                    Some(i) if i > 0 => ch.name_input[..i].chars().count(),
                                    _ => ch.name_input.chars().count(),
                                };
                                let mut state = field.state.clone();
                                state.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(end))));
                                state.store(ui.ctx(), field.response.id);
                                ch.focus_name = false;
                            }
                            let field = field.response;
                            if field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                                accept = true;
                            }
                        }
                        if !ch.spec.filters.is_empty() {
                            let labels: Vec<String> = ch.spec.filters.iter().map(|f| f.label.clone()).collect();
                            // The listing is read again below, once the chooser is back: it filters by it
                            filter_changed = material::dropdown(ui, "chooser_filter", &labels, &mut ch.filter, &theme);
                        }
                        let Chooser { spec, choice_values, .. } = &mut ch;
                        for (choice, value) in spec.choices.iter().zip(choice_values.iter_mut()) {
                            if choice.options.is_empty() {
                                let mut on = value == "true";
                                if ui.checkbox(&mut on, choice.label.replace('_', "")).changed() {
                                    *value = on.to_string();
                                }
                            } else {
                                ui.label(egui::RichText::new(choice.label.replace('_', "")).size(material::FONT_CAPTION).color(theme.subtext1));
                                let labels: Vec<String> = choice.options.iter().map(|(_, label)| label.clone()).collect();
                                let mut at = choice.options.iter().position(|(id, _)| id == value).unwrap_or(0);
                                if material::dropdown(ui, ("chooser_choice", &choice.id), &labels, &mut at, &theme) {
                                    *value = choice.options[at].0.clone();
                                }
                            }
                        }
                    });
                });
            });
        });
        self.chooser = Some(ch);
        if filter_changed {
            self.reread_items();
        }
        if cancel {
            chooser::cancel();
        }
        if accept {
            self.chooser_accept();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chooser::Spec;
    use crate::settings::Settings;
    use crate::ui::theme::SerpantinumTheme;

    fn app_in(dir: &Path, args: &[&str]) -> SkiApp {
        let ctx = egui::Context::default();
        let mut app = SkiApp::new(dir.to_path_buf(), SerpantinumTheme::default(), Settings::default(), &ctx);
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        app.chooser = Spec::parse(&args).map(Chooser::new);
        app.reload_items();
        app
    }

    #[test]
    fn a_dialog_keeps_its_title_and_name_when_hidden_files_are_toggled() {
        use eframe::App;
        let work = std::env::temp_dir().join(format!("ski_chooser_keys_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&work);
        std::fs::create_dir_all(&work).unwrap();
        // Ctrl+H toggles and leaves the name alone; a plain key bound to the same is only typed
        for (bind, key, mods, text, hidden, name) in [
            ("Ctrl+H", egui::Key::H, egui::Modifiers::CTRL | egui::Modifiers::COMMAND, None, true, "new.txt"),
            (".", egui::Key::Period, egui::Modifiers::NONE, Some("."), false, "..txt"),
        ] {
            let ctx = egui::Context::default();
            let mut app = app_in(&work, &["--chooser", "--mode", "save", "--title", "Save it", "--name", "new.txt"]);
            // Whole frames save the settings and follow the file, which here would be the user's own
            app.settings_unreadable = true;
            app.settings_watch = None;
            app.settings.keybinds.insert("toggle_hidden".to_owned(), vec![bind.to_owned()]);
            let mut frame = eframe::Frame::_new_kittest();
            for i in 0..5 {
                let mut raw = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(760.0, 520.0))),
                    time: Some(i as f64 / 10.0),
                    ..Default::default()
                };
                if i == 3 {
                    raw.events.push(egui::Event::ModifiersChanged(mods));
                    raw.events.push(egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: mods });
                    raw.events.extend(text.map(|t: &str| egui::Event::Text(t.to_owned())));
                }
                let mut out = ctx.run_ui(raw, |ui| app.ui(ui, &mut frame));
                out.textures_delta.clear();
            }
            assert_eq!(app.window_title, "Save it");
            assert_eq!(app.show_hidden, hidden, "{bind}");
            assert_eq!(app.chooser.as_ref().unwrap().name_input, name, "{bind}");
        }
        std::fs::remove_dir_all(&work).unwrap();
    }

    #[test]
    fn answers_follow_the_mode() {
        let work = std::env::temp_dir().join(format!("ski_chooser_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&work);
        std::fs::create_dir_all(work.join("sub")).unwrap();
        std::fs::write(work.join("a.txt"), "a").unwrap();
        std::fs::write(work.join("b.png"), "b").unwrap();

        // Opening needs a selected file, and the filter hides the rest
        let mut app = app_in(&work, &["--chooser", "--mode", "open", "--filter", "Text\tg:*.txt"]);
        assert_eq!(app.items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["sub", "a.txt"]);
        assert_eq!(app.chooser_answer(), None);
        app.select_path(&work.join("a.txt"));
        assert_eq!(app.chooser_answer(), Some(vec![work.join("a.txt")]));

        // A folder dialog answers with the open folder when nothing is selected
        let app = app_in(&work, &["--chooser", "--mode", "folder"]);
        assert_eq!(app.items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["sub"]);
        assert_eq!(app.chooser_answer(), Some(vec![app.current_path.clone()]));

        // Saving needs a name and answers with the open folder joined to it
        let app = app_in(&work, &["--chooser", "--mode", "save", "--name", "new.txt"]);
        assert_eq!(app.chooser_answer(), Some(vec![app.current_path.join("new.txt")]));
        let app = app_in(&work, &["--chooser", "--mode", "save"]);
        assert_eq!(app.chooser_answer(), None);

        // A typed path decides where the file goes, and a filter never renames it
        let app = app_in(&work, &["--chooser", "--mode", "save", "--name", "sub/x", "--filter", "PNG\tg:*.png"]);
        assert_eq!(app.chooser_answer(), Some(vec![app.current_path.join("sub/x")]));

        // A typed folder is gone into, not answered with
        let app = app_in(&work, &["--chooser", "--mode", "save", "--name", "sub/"]);
        assert_eq!(app.chooser_answer(), None);
        assert_eq!(app.chooser_typed_dir(), Some(app.current_path.join("sub")));
        let app = app_in(&work, &["--chooser", "--mode", "save", "--name", "/tmp/y.txt"]);
        assert_eq!(app.chooser_answer(), Some(vec![PathBuf::from("/tmp/y.txt")]));

        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn the_click_that_asks_to_replace_does_not_dismiss_the_question() {
        let work = std::env::temp_dir().join(format!("ski_chooser_replace_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&work);
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("a.txt"), "a").unwrap();
        let mut app = app_in(&work, &["--chooser", "--mode", "save", "--name", "a.txt"]);

        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 700.0));
        let corner = egui::pos2(990.0, 690.0);
        let button = |pressed| egui::Event::PointerButton { pos: corner, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        let frame = |events: Vec<egui::Event>, app: &mut SkiApp, accept: bool| {
            ctx.begin_pass(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() });
            if accept {
                app.chooser_accept();
            }
            app.render_dialog(&ctx);
            ctx.end_pass().textures_delta.clear();
        };

        // Save is clicked: the button's release and the dialog opening share a frame
        frame(vec![egui::Event::PointerMoved(corner), button(true)], &mut app, false);
        frame(vec![button(false)], &mut app, true);
        assert!(matches!(app.dialog, Some(Dialog::Confirm { .. })), "the question stays open");

        // A later click outside still dismisses it
        frame(vec![button(true)], &mut app, false);
        frame(vec![button(false)], &mut app, false);
        assert!(app.dialog.is_none(), "a click outside closes it");

        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn a_mime_filter_keeps_the_images() {
        let work = std::env::temp_dir().join(format!("ski_chooser_mime_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&work);
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("Screenshot_2026-10-22-22403.png"), "a").unwrap();
        std::fs::write(work.join("notes.txt"), "b").unwrap();
        let app = app_in(&work, &["--chooser", "--mode", "open", "--filter", "All Supported Types\tm:image/png\tm:image/jpeg"]);
        let names: Vec<&str> = app.items.iter().map(|i| i.name.as_str()).collect();
        // Without a shared-mime-info database every file is shown, by design
        if !crate::fs::apps::mime_candidates_of_name("a.png").is_empty() {
            assert_eq!(names, ["Screenshot_2026-10-22-22403.png"]);
        }
        let _ = std::fs::remove_dir_all(&work);
    }
}
