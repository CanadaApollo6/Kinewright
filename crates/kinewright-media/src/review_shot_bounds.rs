//! Where a graphic inside a composite shot lands on the exported picture.
//!
//! A shot is drawn at its own raster and then stretched over the raster of the
//! timeline that shows it, so the graphic's rectangle goes through the same
//! steps, innermost first: its own treatment, then that of each clip around it.
use std::collections::BTreeMap;

use kinewright_core::{
    AssetId, BlendMode, Clip, ClipId, Document, MediaKind, Parents, TimeCode, Title, TitleDrawing,
    TitlePixelBounds, output_review::OverlayUnknown, title_drawing,
};

use crate::compositor::{LayerParams, params_for};
use crate::render::shot_raster;
use crate::review_geometry::{
    Extent, OverlayGeometry, Spread, effect_parameters_reshape, masks_or_keys, project,
    review_layer_disturbs_below_at,
};
use crate::review_overlays::is_transformed;
use crate::review_shots::ShotPicture;
use crate::timeline::TimelineVisualLayer;

/// Which pixels of the export a graphic may touch, or why nobody can say.
pub(crate) type ShotOverlayBounds = Result<TitlePixelBounds, OverlayUnknown>;

/// Follows graphics out of their shots, for one export raster.
pub(crate) struct ShotOverlayPlacer<'a> {
    document: &'a Document,
    raster: (u32, u32),
    main: BTreeMap<ClipId, &'a Clip>,
    parents: Parents<'a>,
    /// The last layout of each title and the raster it was made for. A title
    /// keeps its layout for most of the frames it is on, but not while its
    /// letters move.
    layouts: BTreeMap<ClipId, Layout>,
}

/// A title, the raster it was laid out for and what it drew there.
type Layout = (Title, (u32, u32), Option<TitleDrawing>);

impl<'a> ShotOverlayPlacer<'a> {
    pub(crate) fn new(document: &'a Document, raster: (u32, u32)) -> Self {
        let timeline = document.timeline();
        let main = (timeline.video_clips().map(|clip| (clip.id, clip))).collect();
        Self {
            document,
            raster,
            main,
            parents: Parents::of(timeline, timeline.video_clips()),
            layouts: BTreeMap::new(),
        }
    }

    /// Place the graphic at the end of `path` in the frame `layers` resolves.
    /// `None` when it is no graphic, or none of it can be seen. No clip on the
    /// path may have a track matte or shape another: see [`Self::is_graphic`].
    pub(crate) fn place(
        &mut self,
        layers: &[TimelineVisualLayer],
        path: &[ClipId],
        at: TimeCode,
    ) -> Option<ShotOverlayBounds> {
        let mut siblings = layers;
        let mut projected = false;
        let (mut authored, mut drawn) = (self.document.resolution, self.raster);
        let mut unknown = None;
        let mut steps = Vec::with_capacity(path.len());
        for (depth, id) in path.iter().enumerate() {
            let index = siblings.iter().position(|layer| layer.clip() == *id)?;
            let (layer, above) = (&siblings[index], &siblings[index + 1..]);
            let params = drawn_params(layer);
            if params.opacity <= 0.0 {
                return None;
            }
            // Check ink and cropping in the screen's own raster. A mesh can
            // bend the picture, so flat placement stops at this boundary.
            if let TimelineVisualLayer::Model(model) = layer {
                if params.fade_mix >= 1.0 {
                    return None;
                }
                let screen = model.screen.as_ref()?;
                drawn = shot_raster(screen.resolution, authored, drawn);
                authored = screen.resolution;
                siblings = &screen.layers;
                steps.clear();
                unknown = None;
                projected = true;
                continue;
            }
            unknown = unknown
                .or_else(|| own_unknown(layer, path.len() > 1))
                .or_else(|| match depth {
                    0 => self.moved_by_main_layers(above, at),
                    _ => above.iter().find_map(upper_unknown),
                });
            let shape = self.shown_size(layer).unwrap_or(drawn);
            let spread = Spread::of(layer.effects(), None, (drawn, shape), &params);
            steps.push((params, spread, drawn));
            if let TimelineVisualLayer::Composite(shot) = layer {
                drawn = shot_raster(shot.resolution, authored, drawn);
                authored = shot.resolution;
                siblings = &shot.layers;
            } else {
                let placed = match self.picture(layer, drawn)? {
                    Ok(bounds) => follow(bounds, drawn, steps, unknown)?,
                    Err(reason) => Err(reason),
                };
                return Some(if projected {
                    Err(OverlayUnknown::GeometryUnavailable)
                } else {
                    placed
                });
            }
        }
        None
    }

