//! The pinhole and the grid live in the model raster. The viewer and agent
//! instead see a frame with the plate and model already placed on it.
use crate::{
    TimelineVisualLayer as Layer,
    compositor::{LayerParams, params_for},
    visual_layers_at,
};
use glam::{DAffine2, DVec2};
use kinewright_core::{ClipId, Document, MatchedCamera, MediaError, TimeCode, perspective};

/// Fit two pairs of receding lines on an active model clip. Coordinates are
/// continuous pixels of the open timeline, measured from the top left. An
/// explicit optical centre can be outside the picture. Without one, use the
/// source centre of the plate below, or the frame centre if there is no plate.
///
/// # Errors
/// Refuses an absent model, ambiguous plate, stretched perspective or weak fit.
pub fn match_model_camera(
    document: &Document,
    clip: ClipId,
    at: TimeCode,
    center: Option<[f64; 2]>,
    pairs: [[[[f64; 2]; 2]; 2]; 2],
) -> Result<perspective::SolvedCamera, MediaError> {
    let size = document.resolution;
    let layers = visual_layers_at(document, at)?;
    let (model, below) = placement(&layers, clip, size)?;
    let point = |p| {
        model
            .to_source
            .transform_point2(DVec2::from_array(p))
            .to_array()
    };
    let principal = plate_center(document, below, model.to_source, center)?;
    let mapped = pairs.map(|lines| lines.map(|line| line.map(point)));
    perspective::solve(size, principal, mapped)
        .map_err(|reason| MediaError::Backend(format!("Cannot match this camera. {reason}")))
}

/// Project a saved or pending match into the open timeline. Segments are
/// clipped first to the visible model rectangle, then to the program frame.
///
/// # Errors
/// Refuses an absent model, singular placement or invalid calibration.
pub fn model_camera_grid(
    document: &Document,
    clip: ClipId,
    at: TimeCode,
    camera: MatchedCamera,
) -> Result<Vec<[[f64; 2]; 2]>, MediaError> {
    let size = document.resolution;
    let layers = visual_layers_at(document, at)?;
    let (model, _) = placement(&layers, clip, size)?;
    let view = camera
        .view(size)
        .map_err(|reason| MediaError::Backend(reason.to_string()))?;
    let to_frame = model.to_source.inverse();
    Ok(view
        .floor_grid()
        .segments
        .into_iter()
        .filter_map(|line| {
            let segment = line.endpoints().map(DVec2::from_array);
            let visible = clipped(segment, model.low, model.high)?;
            let projected = visible.map(|p| to_frame.transform_point2(p));
            clipped(projected, DVec2::ZERO, dimensions(size))
                .map(|points| points.map(|p| p.to_array()))
        })
        .collect())
}

fn dimensions((w, h): (u32, u32)) -> DVec2 {
    DVec2::new(f64::from(w), f64::from(h))
}

fn placement(
    layers: &[Layer],
    clip: ClipId,
    size: (u32, u32),
) -> Result<(Mapping, &[Layer]), MediaError> {
    let absent = || MediaError::Backend("No model is visible at this frame.".into());
    let index = layers
        .iter()
        .position(|layer| layer.clip() == clip)
        .ok_or_else(absent)?;
    let Layer::Model(layer) = layers[index].unmatted() else {
        return Err(absent());
    };
    let params = params_for(&layer.effects, layer.transition);
    Ok((Mapping::new(&params, size, size)?, &layers[..index]))
}

