use std::sync::Arc;

use super::{
    NormalizedRoi, SamplingResolution, ScopeError, VideoScopesV2Args, attach_matte_region,
    ensure_document_media_available, matte_failure, select_frames, waveform_columns,
};
use kinewright_core::{
    AgentCancel, Analysis, Document, MatteProof, MediaError, TimeCode, TimelineRevision,
    WorkingProof, WorkingProofMetadata,
    hdr_scopes::{Accumulator, Error, Evidence, Request, STAGE, UNITS, measure},
};
use serde_json::{Value, json};

const RENDERER: &str = "analysis.working_proof_for_document";

fn refusal(error: Error) -> ScopeError {
    ScopeError::new(error.code(), error.to_string())
        .with_details(json!({"field": error.field(), "stage": STAGE}))
}

fn render_failure(error: &MediaError, frame: TimeCode) -> ScopeError {
    let code = match error {
        MediaError::Cancelled => "cancelled",
        _ => error.recovery_code().unwrap_or("scope_render_failed"),
    };
    let mut details = match error {
        MediaError::ColorContextInvalid {
            field,
            observed,
            allowed,
            location,
            reason,
        } => json!({
            "field": field, "observed": observed, "allowed": allowed, "reason": reason,
            "asset_id": location.as_ref().and_then(|loc| loc.asset),
            "frame": location.as_ref().and_then(|loc| loc.frame),
        }),
        MediaError::SourceColorForAsset(source) => json!({
            "asset_id": source.asset, "field": source.error.field(),
            "observed": source.error.observed(), "allowed": source.error.allowed_values(),
            "description": source.description, "assumption": source.assumption,
        }),
        MediaError::SourceColor(source) => json!({
            "field": source.field(), "observed": source.observed(), "allowed": source.allowed_values(),
        }),
        _ => json!({"field": "working_proof", "observed": error.to_string()}),
    };
    details["project_frame"] = json!(frame.0);
    details["stage"] = json!(STAGE);
    ScopeError::new(
        code,
        format!("Could not measure project frame {frame}: {error}"),
    )
    .with_details(details)
}

fn check_cancel(frame: TimeCode) -> Result<(), ScopeError> {
    if AgentCancel::current().is_some_and(|token| token.is_cancelled()) {
        return Err(render_failure(&MediaError::Cancelled, frame));
    }
    Ok(())
}

fn working_proof(
    document: &Arc<Document>,
    analysis: &dyn Analysis,
    frame: TimeCode,
) -> Result<WorkingProof, ScopeError> {
    let proof = analysis
        .working_proof_for_document(Arc::clone(document), frame)
        .map_err(|error| render_failure(&error, frame))?;
    check_cancel(frame)?;
    let raster = (proof.image.width, proof.image.height);
    if raster != document.resolution {
        return Err(refusal(Error::InvalidProof {
            field: "source_resolution",
        })
        .with_details(json!({
            "field": "source_resolution", "stage": STAGE, "project_frame": frame.0,
            "observed": raster, "allowed": document.resolution,
        })));
    }
    Ok(proof)
}

fn matte_proof(
    document: &Arc<Document>,
    analysis: &dyn Analysis,
    frame: TimeCode,
    args: &VideoScopesV2Args,
) -> Result<Option<MatteProof>, ScopeError> {
    args.matte_region
        .map(|region| {
            analysis
                .matte_proof_for_document(
                    Arc::clone(document),
                    frame,
                    region.clip_id,
                    region.effect_id,
                )
                .map_err(|error| match error {
                    MediaError::Cancelled => render_failure(&error, frame),
                    _ => matte_failure(&error, frame, region),
                })
        })
        .transpose()
}

fn provenance(metadata: &WorkingProofMetadata) -> Value {
    let mut value = json!(metadata.render);
    value["mode"] = json!("full_resolution");
    value["renderer"] = json!(RENDERER);
    value["stage"] = json!(metadata.stage);
    value["encoding"] = json!(metadata.encoding);
    value
}

fn sample(frame: TimeCode, proof: &Value, evidence: &Evidence) -> Value {
    let mut result = json!({
        "project_frame": frame.0,
        "image": evidence.metadata.source_resolution,
        "metadata": evidence.metadata,
        "statistics": evidence.statistics,
        "provenance": proof,
    });
    attach_matte_region(&mut result, evidence.metadata.matte_region.as_ref());
    result
}

