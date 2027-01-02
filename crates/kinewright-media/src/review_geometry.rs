//! CPU-side projection of an authored overlay's bounds through the compositor.
use crate::carrier::{Carrier, carried, uncarried};
use crate::compositor::{LayerParams, params_for_at, pixel_coverage_edge};
use crate::timeline::{placed_render_params, title_alpha};
use kinewright_core::{
    Clip, ClipContent, Document, Effect, EffectUniform as U, MediaError, Parents, PictureEffect,
    TimeCode, TitlePixelBounds, TransitionShading, effect_descriptor, is_picture_effect,
    transition_descriptor,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayGeometry {
    Visible(TitlePixelBounds),
    Hidden,
    Unresolved,
}

/// Invert the compositor transform at a project frame. Both the input picture
/// point and the returned layer point use normalised top-left coordinates.
/// A corner pin, a zero raster or a non-invertible scale has no affine mapping.
pub fn layer_coordinates_at(
    document: &Document,
    clip: &Clip,
    at: TimeCode,
    raster: (u32, u32),
) -> Option<impl Fn([f64; 2]) -> [f64; 2] + use<>> {
    let local = at.checked_sub(clip.timeline_start)?;
    let params = params_for_at(
        &clip.effects,
        placed_render_params(&Parents::of(document.timeline(), [clip]), clip, at),
        Some(local),
    );
    if params.pinned() {
        return None;
    }
    let [width, height] = [raster.0, raster.1].map(f64::from);
    let [sx, sy] = [params.scale_x, params.scale_y].map(f64::from);
    if ![width, height, sx, sy]
        .iter()
        .all(|v| v.is_finite() && *v > 0.0)
    {
        return None;
    }
    let [ax, ay] = [params.anchor_x, params.anchor_y].map(f64::from);
    let [ox, oy] = [params.offset_x, params.offset_y].map(|v| f64::from(v) * 0.5);
    let (sin, cos) = f64::from(params.rotation).sin_cos();
    let carrier = (params.carrier_on != 0.0).then_some(params.carrier);
    if let Some(carrier) = carrier {
        uncarried(carrier, [0.0; 2])?;
    }
    Some(move |point: [f64; 2]| {
        let own = |carrier| uncarried(carrier, clip_space(point)).map(from_clip_space);
        let [x, y] = carrier.and_then(own).unwrap_or(point);
        let dx = (x - ax - ox) * width;
        let dy = (y - ay - oy) * height;
        [
            ax + (dx * cos + dy * sin) / (sx * width),
            ay + (dy * cos - dx * sin) / (sy * height),
        ]
    })
}

/// From shares of the frame, top-left first, to what a carrier works in.
fn clip_space([x, y]: [f64; 2]) -> [f64; 2] {
    [2.0 * x - 1.0, 1.0 - 2.0 * y]
}

fn from_clip_space([x, y]: [f64; 2]) -> [f64; 2] {
    [f64::midpoint(x, 1.0), (1.0 - y) / 2.0]
}

/// Locate the area to compare in the export. A mask or key may leave less
/// visible inside it, which the with/without renders measure. `parents` are
/// those of the timeline the clip is on.
///
/// # Errors
/// Returns an error if the clip's project duration cannot be represented.
pub fn review_overlay_geometry(
    parents: &Parents<'_>,
    clip: &Clip,
    at: TimeCode,
    bounds: TitlePixelBounds,
    raster: (u32, u32),
) -> Result<OverlayGeometry, MediaError> {
    let Some(params) = overlay_params(parents, clip, at, Extent::Review)? else {
        return Ok(OverlayGeometry::Unresolved);
    };
    let local = TimeCode(at.0 - clip.timeline_start.0);
    let shape = shown_size(parents.timeline().project, clip).unwrap_or(raster);
    let spread = Spread::of(&clip.effects, Some(local), (raster, shape), &params);
    Ok(project(bounds, raster, params, spread, Extent::Review))
}

/// Project one title's text box onto the pixel grid of its timeline.
///
/// # Errors
/// Returns an error if the clip's project duration cannot be represented.
pub fn project_text_box(
    parents: &Parents<'_>,
    clip: &Clip,
    at: TimeCode,
    bounds: TitlePixelBounds,
) -> Result<OverlayGeometry, MediaError> {
    let (_, [area]) = project_text_boxes(parents, clip, at, [bounds])?;
    Ok(area)
}

/// Project text boxes laid out for a title onto the pixel grid of its timeline,
/// and tell how opaque the title is, from 0 to 1. Adjacent boxes share an edge
/// even when the compositor filters the pixels there.
///
/// # Errors
/// Returns an error if the clip's project duration cannot be represented.
pub fn project_text_boxes<const N: usize>(
    parents: &Parents<'_>,
    clip: &Clip,
    at: TimeCode,
    boxes: [TitlePixelBounds; N],
) -> Result<(f32, [OverlayGeometry; N]), MediaError> {
    let Some(params) = overlay_params(parents, clip, at, Extent::Layout)? else {
        return Ok((0.0, [OverlayGeometry::Unresolved; N]));
    };
    let raster = parents.timeline().resolution;
    // The words stay where they are, whatever is around them.
    let spread = Spread::default();
    let projected = boxes.map(|bounds| project(bounds, raster, params, spread, Extent::Layout));
    Ok((params.opacity, projected))
}

#[derive(Clone, Copy)]
pub(crate) enum Extent {
    Review,
    Layout,
}

/// These effects remove coverage without moving pixels. The delivery
/// renderer applies them, but a text layout or an isolated still cannot
/// infer the visible ink from the rectangle alone.
pub(crate) fn masks_or_keys(effect: &Effect) -> bool {
    matches!(effect.name.as_str(), "mask" | "chroma_key")
}

/// How the compositor places an overlay at an active project frame, or `None`
/// when a transformed rectangle does not describe what it shows.
fn overlay_params(
    parents: &Parents<'_>,
    clip: &Clip,
    at: TimeCode,
    extent: Extent,
) -> Result<Option<LayerParams>, MediaError> {
    let mut transition = placed_render_params(parents, clip, at);
    if let ClipContent::Title(title) = &clip.content {
        transition.alpha *= title_alpha(parents.timeline(), clip, title, at)?;
    }
    let local = TimeCode(at.0 - clip.timeline_start.0);
    if clip.effects.iter().any(|effect| {
        effect.is_enabled_at(local)
            && !(matches!(extent, Extent::Review) && masks_or_keys(effect))
            && effect_parameters_reshape(effect, Some(local), false)
    }) {
        return Ok(None);
    }
    Ok(Some(params_for_at(&clip.effects, transition, Some(local))))
}

/// The size of a clip's own picture where that is not the frame's.
fn shown_size(document: &Document, clip: &Clip) -> Option<(u32, u32)> {
    let size = match &clip.content {
        ClipContent::Media | ClipContent::Freeze(_) => document.asset(clip.asset)?.resolution?,
        _ => return None,
    };
    (size.0 > 0 && size.1 > 0).then_some(size)
}

/// How many pixels past its own picture a layer can be seen on each side,
/// through a blur, a glow or a shadow.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct Spread {
    left: f64,
    right: f64,
    top: f64,
    bottom: f64,
}

