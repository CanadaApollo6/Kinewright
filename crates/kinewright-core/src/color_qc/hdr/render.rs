//! The two delivery branches of Media's managed output, retaining the
//! destination RGB just before the gamut fit for the triangle measurement.

use super::{Error, Request};
use crate::{
    BT2020_TO_BT709, Cc8KernelError, ColorContext, CompressDest, DeliveryEncodeDepth, DeliveryLane,
    GamutOutput, IntentParams, OpError, OutputTarget, WorkingSpace, apply_matrix, eetf_to_target,
    gamut_compress, hlg_gamma, hlg_output, s_white, scene_to_display,
};

pub(super) struct Transform {
    pub target: OutputTarget,
    pub target_peak: f32,
    project_peak: f32,
    project_gamma: f32,
    scene_white: f32,
    source_ceiling: f32,
    hlg_gamma: Option<f32>,
}

pub(super) struct Pixel {
    pub destination: [f32; 3],
    pub fit: GamutOutput<f32>,
    pub signal: [f32; 3],
    pub clipped: bool,
}

impl Transform {
    #[allow(
        clippy::cast_precision_loss,
        reason = "Validated peaks and ceilings are at most 10000 nits"
    )]
    pub fn new(context: &ColorContext, request: &Request<'_>) -> Result<Self, Error> {
        let reference = context.management.working_reference;
        if reference.space != WorkingSpace::Hdr2020 {
            return Err(Error::InvalidRequest {
                field: "working_space",
            });
        }
        match request.lane {
            DeliveryLane::PreviewSdr => return Err(Error::InvalidRequest { field: "lane" }),
            DeliveryLane::YoutubeHlg if request.delivery_bit_depth != DeliveryEncodeDepth::Ten => {
                return Err(Error::InvalidRequest {
                    field: "delivery_bit_depth",
                });
            }
            DeliveryLane::SdrFromHdr | DeliveryLane::YoutubeHlg => {}
        }
        let settings = |error| Error::InvalidRequest {
            field: match error {
                OpError::InvalidColorManagement { field, .. } => field,
                _ => "color_context",
            },
        };
        context.validate_management().map_err(settings)?;
        let target = context
            .management
            .resolve_output(request.lane)
            .map_err(settings)?;
        let Some(peak) = target.target_peak_nits else {
            return Err(Error::InvalidRequest {
                field: "target_peak_nits",
            });
        };
        let IntentParams::Eetf {
            source_ceiling_nits: Some(ceiling),
        } = target.tone_intent.params
        else {
            return Err(Error::InvalidRequest {
                field: "tone_intent",
            });
        };
        let target_peak = peak as f32;
        let project_peak = reference.peak_nits as f32;
        let project_gamma = reference.gamma().map_err(settings)?;
        let scene_white = s_white(
            reference.reference_white_nits as f32,
            project_peak,
            project_gamma,
        )
        .map_err(|_| Error::InvalidRequest {
            field: "working_reference",
        })?;
        let hlg_gamma = (request.lane == DeliveryLane::YoutubeHlg)
            .then(|| hlg_gamma(target_peak))
            .transpose()
            .map_err(|_| Error::InvalidRequest {
                field: "target_peak_nits",
            })?;
        Ok(Self {
            target,
            target_peak,
            project_peak,
            project_gamma,
            scene_white,
            source_ceiling: ceiling as f32,
            hlg_gamma,
        })
    }

    pub fn pixel(&self, working: [f32; 3]) -> Result<Pixel, Cc8KernelError> {
        let scene = working.map(|w| w * self.scene_white);
        let mut rgb = scene_to_display(scene, self.project_peak, self.project_gamma)?;
        let mut clipped = false;
        for component in &mut rgb {
            let tone = eetf_to_target(*component, self.source_ceiling, self.target_peak)?;
            *component = tone.value;
            clipped |= tone.clipped;
        }
        if let Some(gamma) = self.hlg_gamma {
            let output = hlg_output(rgb, self.target_peak, gamma)?;
            return Ok(Pixel {
                destination: rgb,
                fit: output.fit,
                signal: output.signal,
                clipped,
            });
        }

        // Match managed_output::fit_rec709. Rounded matrix coefficients
        // would otherwise count exact neutral white as a gamut compression.
        let [r, g, b] = rgb;
        let (destination, fit) = if r.to_bits() == g.to_bits()
            && r.to_bits() == b.to_bits()
            && (0.0..=self.target_peak).contains(&r)
        {
            (
                rgb,
                GamutOutput {
                    value: rgb,
                    compressed: false,
                    y_clamped: false,
                },
            )
        } else {
            let destination = apply_matrix(BT2020_TO_BT709, rgb)?;
            let fit = gamut_compress(
                destination,
                CompressDest::Sdr {
                    target_peak: self.target_peak,
                },
            )?;
            (destination, fit)
        };
        let signal = fit
            .value
            .map(|c| (c / self.target_peak).clamp(0., 1.).powf(1. / 2.4));
        Ok(Pixel {
            destination,
            fit,
            signal,
            clipped,
        })
    }
}
