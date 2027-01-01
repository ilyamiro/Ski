//! The update dialog: offers a new version when Ski opens, then follows its download and installation.
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

use super::*;
use crate::fs::file_item::format_bytes;
use crate::update::{self, Download, Offer, Progress, Step, Version, Watch};

#[derive(Default)]
pub(super) struct Updates {
    /// Whether the setting was on last frame.
    on: bool,
    watch: Option<Watch>,
    stage: Stage,
    /// The dialog is up, so its absence means that the person closed it.
    shown: bool,
}

#[derive(Default)]
enum Stage {
    #[default]
    Idle,
    /// `ready` is the package when it was downloaded before, and only its installation is left.
    Offered { offer: Offer, ready: Option<Download> },
    Running { offer: Offer, task: Task, asking: Option<Asking> },
    Installed(Version),
    Failed { offer: Offer, ready: Option<Download>, error: String },
    /// Done with, like `Idle`: the stage the dialog was closed in, which it shows while it fades out.
    Closed(Box<Stage>),
}

/// Where the password is asked for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Asking {
    Polkit,
    Terminal,
}

struct Task {
    progress: Arc<Progress>,
    steps: mpsc::Receiver<Step>,
}

/// What a click in the dialog asks for.
enum Click {
    Update,
    Close,
}

impl SkiApp {
    /// Called once per frame: watch for a new version while the setting is on, take in what an update
    /// reports, and open the dialog once nothing else is in the way.
    pub(super) fn poll_updates(&mut self, ctx: &egui::Context) {
        let on = self.settings.check_updates && self.chooser.is_none();
        if std::mem::replace(&mut self.updates.on, on) != on {
            self.updates.watch = if on { update::watch(ctx) } else { None };
        }
        // An update that is already running goes on when the setting is turned off
        for offer in self.updates.watch.iter().flat_map(|w| w.offers.try_iter()) {
            if matches!(self.updates.stage, Stage::Idle | Stage::Closed(_)) {
                self.updates.stage = Stage::Offered { offer, ready: None };
            }
        }
        if self.updates.shown && !matches!(self.dialog, Some(Dialog::Update)) {
            self.updates.shown = false;
            self.update_dialog_closed();
        }
        self.take_update_steps();
        let free = on && self.dialog.is_none() && self.closing_dialog.is_none() && self.menu.is_none() && self.picker.is_none() && !self.is_editing_path;
        if free && matches!(self.updates.stage, Stage::Offered { .. }) {
            self.dialog = Some(Dialog::Update);
            self.updates.shown = true;
        }
    }

    /// The dialog was closed, by a button, Escape or a click beside it.
    fn update_dialog_closed(&mut self) {
        let stage = std::mem::take(&mut self.updates.stage);
        self.updates.stage = match stage {
            // The package manager is at work, or waits for the password: the result comes as a message
            Stage::Running { asking: Some(_), .. } => stage,
            Stage::Running { ref task, .. } => {
                task.progress.cancel.store(true, Relaxed);
                update::dismiss();
                Stage::Closed(Box::new(stage))
            }
            Stage::Offered { .. } | Stage::Failed { .. } => {
                update::dismiss();
                Stage::Closed(Box::new(stage))
            }
            Stage::Installed(_) => Stage::Closed(Box::new(stage)),
            Stage::Idle | Stage::Closed(_) => stage,
        };
    }

    fn take_update_steps(&mut self) {
        let Stage::Running { offer, task, asking } = &mut self.updates.stage else { return };
        let mut end = None;
        for step in task.steps.try_iter() {
            match step {
                Step::AskingPolkit => *asking = Some(Asking::Polkit),
                Step::AskingTerminal => *asking = Some(Asking::Terminal),
                Step::Installed => end = Some(Stage::Installed(offer.release.version)),
                Step::Dismissed(download) => end = Some(Stage::Offered { offer: offer.clone(), ready: Some(download) }),
                Step::Failed(error, ready) => end = Some(Stage::Failed { offer: offer.clone(), ready, error }),
            }
        }
        let Some(end) = end else { return };
        if self.updates.shown {
            self.updates.stage = end;
            return;
        }
        // The dialog was closed meanwhile, so it stays closed
        match &end {
            Stage::Installed(version) => self.set_toast(trf("Ski {} was installed. Open Ski again to use it.", &[version])),
            Stage::Failed { error, .. } => self.set_toast(trf("Could not update Ski: {}", &[error])),
            _ => {}
        }
        if !matches!(end, Stage::Installed(_)) {
            update::dismiss();
        }
        self.updates.stage = Stage::Idle;
    }