    /// The size of a layer's own picture where that is not the raster's.
    fn shown_size(&self, layer: &TimelineVisualLayer) -> Option<(u32, u32)> {
        let size = match layer.unmatted() {
            TimelineVisualLayer::Video(video) => {
                self.document.asset(video.source.asset)?.resolution?
            }
            TimelineVisualLayer::Composite(shot) => shot.resolution,
            _ => return None,
        };
        (size.0 > 0 && size.1 > 0).then_some(size)
    }

    /// Whether a picture is a title or image card, which the review checks.
    pub(crate) fn is_graphic(&self, picture: &ShotPicture) -> bool {
        match picture {
            ShotPicture::Title | ShotPicture::HiddenByMatte => true,
            ShotPicture::Media { asset, .. } => self.is_image(*asset),
            ShotPicture::Solid
            | ShotPicture::Shape
            | ShotPicture::Particles
            | ShotPicture::Model => false,
        }
    }

    fn is_image(&self, asset: AssetId) -> bool {
        (self.document.asset(asset)).is_some_and(|asset| asset.kind == MediaKind::Image)
    }

    /// Layers above the shot on the main timeline follow the rule of the main
    /// timeline's own titles: only one that moves the picture, or blurs or
    /// lights it, is in the way.
    fn moved_by_main_layers(
        &self,
        above: &[TimelineVisualLayer],
        at: TimeCode,
    ) -> Option<OverlayUnknown> {
        (above.iter())
            .filter_map(|layer| self.main.get(&layer.clip()))
            .any(|clip| review_layer_disturbs_below_at(&self.parents, clip, at))
            .then_some(OverlayUnknown::UpperLayerGeometry)
    }

    /// The part of its raster a title or image card draws on.
    fn picture(
        &mut self,
        layer: &TimelineVisualLayer,
        raster: (u32, u32),
    ) -> Option<ShotOverlayBounds> {
        match layer {
            TimelineVisualLayer::Title(title) => {
                let known = (self.layouts.get(&title.clip))
                    .filter(|(text, size, _)| *text == title.title && *size == raster)
                    .map(|(_, _, drawing)| *drawing);
                let drawing = known.unwrap_or_else(|| {
                    let drawing = title_drawing(&title.title, raster);
                    let entry = (title.title.clone(), raster, drawing);
                    self.layouts.insert(title.clip, entry);
                    drawing
                });
                match drawing {
                    Some(drawing) => drawing.bounds.map(Ok),
                    None => Some(Err(OverlayUnknown::TextLayoutUnavailable)),
                }
            }
            TimelineVisualLayer::Video(video) => {
                self.is_image(video.source.asset).then(|| Ok(whole(raster)))
            }
            _ => None,
        }
    }
}

/// Take a rectangle from the innermost raster out to the export's.
fn follow(
    mut bounds: TitlePixelBounds,
    mut from: (u32, u32),
    steps: Vec<(LayerParams, Spread, (u32, u32))>,
    unknown: Option<OverlayUnknown>,
) -> Option<ShotOverlayBounds> {
    for (params, spread, raster) in steps.into_iter().rev() {
        let sampled = from != raster || is_transformed(&params);
        if sampled {
            bounds = stretched(bounds, from, raster);
        }
        let placed = cropped(bounds, raster, &params).map_or(OverlayGeometry::Hidden, |visible| {
            project(visible, raster, params, spread, Extent::Review)
        });
        bounds = match placed {
            OverlayGeometry::Visible(bounds) => bounds,
            // A reframe or an unknown effect may bring it back into view.
            OverlayGeometry::Hidden => return unknown.map(Err),
            OverlayGeometry::Unresolved => {
                return Some(Err(unknown.unwrap_or(OverlayUnknown::GeometryUnavailable)));
            }
        };
        from = raster;
    }
    Some(unknown.map_or(Ok(bounds), Err))
}

/// How a layer is drawn. While its transition fades from a colour, the
/// compositor draws all of it, however clear it is.
pub(crate) fn drawn_params(layer: &TimelineVisualLayer) -> LayerParams {
    let transition = layer.transition();
    let mut params = params_for(layer.effects(), transition);
    if transition.fade_mix > 0.0 {
        params.opacity = 1.0;
    }
    params
}

