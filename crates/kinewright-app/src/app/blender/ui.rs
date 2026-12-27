use eframe::egui;
use kinewright_core::{BlenderScene, LegacyMediaIdentity};
use kinewright_project::blender::{
    self, Engine, Installation, Progress, RenderSettings, SceneInfo,
};

use super::{Access, Action, KinewrightApp, Render, Setup, Stage, Start};
use crate::{
    mixer_ui::record_strip_rect,
    theme::{self, color, space},
};

#[derive(PartialEq, Eq)]
pub(super) enum Scripts {
    Ask,
    Off,
    Allowed,
}

impl Scripts {
    fn controls(&mut self, ui: &mut egui::Ui) -> Option<bool> {
        match self {
            Self::Ask => {
                ui.label("Run scripts in the sandbox for this project?");
                ui.horizontal_wrapped(|ui| {
                    if button(ui, "Allow scripts") {
                        Some(true)
                    } else if button(ui, "Render without them") {
                        Some(false)
                    } else {
                        None
                    }
                })
                .inner
            }
            Self::Off => {
                if button(ui, "Allow scripts…") {
                    *self = Self::Ask;
                }
                None
            }
            Self::Allowed => button(ui, "Disable scripts").then_some(false),
        }
    }
}

pub(super) struct Panel {
    pub scene: BlenderScene,
    info: SceneInfo,
    settings: RenderSettings,
    pub scripts: Scripts,
    pub blocked: bool,
    pub preview: Option<egui::TextureHandle>,
    pub cached: bool,
}

fn button(ui: &mut egui::Ui, name: &'static str) -> bool {
    let response = ui.button(name);
    record_strip_rect(name, response.rect);
    response.clicked()
}

impl Panel {
    pub fn new(
        scene: BlenderScene,
        info: SceneInfo,
        previous: Option<&RenderSettings>,
        scripts: Scripts,
    ) -> Result<Self, String> {
        if !info.unpacked.is_empty() {
            return Err(format!(
                "Use Pack Resources in Blender.\n{}",
                info.unpacked.join("\n")
            ));
        }
        let camera = previous.map(|s| &s.camera).filter(|name| !name.is_empty());
        if let Some(name) = camera
            && !info.cameras.contains(name)
        {
            return Err(format!("Missing camera “{name}”."));
        }
        let mut settings = previous.cloned().unwrap_or_else(|| RenderSettings {
            camera: String::new(),
            start: info.start,
            end: info.end,
            width: info.width,
            height: info.height,
            engine: if info.engine == "cycles" {
                Engine::CyclesCpu
            } else {
                Engine::Eevee
            },
            samples: info.samples,
        });
        settings.camera = camera
            .or(info.camera.as_ref())
            .or(info.cameras.first())
            .cloned()
            .unwrap_or_default();
        settings.start = settings.start.clamp(info.start, info.end);
        settings.end = settings.end.clamp(settings.start, info.end);
        Ok(Self {
            scene,
            settings,
            blocked: info.blocked && scripts != Scripts::Allowed,
            scripts,
            info,
            preview: None,
            cached: false,
        })
    }

