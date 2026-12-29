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
use std::path::{Path, PathBuf};

use crate::{
    app::KinewrightApp,
    chat_ui::{AgentHarnessChoice, CHECK_FAILED, Detection, authentication_label},
    investigator::{harness_disabled_by_one_strike, investigator_config_path},
    theme::{self, color, radius, size, space, type_size},
};

#[derive(Clone, Debug)]
pub(crate) struct SettingsSheet {
    pub(crate) choices: Vec<ProviderSelectionRecord>,
    pub(crate) status: DirectorStatus,
    pub(crate) error: Option<String>,
    specialist_choices: Vec<ProviderSelectionRecord>,
    specialist_status: SpecialistStatus,
    specialist_error: Option<String>,
}
impl SettingsSheet {
    fn read(folder: Option<&Path>) -> Self {
        Self {
            choices: director_choices(),
            status: director_status(folder),
            error: None,
            specialist_choices: specialist_choices(),
            specialist_status: specialist_status(folder),
            specialist_error: None,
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
    pub(crate) fn open_settings(&mut self) {
        if self.settings_sheet.is_some() {
            return;
        }
        self.load_settings_sheet();
        if let Some(probes) = &self.harness_probes {
            probes.refresh_detection();
        }
    }

    pub(crate) fn show_settings_dialog(&mut self, ctx: &egui::Context) {
        if self.settings_sheet.is_none() {
            return;
        }
        let mut open = true;
        let bounds = ctx.content_rect().shrink(space::FOUR);
        let frame = egui::Frame::window(&ctx.global_style())
            .fill(color::CANVAS)
            .inner_margin(egui::Margin::symmetric(
                theme::margin(space::FOUR),
                theme::margin(space::THREE),
            ));
        egui::Window::new("Settings")
            .open(&mut open)
            .collapsible(false)
            .frame(frame)
            .fixed_size(bounds.size().min(egui::vec2(512.0, 800.0)))
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .vscroll(true)
            .show(ctx, |ui| {
                self.show_director_settings(ui);
                ui.add(egui::Separator::default().spacing(space::FOUR));
                self.show_specialist_settings(ui);
                ui.add(egui::Separator::default().spacing(space::FOUR));
                self.show_investigator_settings(ui);
                ui.add(egui::Separator::default().spacing(space::FOUR));
                self.show_speech_model_settings(ui);
                ui.add(egui::Separator::default().spacing(space::FOUR));
                ui.label(theme::caps_label("PROVIDERS", color::TEXT_MUTED));
                ui.add_space(space::ONE);
                for harness in AgentHarnessChoice::ALL {
                    provider_card(ui, harness, &self.harness[harness.index()].detection);
                }
            });
        if !open {
            self.settings_sheet = None;
            self.commit_investigator_settings();
        }
    }

    pub(crate) fn load_settings_sheet(&mut self) {
        self.settings_sheet = Some(SettingsSheet::read(director_folder().as_deref()));
    }

    pub(crate) fn check_director_readiness(&mut self) {
        let (Some(view), Some(probes)) = (&mut self.settings_sheet, &mut self.harness_probes)
        else {
            return;
        };
        view.status = director_status(director_folder().as_deref());
        if let DirectorStatus::Set(selection) = &view.status
            && let Some(choice) = director_harness(selection)
            && !probes.check_director(choice)
        {
            self.harness[choice.index()].record_detection(Err(()));
        }
    }

    /// Write the person's Director choice through S4, then read it back.
    pub(crate) fn choose_director(&mut self, choice: &ProviderSelectionRecord) {
        let folder = director_folder();
        let error = write_director_setting(folder.as_deref(), choice).err();
        let view = self
            .settings_sheet
            .get_or_insert_with(|| SettingsSheet::read(folder.as_deref()));
        view.status = director_status(folder.as_deref());
        view.error = error;
    }

    /// The Director section (JA-1 S3 C10): the certified connectors S4 offers,
    /// and the one Revise cut runs start with.
    pub(crate) fn show_director_settings(&mut self, ui: &mut egui::Ui) {
        let Some(view) = &self.settings_sheet else {
            return;
        };
        ui.label(theme::caps_label("DIRECTOR", color::TEXT_MUTED));
        ui.add_space(space::ONE);
        let mut chosen = None;
        if view.choices.is_empty() {
            ui.colored_label(color::TEXT_MUTED, "Director unavailable");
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
                field_label(ui, "Provider");
                picker(
                    ui,
                    "director-provider",
                    current.map_or("Not chosen", |d| d.connector.as_str()),
                    |ui| {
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
                    },
                );
            });
            if let Some(current) = current {
                ui.horizontal(|ui| {
                    field_label(ui, "Model");
                    picker(ui, "director-model", current.model.as_str(), |ui| {
                        for choice in view
                            .choices
                            .iter()
                            .filter(|choice| choice.connector == current.connector)
                        {
                            let selected = choice == current;
                            if ui.selectable_label(selected, &choice.model).clicked() && !selected {
                                chosen = Some(choice.clone());
                            }
                        }
                    });
                });
            }
        }
        match &view.status {
            DirectorStatus::Set(_) | DirectorStatus::Missing => {}
            DirectorStatus::NoLongerOffered(director) => {
                ui.colored_label(
                    color::TEXT_MUTED,
                    format!(
                        "{} · {} is no longer available.",
                        director.connector, director.model
                    ),
                );
            }
            DirectorStatus::Unreadable(why) => {
                ui.colored_label(color::TEXT_MUTED, why);
            }
        }
        let check_again = self.show_director_readiness(ui, view);
        if let Some(error) = &view.error {
            ui.colored_label(color::TEXT_MUTED, error);
        }
        if let Some(choice) = chosen {
            self.choose_director(&choice);
        } else if check_again {
            self.check_director_readiness();
        }
    }

