//! Blender scenes and renders for a saved local project.
//!
//! Every call to Blender goes through the sandboxed project service. An agent
//! cannot choose the program, approve it or allow scripts. It is only told
//! which of those a person still has to do.

use base64::Engine as _;
use kinewright_core::{
    AgentCancel, Analysis, AssetId, BlenderScene, BlenderSceneId, Command, Document, Event,
    LegacyMediaIdentity, MediaAsset, Operation, RgbaImage, TimelineRevision,
};
use kinewright_project::blender::{
    self, Engine, Inspected, Installation, Job, RenderSettings, Rendered, SceneInfo,
};
use rmcp::model::{CallToolResult, ContentBlock};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use std::path::{Path, PathBuf};

use super::{
    BASE64, BlenderSetup, KinewrightMcp, McpError, core_refusal_text, encode_png, error_structured,
    lut_revision_conflict, success_structured,
};

pub(super) const INSPECT: &str = "inspect_blender_scene";
pub(super) const STILL: &str = "render_blender_still";
pub(super) const CLIP: &str = "render_blender_clip";

/// What the project service says of a job a person stopped.
const CANCELLED: &str = "Blender cancelled.";

/// Unrelated edits may land while a finished clip is being added.
const ADD_ATTEMPTS: usize = 8;

pub(super) type Cancelled<'a> = &'a dyn Fn() -> bool;
pub(super) type Work<'a> = dyn FnMut(&dyn Worker) -> Result<(), String> + 'a;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct InspectArgs {
    /// A scene already in the project. Send this, `path` or `script`.
    #[serde(default)]
    scene: Option<BlenderSceneId>,
    /// A .blend file to copy into the project after confirmation.
    #[serde(default)]
    path: Option<PathBuf>,
    /// Blender Python that builds a new scene in the sandbox. The person must already have allowed scripts in this project.
    #[serde(default)]
    script: Option<String>,
    /// The revision from `get_timeline_state`. Needed with `path` or `script`.
    #[serde(default)]
    expected_revision: Option<TimelineRevision>,
}

#[derive(Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum RenderEngine {
    Eevee,
    CyclesCpu,
    CyclesGpu,
}