    fn controls(&mut self, ui: &mut egui::Ui) {
        let s = &mut self.settings;
        let before = s.clone();
        egui::Grid::new("blender settings")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label("Camera");
                let menu = egui::ComboBox::from_id_salt("camera")
                    .selected_text(&s.camera)
                    .show_ui(ui, |ui| {
                        for camera in &self.info.cameras {
                            let response =
                                ui.selectable_value(&mut s.camera, camera.clone(), camera);
                            record_strip_rect("Blender camera", response.rect);
                        }
                    });
                record_strip_rect("Camera", menu.response.rect);
                ui.end_row();
                ui.label("Frames");
                ui.horizontal(|ui| {
                    let first =
                        ui.add(egui::DragValue::new(&mut s.start).range(self.info.start..=s.end));
                    record_strip_rect("First frame", first.rect);
                    ui.label("to");
                    let last =
                        ui.add(egui::DragValue::new(&mut s.end).range(s.start..=self.info.end));
                    record_strip_rect("Last frame", last.rect);
                });
                ui.end_row();
                ui.label("Engine");
                ui.horizontal_wrapped(|ui| {
                    for (engine, label) in [
                        (Engine::Eevee, "EEVEE"),
                        (Engine::CyclesCpu, "Cycles CPU"),
                        (Engine::CyclesGpu, "Cycles GPU"),
                    ] {
                        let response = ui.selectable_value(&mut s.engine, engine, label);
                        record_strip_rect(label, response.rect);
                    }
                });
                ui.end_row();
                ui.label("Samples");
                let samples = ui.add(
                    egui::DragValue::new(&mut s.samples)
                        .range(1..=4096)
                        .clamp_existing_to_range(false),
                );
                record_strip_rect("Samples", samples.rect);
                ui.end_row();
                ui.label("Size");
                ui.horizontal(|ui| {
                    let width = ui.add(
                        egui::DragValue::new(&mut s.width)
                            .range(1..=8192)
                            .clamp_existing_to_range(false),
                    );
                    record_strip_rect("Blender width", width.rect);
                    ui.label("×");
                    let height = ui.add(
                        egui::DragValue::new(&mut s.height)
                            .range(1..=8192)
                            .clamp_existing_to_range(false),
                    );
                    record_strip_rect("Blender height", height.rect);
                });
                ui.end_row();
            });
        if *s != before {
            self.preview = None;
            self.cached = false;
        }
    }

    fn show(&mut self, ui: &mut egui::Ui) -> Option<Action> {
        ui.strong(&self.scene.title);
        if self.info.cameras.is_empty() {
            ui.colored_label(color::STATUS_DANGER, "No cameras in the scene.");
            return None;
        }
        self.controls(ui);
        if self.blocked {
            ui.colored_label(color::STATUS_WARNING, "Scripts blocked");
        }
        if let Some(allow) = self.scripts.controls(ui) {
            return Some(Action::Scripts(Some(self.scene.clone()), allow));
        }
        if self.scripts == Scripts::Ask {
            return None;
        }
        if let Some(image) = &self.preview {
            ui.add(egui::Image::new(image).max_size(egui::vec2(ui.available_width(), 250.0)));
        }
        if self.cached {
            ui.label("Using cached render");
        }
        let mut test = self.settings.clone();
        test.end = test.start;
        let render = self.settings.validate(&self.info);
        if let Err(reason) = &render {
            ui.colored_label(color::STATUS_DANGER, reason);
        }
        ui.horizontal(|ui| {
            let purpose = if ui
                .add_enabled_ui(test.validate(&self.info).is_ok(), |ui| {
                    button(ui, "Test frame")
                })
                .inner
            {
                Render::Test
            } else {
                ui.add_enabled_ui(render.is_ok(), |ui| {
                    if button(ui, "Render") {
                        Some(Render::Normal)
                    } else if button(ui, "Re-render") {
                        Some(Render::Fresh)
                    } else {
                        None
                    }
                })
                .inner?
            };
            let settings = if purpose == Render::Test {
                test
            } else {
                self.settings.clone()
            };
            Some(Action::Render(
                self.scene.clone(),
                settings,
                purpose,
                self.scripts == Scripts::Allowed,
            ))
        })
        .inner
    }
}

fn setup(
    ui: &mut egui::Ui,
    installation: &Result<Installation, String>,
    choose: impl FnOnce() -> Option<std::path::PathBuf>,
) -> Option<Start> {
    match installation {
        Ok(found) => {
            ui.label(format!(
                "Blender {} · {}",
                found.version.version, found.version.build
            ));
            ui.label(found.path.display().to_string());
            if button(ui, "Use this Blender") {
                return Some(Start::Approve(found.clone()));
            }
        }
        Err(error) => {
            ui.colored_label(color::STATUS_DANGER, error);
        }
    }
    if button(ui, "Choose Blender…") {
        return choose().map(|path| Start::Discover(Some(path)));
    }
    None
}

fn progress(ui: &mut egui::Ui, active: Option<Progress>) -> bool {
    ui.ctx()
        .request_repaint_after(std::time::Duration::from_millis(100));
    ui.horizontal(|ui| {
        if let Some(Progress {
            completed, total, ..
        }) = active.filter(|p| p.total > 0)
        {
            let fraction = f64::from(completed) / f64::from(total);
            #[allow(clippy::cast_possible_truncation)]
            ui.add(
                egui::ProgressBar::new(fraction as f32)
                    .desired_width(250.0)
                    .text(format!("{completed} / {total}")),
            );
        } else {
            ui.spinner();
        }
        ui.push_id(active.map(|job| job.id), |ui| button(ui, "Cancel"))
            .inner
    })
    .inner
}

impl KinewrightApp {
    pub(crate) fn blender_setup_button(&mut self, ui: &mut egui::Ui) {
        let session = self.focused();
        if session.studio.mode == crate::studio::Mode::Editor
            && Access::capture(session).is_ok()
            && ui
                .add_enabled_ui(session.blender.pending.is_none(), |ui| {
                    button(ui, "Set up Blender…")
                })
                .inner
        {
            self.start_blender(Action::Setup(Setup::Manual));
        }
    }

