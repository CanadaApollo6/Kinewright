//! Isolated local Blender jobs, project scene storage and rendered media.

mod protocol;

pub use protocol::{
    Engine, INSPECT_REQUEST, RenderRecord, RenderSettings, SceneInfo, Version, parse_completion,
};

mod files;
mod jobs;
mod launch;
mod preferences;
mod scenes;

pub use jobs::{Job, Progress, active_job, cancel_job};
pub use preferences::{Installation, script_decision, scripts_allowed, set_scripts_allowed};
pub use scenes::Inspected;
pub(crate) use scenes::copy_scene;
mod sources;
pub use sources::{SourceChecks, source_changed};
mod render;
pub use render::{Rendered, preview};
