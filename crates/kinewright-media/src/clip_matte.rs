//! The parts of a layer's alpha that need more than its flat uniform words: a
//! mask of several windows or a path, and the view of a mask or a key on its own.

use kinewright_core::{
    ClipId, Effect, EffectId, MASK_PATH_VERTEX_LIMIT, MaskPathKnot, MatteProofError, mask_path,
    mask_path_vertices, mask_windows,
};

use super::{
    COMPOSITOR_REQUIRED_STORAGE_BUFFER_BINDING_SIZE, GRADE_BUFFER_WORST_CASE_BYTES,
    GRADE_HEADER_BYTES, LayerParams, MATTE_BLOCK_WORDS, matte_block_words,
    matte_debug_active_index, raster_aspect_of,
};

const PATH_BLOCK_WORST_CASE_WORDS: usize = 5 + 2 * MASK_PATH_VERTEX_LIMIT;

// A mask's windows or path follow the largest stack of colour nodes a layer may carry.
const _: () = assert!(
    MATTE_BLOCK_WORDS <= PATH_BLOCK_WORST_CASE_WORDS
        && (GRADE_BUFFER_WORST_CASE_BYTES + PATH_BLOCK_WORST_CASE_WORDS * 4) as u64
            <= COMPOSITOR_REQUIRED_STORAGE_BUFFER_BINDING_SIZE
);

/// `header.w` of the grade buffer when the layer shows its key alone, past any
/// colour node's index. The shader names the same two words.
const KEY_VIEW: u32 = 0x1_0000;
/// The same for the mask.
const MASK_VIEW: u32 = 0x1_0001;

/// Whose coverage a matte render shows instead of colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CoverageView {
    /// A colour node's matte, by its index among the layer's active nodes.
    Node(usize),
    Key,
    Mask,
}

impl CoverageView {
    pub(super) const fn node(self) -> Option<usize> {
        match self {
            Self::Node(index) => Some(index),
            Self::Key | Self::Mask => None,
        }
    }
}

/// Find what a matte render of `effect` shows.
pub(super) fn coverage_view(
    effects: &[Effect],
    clip: ClipId,
    effect: EffectId,
) -> Result<CoverageView, MatteProofError> {
    let Some(target) = effects.iter().find(|candidate| candidate.id == effect) else {
        return Err(MatteProofError::EffectNotFound { clip, effect });
    };
    let view = match target.name.as_str() {
        "mask" => CoverageView::Mask,
        "chroma_key" => CoverageView::Key,
        _ => return matte_debug_active_index(effects, clip, effect).map(CoverageView::Node),
    };
    // The last mask, and the last key, are the ones a layer draws.
    match last(effects, &target.name) {
        Some(drawn) if drawn.id == effect => Ok(view),
        Some(_) => Err(MatteProofError::NodeInactive {
            reason: "replaced_by_a_later_one".to_owned(),
        }),
        None => Err(MatteProofError::NodeInactive {
            reason: "disabled".to_owned(),
        }),
    }
}

pub(super) fn last<'a>(effects: &'a [Effect], name: &str) -> Option<&'a Effect> {
    effects
        .iter()
        .rfind(|effect| effect.enabled && effect.name == name)
}

/// Add a mask's windows or path to the layer's grade buffer and point the
/// uniform at them, then select the view a matte render asked for.
#[allow(clippy::cast_precision_loss)]
pub(super) fn finish_layer(
    mask: Option<(&Effect, (u32, u32))>,
    view: Option<CoverageView>,
    params: &mut LayerParams,
    grade: &mut Vec<u8>,
) {
    // The source pass of a blur has no mask. Only the stage that places
    // the picture may cut it, before the shadow and glow are made.
    if params.mask_shape > 0.0
        && let Some((effect, resolution)) = mask
    {
        let block = ((grade.len() - GRADE_HEADER_BYTES) / 4) as f32;
        if let Some(windows) = mask_windows(effect) {
            params.mask_shape = 0.0;
            // Canvas::expanded fits this unit rectangle to a padded texture.
            params.mask_center_x = 0.5;
            params.mask_center_y = 0.5;
            params.mask_width = 1.0;
            params.mask_height = 1.0;
            params.mask_block = block;
            for word in matte_block_words(&windows, raster_aspect_of(resolution)) {
                grade.extend_from_slice(&word.to_le_bytes());
            }
        } else if let Some(knots) = mask_path(effect) {
            params.mask_block = block;
            for word in path_block_words(&knots) {
                grade.extend_from_slice(&word.to_le_bytes());
            }
        }
    }
    let word = match view {
        Some(CoverageView::Key) => KEY_VIEW,
        Some(CoverageView::Mask) => MASK_VIEW,
        Some(CoverageView::Node(_)) | None => return,
    };
    grade[GRADE_HEADER_BYTES - 4..GRADE_HEADER_BYTES].copy_from_slice(&word.to_le_bytes());
}

#[allow(clippy::cast_precision_loss)]
fn path_block_words(knots: &[MaskPathKnot]) -> Vec<f32> {
    let points = mask_path_vertices(knots);
    let [mut low, mut high] = [[f32::MAX; 2], [f32::MIN; 2]];
    for point in &points {
        low = [low[0].min(point[0]), low[1].min(point[1])];
        high = [high[0].max(point[0]), high[1].max(point[1])];
    }
    let mut words = vec![points.len() as f32, low[0], low[1], high[0], high[1]];
    words.extend(points.into_iter().flatten());
    words
}