    /// One explicit preference for newly assigned specialists. Existing tasks
    /// retain their original model; choosing this never writes the Director file.
    pub(crate) fn choose_specialist(&mut self, choice: &SpecialistChoice) {
        let folder = director_folder();
        let error = write_specialist_setting(folder.as_deref(), choice).err();
        if let Some(view) = &mut self.settings_sheet {
            view.specialist_status = specialist_status(folder.as_deref());
            view.specialist_error = error;
        }
    }

    fn show_specialist_settings(&mut self, ui: &mut egui::Ui) {
        let Some(view) = &self.settings_sheet else {
            return;
        };
        ui.label(theme::caps_label(
            "SPECIALISTS FOR NEW RUNS",
            color::TEXT_MUTED,
        ));
        ui.add_space(space::ONE);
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
        picker(ui, "specialist-choice", label, |ui| {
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
        if let SpecialistStatus::Unreadable(why) = &view.specialist_status {
            ui.colored_label(color::TEXT_MUTED, why);
        }
        if let Some(error) = &view.specialist_error {
            ui.colored_label(color::TEXT_MUTED, error);
        }
        if let Some(choice) = chosen {
            self.choose_specialist(&choice);
        }
    }

    fn show_director_readiness(&self, ui: &mut egui::Ui, view: &SettingsSheet) -> bool {
        let DirectorStatus::Set(selection) = &view.status else {
            return false;
        };
        let Some(choice) = director_harness(selection) else {
            return false;
        };
        let local = &self.harness[choice.index()];
        let available = view.choices.contains(selection);
        ui.horizontal_wrapped(|ui| {
            let reported = matches!(local.detection, Detection::Found(_) | Detection::Missing);
            match readiness(available, reported, local.info()) {
                Readiness::Install => {
                    ui.hyperlink_to("Install", choice.install_url());
                }
                Readiness::SignIn => {
                    ui.hyperlink_to("Sign in", choice.install_url());
                }
                Readiness::LocalSignIn => {
                    ui.colored_label(color::TEXT_MUTED, "Signed in locally");
                }
                Readiness::CheckAgain => {
                    let label = match local.detection {
                        Detection::Failed(_) => CHECK_FAILED,
                        Detection::Pending => "Detecting…",
                        _ => "Sign-in unknown",
                    };
                    ui.colored_label(color::TEXT_MUTED, label);
                }
                Readiness::NotAvailable => {
                    ui.colored_label(color::TEXT_MUTED, "Unavailable");
                }
            }
            let checking = self
                .harness_probes
                .as_ref()
                .is_some_and(|p| p.checking(choice));
            let label = if checking {
                "Checking…"
            } else {
                "Check again"
            };
            ui.add_enabled(
                self.harness_probes.is_some() && !checking,
                egui::Button::new(label),
            )
            .clicked()
        })
        .inner
    }

    /// The Investigator section: the off switch, the harness and budget
    /// editors, and the focused project's mutes (IN2 §2).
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
        let any_detected = self.harness.iter().any(|state| state.info().is_some());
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
                ui.add(egui::Label::new("Investigate refused edits with an agent").wrap());
            });
        });
        if let Some(enabled) = enabled_changed {
            self.update_investigator_settings(|settings| settings.enabled = enabled);
            self.commit_investigator_settings();
        }
        if self
            .harness
            .iter()
            .all(|state| matches!(state.detection, Detection::Missing))
        {
            ui.colored_label(color::TEXT_MUTED, "No providers detected");
        }
        // The harness picker (§2.2): automatic, or one named harness.
        let mut picked = settings.harness.clone();
        let selected = settings.harness.as_deref().and_then(|key| {
            AgentHarnessChoice::from_key(key).map(|choice| choice.label().to_owned())
        });
        let mut harness_changed = None;
        ui.horizontal(|ui| {
            field_label(ui, "Provider");
            picker(
                ui,
                "investigator-harness",
                selected.as_deref().unwrap_or("Automatic"),
                |ui| {
                    if ui
                        .selectable_value(&mut picked, None, "Automatic")
                        .changed()
                    {
                        harness_changed = Some(None);
                    }
                    for choice in AgentHarnessChoice::ALL {
                        let state = &self.harness[choice.index()];
                        let status = match &state.detection {
                            Detection::Found(info) => format!(
                                "{} · {}",
                                authentication_label(info.authentication),
                                info.version.as_deref().unwrap_or("version unknown")
                            ),
                            Detection::Missing => "not detected".to_owned(),
                            Detection::Pending => "detecting…".to_owned(),
                            Detection::Failed(_) => CHECK_FAILED.to_owned(),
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
                },
            );
        });
        if let Some(harness) = harness_changed {
            self.update_investigator_settings(|settings| settings.harness.clone_from(&harness));
            self.commit_investigator_settings();
        }
        // The named-harness states (§2.2 rules 7–8): missing, or struck out.
        if let Some(key) = settings.harness.as_deref() {
            let missing = AgentHarnessChoice::from_key(key).is_none_or(|choice| {
                matches!(self.harness[choice.index()].detection, Detection::Missing)
            });
            if missing && any_detected {
                ui.colored_label(color::TEXT_MUTED, "Selected provider not detected");
            } else if harness_disabled_by_one_strike(key) {
                ui.colored_label(
                    color::TEXT_MUTED,
                    "Provider disabled for this session after a failure.",
                );
            }
        }
        // Model, effort, and tier overrides: empty means the CLI's default.
        ui.spacing_mut().text_edit_width = ui.available_width();
        let mut model = settings.model.clone().unwrap_or_default();
        ui.horizontal(|ui| {
            field_label(ui, "Model");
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
            field_label(ui, "Effort");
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
            field_label(ui, "Service tier");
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
        ui.add_space(space::ONE);
        let budget_size = egui::vec2(FIELD_LABEL_WIDTH, size::CONTROL_HEIGHT);
        let mut turns = settings.budgets.max_turns;
        let mut turns_commit = false;
        ui.horizontal(|ui| {
            field_label(ui, "Turns");
            let response =
                ui.add_sized(budget_size, egui::DragValue::new(&mut turns).range(1..=64));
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
            field_label(ui, "Wall time (s)");
            let response =
                ui.add_sized(budget_size, egui::DragValue::new(&mut wall).range(5..=900));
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
            field_label(ui, "Tokens");
            let response = ui.add_sized(
                budget_size,
                egui::DragValue::new(&mut tokens).range(1_000..=2_000_000),
            );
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
                ui.horizontal_wrapped(|ui| {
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

fn picker(
    ui: &mut egui::Ui,
    id: &str,
    selected: impl Into<egui::WidgetText>,
    contents: impl FnOnce(&mut egui::Ui),
) {
    egui::ComboBox::from_id_salt(id)
        .width(ui.available_width())
        .wrap()
        .selected_text(selected)
        .show_ui(ui, |ui| {
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
            contents(ui);
        });
}

const FIELD_LABEL_WIDTH: f32 = space::SIX * 4.0;

fn field_label(ui: &mut egui::Ui, label: &str) {
    ui.scope(|ui| {
        ui.set_width(FIELD_LABEL_WIDTH);
        ui.colored_label(color::TEXT_SECONDARY, label);
    });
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

fn provider_card(ui: &mut egui::Ui, harness: AgentHarnessChoice, detection: &Detection) {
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
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let mut enabled = provider_enabled(&ctx, harness);
                    if toggle_switch(ui, &mut enabled).changed() {
                        set_provider_enabled(&ctx, harness, enabled);
                    }
                });
            });
            match detection {
                Detection::Found(info) => {
                    ui.colored_label(
                        color::TEXT_SECONDARY,
                        info.version.as_deref().unwrap_or("version unknown"),
                    );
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
                }
                Detection::Missing => {
                    ui.horizontal_wrapped(|ui| {
                        ui.colored_label(color::TEXT_MUTED, "Not detected on this machine.");
                        ui.hyperlink_to("Install", harness.install_url());
                    });
                }
                Detection::Pending => {
                    ui.colored_label(color::TEXT_MUTED, "Detecting…");
                }
                Detection::Failed(_) => {
                    ui.colored_label(color::TEXT_MUTED, CHECK_FAILED);
                }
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
    match provider {
        "codex" => Some(AgentHarnessChoice::Codex),
        "claude" => Some(AgentHarnessChoice::ClaudeCode),
        _ => None,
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

#[cfg(test)]
mod tests {
    use super::*;
    include!("../../kinewright-agent/tests/fixtures/te15_catalog.rs");
    use crate::app::in1_tests::{in1_harness, in1_shutdown};
    use crate::chat_ui::HarnessUpdate;
    use crate::investigator::HarnessProbes;
    use kinewright_core::HarnessInfo;
    use kinewright_media::test_support::{TempDirectory, workspace_target_dir};
    #[test]
    fn te15_b1_settings_show_default_and_persist_specific_without_director_change() {
        if !te15_catalog_child(
            "settings_ui::tests::te15_b1_settings_show_default_and_persist_specific_without_director_change",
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
        app.load_settings_sheet();
        assert_eq!(
            app.settings_sheet.as_ref().unwrap().specialist_status,
            SpecialistStatus::Set(SpecialistChoice::SameAsDirector)
        );
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            app.show_specialist_settings(ui);
        });
        let shapes = format!("{:?}", output.shapes);
        assert!(shapes.contains("Same as Director"), "TE15_VISIBLE_DEFAULT");
        assert!(
            shapes.contains("SPECIALISTS FOR NEW RUNS"),
            "TE15_FIX_RUN_WORDS"
        );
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
        app.load_settings_sheet();
        assert_eq!(
            app.settings_sheet.as_ref().unwrap().specialist_status,
            SpecialistStatus::Set(specific)
        );
        assert_eq!(std::fs::read(temp.path("director.json")).unwrap(), before);
        in1_shutdown(&mut app);
        crate::ja1_attachment::SCHEDULER_SETTINGS.with(|folder| *folder.borrow_mut() = None);
    }

    fn director_choice(connector: &str) -> ProviderSelectionRecord {
        director_choices()
            .into_iter()
            .find(|d| d.connector == connector)
            .unwrap()
    }

    fn signed_in_codex(version: &str) -> HarnessInfo {
        HarnessInfo {
            id: kinewright_core::HarnessId::new("codex"),
            executable: "fixture".into(),
            version: Some(version.to_owned()),
            authentication: kinewright_core::AuthenticationStatus::Authenticated,
            subscription_tier: None,
        }
    }

    fn sheet_frame(
        app: &mut KinewrightApp,
        ctx: &egui::Context,
        screen: egui::Rect,
        events: Vec<egui::Event>,
    ) -> egui::FullOutput {
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(ctx.input(|i| i.time) + 0.05),
                events,
                ..Default::default()
            },
            |ui| app.show_settings_dialog(ui.ctx()),
        )
    }

    fn click_sheet(
        app: &mut KinewrightApp,
        ctx: &egui::Context,
        screen: egui::Rect,
        pos: egui::Pos2,
    ) {
        sheet_frame(app, ctx, screen, vec![egui::Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            sheet_frame(
                app,
                ctx,
                screen,
                vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
        }
    }

    fn scroll_sheet(
        app: &mut KinewrightApp,
        ctx: &egui::Context,
        screen: egui::Rect,
        version: &str,
        specialist: &str,
    ) -> (egui::Pos2, egui::Pos2) {
        for _ in 0..4 {
            sheet_frame(
                app,
                ctx,
                screen,
                vec![egui::Event::PointerMoved(screen.center())],
            );
        }
        let layer = ctx.layer_id_at(screen.center()).unwrap();
        let sheet = ctx.memory(|mem| mem.area_rect(layer.id)).unwrap();
        assert!(
            screen.contains_rect(sheet),
            "Settings {sheet:?} exceeds {screen:?}"
        );
        let mut seen = std::collections::HashMap::new();
        let mut output = sheet_frame(app, ctx, screen, vec![]);
        for step in 0..24 {
            let mut title = false;
            for clipped in &output.shapes {
                if let egui::Shape::Text(text) = &clipped.shape {
                    assert!(!text.galley.elided, "truncated {}", text.galley.text());
                    let rect = text.galley.rect.translate(text.pos.to_vec2());
                    let clip = clipped.clip_rect.intersect(screen).expand(1.0);
                    assert!(
                        rect.left() >= clip.left() && rect.right() <= clip.right(),
                        "{} clipped horizontally: {rect:?} in {clip:?}",
                        text.galley.text()
                    );
                    if clip.contains_rect(rect) {
                        title |= text.galley.text() == "Settings";
                        seen.insert(text.galley.text().to_owned(), rect);
                    }
                }
            }
            assert!(title, "Settings title scrolled away at {screen:?}");
            if step == 0 {
                let check = seen
                    .get("Check again")
                    .unwrap_or_else(|| panic!("cannot reach Check again at {screen:?}"));
                click_sheet(app, ctx, screen, check.center());
                assert!(
                    app.harness_probes
                        .take()
                        .unwrap()
                        .checking(AgentHarnessChoice::ClaudeCode)
                );
            }
            output = sheet_frame(
                app,
                ctx,
                screen,
                vec![egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, -120.0),
                    phase: egui::TouchPhase::Move,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
        }
        for name in [
            "DIRECTOR",
            "SPECIALISTS FOR NEW RUNS",
            specialist,
            "INVESTIGATOR",
            "Tokens",
            "SPEECH MODEL",
            "PROVIDERS",
            version,
            "Copilot",
        ] {
            assert!(seen.contains_key(name), "cannot reach {name} at {screen:?}");
        }
        let knob = output
            .shapes
            .iter()
            .find_map(|clipped| match &clipped.shape {
                egui::Shape::Circle(circle)
                    if seen["Copilot"].y_range().contains(circle.center.y)
                        && clipped.clip_rect.intersect(screen).contains(circle.center) =>
                {
                    Some(circle.center)
                }
                _ => None,
            })
            .expect("last provider switch");
        let close = egui::pos2(
            sheet.right() - space::FOUR - size::ICON_MD / 2.0,
            seen["Settings"].center().y,
        );
        (knob, close)
    }

    #[test]
    fn settings_sheet_keeps_the_title_and_scrolls_to_the_last_switch() {
        if !te15_catalog_child(
            "settings_ui::tests::settings_sheet_keeps_the_title_and_scrolls_to_the_last_switch",
        ) {
            return;
        }
        let (mut app, _engine) = in1_harness(kinewright_core::Document::default());
        write_director_setting(director_folder().as_deref(), &director_choice("claude")).unwrap();
        let version = "1.0.0-dev".repeat(10);
        app.harness[AgentHarnessChoice::Codex.index()].detection =
            Detection::Found(signed_in_codex(&version));
        let specialist = specialist_choices()
            .into_iter()
            .max_by_key(|s| specialist_label(s).len())
            .unwrap();
        let label = specialist_label(&specialist);
        app.choose_specialist(&SpecialistChoice::Specific(specialist));
        for size in [
            egui::vec2(1280.0, 720.0),
            egui::vec2(980.0, 700.0),
            egui::vec2(360.0, 480.0),
        ] {
            app.open_settings();
            let ctx = egui::Context::default();
            theme::install(&ctx);
            egui_extras::install_image_loaders(&ctx);
            app.harness_probes = Some(HarnessProbes::with_detector(&ctx, |_| None).unwrap());
            let desktop = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1440.0, 900.0));
            for _ in 0..3 {
                sheet_frame(&mut app, &ctx, desktop, vec![]);
            }
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
            let (knob, close) = scroll_sheet(&mut app, &ctx, screen, &version, &label);
            for pos in [knob, close] {
                click_sheet(&mut app, &ctx, screen, pos);
            }
            assert!(!provider_enabled(&ctx, AgentHarnessChoice::Copilot));
            assert!(app.settings_sheet.is_none(), "close at {size:?}");
        }
        in1_shutdown(&mut app);
    }

    #[test]
    fn settings_refreshes_once_per_opening_without_live_probes() {
        if !te15_catalog_child(
            "settings_ui::tests::settings_refreshes_once_per_opening_without_live_probes",
        ) {
            return;
        }
        let ctx = egui::Context::default();
        let (mut first, _engine) = in1_harness(kinewright_core::Document::default());
        first.open_settings();
        first.choose_director(&director_choices()[0]);
        first.check_director_readiness();
        assert!(first.harness_probes.is_none());

        let make_probes = || {
            HarnessProbes::with_detector(&ctx, |choice| {
                Some(HarnessInfo {
                    id: kinewright_core::HarnessId::new(choice.key()),
                    executable: "fixture".into(),
                    version: Some(format!("{:?}", std::thread::current().id())),
                    authentication: kinewright_core::AuthenticationStatus::Unknown,
                    subscription_tier: None,
                })
            })
            .unwrap()
        };
        let (mut second, _other_engine) = in1_harness(kinewright_core::Document::default());
        first.settings_sheet = None;
        first.harness_probes = Some(make_probes());
        second.harness_probes = Some(make_probes());
        first.open_settings();
        first.open_settings();
        first.check_director_readiness();
        first.check_director_readiness();
        second.open_settings();
        first.settings_sheet = None;
        first.open_settings();
        second.open_settings();
        let ui_thread = format!("{:?}", std::thread::current().id());
        for (app, openings) in [(&mut first, 2), (&mut second, 1)] {
            let updates = app.harness_probes.take().unwrap().updates;
            let detected: Vec<_> = updates
                .into_iter()
                .map(|update| {
                    let (choice, manual, info) = match update {
                        HarnessUpdate::Detected(choice, Ok(info)) => (choice, false, info),
                        HarnessUpdate::Checked(choice, Ok(info)) => (choice, true, info),
                        _ => panic!("unexpected result from Settings"),
                    };
                    assert_ne!(info.unwrap().version.unwrap(), ui_thread);
                    (choice, manual)
                })
                .collect();
            let mut expected = AgentHarnessChoice::ALL
                .map(|choice| (choice, false))
                .repeat(openings);
            if openings == 2 {
                expected.insert(
                    AgentHarnessChoice::ALL.len(),
                    (director_harness(&director_choices()[0]).unwrap(), true),
                );
            }
            assert_eq!(detected, expected);
            in1_shutdown(app);
        }
    }

    #[test]
    fn manual_checks_survive_a_switch_a_failed_check_and_rapid_reopens() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let ctx = egui::Context::default();
        let (entered, waiting) = crossbeam_channel::bounded(1);
        let (resume, latch) = crossbeam_channel::bounded(1);
        let calls = AtomicUsize::new(0);
        let mut probes = HarnessProbes::with_detector(&ctx, move |_| {
            match calls.fetch_add(1, Ordering::Relaxed) {
                0 => {
                    entered.send(()).unwrap();
                    latch.recv().unwrap();
                    panic!("fixture failed to detect the first provider");
                }
                2 => {
                    entered.send(()).unwrap();
                    latch.recv().unwrap();
                }
                _ => {}
            }
            None
        })
        .unwrap();
        let [first, second, ..] = AgentHarnessChoice::ALL;
        let wait = || {
            waiting
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
        };
        assert!(probes.check_director(first));
        wait();
        assert!(probes.check_director(second));
        assert!(probes.check_director(first));
        for _ in 0..6 {
            probes.refresh_detection();
        }
        assert!(probes.checking(first) && probes.checking(second));
        resume.send(()).unwrap();
        wait();
        let ready: Vec<_> = probes.drain().collect();
        assert!(matches!(ready.as_slice(), [
            HarnessUpdate::Checked(a, Err(())), HarnessUpdate::Checked(b, Ok(_))
        ] if *a == first && *b == second));
        assert!(!probes.checking(first) && !probes.checking(second));
        assert!(probes.check_director(first));
        resume.send(()).unwrap();
        let mut rest = probes.updates.clone().into_iter();
        drop(probes);
        for choice in AgentHarnessChoice::ALL {
            assert!(matches!(rest.next(), Some(HarnessUpdate::Detected(c,Ok(_))) if c == choice));
        }
        assert!(matches!(rest.next(), Some(HarnessUpdate::Checked(c,Ok(_))) if c == first));
        assert!(rest.next().is_none());
    }

    fn poll_until(
        app: &mut KinewrightApp,
        ctx: &egui::Context,
        done: impl Fn(&KinewrightApp) -> bool,
    ) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            app.poll_background(ctx);
            if done(app) {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "Studio missed the detection result"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    fn sheet_labels(
        app: &mut KinewrightApp,
        ctx: &egui::Context,
    ) -> std::collections::HashSet<String> {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(980.0, 600.0));
        sheet_frame(app, ctx, screen, vec![]);
        sheet_frame(app, ctx, screen, vec![])
            .shapes
            .into_iter()
            .filter_map(|item| match item.shape {
                egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn settings_deliver_detection_while_studio_is_showing() {
        if !te15_catalog_child(
            "settings_ui::tests::settings_deliver_detection_while_studio_is_showing",
        ) {
            return;
        }
        let ctx = egui::Context::default();
        theme::install(&ctx);
        egui_extras::install_image_loaders(&ctx);
        let (mut app, _engine) = in1_harness(kinewright_core::Document::default());
        app.focused_mut().studio.mode = crate::studio::Mode::Studio;
        let (wake, repaint) = crossbeam_channel::unbounded();
        ctx.set_request_repaint_callback(move |_| {
            let _ = wake.send(());
        });
        app.harness_probes = Some(
            HarnessProbes::with_detector(&ctx, |choice| {
                assert_ne!(
                    choice,
                    AgentHarnessChoice::Codex,
                    "fixture detection failed"
                );
                None
            })
            .unwrap(),
        );
        app.open_settings();
        repaint
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("provider detection should wake the window");
        poll_until(&mut app, &ctx, KinewrightApp::harness_detection_finished);
        app.choose_director(&director_choice("codex"));
        let failed = sheet_labels(&mut app, &ctx);
        assert!(failed.contains(CHECK_FAILED), "{failed:?}");
        assert!(!failed.contains("No providers detected"));
        assert!(!failed.contains("Install"));
        app.choose_director(&director_choice("claude"));
        let other = sheet_labels(&mut app, &ctx);
        assert!(other.contains("Install") && other.contains("Check again"));
        assert!(!other.contains(CHECK_FAILED));
        in1_shutdown(&mut app);
    }

    #[test]
    fn check_again_requires_a_director_and_absence_requires_a_result() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        if !te15_catalog_child(
            "settings_ui::tests::check_again_requires_a_director_and_absence_requires_a_result",
        ) {
            return;
        }
        let (mut app, _engine) = in1_harness(kinewright_core::Document::default());
        let ctx = egui::Context::default();
        theme::install(&ctx);
        egui_extras::install_image_loaders(&ctx);
        app.open_settings();
        let initial = sheet_labels(&mut app, &ctx);
        assert!(!initial.contains("Check again") && !initial.contains("No providers detected"));

        let choice = AgentHarnessChoice::Codex;
        set_provider_enabled(&ctx, choice, false);
        let calls = AtomicUsize::new(0);
        app.harness_probes = Some(
            HarnessProbes::with_detector(&ctx, move |provider| {
                if provider == choice {
                    match calls.fetch_add(1, Ordering::Relaxed) {
                        0 | 3 => return Some(signed_in_codex("1.2.3")),
                        1 => panic!("fixture sign-in failed"),
                        _ => {}
                    }
                }
                None
            })
            .unwrap(),
        );
        let check = |app: &mut KinewrightApp| {
            app.check_director_readiness();
            poll_until(app, &ctx, |app| {
                !app.harness_probes.as_ref().unwrap().checking(choice)
            });
        };
        let mut director = director_choice("codex");
        app.choose_director(&director);
        check(&mut app);
        assert!(sheet_labels(&mut app, &ctx).contains("Signed in locally"));
        director.model = "unavailable-model".into();
        app.choose_director(&director);
        app.choose_specialist(&SpecialistChoice::Specific(director));
        let sheet = app.settings_sheet.as_ref().unwrap();
        let write_error = sheet.error.clone().unwrap();
        let specialist_error = sheet.specialist_error.clone().unwrap();
        check(&mut app);
        let failed = sheet_labels(&mut app, &ctx);
        assert!(failed.contains(CHECK_FAILED), "{failed:?}");
        assert!(!failed.contains("Signed in locally"));
        assert!(
            failed.contains(&write_error) && failed.contains(&specialist_error),
            "{failed:?}"
        );
        assert_eq!(
            app.harness[choice.index()].info(),
            Some(&signed_in_codex("1.2.3"))
        );
        app.harness_probes.as_ref().unwrap().refresh_detection();
        poll_until(&mut app, &ctx, KinewrightApp::harness_detection_finished);
        let recovered = sheet_labels(&mut app, &ctx);
        assert!(recovered.contains("Check again") && recovered.contains("No providers detected"));
        assert!(!recovered.contains(CHECK_FAILED));
        assert!(recovered.contains(&write_error) && recovered.contains(&specialist_error));
        check(&mut app);
        assert!(sheet_labels(&mut app, &ctx).contains("Signed in locally"));
        assert!(!provider_enabled(&ctx, choice));
        in1_shutdown(&mut app);
    }
}
