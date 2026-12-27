use std::sync::Arc;

use kinewright_core::{
    Analysis, DeliveryLane, Document, HDR_WORKING_PROOF_ENCODING, IntentParams,
    MonitorProofMetadata, MonitorProofRenderKind, Operation, SolidColor, TimeCode, Track,
    TrackKind, WORKING_PROOF_STAGE, apply_batch, eetf_to_target, hlg_gamma, hlg_output, s_white,
    scene_to_display,
};

use super::{HdrEvalRequest, HdrImport, Insertion, SdrRegression};

pub(super) fn import(
    request: &HdrEvalRequest,
    analysis: &dyn Analysis,
    document: &Document,
) -> Result<HdrImport, String> {
    let asset = document
        .asset(request.source_asset)
        .ok_or_else(|| format!("missing source asset {}", request.source_asset.0))?;
    let raw = analysis
        .probe(&asset.path)
        .map_err(|error| error.to_string())?;
    if asset.source_fingerprint != raw.source_fingerprint
        || asset.color_description != raw.color_description
    {
        return Err("source bytes or colour description differ from the original probe".into());
    }
    let source = document
        .color_context
        .management
        .resolve_source(asset)
        .map_err(|error| error.to_string())?;
    Ok(HdrImport {
        profile: source.profile,
        assumption: source
            .profile_assumption
            .ok_or("no source white-point assumption")?,
        raw_white: raw.color_description.white_point,
    })
}

fn add_swatch(document: &mut Document, at: TimeCode, [r, g, b]: [u8; 3]) -> Result<(), String> {
    let id = document
        .next_track_id()
        .map_err(|error| error.to_string())?;
    apply_batch(
        document,
        &[
            Operation::AddTrack {
                track: Track {
                    id,
                    kind: TrackKind::Video,
                    name: None,
                    sync_lock: true,
                    clips: Vec::new(),
                },
            },
            Operation::AddSolidClip {
                track: id,
                timeline_start: at,
                duration: TimeCode(1),
                color: SolidColor { r, g, b },
            },
        ],
    )
    .map_err(|error| error.to_string())
}

fn check_raster(
    metadata: &MonitorProofMetadata,
    size: (u32, u32),
    expected: (u32, u32),
    samples: usize,
) -> Result<(), String> {
    if metadata.render_kind != MonitorProofRenderKind::GpuPreview
        || !metadata.full_resolution
        || size != expected
        || samples == 0
        || (size.0 as usize)
            .checked_mul(size.1 as usize)
            .and_then(|n| n.checked_mul(4))
            != Some(samples)
    {
        return Err(format!(
            "expected a full {expected:?} renderer proof, got {size:?}, {samples} samples"
        ));
    }
    Ok(())
}

pub(super) fn insertion(
    request: &HdrEvalRequest,
    analysis: &dyn Analysis,
    document: &Document,
) -> Result<Insertion, String> {
    let at = request.insertion_frame;
    if !(TimeCode::ZERO..document.duration).contains(&at) {
        return Err(format!(
            "insertion frame {} outside 0..{}",
            at.0, document.duration.0
        ));
    }
    if request.lane != DeliveryLane::YoutubeHlg {
        return Err(format!("cannot measure HLG white on {:?}", request.lane));
    }
    let mut inserted = document.clone();
    add_swatch(&mut inserted, at, [255; 3])?;
    let proof = analysis
        .working_proof_for_document(Arc::new(inserted), at)
        .map_err(|error| error.to_string())?;
    let image = proof.image;
    check_raster(
        &proof.metadata.render,
        (image.width, image.height),
        document.resolution,
        image.pixels.len(),
    )?;
    if proof.metadata.stage != WORKING_PROOF_STAGE
        || proof.metadata.encoding != HDR_WORKING_PROOF_ENCODING
    {
        return Err("expected a scene-linear Rec.2020 working proof".into());
    }
    let pixels = image.pixels.as_chunks::<4>().0;
    let [r, g, b, alpha] = pixels[0];
    if ![r, g, b].iter().all(|c| c.is_finite())
        || alpha.to_bits() != 1_f32.to_bits()
        || !pixels
            .iter()
            .all(|p| p.map(f32::to_bits) == pixels[0].map(f32::to_bits))
    {
        return Err("the inserted solid did not produce a finite, opaque uniform proof".into());
    }
    Ok(Insertion {
        white_bit_equal_working_1: [r, g, b].map(f32::to_bits) == [1_f32.to_bits(); 3],
        hlg_signal: signal(document, [r, g, b])?,
    })
}

// Measure before integer packing. A decoded ten-bit code cannot resolve 1e-5.
fn signal(document: &Document, working: [f32; 3]) -> Result<f32, String> {
    let management = &document.color_context.management;
    let reference = management.working_reference;
    let target = management
        .resolve_output(DeliveryLane::YoutubeHlg)
        .map_err(|e| e.to_string())?;
    let IntentParams::Eetf {
        source_ceiling_nits: Some(ceiling),
    } = target.tone_intent.params
    else {
        return Err("HLG delivery did not resolve its source ceiling".into());
    };
    let nits = |n| {
        u16::try_from(n)
            .map(f32::from)
            .map_err(|_| format!("invalid luminance {n}"))
    };
    let peak = nits(reference.peak_nits)?;
    let gamma = reference.gamma().map_err(|e| e.to_string())?;
    let white =
        s_white(nits(reference.reference_white_nits)?, peak, gamma).map_err(|e| e.to_string())?;
    let mut display =
        scene_to_display(working.map(|w| w * white), peak, gamma).map_err(|e| e.to_string())?;
    let target_peak = nits(target.target_peak_nits.ok_or("unresolved HLG peak")?)?;
    for channel in &mut display {
        *channel = eetf_to_target(*channel, nits(ceiling)?, target_peak)
            .map_err(|e| e.to_string())?
            .value;
    }
    let target_gamma = hlg_gamma(target_peak).map_err(|e| e.to_string())?;
    Ok(hlg_output(display, target_peak, target_gamma)
        .map_err(|e| e.to_string())?
        .signal[0])
}

pub(super) fn sdr(analysis: &dyn Analysis) -> Result<SdrRegression, String> {
    // Independent sRGB EOTF then BT.709 OETF, rounded to eight bits.
    const SIZE: (u32, u32) = (64, 64);
    const EXPECTED: [u8; 4] = [3, 91, 206, 255];
    let mut chart = Document {
        resolution: SIZE,
        ..Document::default()
    };
    add_swatch(&mut chart, TimeCode::ZERO, [8, 105, 211])?;
    let proof = analysis
        .monitor_proof_for_document(Arc::new(chart), TimeCode::ZERO)
        .map_err(|e| e.to_string())?;
    let image = proof.image;
    check_raster(
        &proof.metadata,
        (image.width, image.height),
        SIZE,
        image.pixels.len(),
    )?;
    Ok(SdrRegression {
        byte_equal: image
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .all(|pixel| *pixel == EXPECTED),
    })
}
