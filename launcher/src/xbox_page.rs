//! "Install on Xbox": the four-check wizard over the Device Portal
//! (`horizon_launcher::xbox_deploy`), drawn as a standalone GPUI view in the style of the
//! small launcher pages (a column of labelled rows, one primary button, work on a thread
//! reported over a channel — the pattern `setup_page.rs` uses).
//!
//! It is a lib view, not a `Launcher` page: the host page that wires navigation (the
//! integration this slice deliberately does not do) creates it with
//! `cx.new(|_| XboxPage::new(config, package_input, assets_dir))` and puts the entity in
//! its column. The console address, credentials, package folder and assets folder arrive
//! through that constructor (and the setters below); text fields for them are the host
//! page's to add, as it already has line edits.
//!
//! Everything runs on this computer against the console's portal; nothing here is part
//! of the game that ships to the Xbox.
use crate::i18n::{tr, trf};
use crate::xbox_deploy::{
    DevicePortalClient, Progress, StepStatus, WizardState, WizardStep, XdpConfig,
};
use gpui::{
    div, prelude::*, px, relative, ClickEvent, Context, Div, FontWeight, Render, SharedString,
    Stateful, Window,
};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::Duration;

enum Event {
    Progress(Progress),
    Finished(Result<String, String>),
}

/// The wizard page: [`WizardState`] plus the worker reporting into it.
pub struct XboxPage {
    wizard: WizardState,
    /// The running check's reports, while one runs (the Setup page's channel).
    rx: Option<Receiver<Event>>,
}

impl XboxPage {
    pub fn new(config: XdpConfig, package_input: PathBuf, assets_dir: PathBuf) -> Self {
        Self {
            wizard: WizardState::new(config, package_input, assets_dir),
            rx: None,
        }
    }

    pub fn with_wizard(wizard: WizardState) -> Self {
        Self { wizard, rx: None }
    }

    pub fn wizard(&self) -> &WizardState {
        &self.wizard
    }

    pub fn set_config(&mut self, config: XdpConfig) {
        self.wizard.config = config;
    }

    pub fn set_package_input(&mut self, package_input: PathBuf) {
        self.wizard.package_input = package_input;
    }

    pub fn set_assets_dir(&mut self, assets_dir: PathBuf) {
        self.wizard.assets_dir = assets_dir;
    }

    fn busy(&self) -> bool {
        self.rx.is_some()
    }

