//! The Settings window (T3-style): a providers page showing each harness's
//! brand mark, detected version, authentication state, executable, and an
//! enable toggle.
//!
//! Provider toggles gate which harnesses the composer offers for new turns;
//! they never interrupt a session that is already running.

use crate::director_readiness::{Readiness, readiness};
use eframe::egui;
use kinewright_agent::{
    orchestration::orchestration_records::ProviderSelectionRecord,
    writer_host::{
        DirectorStatus, SpecialistChoice, SpecialistStatus, director_choices, director_status,
        specialist_choices, specialist_status, write_director_setting, write_specialist_setting,
    },
};
use kinewright_core::HarnessInfo;
use std::path::{Path, PathBuf};

use crate::{
    app::KinewrightApp,
    chat_ui::{AgentHarnessChoice, authentication_label},
    investigator::{
        harness_disabled_by_one_strike, investigator_config_path, note_settings_window,
    },
    theme::{self, color, radius, size, space, type_size},
};

/// What the Settings window shows of S4's Director setting.
#[derive(Clone, Debug)]
pub(crate) struct DirectorView {
    pub(crate) choices: Vec<ProviderSelectionRecord>,
    pub(crate) status: DirectorStatus,
    pub(crate) error: Option<String>,
    specialist_choices: Vec<ProviderSelectionRecord>,
    specialist_status: SpecialistStatus,
    specialist_error: Option<String>,
    check: Option<crossbeam_channel::Receiver<(AgentHarnessChoice, Option<HarnessInfo>)>>,
}
impl DirectorView {
    fn read(folder: Option<&Path>) -> Self {
        Self {
            choices: director_choices(),
            status: director_status(folder),
            error: None,
            specialist_choices: specialist_choices(),
            specialist_status: specialist_status(folder),
            specialist_error: None,
            check: None,
        }
    }
}

/// The per-user scheduler folder; App tests name their own.
#[cfg_attr(
    test,
    allow(
        clippy::unnecessary_wraps,
        reason = "production uses None; tests must always name an isolated folder"
    )
)]
fn director_folder() -> Option<PathBuf> {
    #[cfg(test)]
    {
        Some(crate::ja1_attachment::test_scheduler_folder())
    }
    #[cfg(not(test))]
    {
        None
    }
}

const fn provider_memory_id(harness: AgentHarnessChoice) -> &'static str {
    match harness {
        AgentHarnessChoice::ClaudeCode => "kinewright-provider-enabled-claude-code",
        AgentHarnessChoice::Codex => "kinewright-provider-enabled-codex",
        AgentHarnessChoice::Cursor => "kinewright-provider-enabled-cursor",
        AgentHarnessChoice::Muse => "kinewright-provider-enabled-muse",
        AgentHarnessChoice::OpenCode => "kinewright-provider-enabled-opencode",
        AgentHarnessChoice::Qwen => "kinewright-provider-enabled-qwen",
        AgentHarnessChoice::Kimi => "kinewright-provider-enabled-kimi",
        AgentHarnessChoice::Kiro => "kinewright-provider-enabled-kiro",
        AgentHarnessChoice::Devin => "kinewright-provider-enabled-devin",
        AgentHarnessChoice::Copilot => "kinewright-provider-enabled-copilot",
    }
}

/// Whether the user has this provider switched on (default: yes). Installed
/// state is a separate fact - a provider can be enabled but not detected.
pub(crate) fn provider_enabled(ctx: &egui::Context, harness: AgentHarnessChoice) -> bool {
    ctx.data_mut(|data| data.get_persisted::<bool>(egui::Id::new(provider_memory_id(harness))))
        .unwrap_or(true)
}

fn set_provider_enabled(ctx: &egui::Context, harness: AgentHarnessChoice, enabled: bool) {
    ctx.data_mut(|data| {
        data.insert_persisted(egui::Id::new(provider_memory_id(harness)), enabled);
    });
}