impl Spread {
    /// `shape` is the size of the layer's own picture, which is stretched over
    /// the raster with its blur.
    pub(crate) fn of(
        effects: &[Effect],
        at: Option<TimeCode>,
        (raster, shape): ((u32, u32), (u32, u32)),
        params: &LayerParams,
    ) -> Self {
        let height = f64::from(raster.1);
        let ratio = |(width, height): (u32, u32)| f64::from(width) / f64::from(height);
        let stretch = if params.reframe_aspect > 0.0 {
            ratio(raster) / f64::from(params.reframe_aspect)
        } else {
            ratio(raster) / ratio(shape)
        };
        // This many deviations hold all of a Gaussian that can be seen.
        let reach = |deviation: f64| (4.5 * deviation * height + 2.0).ceil();
        let scale = [
            f64::from(params.scale_x.abs()) * stretch,
            f64::from(params.scale_y.abs()),
        ];
        let axes = params.picture_axes(raster);
        let (mut blur, mut halo) = ([0.0_f64; 2], Self::default());
        for effect in effects {
            match PictureEffect::of(effect, at) {
                Some(PictureEffect::Blur(it)) => {
                    // The blur is as large as the layer makes it, and turns
                    // with it.
                    let [across, down] = [0, 1].map(|axis| it.deviation[axis] * scale[axis]);
                    for (extent, [x, y]) in blur.iter_mut().zip(axes) {
                        *extent += reach((across * x).hypot(down * y));
                    }
                }
                Some(PictureEffect::Glow(glow)) => halo.include(reach(glow.deviation), [0.0; 2]),
                Some(PictureEffect::Shadow(shadow)) => halo.include(
                    reach(shadow.deviation),
                    shadow.offset.map(|share| share * height),
                ),
                None => {}
            }
        }
        Self {
            left: halo.left + blur[0],
            right: halo.right + blur[0],
            top: halo.top + blur[1],
            bottom: halo.bottom + blur[1],
        }
    }