    pub(crate) fn blender_cards(&mut self, ui: &mut egui::Ui) {
        if self.focused().document.blender_scenes.is_empty() {
            return;
        }
        let access = Access::capture(self.focused());
        if let Ok(owner) = &access {
            self.check_blender_sources(ui.ctx(), owner.clone());
        }
        let session = self.focused();
        let mut action = None;
        for scene in &session.document.blender_scenes {
            ui.push_id(("blender", scene.id), |ui| {
                theme::card_frame(false).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.strong(&scene.title);
                    if let Err(reason) = &access {
                        ui.colored_label(color::STATUS_DANGER, reason);
                        return;
                    }
                    ui.add_enabled_ui(session.blender.pending.is_none(), |ui| {
                        if button(ui, "Blender…") {
                            action = Some(Action::Inspect(scene.clone()));
                        }
                        if session.blender.sources.newer.contains(scene) {
                            ui.horizontal_wrapped(|ui| {
                                ui.label("Newer file found");
                                if button(ui, "Update") {
                                    action = Some(Action::Update(scene.clone()));
                                }
                            });
                        }
                    });
                });
            });
            ui.add_space(space::ONE);
        }
        if let Some(action) = action {
            self.start_blender(action);
        }
    }

    pub(crate) fn show_blender(&mut self, ctx: &egui::Context) {
        self.show_blender_jobs(ctx, blender::cancel_job, || {
            rfd::FileDialog::new()
                .set_title("Choose Blender")
                .pick_file()
        });
    }

    pub(super) fn show_blender_jobs(
        &mut self,
        ctx: &egui::Context,
        cancel_job: impl FnOnce(LegacyMediaIdentity, u64) -> bool,
        choose: impl FnOnce() -> Option<std::path::PathBuf>,
    ) {
        let active = self.focused().blender_progress();
        let session = self.focused_mut();
        let workflow = &mut session.blender;
        if workflow.pending.is_none()
            && workflow.panel.is_none()
            && workflow.error.is_none()
            && active.is_none()
        {
            return;
        }
        let mut open = true;
        let mut action = None;
        let mut start = None;
        let mut cancel = false;
        let busy = matches!(
            workflow.pending.as_ref().map(|p| &p.stage),
            Some(Stage::Working(_))
        );
        let mut window = egui::Window::new("Blender").id(egui::Id::new(("blender", session.id)));
        if active.is_none()
            && workflow
                .pending
                .as_ref()
                .is_none_or(|p| p.stage.waiting_for_user())
        {
            window = window.open(&mut open);
        }
        window.collapsible(false).auto_sized().show(ctx, |ui| {
            ui.set_width(410.0_f32.min(ctx.content_rect().width() - 32.0));
            egui::ScrollArea::vertical()
                .max_height((ctx.content_rect().height() - 72.0).max(64.0))
                .show(ui, |ui| {
                    if let Some(reason) = &workflow.error {
                        ui.colored_label(color::STATUS_DANGER, reason);
                    }
                    if busy || active.is_some() {
                        cancel = progress(ui, active.map(|(_, p)| p));
                    } else if let Some(pending) = &mut workflow.pending {
                        match &mut pending.stage {
                            Stage::Setup(choice) => start = setup(ui, choice, choose),
                            Stage::Scripts(scripts) => {
                                if let Some(allow) = scripts.controls(ui) {
                                    pending.request.action = Action::Scripts(None, allow);
                                    start = Some(Start::Discover(None));
                                }
                            }
                            _ => {
                                ui.spinner();
                            }
                        }
                    } else if let Some(panel) = &mut workflow.panel {
                        action = panel.show(ui);
                        workflow.choices.insert(
                            (panel.scene.id, panel.scene.sha256.clone()),
                            panel.settings.clone(),
                        );
                    }
                });
        });
        if cancel {
            if let Some((id, job)) = active {
                cancel_job(id, job.id);
            }
            if let Some(Stage::Working(worker)) = workflow.pending.as_ref().map(|p| &p.stage) {
                worker.cancel();
            }
        }
        if !open {
            workflow.error = None;
            workflow.panel = None;
            if workflow
                .pending
                .as_ref()
                .is_some_and(|p| p.stage.waiting_for_user())
            {
                workflow.pending = None;
            }
        } else if let Some(start) = start
            && let Some(pending) = workflow.pending.take()
        {
            self.launch_blender(pending.request, start);
        } else if let Some(action) = action {
            self.start_blender(action);
        }
    }
}
