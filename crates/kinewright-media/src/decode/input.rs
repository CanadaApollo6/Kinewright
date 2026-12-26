//! CC8 source signal → timeline working light. The source reference is
//! fixed here, before a decoder is handed to a reader or reused for a seek.

use half::f16;
use kinewright_core::{
    AssetId, BT709_TO_BT2020, BT2020_TO_BT709, Cc8KernelError, ColorDescription, ColorFailureKind,
    ColorManagement, ColorRenderLocation, ColorSourceProfile, ColorSourceProfileAssumption,
    ColorTransfer, CompressDest, DeliveryLane, IntentId, IntentParams, MediaAsset, MediaError,
    OpError, SourceInterpretation, WorkingReference, apply_matrix, classify_source_with_assumption,
    display_to_scene, eetf_to_target, gamut_compress, hlg_inverse_oetf, normative_d65_assumption,
    pq_eotf, s_white, scene_to_display, scene_to_working,
};

use crate::color_pipeline::decode_srgb;

#[derive(Debug, Clone)]
pub(crate) struct ResolvedInput {
    pub(super) description: ColorDescription,
    pub(super) assumption: Option<ColorSourceProfileAssumption>,
    pub(super) transform: Option<InputTransform>,
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct InputCounts {
    pub(crate) below_black_channels: u64,
    pub(crate) clipped_channels: u64,
    pub(crate) compressed_pixels: u64,
    pub(crate) clamped_luma_pixels: u64,
}

#[derive(Debug, Clone, Copy)]
struct Reference {
    white: f32,
    peak: f32,
    gamma: f32,
    scene_white: f32,
}

#[derive(Debug, Clone, Copy)]
enum Light {
    Hlg,
    Pq,
    Insert {
        srgb: bool,
        scene_matching: bool,
    },
    ToSdr {
        hlg: bool,
        ceiling: f32,
        target: f32,
    },
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct InputTransform {
    asset: Option<AssetId>,
    reference: Reference,
    light: Light,
}

fn settings_error(error: &OpError, asset: AssetId) -> MediaError {
    let (field, observed, allowed) = match error {
        OpError::InvalidColorManagement {
            field,
            observed,
            allowed,
            ..
        } => (*field, observed.clone(), *allowed),
        _ => (
            "input_intent",
            error.to_string(),
            "a supported source interpretation",
        ),
    };
    MediaError::ColorContextInvalid {
        field,
        observed,
        allowed,
        reason: ColorFailureKind::Settings,
        location: Some(Box::new(ColorRenderLocation {
            asset: Some(asset),
            frame: None,
        })),
    }
}

// Core's operation boundary reports all resolution failures as settings.
// Reclassify only the failed effective description to recover the typed
// source cause, without treating a bad reference or intent as a probe error.
fn resolution_error(
    management: &ColorManagement,
    asset: &MediaAsset,
    error: &OpError,
) -> MediaError {
    let mut desc = asset.color_description.clone();
    if let Some(SourceInterpretation::Explicit {
        primaries,
        transfer,
        white,
        ..
    }) = management.sources.get(&asset.id)
    {
        desc.primaries.clone_from(primaries);
        desc.transfer.clone_from(transfer);
        desc.white_point.clone_from(white);
    }
    if let Err(cause) = classify_source_with_assumption(&desc, normative_d65_assumption(&desc))
        && matches!(error, OpError::InvalidColorManagement { field, .. } if *field == cause.field())
    {
        return MediaError::SourceColor(cause);
    }
    settings_error(error, asset.id)
}

fn sample_error(asset: Option<AssetId>, error: Cc8KernelError) -> MediaError {
    MediaError::ColorContextInvalid {
        field: "source_sample",
        observed: error.to_string(),
        allowed: "finite working samples representable in binary16",
        reason: ColorFailureKind::NonFiniteSample,
        location: Some(Box::new(ColorRenderLocation { asset, frame: None })),
    }
}

#[allow(
    clippy::cast_precision_loss,
    reason = "Core bounds resolved references to 10000 nits"
)]
impl Reference {
    fn new(reference: WorkingReference, gamma: f32) -> Result<Self, Cc8KernelError> {
        let white = reference.reference_white_nits as f32;
        let peak = reference.peak_nits as f32;
        Ok(Self {
            white,
            peak,
            gamma,
            scene_white: s_white(white, peak, gamma)?,
        })
    }
}

impl ResolvedInput {
    pub(super) fn legacy(
        description: &ColorDescription,
        assumption: Option<ColorSourceProfileAssumption>,
    ) -> Self {
        Self {
            description: description.clone(),
            assumption,
            transform: None,
        }
    }