impl From<RenderEngine> for Engine {
    fn from(engine: RenderEngine) -> Self {
        match engine {
            RenderEngine::Eevee => Self::Eevee,
            RenderEngine::CyclesCpu => Self::CyclesCpu,
            RenderEngine::CyclesGpu => Self::CyclesGpu,
        }
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct StillArgs {
    /// The scene id from `inspect_blender_scene`.
    scene: BlenderSceneId,
    /// Exact camera name. Defaults to the scene's active camera.
    #[serde(default)]
    camera: Option<String>,
    /// Blender frame. Defaults to the first.
    #[serde(default)]
    frame: Option<i32>,
    /// Send with `height`. Defaults to the scene's size.
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
    /// Defaults to the scene's engine, with Cycles on the CPU.
    #[serde(default)]
    engine: Option<RenderEngine>,
    #[serde(default)]
    samples: Option<u32>,
    /// Render again instead of returning the stored result.
    #[serde(default)]
    fresh: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ClipArgs {
    /// The scene id from `inspect_blender_scene`.
    scene: BlenderSceneId,
    /// Exact camera name. Defaults to the scene's active camera.
    #[serde(default)]
    camera: Option<String>,
    /// First Blender frame. Defaults to the scene's.
    #[serde(default)]
    start: Option<i32>,
    /// Last Blender frame, included. Defaults to the scene's.
    #[serde(default)]
    end: Option<i32>,
    /// Send with `height`. Defaults to the scene's size.
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
    /// Defaults to the scene's engine, with Cycles on the CPU.
    #[serde(default)]
    engine: Option<RenderEngine>,
    #[serde(default)]
    samples: Option<u32>,
    /// Render a new clip instead of returning the stored one.
    #[serde(default)]
    fresh: bool,
}

/// The settings a request names. The scene supplies the rest.
#[derive(Default)]
struct Look {
    camera: Option<String>,
    frames: Frames,
    size: (Option<u32>, Option<u32>),
    engine: Option<RenderEngine>,
    samples: Option<u32>,
}

#[derive(Clone, Copy)]
enum Frames {
    One(Option<i32>),
    Range(Option<i32>, Option<i32>),
}

impl Default for Frames {
    fn default() -> Self {
        Self::Range(None, None)
    }
}

impl Look {
    fn settings(self, info: &SceneInfo) -> Result<RenderSettings, (&'static str, String)> {
        let camera = match (self.camera, &info.camera, info.cameras.as_slice()) {
            (Some(camera), ..) => camera,
            (None, Some(active), _) => active.clone(),
            (None, None, [only]) => only.clone(),
            (None, None, []) => return Err(("no_camera", "The scene has no camera.".into())),
            (None, None, _) => {
                return Err((
                    "camera_required",
                    "The scene has no active camera. Send one of its cameras.".into(),
                ));
            }
        };
        let (width, height) = match self.size {
            (Some(width), Some(height)) => (width, height),
            (None, None) => (info.width, info.height),
            _ => return Err(("invalid_render", "Send width and height together.".into())),
        };
        let (start, end) = match self.frames {
            Frames::One(frame) => {
                let frame = frame.unwrap_or(info.start);
                (frame, frame)
            }
            Frames::Range(start, end) => (start.unwrap_or(info.start), end.unwrap_or(info.end)),
        };
        let settings = RenderSettings {
            camera,
            start,
            end,
            width,
            height,
            engine: match self.engine {
                Some(engine) => engine.into(),
                None if info.engine == "eevee" => Engine::Eevee,
                None => Engine::CyclesCpu,
            },
            samples: self.samples.unwrap_or(info.samples),
        };
        settings
            .validate(info)
            .map_err(|reason| ("invalid_render", reason))?;
        Ok(settings)
    }
}

/// Why no work started in Blender, or why it stopped.
pub(super) enum Refusal {
    NotApproved,
    Failed(String),
}

/// The parts of the project service that leave this process.
pub(super) trait Service: Send + Sync {
    fn script_decision(&self, project: &Path) -> Option<bool>;
    fn scripts_allowed(&self, project: &Path) -> bool {
        self.script_decision(project) == Some(true)
    }
    /// Whether a person approved the installed Blender.
    fn approved(&self, cancelled: Cancelled) -> Result<(), Refusal>;
    /// Run `work` while holding the only Blender job.
    fn run(
        &self,
        project: &Path,
        analysis: &dyn Analysis,
        cancelled: Cancelled,
        work: &mut Work,
    ) -> Result<(), Refusal>;
    fn preview(&self, asset: &MediaAsset, analysis: &dyn Analysis) -> Result<RgbaImage, String>;
}

pub(super) trait Worker {
    fn import(
        &self,
        path: &Path,
        choose: &dyn Fn(&str) -> Option<BlenderSceneId>,
    ) -> Result<Option<Inspected>, String>;
    fn create(&self, script: &str, id: BlenderSceneId) -> Result<Inspected, String>;
    fn inspect(&self, scene: &BlenderScene) -> Result<SceneInfo, String>;
    fn render(
        &self,
        scene: &BlenderScene,
        settings: &RenderSettings,
        fresh: bool,
    ) -> Result<Rendered, String>;
}

impl Worker for Job<'_> {
    fn import(
        &self,
        path: &Path,
        choose: &dyn Fn(&str) -> Option<BlenderSceneId>,
    ) -> Result<Option<Inspected>, String> {
        Job::import_if(self, path, choose)
    }
    fn create(&self, script: &str, id: BlenderSceneId) -> Result<Inspected, String> {
        Job::create(self, script, id)
    }
    fn inspect(&self, scene: &BlenderScene) -> Result<SceneInfo, String> {
        Job::inspect(self, scene)
    }
    fn render(
        &self,
        scene: &BlenderScene,
        settings: &RenderSettings,
        fresh: bool,
    ) -> Result<Rendered, String> {
        Job::render(self, scene, settings, fresh)
    }
}

/// The Blender this person installed and approved.
pub(super) struct Local;

impl Local {
    fn installation(cancelled: Cancelled) -> Result<Installation, Refusal> {
        Installation::confirmed(cancelled)
            .map_err(Refusal::Failed)?
            .ok_or(Refusal::NotApproved)
    }
}

impl Service for Local {
    fn script_decision(&self, project: &Path) -> Option<bool> {
        blender::script_decision(project)
    }
    fn approved(&self, cancelled: Cancelled) -> Result<(), Refusal> {
        Self::installation(cancelled).map(drop)
    }
    fn run(
        &self,
        project: &Path,
        analysis: &dyn Analysis,
        cancelled: Cancelled,
        work: &mut Work,
    ) -> Result<(), Refusal> {
        let installation = Self::installation(cancelled)?;
        let job =
            Job::start(project, &installation, analysis, cancelled).map_err(Refusal::Failed)?;
        work(&job).map_err(Refusal::Failed)
    }
    fn preview(&self, asset: &MediaAsset, analysis: &dyn Analysis) -> Result<RgbaImage, String> {
        blender::preview(asset, analysis)
    }
}

/// The project and media grant one request started with. Work for it stops,
/// and nothing is published, once either changes or the caller cancels.
struct Held<'a> {
    server: &'a KinewrightMcp,
    tool: &'static str,
    project: PathBuf,
    identity: LegacyMediaIdentity,
    cancel: Option<AgentCancel>,
    requires_scripts: bool,
}

impl Held<'_> {
    fn stopped(&self) -> Option<CallToolResult> {
        self.stopped_at(self.server.project_path().as_ref())
    }