fn blend_mode(layer: &TimelineVisualLayer) -> BlendMode {
    match layer {
        TimelineVisualLayer::Video(layer) => layer.blend_mode,
        TimelineVisualLayer::Title(layer) => layer.blend_mode,
        TimelineVisualLayer::Solid(layer) => layer.blend_mode,
        TimelineVisualLayer::Adjustment(layer) => layer.blend_mode,
        TimelineVisualLayer::Composite(layer) => layer.blend_mode,
        TimelineVisualLayer::Matted(matted) => blend_mode(&matted.layer),
        TimelineVisualLayer::Shape(layer) => layer.blend_mode,
        TimelineVisualLayer::Model(layer) => layer.blend_mode,
        TimelineVisualLayer::Particles(layer) => layer.blend_mode,
    }
}

/// What keeps the graphic, or a clip around it, from being checked.
fn own_unknown(layer: &TimelineVisualLayer, through_shot: bool) -> Option<OverlayUnknown> {
    // A main-timeline title is compared using its authored blend. Only a
    // shot needs to isolate the graphic from other layers inside it.
    if through_shot && blend_mode(layer) != BlendMode::Normal {
        return Some(OverlayUnknown::BlendMode);
    }
    (layer.effects().iter())
        .any(|effect| {
            effect.name != "crop"
                && !masks_or_keys(effect)
                && effect_parameters_reshape(effect, None, false)
        })
        .then_some(OverlayUnknown::MaskOrKey)
}

/// What a layer above the graphic in the same shot does to it. A track matte
/// leaves less of that layer, and what is left does the same.
fn upper_unknown(layer: &TimelineVisualLayer) -> Option<OverlayUnknown> {
    let moves_below = layer.transition().backdrop.is_some();
    if drawn_params(layer).opacity <= 0.0 && !moves_below {
        None
    } else if matches!(layer.unmatted(), TimelineVisualLayer::Adjustment(_)) {
        Some(OverlayUnknown::AdjustmentLayer)
    } else if blend_mode(layer) != BlendMode::Normal {
        Some(OverlayUnknown::BlendMode)
    } else {
        moves_below.then_some(OverlayUnknown::UpperLayerGeometry)
    }
}

fn whole(raster: (u32, u32)) -> TitlePixelBounds {
    TitlePixelBounds {
        left: 0,
        top: 0,
        right: i32::try_from(raster.0).unwrap_or(i32::MAX),
        bottom: i32::try_from(raster.1).unwrap_or(i32::MAX),
    }
}

/// The rectangle after its raster is stretched over another one. Filtering
/// blends each pixel with its neighbours, so the picture reaches half a pixel
/// of the first raster further, which is many of a much larger one.
fn stretched(bounds: TitlePixelBounds, from: (u32, u32), to: (u32, u32)) -> TitlePixelBounds {
    let axis = |low: i32, high: i32, from: u32, to: u32| {
        let ratio = f64::from(to) / f64::from(from.max(1));
        #[allow(clippy::cast_possible_truncation, reason = "rasters fit an i32")]
        let edges = (
            ((f64::from(low) - 0.5) * ratio).floor() as i32,
            ((f64::from(high) + 0.5) * ratio).ceil() as i32,
        );
        edges
    };
    let (left, right) = axis(bounds.left, bounds.right, from.0, to.0);
    let (top, bottom) = axis(bounds.top, bounds.bottom, from.1, to.1);
    TitlePixelBounds {
        left,
        top,
        right,
        bottom,
    }
}

/// The part of the rectangle inside the layer's crop, if any is.
fn cropped(
    bounds: TitlePixelBounds,
    raster: (u32, u32),
    params: &LayerParams,
) -> Option<TitlePixelBounds> {
    let [left, right, top, bottom] = params.crop_insets().map(f64::from);
    let (width, height) = (f64::from(raster.0), f64::from(raster.1));
    #[allow(clippy::cast_possible_truncation, reason = "rasters fit an i32")]
    let kept = TitlePixelBounds {
        left: bounds.left.max((left * width).floor() as i32),
        top: bounds.top.max((top * height).floor() as i32),
        right: bounds.right.min(((1.0 - right) * width).ceil() as i32),
        bottom: bounds.bottom.min(((1.0 - bottom) * height).ceil() as i32),
    };
    (kept.left < kept.right && kept.top < kept.bottom).then_some(kept)
}