    fn include(&mut self, reach: f64, [right, down]: [f64; 2]) {
        self.left = self.left.max(reach - right);
        self.right = self.right.max(reach + right);
        self.top = self.top.max(reach - down);
        self.bottom = self.bottom.max(reach + down);
    }
}

/// Whether a layer can reshape the already-composited picture during its range.
/// An adjustment does so when it follows a clip as well: what is below goes
/// along with it.
#[must_use]
pub fn review_layer_can_reshape_below(clip: &Clip) -> bool {
    reshaping_transition_frames(clip).is_some()
        || (matches!(clip.content, ClipContent::Adjustment)
            && (clip.parent.is_some()
                || clip.effects.iter().any(|effect| {
                    (effect.enabled || effect.enabled_curve.is_some())
                        && effect_parameters_reshape(effect, None, true)
                })))
}

/// Whether this layer can reshape the backdrop at one project frame. `parents`
/// are those of the timeline the layer is on.
#[must_use]
pub fn review_layer_reshapes_below_at(parents: &Parents<'_>, clip: &Clip, at: TimeCode) -> bool {
    let local = TimeCode(at.0 - clip.timeline_start.0);
    clip.is_enabled_at(local)
        && (reshaping_transition_frames(clip).is_some_and(|end| (0..end).contains(&local.0))
            || (matches!(clip.content, ClipContent::Adjustment)
                && (Carrier::of(parents, clip, at).is_some()
                    || clip.effects.iter().any(|effect| {
                        effect.is_enabled_at(local)
                            && effect_parameters_reshape(effect, Some(local), true)
                    }))))
}

/// Whether a layer can change how the picture below it looks around a graphic,
/// by reshaping it or by blurring or lighting it, during its range.
#[must_use]
pub fn review_layer_can_disturb_below(clip: &Clip) -> bool {
    review_layer_can_reshape_below(clip)
        || (matches!(clip.content, ClipContent::Adjustment)
            && (clip.effects.iter()).any(|effect| {
                (effect.enabled || effect.enabled_curve.is_some())
                    && is_picture_effect(&effect.name)
            }))
}