    /// `stopped` for a caller that already holds the saved path's lock.
    fn stopped_at(&self, saved: Option<&PathBuf>) -> Option<CallToolResult> {
        if self.cancel.as_ref().is_some_and(AgentCancel::is_cancelled) {
            return Some(rejected(
                self.tool,
                "cancelled",
                "The request was cancelled.",
            ));
        }
        if saved != Some(&self.project) {
            return Some(rejected(
                self.tool,
                "project_changed",
                "The saved project changed. Send the request again.",
            ));
        }
        if self.server.model_authority() != Some(self.identity) {
            return Some(unavailable(self.tool));
        }
        (self.requires_scripts && !self.server.blender.scripts_allowed(&self.project)).then(|| {
            rejected(
                self.tool,
                "scripts_not_allowed",
                "Blender scripts are disabled for this project.",
            )
        })
    }

    fn refuse(&self, refusal: Refusal) -> CallToolResult {
        // A cancelled job reports its own stop. Say why it was stopped.
        if let Some(stopped) = self.stopped() {
            return stopped;
        }
        if matches!(refusal, Refusal::NotApproved) {
            self.server
                .confirmations
                .request_blender_setup(&self.project, BlenderSetup::Installation);
        }
        match refusal {
            Refusal::NotApproved => rejected(
                self.tool,
                "blender_not_approved",
                "A person has to approve this Blender in Kinewright first.",
            ),
            // A person stopped it from the job list.
            Refusal::Failed(reason) if reason == CANCELLED => {
                rejected(self.tool, "cancelled", &reason)
            }
            Refusal::Failed(reason) => {
                rejected(self.tool, "blender_failed", &self.without_folder(reason))
            }
        }
    }

    /// A media error can name the stored file. The agent needs the reason only.
    fn without_folder(&self, reason: String) -> String {
        let resolved = self.project.canonicalize().ok();
        [resolved.as_deref(), Some(self.project.as_path())]
            .into_iter()
            .flatten()
            .filter_map(Path::parent)
            .filter(|folder| folder.components().count() > 1)
            .fold(reason, |reason, folder| {
                reason.replace(&*folder.to_string_lossy(), "…")
            })
    }

    fn run<T>(
        &self,
        mut work: impl FnMut(&dyn Worker) -> Result<Result<T, CallToolResult>, String>,
    ) -> Result<T, CallToolResult> {
        let mut done = None;
        self.server
            .blender
            .run(
                &self.project,
                self.server.analysis.as_ref(),
                &|| self.stopped().is_some(),
                &mut |worker| {
                    done = Some(work(worker)?);
                    Ok(())
                },
            )
            .map_err(|refusal| self.refuse(refusal))?;
        if let Some(stopped) = self.stopped() {
            return Err(stopped);
        }
        done.unwrap_or_else(|| Err(self.refuse(Refusal::Failed("Blender did not run.".into()))))
    }
}