    /// Runs the current check on a thread, its progress arriving over a channel
    /// (drained by `drain`, on the 80 ms cadence the Setup page uses).
    fn run_current(&mut self, cx: &mut Context<Self>) {
        if self.busy() || self.wizard.is_current_done() {
            return;
        }
        self.wizard.mark_running();
        let (tx, rx): (Sender<Event>, Receiver<Event>) = channel();
        self.rx = Some(rx);
        let mut worker = self.wizard.clone();
        std::thread::spawn(move || {
            let client = DevicePortalClient::new(worker.config.clone());
            let report_tx = tx.clone();
            let outcome = worker.run_current_with(&client, &mut move |p: Progress| {
                let _ = report_tx.send(Event::Progress(p));
            });
            let said = match outcome {
                Ok(()) => Ok(worker.message.clone()),
                Err(error) => Err(error),
            };
            let _ = tx.send(Event::Finished(said));
        });
        cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(80))
                .await;
            match this.update(cx, |this, cx| this.drain(cx)) {
                Ok(true) => {}
                _ => break,
            }
        })
        .detach();
        cx.notify();
    }

    /// Takes what the worker said; false once it has finished.
    fn drain(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(rx) = &self.rx else {
            return false;
        };
        let (mut changed, mut finished) = (false, false);
        while let Ok(event) = rx.try_recv() {
            changed = true;
            match event {
                Event::Progress(progress) => self.wizard.apply_progress(progress),
                Event::Finished(Ok(said)) => {
                    self.wizard.finish_ok(said);
                    finished = true;
                }
                Event::Finished(Err(error)) => {
                    self.wizard.finish_err(error);
                    finished = true;
                }
            }
        }
        if finished {
            self.rx = None;
        }
        if changed {
            cx.notify();
        }
        !finished
    }

    fn primary_clicked(&mut self, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        if self.wizard.is_current_done() {
            self.wizard.advance();
        } else {
            self.run_current(cx);
        }
        cx.notify();
    }

    fn step_title(step: WizardStep) -> String {
        match step {
            WizardStep::Connection => tr("Xbox reachable").to_string(),
            WizardStep::InstallPackage => tr("Install the package").to_string(),
            WizardStep::SendAssets => tr("Send the assets").to_string(),
            WizardStep::Done => tr("Done: open the game").to_string(),
        }
    }

    fn action_label(&self) -> String {
        if self.wizard.is_current_done() {
            return match self.wizard.step.next() {
                Some(_) => tr("Continue").to_string(),
                None => tr("Done").to_string(),
            };
        }
        match self.wizard.step {
            WizardStep::Connection => tr("Test the connection").to_string(),
            WizardStep::InstallPackage => tr("Install").to_string(),
            WizardStep::SendAssets => tr("Send").to_string(),
            WizardStep::Done => tr("Open the game").to_string(),
        }
    }

    /// One check's row: its number (or tick/cross while it runs or fails), its
    /// title, and, for the current one, its outcome line.
    fn step_row(&self, step: WizardStep) -> Div {
        let status = &self.wizard.statuses[step.index()];
        let (mark, color) = match status {
            StepStatus::Pending => (format!("{}", step.index() + 1), gpui::white().opacity(0.6).into()),
            StepStatus::Running => ("…".to_string(), gpui::white().into()),
            StepStatus::Done => ("✓".to_string(), gpui::rgb(0x7ee2a0)),
            StepStatus::Failed(_) => ("!".to_string(), gpui::rgb(0xff8a80)),
        };
        let current = step == self.wizard.step;
        let mut row = div()
            .flex()
            .items_center()
            .gap(px(12.))
            .child(
                div()
                    .flex_none()
                    .w(px(28.))
                    .h(px(28.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(gpui::white().opacity(if current { 0.14 } else { 0.06 }))
                    .text_size(px(13.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(color)
                    .child(SharedString::from(mark)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_weight(if current {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(gpui::white().opacity(if current { 1.0 } else { 0.75 }))
                            .child(Self::step_title(step)),
                    )
                    .children(current.then(|| {
                        div()
                            .text_size(px(13.))
                            .text_color(match status {
                                StepStatus::Failed(_) => gpui::rgb(0xff8a80),
                                _ => gpui::white().opacity(0.6).into(),
                            })
                            .child(SharedString::from(self.outcome_line(status)))
                    })),
            );
        if current && matches!(status, StepStatus::Running | StepStatus::Done) {
            row = row.child(
                div()
                    .ml_auto()
                    .text_size(px(13.))
                    .text_color(gpui::white().opacity(0.6))
                    .child(SharedString::from(format!("{}%", self.wizard.percent))),
            );
        }
        row
    }

    fn outcome_line(&self, status: &StepStatus) -> String {
        match status {
            StepStatus::Pending => tr("Not checked yet").to_string(),
            StepStatus::Running => match self.wizard.step {
                WizardStep::Connection => tr("Checking…").to_string(),
                WizardStep::InstallPackage => tr("Installing…").to_string(),
                WizardStep::SendAssets => tr("Upload").to_string(),
                WizardStep::Done => tr("Opening…").to_string(),
            },
            StepStatus::Done => {
                let said = crate::i18n::tr(&self.wizard.message);
                if said.is_empty() {
                    tr("Done").to_string()
                } else {
                    said.to_string()
                }
            }
            StepStatus::Failed(error) => error.clone(),
        }
    }

    fn progress_bar(&self) -> Div {
        let fraction = f32::from(self.wizard.percent) / 100.0;
        div()
            .w_full()
            .h(px(6.))
            .rounded_full()
            .bg(gpui::white().opacity(0.1))
            .child(
                div()
                    .h_full()
                    .w(relative(fraction.clamp(0., 1.)))
                    .rounded_full()
                    .bg(gpui::rgb(0x8f7bff)),
            )
    }

    fn button(id: &'static str, label: String, primary: bool, enabled: bool) -> Stateful<Div> {
        let mut button = div()
            .id(id)
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .h(px(36.))
            .px(px(16.))
            .rounded(px(10.))
            .cursor_pointer()
            .text_size(px(14.))
            .font_weight(FontWeight::SEMIBOLD)
            .child(SharedString::from(label));
        button = if primary {
            button
                .bg(gpui::rgb(0x6d4aff))
                .text_color(gpui::white())
                .hover(|s| s.opacity(0.92))
        } else {
            button
                .bg(gpui::white().opacity(0.08))
                .text_color(gpui::white())
                .hover(|s| s.bg(gpui::white().opacity(0.14)))
        };
        if !enabled {
            button = button.opacity(0.45);
        }
        button
    }

    fn footer(&self, cx: &mut Context<Self>) -> Div {
        let last = self.wizard.step.next().is_none();
        let can_continue = self.wizard.is_current_done() && !last;
        let action = self.action_label();
        let enabled = !self.busy() && (!self.wizard.is_current_done() || can_continue);
        let mut bar = div()
            .flex()
            .items_center()
            .justify_end()
            .gap(px(10.))
            .w_full();
        if self.wizard.step.previous().is_some() && !self.busy() {
            bar = bar.child(
                Self::button("xbox-back", tr("Back").to_string(), false, true)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.wizard.back();
                        cx.notify();
                    })),
            );
        }
        if matches!(self.wizard.current_status(), StepStatus::Failed(_)) && !self.busy() {
            bar = bar.child(
                Self::button("xbox-retry", tr("Retry").to_string(), false, true)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.wizard.statuses[this.wizard.step.index()] = StepStatus::Pending;
                        this.run_current(cx);
                    })),
            );
        }
        bar.child(
            Self::button("xbox-go", action, true, enabled).on_click(
                cx.listener(|this, _: &ClickEvent, _, cx| this.primary_clicked(cx)),
            ),
        )
    }
}