/// Whether it does so at one project frame of the main timeline. There is a
/// picture everywhere below an adjustment there, so its shadow never shows.
/// One that only reaches a part of the frame has a crop, a mask or a transform,
/// which count as reshaping.
#[must_use]
pub fn review_layer_disturbs_below_at(parents: &Parents<'_>, clip: &Clip, at: TimeCode) -> bool {
    let local = TimeCode(at.0 - clip.timeline_start.0);
    let spreads = || {
        matches!(clip.content, ClipContent::Adjustment)
            && clip.is_enabled_at(local)
            && (clip.effects.iter())
                .filter_map(|effect| PictureEffect::of(effect, Some(local)))
                .any(|effect| !matches!(effect, PictureEffect::Shadow(_)))
            && params_for_at(
                &clip.effects,
                placed_render_params(parents, clip, at),
                Some(local),
            )
            .opacity
                > 0.0
    };
    review_layer_reshapes_below_at(parents, clip, at) || spreads()
}

fn reshaping_transition_frames(clip: &Clip) -> Option<i64> {
    let transition = clip.transition_in.as_ref().filter(|t| t.duration.0 > 1)?;
    let reshapes = transition_descriptor(&transition.name).is_none_or(|desc| {
        match desc.shading {
            TransitionShading::Push { .. } => true,
            TransitionShading::CrossfadeAlpha | TransitionShading::FadeFromColor { .. } => false,
            // Adjustment layers sample the stack below them. A spatial
            // transition can move or mask those pixels as well.
            _ => matches!(clip.content, ClipContent::Adjustment),
        }
    });
    // The renderer reaches the authored, undisplaced state at d - 1.
    reshapes.then_some(transition.duration.0 - 1)
}

pub(crate) fn effect_parameters_reshape(
    effect: &Effect,
    local: Option<TimeCode>,
    include_transforms: bool,
) -> bool {
    effect_descriptor(&effect.name).is_none_or(|desc| {
        desc.parameters.iter().any(|parameter| {
            match parameter.uniform {
                U::Brightness
                | U::Contrast
                | U::Saturation
                | U::Opacity
                | U::PrimaryExposure
                | U::PrimaryTemperature
                | U::PrimaryTint
                | U::PrimaryContrast
                | U::PrimaryPivot
                | U::Blacks
                | U::Shadows
                | U::Highlights
                | U::Whites
                | U::PrimarySaturation
                | U::LutPreset
                | U::LutIntensity
                | U::ExternalLutIntensity
                | U::ColorNode
                // These spread a picture and leave it where it is.
                | U::PictureEffect
                | U::AnchorX
                | U::AnchorY => false,
                U::Scale
                | U::ScaleX
                | U::ScaleY
                | U::ScaleFine
                | U::OffsetX
                | U::OffsetY
                | U::OffsetXBasisPoints
                | U::OffsetYBasisPoints
                | U::Rotation
                | U::CornerPin => {
                    (include_transforms || matches!(parameter.uniform, U::CornerPin))
                        && match local {
                            Some(at) => effect
                                .integer_parameter_at(parameter.name, at)
                                .is_some_and(|value| value != parameter.neutral),
                            None => {
                                effect
                                    .static_integer_parameter(parameter.name)
                                    .is_some_and(|value| value != parameter.neutral)
                                    || effect.keyframes.get(parameter.name).is_some_and(|curve| {
                                        curve
                                            .keyframes
                                            .iter()
                                            .any(|key| key.value != parameter.neutral)
                                    })
                            }
                        }
                }
                // Crops, reframes, masks, keys and any unclassified uniform
                // require a visibility proof beyond a transformed rectangle.
                _ => true,
            }
        })
    })
}