fn plate_center(
    document: &Document,
    below: &[Layer],
    to_model: DAffine2,
    center: Option<[f64; 2]>,
) -> Result<[f64; 2], MediaError> {
    let frame = document.resolution;
    let mut plate = None;
    for layer in below {
        let (params, source) = match layer.unmatted() {
            Layer::Video(video) => (
                params_for(&video.effects, video.transition),
                document
                    .asset(video.source.asset)
                    .and_then(|a| a.resolution),
            ),
            Layer::Composite(shot) => (
                params_for(&shot.effects, shot.transition),
                Some(shot.resolution),
            ),
            _ => continue,
        };
        if params.opacity <= 0. || params.fade_mix >= 1. {
            continue;
        }
        if center.is_none() && plate.is_some() {
            return Err(MediaError::Backend(
                "Choose an optical centre for these overlapping pictures.".into(),
            ));
        }
        let source =
            source.ok_or_else(|| MediaError::Backend("The plate size is unknown.".into()))?;
        let map = Mapping::new(&params, frame, source)?;
        // Choosing a point resolves ambiguity about the lens centre only.
        // Every possible reference must preserve angles in model space.
        let relative = to_model * map.to_source.inverse();
        require_similarity(relative)?;
        plate = Some((relative, source));
    }
    if plate.is_none() {
        require_similarity(to_model)?;
    }
    if let Some(point) = center {
        return Ok(to_model
            .transform_point2(DVec2::from_array(point))
            .to_array());
    }
    let (relative, size) = plate.unwrap_or((to_model, frame));
    Ok(relative.transform_point2(0.5 * dimensions(size)).to_array())
}

// A common transform on both layers cancels. Only their relative map
// determines whether a square-pixel pinhole can reproduce the guide lines.
fn require_similarity(map: DAffine2) -> Result<(), MediaError> {
    let x = map.matrix2.x_axis;
    let y = map.matrix2.y_axis;
    let scale = x.abs().max(y.abs()).max_element();
    let (x, y) = (x / scale, y / scale);
    // Allow for f32 placement rows and a reframe aspect rounded to 1/10000.
    if !(map.is_finite()
        && x.perp_dot(y) > 0.
        && x.dot(y).abs() < 1e-5 * x.length() * y.length()
        && (x.length() - y.length()).abs() < 0.0002 * x.length().max(y.length()))
    {
        return Err(MediaError::Backend(
            "The picture is stretched or reflected.".into(),
        ));
    }
    Ok(())
}

struct Mapping {
    to_source: DAffine2,
    low: DVec2,
    high: DVec2,
}

impl Mapping {
    fn new(
        params: &LayerParams,
        frame: (u32, u32),
        source: (u32, u32),
    ) -> Result<Self, MediaError> {
        let size = dimensions(frame);
        let mut extent = dimensions(source);
        let mut start = DVec2::ZERO;
        if let Some(crop) = params.reframe(source) {
            start[crop.axis] = f64::from(crop.start) * extent[crop.axis];
            extent[crop.axis] *= f64::from(crop.visible);
        }
        let rows = crate::shape::inverse_rows(params, size.to_array());
        let column = |i: usize| DVec2::new(rows[0][i], rows[1][i]) * extent / size;
        let to_source = DAffine2::from_cols(column(0), column(1), column(2) + 0.5 * extent + start);
        if !to_source.is_finite() || to_source.matrix2.determinant() <= f64::EPSILON {
            return Err(MediaError::Backend(
                "The layer is collapsed or reflected.".into(),
            ));
        }
        let [l, r, t, b] = params.crop_insets().map(f64::from);
        Ok(Self {
            to_source,
            low: start + extent * DVec2::new(l, t),
            high: start + extent * DVec2::new(1. - r, 1. - b),
        })
    }
}

fn clipped([a, b]: [DVec2; 2], low: DVec2, high: DVec2) -> Option<[DVec2; 2]> {
    let delta = b - a;
    if !a.is_finite() || !delta.is_finite() {
        return None;
    }
    let (mut enter, mut leave) = (0.0_f64, 1.0_f64);
    for axis in 0..2 {
        if low[axis] >= high[axis] {
            return None;
        }
        if delta[axis].abs() <= f64::EPSILON {
            if !(low[axis]..=high[axis]).contains(&a[axis]) {
                return None;
            }
            continue;
        }
        let t = (low[axis] - a[axis]) / delta[axis];
        let u = (high[axis] - a[axis]) / delta[axis];
        enter = enter.max(t.min(u));
        leave = leave.min(t.max(u));
    }
    (leave > enter).then(|| [enter, leave].map(|t| (a + delta * t).clamp(low, high)))
}