    fn start_update(&mut self) {
        let (offer, ready) = match std::mem::take(&mut self.updates.stage) {
            Stage::Offered { offer, ready } | Stage::Failed { offer, ready, .. } => (offer, ready),
            other => {
                self.updates.stage = other;
                return;
            }
        };
        let (tx, steps) = mpsc::channel();
        let progress = Arc::new(Progress::default());
        let (thread_offer, thread_progress) = (offer.clone(), progress.clone());
        let (terminal, ctx) = (self.settings.terminal.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            update::update(&thread_offer, ready, &terminal, &thread_progress, |step| {
                let _ = tx.send(step);
                ctx.request_repaint();
            });
        });
        self.updates.stage = Stage::Running { offer, task: Task { progress, steps }, asking: None };
    }

    pub(super) fn update_dialog_contents(&mut self, ui: &mut egui::Ui) -> bool {
        let theme = self.theme;
        let stage = match &self.updates.stage {
            Stage::Closed(stage) => stage,
            stage => stage,
        };
        let title = match stage {
            Stage::Offered { .. } => tr("Update available"),
            Stage::Running { .. } => tr("Updating Ski"),
            Stage::Installed(_) => tr("Ski was updated"),
            Stage::Failed { .. } => tr("Could not update Ski"),
            Stage::Idle | Stage::Closed(_) => return true,
        };
        let mut click = material::dialog_header(ui, title, None, &theme, "update_close").then_some(Click::Close);
        let text = |ui: &mut egui::Ui, text: &str| {
            ui.label(egui::RichText::new(text).size(material::FONT_BODY).color(theme.subtext0));
        };
        match stage {
            Stage::Offered { offer, .. } => {
                version_card(ui, &theme, offer);
                click = click.or(buttons(ui, &theme, Some((icons::DOWNLOAD, tr("Update"))), tr("Later")));
            }
            Stage::Running { offer, task, asking: None } => {
                version_card(ui, &theme, offer);
                let (done, total) = (task.progress.done.load(Relaxed), task.progress.total.load(Relaxed));
                let status = if total > 0 {
                    trf("{} of {}", &[&format_bytes(done.min(total)), &format_bytes(total)])
                } else {
                    tr("Downloading…").to_owned()
                };
                text(ui, &status);
                let fraction = (total > 0).then(|| (done as f64 / total as f64) as f32);
                material::progress_bar(ui, "update_bar", ui.available_width(), fraction, &theme, theme.mauve);
                ui.ctx().request_repaint_after(Duration::from_millis(100));
                click = click.or(buttons(ui, &theme, None, tr("Cancel")));
            }
            Stage::Running { offer, asking: Some(asking), .. } => {
                version_card(ui, &theme, offer);
                text(ui, match asking {
                    Asking::Polkit => tr("Enter your password when asked. The update is then installed."),
                    Asking::Terminal => tr("Enter your password in the terminal that opened. The update is then installed."),
                });
                material::progress_bar(ui, "update_bar", ui.available_width(), None, &theme, theme.mauve);
            }
            Stage::Installed(version) => {
                text(ui, &trf("Ski {} was installed. Open Ski again to use it.", &[version]));
                click = click.or(buttons(ui, &theme, None, tr("Got it")));
            }
            Stage::Failed { error, .. } => {
                text(ui, error);
                click = click.or(buttons(ui, &theme, Some((icons::REFRESH, tr("Try again"))), tr("Later")));
            }
            Stage::Idle | Stage::Closed(_) => {}
        }
        if matches!(click, Some(Click::Update)) {
            self.start_update();
        }
        matches!(click, Some(Click::Close))
    }
}

/// The installed version above the new one.
fn version_card(ui: &mut egui::Ui, theme: &SerpantinumTheme, offer: &Offer) {
    let rows = [
        (tr("Current version"), Version::current().to_string(), theme.subtext1),
        (tr("New version"), offer.release.version.to_string(), theme.green),
        (tr("Download size"), format_bytes(offer.release.size), theme.subtext1),
    ];
    egui::Frame::new().fill(theme.surface1).corner_radius(egui::CornerRadius::same(material::radius_container())).inner_margin(egui::Margin::symmetric(16, 8)).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        for (label, value, color) in rows {
            let (row, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 30.0), egui::Sense::hover());
            let font = egui::FontId::proportional(material::FONT_BODY);
            ui.painter().text(row.left_center(), egui::Align2::LEFT_CENTER, label, font.clone(), theme.text);
            ui.painter().text(row.right_center(), egui::Align2::RIGHT_CENTER, value, font, color);
        }
    });
}

/// The dialog's buttons. Unlike `material::dialog_footer`, neither takes the focus: the dialog opens
/// by itself, and an Enter meant for the listing must not start an update.
fn buttons(ui: &mut egui::Ui, theme: &SerpantinumTheme, primary: Option<(&str, &str)>, close: &str) -> Option<Click> {
    let mut click = None;
    ui.add_space(8.0);
    ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), 36.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
        if let Some((icon, label)) = primary
            && material::button(ui, "update_primary", Some(icon), label, theme, ButtonKind::Filled, true).clicked()
        {
            click = Some(Click::Update);
        }
        if material::button(ui, "update_dismiss", None, close, theme, ButtonKind::Text, true).clicked() {
            click = Some(Click::Close);
        }
    });
    click
}