/// Where a scene the project does not have yet comes from.
enum Source<'a> {
    File(&'a Path),
    Script(&'a str),
}

impl KinewrightMcp {
    /// The same authority as `import_model`, which a local chat branch has and
    /// a hosted, task or investigator session does not.
    fn hold(&self, tool: &'static str) -> Result<Held<'_>, CallToolResult> {
        let Some(identity) = self.model_authority() else {
            return Err(unavailable(tool));
        };
        let Some(project) = self.project_path() else {
            return Err(rejected(
                tool,
                "project_not_saved",
                "Save the project before using Blender.",
            ));
        };
        Ok(Held {
            server: self,
            tool,
            project,
            identity,
            cancel: AgentCancel::current(),
            requires_scripts: false,
        })
    }

    pub(super) fn inspect_blender_scene(
        &self,
        args: &InspectArgs,
    ) -> Result<CallToolResult, McpError> {
        let (scene, source) = match (args.scene, &args.path, &args.script) {
            (Some(id), None, None) => (Some(id), None),
            (None, Some(path), None) => (None, Some(Source::File(path))),
            (None, None, Some(script)) => (None, Some(Source::Script(script))),
            _ => (None, None),
        };
        let held = match self.hold(INSPECT) {
            Ok(held) => held,
            Err(refusal) => return Ok(refusal),
        };
        let answer = match (scene, source) {
            (Some(id), _) => self.inspect_stored(&held, id)?,
            (_, Some(source)) => self.add_scene(held, &source, args.expected_revision)?,
            _ => Err(rejected(
                INSPECT,
                "invalid_source",
                "Send one of scene, path or script.",
            )),
        };
        Ok(answer.unwrap_or_else(|refusal| refusal))
    }

    fn inspect_stored(
        &self,
        held: &Held,
        id: BlenderSceneId,
    ) -> Result<Result<CallToolResult, CallToolResult>, McpError> {
        let (_, document) = self.snapshot()?;
        let Some(scene) = stored(&document, id) else {
            return Ok(Err(unknown_scene(INSPECT, id)));
        };
        let info = match held.run(|worker| worker.inspect(scene).map(Ok)) {
            Ok(info) => info,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let (revision, document) = self.snapshot()?;
        if let Some(refusal) = changed(INSPECT, &document, scene) {
            return Ok(Err(refusal));
        }
        Ok(Ok(self.inspected(held, scene, &info, revision, None)))
    }

    /// Copy in a file a person confirms, or build a scene where they already
    /// allowed scripts. One undoable edit registers it.
    fn add_scene(
        &self,
        mut held: Held,
        source: &Source,
        expected: Option<TimelineRevision>,
    ) -> Result<Result<CallToolResult, CallToolResult>, McpError> {
        let Some(expected) = expected else {
            return Ok(Err(rejected(
                INSPECT,
                "revision_required",
                "Send expected_revision with path or script.",
            )));
        };
        let (revision, document) = self.snapshot()?;
        if revision != expected {
            return Ok(Err(lut_revision_conflict(INSPECT, expected, revision)));
        }
        let full = || {
            rejected(
                INSPECT,
                "too_many_blender_scenes",
                "The project cannot hold another Blender scene.",
            )
        };
        let id = next_scene_id(&document);
        if id.is_none() && matches!(source, Source::Script(_)) {
            return Ok(Err(full()));
        }
        if let Err(refusal) = self.permit(&held, source) {
            return Ok(Err(refusal));
        }
        held.requires_scripts = matches!(source, Source::Script(_));
        // A person may have edited while they were being asked.
        let (revision, _) = self.snapshot()?;
        if revision != expected {
            return Ok(Err(lut_revision_conflict(INSPECT, expected, revision)));
        }
        let read = held.run(|worker| match source {
            Source::File(path) => {
                let choose = |digest: &str| {
                    id.or_else(|| {
                        document
                            .blender_scenes
                            .iter()
                            .find(|s| s.sha256 == digest)
                            .map(|s| s.id)
                    })
                };
                Ok(worker.import(path, &choose)?.ok_or_else(full))
            }
            Source::Script(script) => match id {
                Some(id) => worker.create(script, id).map(Ok),
                None => Ok(Err(full())),
            },
        });
        let Inspected { scene, info } = match read {
            Ok(read) => read,
            Err(refusal) => return Ok(Err(refusal)),
        };
        // Save As cannot move the project until the scene is registered.
        let saved = self
            .project_path
            .read()
            .map_err(|_| McpError::internal_error("Project path unavailable", None))?;
        if let Some(stopped) = held.stopped_at(saved.as_ref()) {
            return Ok(Err(stopped));
        }
        let (revision, document) = self.snapshot()?;
        if revision != expected {
            return Ok(Err(lut_revision_conflict(INSPECT, expected, revision)));
        }
        let same = document
            .blender_scenes
            .iter()
            .find(|entry| entry.sha256 == scene.sha256);
        let (scene, revision, reused) = if let Some(same) = same {
            (same.clone(), revision, true)
        } else if id.is_none() {
            return Ok(Err(full()));
        } else {
            let edit = Operation::SetBlenderScene {
                scene: scene.clone(),
                previous_sha256: None,
            };
            match self.apply_asset_batch(INSPECT, expected, &[edit])? {
                Ok(revision) => (scene, revision, false),
                Err(refusal) => return Ok(Err(refusal)),
            }
        };
        drop(saved);
        Ok(Ok(self.inspected(
            &held,
            &scene,
            &info,
            revision,
            Some(reused),
        )))
    }

    /// Ask about a file. A script needs the answer a person already gave.
    fn permit(&self, held: &Held, source: &Source) -> Result<(), CallToolResult> {
        let refuse = |code, message| Err(rejected(INSPECT, code, message));
        match source {
            Source::Script(script) if script.trim().is_empty() => {
                refuse("invalid_source", "The script is empty.")
            }
            Source::Script(_) => {
                let decision = self.blender.script_decision(&held.project);
                if decision == Some(true) {
                    return Ok(());
                }
                if let Some(stopped) = held.stopped() {
                    return Err(stopped);
                }
                // A recorded refusal needs no new prompt and must not displace
                // an installation choice already waiting in the editor.
                if decision.is_none() {
                    self.confirmations
                        .request_blender_setup(&held.project, BlenderSetup::Scripts);
                }
                refuse(
                    "scripts_not_allowed",
                    "A person has to allow scripts in this project's Blender settings first.",
                )
            }
            Source::File(path) => {
                if !path
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("blend"))
                {
                    return refuse("invalid_source", "Choose a .blend file.");
                }
                // Never ask about a file that could not be opened afterwards.
                self.blender
                    .approved(&|| held.stopped().is_some())
                    .map_err(|refusal| held.refuse(refusal))?;
                let question = format!(
                    "Import “{}” and copy it into the assets for “{}”?",
                    path.display().to_string().escape_debug(),
                    held.project.display().to_string().escape_debug()
                );
                self.confirmations
                    .confirm(INSPECT, question)
                    .map_err(|reason| rejected(INSPECT, "import_refused", &reason))?;
                held.stopped().map_or(Ok(()), Err)
            }
        }
    }

    fn inspected(
        &self,
        held: &Held,
        scene: &BlenderScene,
        info: &SceneInfo,
        revision: TimelineRevision,
        reused: Option<bool>,
    ) -> CallToolResult {
        // The answer says up front whether the scene's own settings render.
        let (defaults, problem) = match Look::default().settings(info) {
            Ok(settings) => (Some(settings), None),
            Err((_, reason)) => (None, Some(reason)),
        };
        let mut text = format!(
            "blender_scene={} {:?} frames={}..={} {}x{} cameras={} timeline_revision={revision}",
            scene.id,
            scene.title,
            info.start,
            info.end,
            info.width,
            info.height,
            info.cameras.len()
        );
        if let Some(problem) = &problem {
            text.push_str("\nWith the scene's own settings: ");
            text.push_str(problem);
        }
        success_structured(
            text,
            json!({
                "timeline_revision":revision,
                "blender_scene":{
                    "id":scene.id, "title":scene.title, "sha256":scene.sha256,
                    "byte_len":scene.byte_len,
                },
                "info":info,
                "clip_defaults":defaults,
                "problem":problem,
                "scripts_allowed":self.blender.scripts_allowed(&held.project),
                "reused_existing_scene":reused.unwrap_or(false),
                "applied":reused == Some(false),
                "next":"Check one frame with render_blender_still, then call render_blender_clip.",
            }),
        )
    }

    pub(super) fn render_blender_still(&self, args: StillArgs) -> Result<CallToolResult, McpError> {
        let look = Look {
            camera: args.camera,
            frames: Frames::One(args.frame),
            size: (args.width, args.height),
            engine: args.engine,
            samples: args.samples,
        };
        let (held, scene, settings, rendered) =
            match self.blender_render(STILL, args.scene, look, args.fresh)? {
                Ok(done) => done,
                Err(refusal) => return Ok(refusal),
            };
        let image = match self
            .blender
            .preview(&rendered.asset, self.analysis.as_ref())
        {
            Ok(image) => image,
            Err(reason) => return Ok(held.refuse(Refusal::Failed(reason))),
        };
        let png = encode_png(&image)?;
        if let Some(stopped) = held.stopped() {
            return Ok(stopped);
        }
        let (revision, document) = self.snapshot()?;
        if let Some(refusal) = changed(STILL, &document, &scene) {
            return Ok(refusal);
        }
        let mut result = success_structured(
            format!(
                "Rendered frame {} of blender_scene={} through {:?} at {}x{}. Nothing was added to the project.{}",
                settings.start,
                scene.id,
                settings.camera,
                settings.width,
                settings.height,
                blocked_note(&rendered)
            ),
            json!({
                "timeline_revision":revision, "applied":false,
                "scene":scene.id, "settings":settings, "render":rendered.key,
                "cached":rendered.cached, "scripts_blocked":rendered.blocked,
                "peak_bytes":rendered.peak_bytes,
                "next":"If the frame looks right, call render_blender_clip with the same settings.",
            }),
        );
        result
            .content
            .push(ContentBlock::image(BASE64.encode(png), "image/png"));
        Ok(result)
    }

    pub(super) fn render_blender_clip(&self, args: ClipArgs) -> Result<CallToolResult, McpError> {
        let look = Look {
            camera: args.camera,
            frames: Frames::Range(args.start, args.end),
            size: (args.width, args.height),
            engine: args.engine,
            samples: args.samples,
        };
        let (held, scene, settings, rendered) =
            match self.blender_render(CLIP, args.scene, look, args.fresh)? {
                Ok(done) => done,
                Err(refusal) => return Ok(refusal),
            };
        let (asset, revision, added) = match self.add_render(&held, &scene, &rendered.asset)? {
            Ok(added) => added,
            Err(refusal) => return Ok(refusal),
        };
        Ok(success_structured(
            format!(
                "asset={} {:?} is {}, {} {} at {}x{}. timeline_revision={revision}{}",
                asset.id,
                asset.name,
                if added {
                    "in the bin"
                } else {
                    "already in the bin"
                },
                settings.count(),
                if settings.count() == 1 {
                    "frame"
                } else {
                    "frames"
                },
                settings.width,
                settings.height,
                blocked_note(&rendered)
            ),
            json!({
                "timeline_revision":revision, "applied":added,
                "asset":{
                    "id":asset.id, "name":asset.name, "kind":asset.kind, "duration":asset.duration,
                    "fps":asset.fps, "resolution":asset.resolution,
                },
                "scene":scene.id, "settings":settings, "render":rendered.key,
                "cached":rendered.cached, "scripts_blocked":rendered.blocked,
                "peak_bytes":rendered.peak_bytes,
                "next":"The clip is not on the timeline. Place asset.id through prepare_edit_plan.",
            }),
        ))
    }

    /// Render one stored scene. The job is over when this returns.
    #[allow(clippy::type_complexity, reason = "one tuple, read by two callers")]
    fn blender_render(
        &self,
        tool: &'static str,
        id: BlenderSceneId,
        look: Look,
        fresh: bool,
    ) -> Result<Result<(Held<'_>, BlenderScene, RenderSettings, Rendered), CallToolResult>, McpError>
    {
        let held = match self.hold(tool) {
            Ok(held) => held,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let (_, document) = self.snapshot()?;
        let Some(scene) = stored(&document, id).cloned() else {
            return Ok(Err(unknown_scene(tool, id)));
        };
        let mut look = Some(look);
        let rendered = held.run(|worker| {
            let info = worker.inspect(&scene)?;
            let settings = match look.take().unwrap_or_default().settings(&info) {
                Ok(settings) => settings,
                Err((code, message)) => {
                    return Ok(Err(error_structured(
                        format!("{tool} rejected: {message}"),
                        json!({
                            "code":code, "message":message, "applied":false,
                            "cameras":info.cameras, "start":info.start, "end":info.end,
                        }),
                    )));
                }
            };
            let rendered = worker.render(&scene, &settings, fresh)?;
            Ok(Ok((settings, rendered)))
        });
        Ok(rendered.map(|(settings, rendered)| (held, scene, settings, rendered)))
    }

    /// Put a finished clip in the bin once, at whatever revision the project
    /// has reached, as long as its scene has not changed.
    fn add_render(
        &self,
        held: &Held,
        scene: &BlenderScene,
        rendered: &MediaAsset,
    ) -> Result<Result<(MediaAsset, TimelineRevision, bool), CallToolResult>, McpError> {
        for _ in 0..ADD_ATTEMPTS {
            let saved = self
                .project_path
                .read()
                .map_err(|_| McpError::internal_error("Project path unavailable", None))?;
            if let Some(stopped) = held.stopped_at(saved.as_ref()) {
                return Ok(Err(stopped));
            }
            let (revision, document) = self.snapshot()?;
            if let Some(refusal) = changed(CLIP, &document, scene) {
                return Ok(Err(refusal));
            }
            if let Some(present) = document
                .media_pool
                .iter()
                .find(|asset| asset.path == rendered.path)
            {
                return Ok(Ok((present.clone(), revision, false)));
            }
            let Some(id) = asset_id(&document, rendered.id) else {
                return Ok(Err(rejected(
                    CLIP,
                    "asset_id_exhausted",
                    "The project cannot hold another asset.",
                )));
            };
            let asset = MediaAsset {
                id,
                ..rendered.clone()
            };
            let event = match self.core.request(Command::DoIfRevision {
                expected: revision,
                operation: Operation::AddAsset {
                    asset: asset.clone(),
                },
                token: None,
            }) {
                Ok(event) => event,
                Err(error) => return Ok(Err(core_refusal_text(&error))),
            };
            match event {
                Event::DocumentChanged { doc, revision, .. } => {
                    if self.publish_to_playback {
                        self.playback.set_document(doc);
                    }
                    // No analysis: a render is silent, and transcribing one
                    // could download a speech model.
                    return Ok(Ok((asset, revision, true)));
                }
                Event::RevisionConflict { .. } => {}
                Event::OpRejected { error, .. } => {
                    return Ok(Err(rejected(CLIP, "core_rejected", &error.to_string())));
                }
                _ => {
                    return Ok(Err(rejected(
                        CLIP,
                        "core_rejected",
                        "Core returned the wrong operation result.",
                    )));
                }
            }
        }
        Ok(Err(rejected(
            CLIP,
            "project_busy",
            "The project kept changing. Send the request again to add the finished clip.",
        )))
    }
}

fn stored(document: &Document, id: BlenderSceneId) -> Option<&BlenderScene> {
    document.blender_scenes.iter().find(|scene| scene.id == id)
}

fn changed(tool: &str, document: &Document, scene: &BlenderScene) -> Option<CallToolResult> {
    let same = stored(document, scene.id).is_some_and(|now| now.sha256 == scene.sha256);
    (!same).then(|| {
        rejected(
            tool,
            "scene_changed",
            "The Blender scene changed. Send the request again.",
        )
    })
}

fn next_scene_id(document: &Document) -> Option<BlenderSceneId> {
    let scenes = &document.blender_scenes;
    let next = scenes.iter().map(|scene| scene.id.0).max().unwrap_or(0) + 1;
    (scenes.len() < BlenderScene::PROJECT_LIMIT && next <= BlenderScene::ID_MAX)
        .then_some(BlenderSceneId(next))
}

/// Keep the id the media engine gave the file while it is free, so clips added
/// on two branches of a project can both be merged.
fn asset_id(document: &Document, given: AssetId) -> Option<AssetId> {
    if given.0 > 0 && document.asset(given).is_none() {
        return Some(given);
    }
    let last = document.media_pool.iter().map(|asset| asset.id.0).max();
    last.unwrap_or(0).checked_add(1).map(AssetId)
}

fn blocked_note(rendered: &Rendered) -> &'static str {
    if rendered.blocked {
        " Blender blocked scripts in this scene, so it can look different from the original."
    } else {
        ""
    }
}

fn unavailable(tool: &str) -> CallToolResult {
    rejected(
        tool,
        "blender_unavailable",
        "Blender requires a local project with active media access.",
    )
}

fn unknown_scene(tool: &str, id: BlenderSceneId) -> CallToolResult {
    rejected(
        tool,
        "unknown_blender_scene",
        &format!("Blender scene {id} is not in the project."),
    )
}

fn rejected(tool: &str, code: &str, message: &str) -> CallToolResult {
    error_structured(
        format!("{tool} rejected: {message}"),
        json!({"code":code, "message":message, "applied":false}),
    )
}