fn empty_sample(
    frame: TimeCode,
    proof: &Value,
    matte: Option<&MatteProof>,
) -> Result<Value, ScopeError> {
    let mut result = json!({
        "project_frame": frame.0, "provenance": proof, "statistics": null,
        "code": Error::EmptyPopulation.code(),
    });
    if let Some(matte) = matte {
        let coverage =
            kinewright_core::matte_coverage_statistics(&matte.coverage).map_err(|_| {
                refusal(Error::InvalidProof {
                    field: "matte_region.coverage",
                })
            })?;
        let region = kinewright_core::MatteRegionDescription::new(
            matte.metadata.clip,
            matte.metadata.effect,
            coverage.covered_pixel_count,
        );
        attach_matte_region(&mut result, Some(&region));
    }
    Ok(result)
}

fn scope_request(
    document: &Document,
    args: &VideoScopesV2Args,
    roi: NormalizedRoi,
) -> Result<Request, ScopeError> {
    let resolution = SamplingResolution::parse(
        args.resolution.as_deref(),
        args.proxy_sampling,
        args.max_width,
    )?;
    if resolution.proxy {
        return Err(ScopeError::new("unsupported_sampling_resolution", "HDR scopes require full resolution.")
            .with_details(json!({"field": "resolution", "stage": STAGE, "observed": "proxy", "allowed": "full_resolution"})));
    }
    let columns = waveform_columns(args.columns)?;
    let mut request = Request::new(document.color_context.management.working_reference);
    request.roi = roi.core()?;
    request.bins = args.bins;
    request.columns = args.include_grids.unwrap_or(true).then_some(columns);
    request.matte_region = args
        .matte_region
        .map(|region| (region.clip_id, region.effect_id));
    Ok(request)
}

pub(super) fn scopes(
    document: &Arc<Document>,
    revision: TimelineRevision,
    analysis: &dyn Analysis,
    args: &VideoScopesV2Args,
) -> Result<Value, ScopeError> {
    let selection = select_frames(
        document.duration,
        args.timecode,
        args.range.as_ref(),
        args.frames.as_deref(),
        args.step_frames,
    )?;
    let roi = NormalizedRoi::validate(args.roi.as_ref())?;
    let request = scope_request(document, args, roi)?;
    let mut aggregate = Accumulator::new(&request).map_err(|error| {
        let mut failure = refusal(error);
        if error.field() == "bins" {
            failure.details["observed"] = json!(args.bins);
            failure.details["allowed"] = json!(kinewright_core::hdr_scopes::BINS);
        }
        failure
    })?;
    check_cancel(selection.frames[0])?;
    ensure_document_media_available(document, analysis)?;
    let mut proofs = Vec::with_capacity(selection.frames.len());
    let mut samples = Vec::with_capacity(selection.frames.len());
    for &frame in &selection.frames {
        check_cancel(frame)?;
        let proof = working_proof(document, analysis, frame)?;
        let matte = matte_proof(document, analysis, frame, args)?;
        check_cancel(frame)?;
        aggregate
            .push(frame.0, &proof, matte.as_ref())
            .map_err(|error| {
                let mut failure = refusal(error);
                failure.details["project_frame"] = json!(frame.0);
                failure
            })?;
        let provenance = provenance(&proof.metadata);
        if selection.frames.len() > 1 {
            let single = Request {
                columns: None,
                ..request
            };
            match measure(&single, frame.0, &proof, matte.as_ref()) {
                Ok(evidence) => samples.push(sample(frame, &provenance, &evidence)),
                Err(Error::EmptyPopulation) => {
                    samples.push(empty_sample(frame, &provenance, matte.as_ref())?);
                }
                Err(error) => return Err(refusal(error)),
            }
        }
        proofs.push(json!({"project_frame": frame.0, "resolution": provenance}));
        check_cancel(frame)?;
    }
    let evidence = aggregate.finish().map_err(refusal)?;
    if let [frame] = selection.frames.as_slice() {
        samples.push(sample(*frame, &proofs[0]["resolution"], &evidence));
    }
    let mut value = json!({
        "timeline_revision": revision.0,
        "stage": STAGE,
        "requested_stage": args.stage,
        "render_stage": kinewright_core::WORKING_PROOF_STAGE,
        "units": UNITS,
        "resolution": {
            "mode": "full_resolution",
            "renderer": RENDERER,
            "full_resolution": true,
            "max_width": null,
        },
        "full_resolution": true,
        "roi": roi.value(),
        "temporal": selection.value(),
        "provenance": {
            "timeline_revision": revision.0,
            "document_resolution": evidence.metadata.source_resolution,
            "stage_requested": args.stage,
            "stage_measured": STAGE,
            "samples": proofs,
            "scope_engine": "kinewright_core::hdr_scopes",
        },
        "core_evidence": evidence,
        "grids_omitted": request.columns.is_none(),
        "sample_results": samples,
    });
    if let Some(matte) = evidence.metadata.matte_region.as_ref() {
        attach_matte_region(&mut value, Some(matte));
        value["provenance"]["matte_region"] = json!(matte);
    }
    Ok(value)
}