impl Render for XboxPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut column = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .max_w(px(640.))
            .font_family(horizon_theme::glass::FONT)
            .child(
                div()
                    .text_size(px(22.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(gpui::white())
                    .child(tr("Install on Xbox").to_string()),
            )
            .child(
                div()
                    .text_size(px(14.))
                    .line_height(px(20.))
                    .text_color(gpui::white().opacity(0.65))
                    .child(
                        tr(
                            "From this computer, over the Xbox's Device Portal: check the console, \
                             install the package, then send the assets into the app's LocalState.",
                        )
                        .to_string(),
                    ),
            );
        if let Some(device) = &self.wizard.device {
            let said = match &device.name {
                Some(name) => trf("Xbox: {name}", &[("name", name)]),
                None => tr("The Xbox answered.").to_string(),
            };
            column = column.child(
                div()
                    .text_size(px(13.))
                    .text_color(gpui::white().opacity(0.6))
                    .child(said),
            );
        }
        column = column.child(
            div()
                .mt(px(8.))
                .flex()
                .flex_col()
                .gap(px(14.))
                .children(WizardStep::ALL.iter().map(|step| self.step_row(*step))),
        );
        if self.wizard.is_running() || (self.wizard.percent > 0 && self.wizard.percent < 100) {
            column = column.child(self.progress_bar());
        }
        column
            .child(div().mt(px(8.)).child(self.footer(cx)))
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(gpui::white().opacity(0.45))
                    .child(trf(
                        "The portal is at https://{host}:11443 with the user and password from Dev Home.",
                        &[("host", &self.wizard.config.host)],
                    )),
            )
    }
}