    #[allow(
        clippy::cast_precision_loss,
        reason = "Core bounds resolved targets to 10000 nits"
    )]
    #[cfg_attr(
        not(test),
        allow(dead_code, reason = "S3 renderer wiring follows decoder admission")
    )]
    pub(crate) fn new(
        management: &ColorManagement,
        asset: &MediaAsset,
    ) -> Result<Self, MediaError> {
        let source = management
            .resolve_source(asset)
            .map_err(|error| resolution_error(management, asset, &error))?;
        let light = match source.input_intent.id {
            IntentId::None if !source.profile.is_hdr() => None,
            IntentId::None => Some(Light::Hlg),
            IntentId::DisplayToScene => Some(Light::Pq),
            IntentId::AppearancePreserving | IntentId::SceneMatching => Some(Light::Insert {
                srgb: source.description.transfer == ColorTransfer::Srgb,
                scene_matching: source.input_intent.id == IntentId::SceneMatching,
            }),
            IntentId::EetfToTarget => {
                let IntentParams::Eetf {
                    source_ceiling_nits: Some(ceiling),
                } = source.input_intent.params
                else {
                    unreachable!("Core resolves the input EETF ceiling")
                };
                let preview = management
                    .resolve_output(DeliveryLane::PreviewSdr)
                    .map_err(|error| settings_error(&error, asset.id))?;
                Some(Light::ToSdr {
                    hlg: source.profile == ColorSourceProfile::HlgRec2020,
                    ceiling: ceiling as f32,
                    target: preview.target_peak_nits.expect("resolved SDR target") as f32,
                })
            }
            IntentId::GamutCompress | IntentId::HlgOutput | IntentId::HardClipInspect => {
                unreachable!("Core excludes output intents from resolved sources")
            }
        };
        let transform = if let Some(light) = light {
            Some(InputTransform {
                asset: Some(asset.id),
                reference: Reference::new(source.reference, source.gamma)
                    .map_err(|error| sample_error(Some(asset.id), error))?,
                light,
            })
        } else {
            None
        };
        Ok(Self {
            description: source.description,
            assumption: source.profile_assumption,
            transform,
        })
    }
}

fn hlg([r, g, b]: [f32; 3]) -> Result<[f32; 3], Cc8KernelError> {
    Ok([
        hlg_inverse_oetf(r)?,
        hlg_inverse_oetf(g)?,
        hlg_inverse_oetf(b)?,
    ])
}

// PQ and SDR insertion define no light below black. Count signal
// undershoot before decoding. Signed HLG bypasses this step.
fn above_black(signal: [f32; 3], counts: &mut InputCounts) -> [f32; 3] {
    signal.map(|v| {
        if v.is_finite() && v < 0.0 {
            counts.below_black_channels += 1;
            0.0
        } else {
            v
        }
    })
}

fn pq(signal: [f32; 3], counts: &mut InputCounts) -> Result<[f32; 3], Cc8KernelError> {
    let [r, g, b] = above_black(signal, counts);
    Ok([pq_eotf(r)?, pq_eotf(g)?, pq_eotf(b)?])
}

fn scene_709(v: f32) -> f32 {
    if v < 0.081_242_86 {
        v / 4.5
    } else {
        ((v + 0.099_296_8) / 1.099_296_8).powf(1.0 / 0.45)
    }
}

impl InputTransform {
    /// Description-only opens have always produced legacy SDR working frames.
    pub(crate) fn default_sdr(profile: ColorSourceProfile) -> Self {
        let reference = WorkingReference::default();
        let reference = Reference::new(reference, reference.gamma().expect("default gamma"))
            .expect("default reference");
        Self {
            asset: None,
            reference,
            light: Light::ToSdr {
                hlg: profile == ColorSourceProfile::HlgRec2020,
                ceiling: reference.peak,
                target: 100.0,
            },
        }
    }

    pub(super) fn working(
        self,
        signal: [f32; 3],
        counts: &mut InputCounts,
    ) -> Result<[f32; 3], Cc8KernelError> {
        let Reference {
            white,
            peak,
            gamma,
            scene_white,
        } = self.reference;
        match self.light {
            Light::Hlg => scene_to_working(hlg(signal)?, scene_white),
            Light::Pq => scene_to_working(
                display_to_scene(pq(signal, counts)?, peak, gamma)?,
                scene_white,
            ),
            Light::Insert {
                srgb,
                scene_matching,
            } => {
                let signal = above_black(signal, counts);
                if signal.map(f32::to_bits) == [1.0_f32.to_bits(); 3] {
                    return Ok([1.0; 3]);
                }
                let linear = if srgb {
                    signal.map(decode_srgb)
                } else if scene_matching {
                    signal.map(scene_709)
                } else {
                    signal.map(|v| v.powf(2.4))
                };
                let rec2020 = apply_matrix(BT709_TO_BT2020, linear)?;
                if scene_matching {
                    return Ok(rec2020);
                }
                // The display ratios already divide out the SDR peak.
                // Invert with Rec.2020 luma, after converting the primaries.
                let display = rec2020.map(|v| v * white);
                scene_to_working(display_to_scene(display, peak, gamma)?, scene_white)
            }
            Light::ToSdr {
                hlg: is_hlg,
                ceiling,
                target,
            } => {
                let [r, g, b] = if is_hlg {
                    scene_to_display(hlg(signal)?, peak, gamma)?
                } else {
                    pq(signal, counts)?
                };
                let mut tone = |v| {
                    eetf_to_target(v, ceiling, target).map(|mapped| {
                        counts.clipped_channels += u64::from(mapped.clipped);
                        mapped.value
                    })
                };
                let rgb = apply_matrix(BT2020_TO_BT709, [tone(r)?, tone(g)?, tone(b)?])?;
                let fitted = gamut_compress(
                    rgb,
                    CompressDest::Sdr {
                        target_peak: target,
                    },
                )?;
                counts.compressed_pixels += u64::from(fitted.compressed);
                counts.clamped_luma_pixels += u64::from(fitted.y_clamped);
                Ok(fitted.value.map(|v| v / target))
            }
        }
    }

    pub(super) fn pixel(
        self,
        signal: [f32; 3],
        alpha: f32,
        counts: &mut InputCounts,
    ) -> Result<[f16; 4], MediaError> {
        let [r, g, b] = self
            .working(signal, counts)
            .map_err(|error| sample_error(self.asset, error))?;
        let stored = [r, g, b, alpha].map(f16::from_f32);
        if !stored.iter().all(|v| v.is_finite()) {
            return Err(sample_error(
                self.asset,
                Cc8KernelError::NonFiniteResult {
                    function: "working_frame",
                },
            ));
        }
        Ok(stored)
    }
}
