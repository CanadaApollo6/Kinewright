//! A `chroma_key` that takes a lit green or blue screen out of the picture.
//!
//! `method_token` 0 is the original key, by distance from a colour. 1 measures
//! how much of the screen's light each pixel holds and takes that light out.

use crate::{
    BlendMode, ClipId, Document, Effect, EffectParameterDescriptor, EffectUniform, OpError,
    Operation, SolidColor, TimeCode, Track, TrackId, TrackKind,
};

/// 0 keys by distance from a colour, 1 takes a lit screen out.
pub const KEY_METHOD_PARAMETER: &str = "method_token";
/// The value of [`KEY_METHOD_PARAMETER`] that takes a lit screen out.
pub const KEY_METHOD_SCREEN: i64 = 1;
/// How far the screen's strongest channel must stand above the mean of the
/// other two, in linear light. The shader leaves the picture alone below it.
const SCREEN_STRENGTH_MIN: f64 = 0.02;

const fn percent(
    name: &'static str,
    max: i64,
    neutral: i64,
    uniform: EffectUniform,
) -> EffectParameterDescriptor {
    EffectParameterDescriptor {
        name,
        min: 0,
        max,
        neutral,
        uniform,
    }
}

/// The parameters of `chroma_key`: its original ones, then the screen's.
pub(crate) const fn with_screen_key(
    original: &[EffectParameterDescriptor; 6],
) -> [EffectParameterDescriptor; 11] {
    let [red, green, blue, threshold, softness, spill] = *original;
    [
        red,
        green,
        blue,
        threshold,
        softness,
        spill,
        percent(KEY_METHOD_PARAMETER, 1, 0, EffectUniform::KeyMethod),
        percent(
            "screen_removal_percent",
            95,
            25,
            EffectUniform::KeyScreenRemoval,
        ),
        percent(
            "screen_softness_percent",
            100,
            90,
            EffectUniform::KeyScreenSoftness,
        ),
        percent(
            "screen_spill_percent",
            100,
            100,
            EffectUniform::KeyScreenSpill,
        ),
        percent(
            "screen_balance_percent",
            100,
            45,
            EffectUniform::KeyScreenBalance,
        ),
    ]
}

/// Whether a colour, in 8-bit BT.709 codes, is far enough from grey to be the
/// screen of a key.
#[must_use]
pub fn is_screen_color(rgb: [u8; 3]) -> bool {
    let mut linear = rgb.map(|code| {
        let encoded = f64::from(code) / 255.0;
        if encoded < 0.081 {
            encoded / 4.5
        } else {
            ((encoded + 0.099) / 1.099).powf(1.0 / 0.45)
        }
    });
    linear.sort_by(f64::total_cmp);
    linear[2] - f64::midpoint(linear[0], linear[1]) > SCREEN_STRENGTH_MIN
}

/// A copy of the project that shows one clip's own picture where it stands,
/// with nothing hiding any of it: what a key on that clip looks at, to pick a
/// colour from. A clip that is switched off is shown too. `None` when the
/// project has no such clip.
#[must_use]
pub fn unkeyed_picture(document: &Document, clip: ClipId) -> Option<Document> {
    document.clip(clip)?;
    let mut shown = document.clone();
    for candidate in shown.tracks.iter_mut().flat_map(|track| &mut track.clips) {
        if candidate.id != clip {
            candidate.enabled = false;
            candidate.enabled_curve = None;
            continue;
        }
        candidate.enabled = true;
        candidate.enabled_curve = None;
        candidate.blend_mode = BlendMode::Normal;
        candidate.track_matte = None;
        candidate.transition_in = None;
        for effect in &mut candidate.effects {
            if hides_picture(effect) {
                effect.enabled = false;
                effect.enabled_curve = None;
            }
        }
    }
    Some(shown)
}

/// The same project with white behind everything, where an empty timeline is
/// black. What shines through tells how much of a picture is there.
///
/// # Errors
/// Returns an error when the project has no number left for a track or a clip.
pub fn over_white(document: &Document) -> Result<Document, OpError> {
    let mut lit = document.clone();
    if lit.duration <= TimeCode::ZERO {
        return Ok(lit);
    }
    let last = lit.every_track().map(|track| track.id.0).max();
    let id = TrackId(
        last.unwrap_or(0)
            .checked_add(1)
            .ok_or(OpError::TimeOverflow)?,
    );
    let track = Track {
        id,
        kind: TrackKind::Video,
        name: None,
        sync_lock: true,
        clips: Vec::new(),
    };
    Operation::AddTrack { track }.apply(&mut lit)?;
    Operation::AddSolidClip {
        track: id,
        timeline_start: TimeCode::ZERO,
        duration: lit.duration,
        color: SolidColor {
            r: 255,
            g: 255,
            b: 255,
        },
    }
    .apply(&mut lit)?;
    let track = lit.tracks.pop().ok_or(OpError::MissingTrack(id))?;
    lit.tracks.insert(0, track);
    Ok(lit)
}

fn hides_picture(effect: &Effect) -> bool {
    matches!(
        effect.name.as_str(),
        "opacity" | "mask" | "chroma_key" | "gaussian_blur" | "glow" | "drop_shadow"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_screen_is_a_colour_and_not_a_grey() {
        for screen in [[46, 190, 72], [30, 60, 200], [0, 255, 0], [20, 60, 24]] {
            assert!(is_screen_color(screen), "{screen:?}");
        }
        for grey in [[0, 0, 0], [128, 128, 128], [255, 255, 255], [120, 124, 121]] {
            assert!(!is_screen_color(grey), "{grey:?}");
        }
    }
}