impl KinewrightApp {
    pub(crate) fn show_settings_dialog(&mut self, ctx: &egui::Context) {
        // The closed-to-open edge re-runs harness detection (IN2 §2.2 rule 7).
        note_settings_window(self.settings_open);
        if !self.settings_open {
            return;
        }
        let was_open = self.settings_open;
        // The Director section reads S4's setting once per opening; nothing
        // here detects, launches or calls a provider.
        if self.director_setting.is_none() {
            self.refresh_director_setting();
        }
        let mut open = true;
        egui::Window::new("Settings")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_width(440.0);
                self.show_director_settings(ui);
                ui.add_space(space::TWO);
                self.show_specialist_settings(ui);
                ui.add_space(space::TWO);
                self.show_investigator_settings(ui);
                ui.add_space(space::TWO);
                self.show_speech_model_settings(ui);
                ui.add_space(space::TWO);
                ui.label(theme::caps_label("PROVIDERS", color::TEXT_MUTED));
                ui.add_space(space::ONE);
                egui::ScrollArea::vertical()
                    .max_height(360.0)
                    .show(ui, |ui| {
                        for harness in AgentHarnessChoice::ALL {
                            provider_card(
                                ui,
                                harness,
                                self.harness[harness.index()].info.as_ref(),
                                self.harness[harness.index()].detected,
                                harness.install_url(),
                            );
                            ui.add_space(space::ONE);
                        }
                    });
            });
        self.settings_open = open;
        if was_open && !open {
            self.director_setting = None;
            self.commit_investigator_settings();
        }
    }

    pub(crate) fn refresh_director_setting(&mut self) {
        self.director_setting = Some(DirectorView::read(director_folder().as_deref()));
    }

    pub(crate) fn check_director_readiness(&mut self) {
        if self
            .director_setting
            .as_ref()
            .is_some_and(|view| view.check.is_some())
        {
            return;
        }
        self.refresh_director_setting();
        let Some(view) = &mut self.director_setting else {
            return;
        };
        let DirectorStatus::Set(selection) = &view.status else {
            return;
        };
        let Some(choice) = director_harness(selection) else {
            return;
        };
        if READINESS_CHECKING
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .is_err()
        {
            return;
        }
        let guard = ReadinessCheck;
        let (sender, receiver) = crossbeam_channel::bounded(1);
        match std::thread::Builder::new()
            .name("kinewright-director-readiness".into())
            .spawn(move || {
                let _guard = guard;
                // Only local --version and login/auth status; never model discovery or a session.
                let _ = sender.send((choice, crate::chat_ui::detect_harness(choice)));
            }) {
            Ok(_) => view.check = Some(receiver),
            Err(_) => view.error = Some("Could not check the local sign-in right now.".into()),
        }
    }
    fn poll_director_readiness(&mut self, ctx: &egui::Context) {
        let Some(view) = &mut self.director_setting else {
            return;
        };
        let Some(receiver) = &view.check else {
            return;
        };
        match receiver.try_recv() {
            Ok((choice, info)) => {
                self.harness[choice.index()].info = info;
                self.harness[choice.index()].detected = true;
                view.check = None;
            }
            Err(crossbeam_channel::TryRecvError::Disconnected) => view.check = None,
            Err(crossbeam_channel::TryRecvError::Empty) => {
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
            }
        }
    }

    /// Write the person's Director choice through S4, then read it back.
    pub(crate) fn choose_director(&mut self, choice: &ProviderSelectionRecord) {
        let folder = director_folder();
        let error = write_director_setting(folder.as_deref(), choice).err();
        let mut view = DirectorView::read(folder.as_deref());
        view.error = error;
        self.director_setting = Some(view);
    }

    /// The Director section (JA-1 S3 C10): the certified connectors S4 offers,
    /// and the one Revise cut runs start with.
    pub(crate) fn show_director_settings(&mut self, ui: &mut egui::Ui) {
        self.poll_director_readiness(ui.ctx());
        let Some(view) = self.director_setting.clone() else {
            return;
        };
        ui.label(theme::caps_label("DIRECTOR", color::TEXT_MUTED));
        ui.add_space(space::ONE);
        let mut chosen = None;
        if view.choices.is_empty() {
            ui.colored_label(
                color::TEXT_MUTED,
                "The Director is not available yet. Your notes and saved choice are kept.",
            );
        } else {
            let current = match &view.status {
                DirectorStatus::Set(director) => Some(director),
                _ => None,
            };
            let mut connectors: Vec<&str> = Vec::new();
            for choice in &view.choices {
                if !connectors.contains(&choice.connector.as_str()) {
                    connectors.push(&choice.connector);
                }
            }
            ui.horizontal(|ui| {
                ui.label("Provider");
                egui::ComboBox::from_id_salt("director-provider")
                    .selected_text(current.map_or("Not chosen", |d| d.connector.as_str()))
                    .show_ui(ui, |ui| {
                        for connector in &connectors {
                            let selected =
                                current.is_some_and(|d| d.connector.as_str() == *connector);
                            if ui.selectable_label(selected, *connector).clicked() && !selected {
                                chosen = view
                                    .choices
                                    .iter()
                                    .find(|choice| choice.connector.as_str() == *connector)
                                    .cloned();
                            }
                        }
                    });
            });
            if let Some(current) = current {
                ui.horizontal(|ui| {
                    ui.label("Model");
                    egui::ComboBox::from_id_salt("director-model")
                        .selected_text(current.model.as_str())
                        .show_ui(ui, |ui| {
                            for choice in view
                                .choices
                                .iter()
                                .filter(|choice| choice.connector == current.connector)
                            {
                                let selected = choice == current;
                                if ui.selectable_label(selected, &choice.model).clicked()
                                    && !selected
                                {
                                    chosen = Some(choice.clone());
                                }
                            }
                        });
                });
            }
        }
        let status = match &view.status {
            DirectorStatus::Set(_) => "Revise cut runs start with this Director.".to_owned(),
            DirectorStatus::Missing if view.choices.is_empty() => String::new(),
            DirectorStatus::Missing => "Choose a Director to start Revise cut runs.".to_owned(),
            DirectorStatus::NoLongerOffered(director) => format!(
                "Your earlier choice ({} · {}) is no longer available. Revise cut waits until you choose another.",
                director.connector, director.model
            ),
            DirectorStatus::Unreadable(why) => {
                format!("{why} Choose a Director to replace it.")
            }
        };
        if !status.is_empty() {
            ui.colored_label(color::TEXT_MUTED, status);
        }
        self.show_director_readiness(ui, &view);
        if let Some(error) = &view.error {
            ui.colored_label(color::TEXT_MUTED, error);
        }
        if let Some(choice) = chosen {
            self.choose_director(&choice);
        }
    }

    /// One explicit preference for newly assigned specialists. Existing tasks
    /// retain their original model; choosing this never writes the Director file.
    pub(crate) fn choose_specialist(&mut self, choice: &SpecialistChoice) {
        let folder = director_folder();
        let error = write_specialist_setting(folder.as_deref(), choice).err();
        if let Some(view) = &mut self.director_setting {
            view.specialist_status = specialist_status(folder.as_deref());
            view.specialist_error = error;
        }
    }

    fn show_specialist_settings(&mut self, ui: &mut egui::Ui) {
        let Some(view) = self.director_setting.clone() else {
            return;
        };
        ui.label(theme::caps_label("SPECIALISTS", color::TEXT_MUTED));
        let label = match &view.specialist_status {
            SpecialistStatus::Set(SpecialistChoice::SameAsDirector) => {
                "Same as Director".to_owned()
            }
            SpecialistStatus::Set(SpecialistChoice::Specific(selection)) => {
                specialist_label(selection)
            }
            SpecialistStatus::NoLongerOffered(_) => "Unavailable saved specialist choice".into(),
            SpecialistStatus::Unreadable(_) => "Saved choice cannot be read".to_owned(),
        };
        let mut chosen = None;
        egui::ComboBox::from_id_salt("specialist-choice")
            .width(410.0)
            .selected_text(label)
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(
                        view.specialist_status
                            == SpecialistStatus::Set(SpecialistChoice::SameAsDirector),
                        "Same as Director",
                    )
                    .clicked()
                {
                    chosen = Some(SpecialistChoice::SameAsDirector);
                }
                for selection in &view.specialist_choices {
                    let choice = SpecialistChoice::Specific(selection.clone());
                    if ui
                        .selectable_label(
                            view.specialist_status == SpecialistStatus::Set(choice.clone()),
                            specialist_label(selection),
                        )
                        .clicked()
                    {
                        chosen = Some(choice);
                    }
                }
            });
        match &view.specialist_status {
            SpecialistStatus::Set(SpecialistChoice::SameAsDirector) => {
                ui.colored_label(color::TEXT_MUTED, "Specialists follow the Director of their run. A run that's already open keeps its own.");
            }
            SpecialistStatus::NoLongerOffered(_) => {
                ui.colored_label(color::TEXT_MUTED, "This choice is kept. Runs wait until you choose an available specialist in Settings.");
            }
            SpecialistStatus::Unreadable(why) => {
                ui.colored_label(color::TEXT_MUTED, why);
            }
            SpecialistStatus::Set(SpecialistChoice::Specific(_)) => {}
        }
        ui.colored_label(
            color::TEXT_MUTED,
            "Tasks already started keep their model and options.",
        );
        if let Some(error) = &view.specialist_error {
            ui.colored_label(color::TEXT_MUTED, error);
        }
        if let Some(choice) = chosen {
            self.choose_specialist(&choice);
        }
    }

    fn show_director_readiness(&mut self, ui: &mut egui::Ui, view: &DirectorView) {
        let selection = match &view.status {
            DirectorStatus::Set(selection) | DirectorStatus::NoLongerOffered(selection) => {
                Some(selection)
            }
            _ => None,
        };
        if let Some(selection) = selection {
            let qualified = view.choices.contains(selection);
            if let Some(choice) = director_harness(selection) {
                let local = &self.harness[choice.index()];
                match readiness(qualified, local.detected, local.info.as_ref()) {
                    Readiness::Install => {
                        ui.hyperlink_to("Install", choice.install_url());
                    }
                    Readiness::SignIn => {
                        ui.hyperlink_to("Sign in", choice.install_url())
                            .on_hover_text(
                                "Follow the provider's CLI sign-in instructions, then Check again.",
                            );
                    }
                    Readiness::LocalSignIn => {
                        ui.colored_label(
                            color::TEXT_MUTED,
                            "Installed · local sign-in detected. Launch checks run when needed.",
                        );
                    }
                    Readiness::CheckAgain => {
                        ui.colored_label(color::TEXT_MUTED, "Local readiness needs checking.");
                    }
                    Readiness::NotAvailable => {
                        ui.colored_label(color::TEXT_MUTED, "Not available yet.");
                    }
                }
            }
        }
        if ui
            .add_enabled(view.check.is_none(), egui::Button::new("Check again"))
            .clicked()
        {
            self.check_director_readiness();
        }
    }

    /// The Investigator section: the off switch, the harness and budget
    /// editors, and the focused project's mutes (IN2 §2).
    ///
    /// Untested by design, exactly as the provider cards are: the tested
    /// things are the settings file round-trip and the session behaviour.
    #[allow(
        clippy::too_many_lines,
        reason = "the settings page keeps one coherent investigator section"
    )]
    fn show_investigator_settings(&mut self, ui: &mut egui::Ui) {
        let settings = self
            .focused()
            .investigator
            .as_ref()
            .map(|session| session.settings.clone())
            .unwrap_or_default();
        let any_detected = self.harness.iter().any(|state| state.info.is_some());
        ui.label(theme::caps_label("INVESTIGATOR", color::TEXT_MUTED));
        ui.add_space(space::ONE);
        // The off switch (§2.3 rule 9): switchable on only when a harness is
        // detected, always switchable off.
        let mut enabled = settings.enabled;
        let mut enabled_changed = None;
        ui.add_enabled_ui(any_detected || enabled, |ui| {
            ui.horizontal(|ui| {
                if toggle_switch(ui, &mut enabled).changed() {
                    enabled_changed = Some(enabled);
                }
                ui.label("Investigate refused edits with an agent session");
            });
        });
        if let Some(enabled) = enabled_changed {
            self.update_investigator_settings(|settings| settings.enabled = enabled);
            self.commit_investigator_settings();
        }
        if !any_detected {
            ui.colored_label(color::TEXT_MUTED, "No harness detected on this machine.");
        }
        // The harness picker (§2.2): automatic, or one named harness.
        let mut picked = settings.harness.clone();
        let selected = settings.harness.as_deref().and_then(|key| {
            AgentHarnessChoice::from_key(key).map(|choice| choice.label().to_owned())
        });
        let mut harness_changed = None;
        egui::ComboBox::from_id_salt("investigator-harness")
            .selected_text(selected.as_deref().unwrap_or("Automatic"))
            .show_ui(ui, |ui| {
                if ui
                    .selectable_value(&mut picked, None, "Automatic")
                    .changed()
                {
                    harness_changed = Some(None);
                }
                for choice in AgentHarnessChoice::ALL {
                    let state = &self.harness[choice.index()];
                    let status = match (&state.info, state.detected) {
                        (Some(info), _) => format!(
                            "{} · {}",
                            authentication_label(info.authentication),
                            info.version.as_deref().unwrap_or("version unknown")
                        ),
                        (None, true) => "not detected".to_owned(),
                        (None, false) => "detecting…".to_owned(),
                    };
                    let value = Some(choice.key().to_owned());
                    if ui
                        .selectable_value(
                            &mut picked,
                            value.clone(),
                            format!("{} ({status})", choice.label()),
                        )
                        .changed()
                    {
                        harness_changed = Some(value);
                    }
                }
            });
        if let Some(harness) = harness_changed {
            self.update_investigator_settings(|settings| settings.harness.clone_from(&harness));
            self.commit_investigator_settings();
        }
        // The named-harness states (§2.2 rules 7–8): missing, or struck out.
        if let Some(key) = settings.harness.as_deref() {
            let missing = AgentHarnessChoice::from_key(key)
                .is_none_or(|choice| self.harness[choice.index()].info.is_none());
            if missing {
                ui.colored_label(color::TEXT_MUTED, "harness not detected");
            } else if harness_disabled_by_one_strike(key) {
                ui.colored_label(
                    color::TEXT_MUTED,
                    "Harness disabled for this session after a failure.",
                );
            }
        }
        // Model, effort, and tier overrides: empty means the CLI's default.
        let mut model = settings.model.clone().unwrap_or_default();
        ui.horizontal(|ui| {
            ui.label("Model");
            let response = ui.text_edit_singleline(&mut model);
            if response.changed() {
                let trimmed = model.trim();
                let value = (!trimmed.is_empty()).then(|| trimmed.to_owned());
                self.update_investigator_settings(|settings| settings.model.clone_from(&value));
            }
            if response.lost_focus() {
                self.commit_investigator_settings();
            }
        });
        let mut effort = settings.effort.clone().unwrap_or_default();
        ui.horizontal(|ui| {
            ui.label("Effort");
            let response = ui.text_edit_singleline(&mut effort);
            if response.changed() {
                let trimmed = effort.trim();
                let value = (!trimmed.is_empty()).then(|| trimmed.to_owned());
                self.update_investigator_settings(|settings| settings.effort.clone_from(&value));
            }
            if response.lost_focus() {
                self.commit_investigator_settings();
            }
        });
        let mut tier = settings.service_tier.clone().unwrap_or_default();
        ui.horizontal(|ui| {
            ui.label("Service tier");
            let response = ui.text_edit_singleline(&mut tier);
            if response.changed() {
                let trimmed = tier.trim();
                let value = (!trimmed.is_empty()).then(|| trimmed.to_owned());
                self.update_investigator_settings(|settings| {
                    settings.service_tier.clone_from(&value);
                });
            }
            if response.lost_focus() {
                self.commit_investigator_settings();
            }
        });
        // The three budgets (§2.1 rule 5, §5.1 rule 2): clamped, never refused.
        let mut turns = settings.budgets.max_turns;
        let mut turns_commit = false;
        ui.horizontal(|ui| {
            ui.label("Turns");
            let response = ui.add(egui::DragValue::new(&mut turns).range(1..=64));
            turns_commit = response.drag_stopped() || response.lost_focus();
        });
        if turns != settings.budgets.max_turns {
            self.update_investigator_settings(|settings| {
                settings.budgets.max_turns = turns;
                settings.clamp();
            });
        }
        if turns_commit {
            self.commit_investigator_settings();
        }
        let mut wall = settings.budgets.max_wall_time_seconds;
        let mut wall_commit = false;
        ui.horizontal(|ui| {
            ui.label("Wall time (s)");
            let response = ui.add(egui::DragValue::new(&mut wall).range(5..=900));
            wall_commit = response.drag_stopped() || response.lost_focus();
        });
        if wall != settings.budgets.max_wall_time_seconds {
            self.update_investigator_settings(|settings| {
                settings.budgets.max_wall_time_seconds = wall;
                settings.clamp();
            });
        }
        if wall_commit {
            self.commit_investigator_settings();
        }
        let mut tokens = settings.budgets.max_tokens;
        let mut tokens_commit = false;
        ui.horizontal(|ui| {
            ui.label("Tokens");
            let response = ui.add(egui::DragValue::new(&mut tokens).range(1_000..=2_000_000));
            tokens_commit = response.drag_stopped() || response.lost_focus();
        });
        if tokens != settings.budgets.max_tokens {
            self.update_investigator_settings(|settings| {
                settings.budgets.max_tokens = tokens;
                settings.clamp();
            });
        }
        if tokens_commit {
            self.commit_investigator_settings();
        }
        // The non-durable-path notice (§2.1 rule 1).
        let path = investigator_config_path(&self.data_dir);
        let durable = self
            .focused()
            .investigator
            .as_ref()
            .is_some_and(|session| session.settings_durable);
        if !durable || path.is_err() {
            let reason = path.err().map_or_else(
                || "storage was unavailable at startup; restart after it is available".to_owned(),
                |error| error.to_string(),
            );
            ui.colored_label(
                color::TEXT_MUTED,
                format!("Settings stay in memory: {reason}."),
            );
        }
        // The focused project's mutes, each removable (§2.4 rule 14).
        let mutes = self
            .focused()
            .investigator
            .as_ref()
            .map(|session| session.muted_codes().to_vec())
            .unwrap_or_default();
        if !mutes.is_empty() {
            ui.label(theme::caps_label("MUTED CODES", color::TEXT_MUTED));
            let mut unmute = None;
            for code in &mutes {
                ui.horizontal(|ui| {
                    ui.label(code);
                    if ui.button("Remove").clicked() {
                        unmute = Some(code.clone());
                    }
                });
            }
            if let Some(code) = unmute {
                let project_index = self.focused_project;
                self.unmute_investigator_code(project_index, &code);
            }
        }
    }
}