pub(crate) fn project(
    bounds: TitlePixelBounds,
    raster: (u32, u32),
    mut params: LayerParams,
    spread: Spread,
    extent: Extent,
) -> OverlayGeometry {
    if params.opacity <= 0.0 || params.scale_x == 0.0 || params.scale_y == 0.0 {
        return OverlayGeometry::Hidden;
    }
    let width = f64::from(raster.0);
    let height = f64::from(raster.1);
    let anchor_x = f64::from(params.anchor_x) * width;
    let anchor_y = f64::from(params.anchor_y) * height;
    let offset_x = f64::from(params.offset_x) * width * 0.5;
    let offset_y = f64::from(params.offset_y) * height * 0.5;
    let (sin, cos) = f64::from(params.rotation).sin_cos();
    let mut left = f64::INFINITY;
    let mut right = f64::NEG_INFINITY;
    let mut top = f64::INFINITY;
    let mut bottom = f64::NEG_INFINITY;
    for x in [bounds.left, bounds.right] {
        for y in [bounds.top, bounds.bottom] {
            let dx = (f64::from(x) - anchor_x) * f64::from(params.scale_x);
            let dy = (f64::from(y) - anchor_y) * f64::from(params.scale_y);
            let x = anchor_x + dx * cos - dy * sin + offset_x;
            let y = anchor_y + dx * sin + dy * cos + offset_y;
            let [x, y] = if params.carrier_on == 0.0 {
                [x, y]
            } else {
                let point = carried(params.carrier, clip_space([x / width, y / height]));
                let [x, y] = from_clip_space(point);
                [x * width, y * height]
            };
            left = left.min(x);
            right = right.max(x);
            top = top.min(y);
            bottom = bottom.max(y);
        }
    }
    if ![left, top, right, bottom].into_iter().all(f64::is_finite) {
        return OverlayGeometry::Unresolved;
    }
    left -= spread.left;
    right += spread.right;
    top -= spread.top;
    bottom += spread.bottom;
    if params.coverage_on > 0.5 {
        pixel_coverage_edge(&mut params, raster.0, raster.1);
        let (low, high) = if params.coverage_axis > 0.5 {
            (&mut top, &mut bottom)
        } else {
            (&mut left, &mut right)
        };
        let column = f64::from(params.coverage_edge) - 0.5;
        if params.coverage_on < 1.5 {
            *high = high.min(column);
        } else {
            *low = low.max(column);
        }
    }
    if left.max(0.0) >= right.min(width) || top.max(0.0) >= bottom.min(height) {
        return OverlayGeometry::Hidden;
    }
    if matches!(extent, Extent::Layout) {
        // Use the same rounding for both sides. Output review also needs
        // the neighbouring pixels touched by filtering, so it rounds out.
        #[allow(clippy::cast_possible_truncation)]
        let pixels = TitlePixelBounds {
            left: left.round().max(0.0) as i32,
            top: top.round().max(0.0) as i32,
            right: right.round().min(width) as i32,
            bottom: bottom.round().min(height) as i32,
        };
        return OverlayGeometry::Visible(pixels);
    }
    // The compositor rounds to f32 and samples with filtering on transformed
    // quads. Static identity bounds already include layout's pixel padding.
    #[allow(
        clippy::float_cmp,
        reason = "only the exact identity uses unexpanded bounds"
    )]
    let transformed = params.scale_x != 1.0
        || params.scale_y != 1.0
        || params.rotation != 0.0
        || offset_x != 0.0
        || offset_y != 0.0
        || params.carrier_on != 0.0;
    let margin = f64::from(u8::from(transformed));
    #[allow(clippy::cast_possible_truncation)]
    let pixels = TitlePixelBounds {
        left: (left - margin).floor().max(0.0) as i32,
        top: (top - margin).floor().max(0.0) as i32,
        right: (right + margin).ceil().min(width) as i32,
        bottom: (bottom + margin).ceil().min(height) as i32,
    };
    OverlayGeometry::Visible(pixels)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compositor::twin::{rasterized, transition_covers};

    fn rasterized_bounds(raster: (u16, u16), params: &LayerParams) -> Option<TitlePixelBounds> {
        let size = [f32::from(raster.0), f32::from(raster.1)];
        let mut result: Option<TitlePixelBounds> = None;
        for y in 0..raster.1 {
            for x in 0..raster.0 {
                let pixel = [usize::from(x), usize::from(y)];
                if !rasterized(params, size, pixel) || !transition_covers(params, size, pixel) {
                    continue;
                }
                let (x, y) = (i32::from(x), i32::from(y));
                let bounds = result.get_or_insert(TitlePixelBounds {
                    left: x,
                    top: y,
                    right: x + 1,
                    bottom: y + 1,
                });
                bounds.left = bounds.left.min(x);
                bounds.top = bounds.top.min(y);
                bounds.right = bounds.right.max(x + 1);
                bounds.bottom = bounds.bottom.max(y + 1);
            }
        }
        result
    }

    #[test]
    fn output_review_fix2_geometry_matches_compositor_cpu_twin() {
        for raster in [(33_u16, 21_u16), (19, 35)] {
            let full = TitlePixelBounds {
                left: 0,
                top: 0,
                right: i32::from(raster.0),
                bottom: i32::from(raster.1),
            };
            // Keep lightly clipped quads so the same tight bound holds
            // whether the rasterizer covers a rotated or axis-aligned edge.
            for [anchor_x, anchor_y] in [[0.5, 0.5], [0.38, 0.60]] {
                for [scale_x, scale_y] in [[0.75, 0.75], [-0.58, 0.77]] {
                    for rotation in [0.0, 0.41, -0.41] {
                        for [offset_x, offset_y] in [[0.0, 0.0], [0.10, -0.11]] {
                            for [on, axis, edge] in
                                [[0.0, 0.0, 0.0], [1.0, 0.0, 0.68], [2.0, 1.0, 0.27]]
                            {
                                let mut params = params_for_at(
                                    &[],
                                    crate::TransitionRenderParams::default(),
                                    None,
                                );
                                params.anchor_x = anchor_x;
                                params.anchor_y = anchor_y;
                                params.scale_x = scale_x;
                                params.scale_y = scale_y;
                                params.rotation = rotation;
                                params.offset_x = offset_x;
                                params.offset_y = offset_y;
                                params.frame_aspect = f32::from(raster.1) / f32::from(raster.0);
                                params.coverage_on = on;
                                params.coverage_axis = axis;
                                params.coverage_edge = edge;
                                // Half of them follow a turned parent.
                                if (rotation > 0.0) == (offset_x > 0.0) {
                                    let (sin, cos) = 0.3_f32.sin_cos();
                                    let shape = params.frame_aspect;
                                    params.carrier = [
                                        0.9 * cos,
                                        0.9 * sin * shape,
                                        0.05,
                                        -0.9 * sin / shape,
                                        0.9 * cos,
                                        -0.04,
                                    ];
                                    params.carrier_on = 1.0;
                                }
                                let actual =
                                    rasterized_bounds(raster, &params).expect("visible test quad");
                                let OverlayGeometry::Visible(expected) = project(
                                    full,
                                    (raster.0.into(), raster.1.into()),
                                    params,
                                    Spread::default(),
                                    Extent::Review,
                                ) else {
                                    panic!("a rasterized quad must have expected bounds");
                                };
                                assert!(
                                    expected.contains(actual),
                                    "{params:?} {actual:?} outside {expected:?}"
                                );
                                let excess = [
                                    actual.left - expected.left,
                                    actual.top - expected.top,
                                    expected.right - actual.right,
                                    expected.bottom - actual.bottom,
                                ];
                                // A wipe can cut a corner off a leaning quad,
                                // and the bounds do not follow it.
                                let cut = params.carrier_on != 0.0 && on != 0.0;
                                assert!(
                                    cut || excess.into_iter().all(|edge| edge <= 2),
                                    "{params:?} {actual:?} vs {expected:?}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    /// Tracking a layer asks where a point of the picture is on it.
    #[test]
    fn carried_blur_bounds_follow_the_parents_turn_and_scale() {
        use crate::mo2_fixtures::effect;
        let effects = [effect(
            1,
            "gaussian_blur",
            &[("radius_basis_points", 1_000), ("vertical_percent", 0)],
        )];
        let size = (200, 100);
        let spread = |params| Spread::of(&effects, None, (size, size), &params);
        let plain = spread(LayerParams::default());
        // A quarter turn clockwise after doubling the horizontal scale.
        let mut params = LayerParams::default();
        params.carrier = [0.0, 0.5, 0.0, -4.0, 0.0, 0.0];
        params.carrier_on = 1.0;
        let moved = spread(params);
        assert!(moved.left <= plain.top && moved.right <= plain.bottom);
        assert!(moved.top > 1.8 * plain.left && moved.bottom > 1.8 * plain.right);
    }

    #[test]
    fn a_point_on_a_carried_layer_is_found_through_its_parent() {
        use crate::mo2_fixtures::{BLUE, GREY, document, effect, solid};
        let turn = effect(1, "transform", &[("rotation_centidegrees", 9_000)]);
        let half = effect(1, "transform", &[("scale_percent", 50)]);
        let normal = kinewright_core::BlendMode::Normal;
        let mut child = solid(2, BLUE, normal, vec![half]);
        child.parent = Some(Box::new(kinewright_core::ParentLink {
            clip: Some(kinewright_core::ClipId(1)),
            ..kinewright_core::ParentLink::default()
        }));
        let document = document(vec![solid(1, GREY, normal, vec![turn]), child.clone()]);
        let raster = document.resolution;
        let on_layer = layer_coordinates_at(&document, &child, TimeCode(0), raster).unwrap();
        // A quarter turn clockwise puts the layer's right edge at the bottom.
        let down = f64::from(raster.0) / 4.0 / f64::from(raster.1);
        let [x, y] = on_layer([0.5, 0.5 + down]);
        assert!((x - 1.0).abs() < 1e-5 && (y - 0.5).abs() < 1e-5, "{x} {y}");
    }

    #[test]
    fn a_corner_pin_has_no_affine_inverse() {
        use crate::mo2_fixtures::{BLUE, document, effect, solid};
        let pin = effect(1, "corner_pin", &[("tl_x", 20_000)]);
        let mut clip = solid(1, BLUE, kinewright_core::BlendMode::Normal, vec![pin]);
        for enabled in [true, false] {
            clip.effects[0].enabled = enabled;
            let doc = document(vec![clip.clone()]);
            assert_eq!(
                layer_coordinates_at(&doc, &clip, TimeCode(0), doc.resolution).is_none(),
                enabled
            );
        }
    }

    #[test]
    fn output_review_fix1_unknown_upper_effect_is_conservative() {
        let effect = Effect {
            id: kinewright_core::EffectId(1),
            name: "future_geometry".into(),
            parameters: std::collections::BTreeMap::new(),
            keyframes: std::collections::BTreeMap::new(),
            enabled: true,
            enabled_curve: None,
        };
        assert!(effect_parameters_reshape(&effect, None, true));
    }

    #[test]
    fn output_review_fix2_unknown_upper_transition_is_unresolved_while_active() {
        let clip = Clip {
            id: kinewright_core::ClipId(1),
            asset: kinewright_core::AssetId(0),
            content: ClipContent::Adjustment,
            timeline_start: TimeCode(10),
            source_range: TimeCode(0)..TimeCode(30),
            transition_in: Some(kinewright_core::Transition {
                name: "future_spatial_transition".into(),
                duration: TimeCode(21),
            }),
            effects: Vec::new(),
            link: None,
            picture_only: false,
            audio_gain_tenth_db: 0,
            audio_fade_in_frames: TimeCode::ZERO,
            audio_fade_out_frames: TimeCode::ZERO,
            audio_gain_curve: None,
            speed_percent: 100,
            enabled: true,
            enabled_curve: None,
            blend_mode: kinewright_core::BlendMode::Normal,
            track_matte: None,
            parent: None,
            time_remap: None,
        };
        assert!(review_layer_can_reshape_below(&clip));
        let document = Document::default();
        let parents = Parents::of(document.timeline(), []);
        let reshapes = |at| review_layer_reshapes_below_at(&parents, &clip, TimeCode(at));
        assert!(reshapes(10));
        assert!(reshapes(29));
        assert!(!reshapes(30));
    }
}
