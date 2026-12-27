//! Typed Blender worker protocol and render cache identity.

mod protocol;

pub use protocol::{
    Engine, INSPECT_REQUEST, RenderRecord, RenderSettings, SceneInfo, Version, parse_completion,
};