/// A small pill toggle - reads as a switch, not a form checkbox. Toggles are
/// one of the accent's four earned places.
fn toggle_switch(ui: &mut egui::Ui, on: &mut bool) -> egui::Response {
    let size = egui::vec2(30.0, 16.0);
    let (rect, mut response) = ui.allocate_exact_size(size, egui::Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    let progress = ui
        .ctx()
        .animate_bool_responsive(response.id.with("toggle"), *on);
    let track = if *on {
        color::ACCENT_DIM_BORDER
    } else {
        color::SURFACE_ACTIVE
    };
    let radius = rect.height() / 2.0;
    ui.painter().rect_filled(rect, radius, track);
    let knob_x = egui::lerp((rect.left() + radius)..=(rect.right() - radius), progress);
    let knob = if *on {
        color::ACCENT
    } else {
        color::TEXT_MUTED
    };
    ui.painter()
        .circle_filled(egui::pos2(knob_x, rect.center().y), radius - 3.0, knob);
    response.on_hover_text(if *on { "Enabled" } else { "Disabled" })
}

fn provider_card(
    ui: &mut egui::Ui,
    harness: AgentHarnessChoice,
    info: Option<&HarnessInfo>,
    detected: bool,
    install_url: &str,
) {
    let ctx = ui.ctx().clone();
    let card = egui::Frame::new()
        .fill(color::SURFACE)
        .corner_radius(radius::MD)
        .inner_margin(egui::Margin::same(theme::margin(space::TWO)))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.add(harness.brand_icon().image(size::ICON_MD));
                ui.label(
                    egui::RichText::new(harness.label()).font(theme::semibold(type_size::BODY)),
                );
                if let Some(info) = info {
                    ui.colored_label(
                        color::TEXT_SECONDARY,
                        info.version.as_deref().unwrap_or("version unknown"),
                    );
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let mut enabled = provider_enabled(&ctx, harness);
                    if toggle_switch(ui, &mut enabled).changed() {
                        set_provider_enabled(&ctx, harness, enabled);
                    }
                });
            });
            if let Some(info) = info {
                let identity = info.subscription_tier.as_ref().map_or_else(
                    || authentication_label(info.authentication).to_owned(),
                    |tier| format!("{} · {tier}", authentication_label(info.authentication)),
                );
                ui.colored_label(color::TEXT_MUTED, identity);
                if let Some(notice) = harness.sandbox_notice() {
                    ui.colored_label(
                        color::TEXT_MUTED,
                        egui::RichText::new(notice).size(type_size::CAPTION),
                    );
                }
            } else if detected {
                ui.horizontal(|ui| {
                    ui.colored_label(color::TEXT_MUTED, "Not detected on this machine.");
                    ui.hyperlink_to("Install", install_url.to_owned());
                });
            } else {
                // The probe thread has not reached this harness yet, so
                // "not detected" would be a guess rather than an answer.
                ui.colored_label(color::TEXT_MUTED, "Detecting…");
            }
        });
    theme::paint_raised_lighting(ui.painter(), card.response.rect, radius::px(radius::MD));
}

/// Only these two providers have local, non-inference readiness probes.
fn director_harness(selection: &ProviderSelectionRecord) -> Option<AgentHarnessChoice> {
    let provider = kinewright_agent::orchestration::adapters::available_connectors()
        .iter()
        .find(|spec| spec.selection() == *selection)?
        .provider();
    match AgentHarnessChoice::from_key(provider)? {
        choice @ (AgentHarnessChoice::Codex | AgentHarnessChoice::ClaudeCode) => Some(choice),
        _ => None,
    }
}

// One local check at a time, including across closing and reopening Settings.
static READINESS_CHECKING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
struct ReadinessCheck;
impl Drop for ReadinessCheck {
    fn drop(&mut self) {
        READINESS_CHECKING.store(false, std::sync::atomic::Ordering::Release);
    }
}

fn specialist_label(selection: &ProviderSelectionRecord) -> String {
    let mut label = format!("{} · {}", selection.connector, selection.model);
    for option in &selection.options {
        if option.name == "service_tier" {
            label.push_str(" · Fast (increased plan usage)");
        } else {
            label.push_str(" · ");
            label.push_str(&option.value);
            label.push_str(" reasoning");
        }
    }
    label
}

#[cfg(all(test, target_os = "linux"))]
mod te15_tests {
    use super::*;
    include!("../../kinewright-agent/tests/fixtures/te15_catalog.rs");
    use crate::app::in1_tests::{in1_harness, in1_shutdown};
    use kinewright_media::test_support::{TempDirectory, workspace_target_dir};
    #[test]
    fn te15_b1_settings_show_default_and_persist_specific_without_director_change() {
        if !te15_catalog_child(
            "settings_ui::te15_tests::te15_b1_settings_show_default_and_persist_specific_without_director_change",
        ) {
            return;
        }
        let default = director_folder();
        assert!(
            default
                .as_ref()
                .is_some_and(|folder| folder.starts_with(workspace_target_dir())),
            "TE15_FIX_APP_SETTINGS_ISOLATED"
        );
        let temp = TempDirectory::new_in(&workspace_target_dir(), "te15-specialist-ui");
        crate::ja1_attachment::SCHEDULER_SETTINGS
            .with(|folder| *folder.borrow_mut() = Some(temp.root().into()));
        let (mut app, _engine) = in1_harness(kinewright_core::Document::default());
        app.refresh_director_setting();
        assert_eq!(
            app.director_setting.as_ref().unwrap().specialist_status,
            SpecialistStatus::Set(SpecialistChoice::SameAsDirector)
        );
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            app.show_specialist_settings(ui);
        });
        let shapes = format!("{:?}", output.shapes);
        assert!(shapes.contains("Same as Director"), "TE15_VISIBLE_DEFAULT");
        assert!(shapes.contains("Specialists follow the Director of their run. A run that's already open keeps its own."), "TE15_FIX_RUN_WORDS");
        let fast = specialist_choices()
            .into_iter()
            .find(|selection| {
                selection
                    .options
                    .iter()
                    .any(|option| option.name == "service_tier" && option.value == "priority")
            })
            .expect("TE15_FIX2_APP_PRIORITY_CATALOG");
        assert!(
            specialist_label(&fast).contains("Fast (increased plan usage)"),
            "TE15_FIX_FAST_WORDS"
        );
        let director = director_choices()[0].clone();
        app.choose_director(&director);
        let before = std::fs::read(temp.path("director.json")).unwrap();
        let specific = SpecialistChoice::Specific(
            specialist_choices()
                .into_iter()
                .find(|s| s.connector == "claude")
                .unwrap(),
        );
        app.choose_specialist(&specific);
        app.refresh_director_setting();
        assert_eq!(
            app.director_setting.as_ref().unwrap().specialist_status,
            SpecialistStatus::Set(specific)
        );
        assert_eq!(std::fs::read(temp.path("director.json")).unwrap(), before);
        in1_shutdown(&mut app);
        crate::ja1_attachment::SCHEDULER_SETTINGS.with(|folder| *folder.borrow_mut() = None);
    }
}
