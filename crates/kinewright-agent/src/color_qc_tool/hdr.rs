use super::{
    ColorQcArgs, ColorQcMatteRegionArgs, ScopeError, matte_proof, matte_region_scope,
    media_refusal, qc_refusal,
};
use kinewright_core::{
    Analysis, ColorDescription, ColorQcCheck, ColorQcError, DeliveryEncodeDepth, DeliveryLane,
    DeliveryTagSource, Document, MATTE_COVERAGE_ENCODING, MATTE_COVERAGE_SCALE, MatteProof,
    MediaError, TimeCode, TimelineRevision, WorkingProof, delivery_tag_check, hdr_qc,
};
use serde_json::{Value, json};
use std::sync::Arc;

pub(super) fn invalid_lane(lane: DeliveryLane, allowed: &str) -> ScopeError {
    ScopeError::new("color_qc_invalid_request", "Invalid QC delivery lane").with_details(json!({
        "field": "delivery_lane", "observed": lane, "allowed": allowed,
        "recovery_action": "Omit delivery_lane for the timeline default.",
    }))
}

fn delivery(args: &ColorQcArgs) -> Result<(DeliveryLane, DeliveryEncodeDepth), ScopeError> {
    let lane = args.delivery_lane.unwrap_or(DeliveryLane::SdrFromHdr);
    let depth = match lane {
        DeliveryLane::PreviewSdr => return Err(invalid_lane(lane, "sdr_from_hdr or youtube_hlg")),
        DeliveryLane::SdrFromHdr => args.delivery_bit_depth.unwrap_or_default(),
        DeliveryLane::YoutubeHlg => {
            if args.delivery_bit_depth == Some(DeliveryEncodeDepth::Eight) {
                return Err(ScopeError::new(
                    "color_qc_invalid_request",
                    "YouTube HLG requires 10 bits",
                )
                .with_details(json!({
                    "field": "delivery_bit_depth", "observed": args.delivery_bit_depth,
                    "allowed": "ten", "recovery_action": "Omit delivery_bit_depth or select ten.",
                })));
            }
            DeliveryEncodeDepth::Ten
        }
    };
    Ok((lane, depth))
}

fn refusal(error: hdr_qc::Error) -> ScopeError {
    use hdr_qc::Error;
    let (allowed, recovery) = match error {
        Error::InvalidProof {
            field: "full_resolution",
        } => {
            return qc_refusal(&ColorQcError::ProxyProofRefused {
                observed: "false".to_owned(),
                allowed: "true (a working proof always binds full resolution)",
            });
        }
        Error::EmptyPopulation => (
            "positive coverage inside the ROI",
            "Select a region with at least one covered pixel.",
        ),
        Error::InvalidRequest { field: "roi" } => (
            "a nonempty rectangle within 0..10000 basis points",
            "Correct or omit roi.",
        ),
        Error::InvalidRequest { .. } => (
            "a valid HDR delivery target",
            "Check the project colour settings and delivery lane.",
        ),
        Error::InvalidProof { .. } | Error::NonFinite => (
            "a full-resolution HDR proof with finite samples and matching coverage",
            "Render the selected frame again and check the proof metadata.",
        ),
    };
    ScopeError::new(error.code(), error.to_string()).with_details(json!({
        "field": error.field(), "observed": error.to_string(), "allowed": allowed, "recovery_action": recovery,
    }))
}

fn validate_matte(
    proof: &WorkingProof,
    region: ColorQcMatteRegionArgs,
    matte: &MatteProof,
) -> Result<(), ScopeError> {
    let meta = &matte.metadata;
    for (field, valid) in [
        ("matte_region.clip_id", meta.clip == region.clip_id),
        ("matte_region.effect_id", meta.effect == region.effect_id),
        ("matte_region.full_resolution", meta.render.full_resolution),
        (
            "matte_region.coverage_encoding",
            meta.coverage_encoding == MATTE_COVERAGE_ENCODING,
        ),
        (
            "matte_region.coverage_scale",
            meta.coverage_scale == MATTE_COVERAGE_SCALE,
        ),
        (
            "matte_region.raster_aspect_millionths",
            meta.raster_aspect_millionths == proof.metadata.raster_aspect_millionths,
        ),
    ] {
        if !valid {
            return Err(refusal(hdr_qc::Error::InvalidProof { field }));
        }
    }
    Ok(())
}

fn measure(
    document: &Document,
    proof: &WorkingProof,
    request: &hdr_qc::Request<'_>,
) -> Result<hdr_qc::Report, ScopeError> {
    let raster = (proof.image.width, proof.image.height);
    if raster != document.resolution {
        return Err(ScopeError::new(
            "color_qc_invalid_proof",
            "Working proof size differs from the project",
        )
        .with_details(json!({
            "field": "raster", "observed": raster, "allowed": document.resolution,
            "recovery_action": "Render the current document at full resolution.",
        })));
    }
    hdr_qc::measure(proof, &document.color_context, request).map_err(refusal)
}

fn delivery_settings(
    document: &Document,
    lane: DeliveryLane,
    depth: DeliveryEncodeDepth,
) -> kinewright_core::ExportSettings {
    let mut settings = kinewright_core::DeliveryProfile::SourceMaster.export_settings(
        document,
        depth,
        kinewright_core::ExportCancellation::for_agent_request(),
    );
    if lane == DeliveryLane::YoutubeHlg {
        settings.delivery_color = ColorDescription::youtube_hlg();
    }
    settings
}

pub(super) fn inspect(
    document: &Arc<Document>,
    revision: TimelineRevision,
    analysis: &dyn Analysis,
    args: &ColorQcArgs,
    at: TimeCode,
    checks: &[ColorQcCheck],
) -> Result<Value, ScopeError> {
    let (lane, depth) = delivery(args)?;
    if checks.contains(&ColorQcCheck::PerNode) {
        return Err(ScopeError::new(
            "color_qc_hdr_per_node_unavailable",
            "Per-node clipping attribution requires an SDR working space",
        )
            .with_details(json!({
                "field": "checks", "observed": "per_node", "allowed": "range, gamut, tags, skin (withheld)",
                "recovery_action": "Omit per_node to measure the composited HDR frame.",
            })));
    }
    let (proof, domains) = analysis
        .working_proof_with_domains_for_document(Arc::clone(document), at)
        .map_err(|error| media_refusal(&error, "working_proof"))?;
    let matte = args
        .matte_region
        .map(|region| {
            let matte = matte_proof(document, analysis, at, region)?;
            validate_matte(&proof, region, &matte)?;
            matte_region_scope(region, matte)
        })
        .transpose()?;
    let mut request = hdr_qc::Request::new(lane, depth, at.0);
    request.roi = args.roi;
    request.matte_region = matte.as_ref();
    let measured = measure(document, &proof, &request)?;
    let settings = delivery_settings(document, lane, depth);
    let mut assumptions = vec![
        "Full-resolution post-grade HDR working proof. Rates and means use every pixel in the ROI with positive matte coverage when scoped.",
        "Frame light is an estimate in nits after tone and gamut mapping. Programme maxima require a bound export.",
        "Predicted limited-range codes precede quantization, subsampling and encoding. Transform counts can overlap.",
        "Skin diagnostics require an SDR working space.",
        "Node input counts cover the full proof across placements, before compositing. Below and above can overlap. Outside counts their union.",
        "Curves use grade709 [-0.2, 1.2], wheels nominal grade709 [0, 1], qualifiers [0, Gmax], and primary tonal weights working RGB [0, 1] after exposure and white balance.",
    ];
    let tags = checks.contains(&ColorQcCheck::Tags).then(|| {
        assumptions.push("Pre-export tags compare the selected settings with the delivery contract. Both tag descriptions come from settings. No exported file was probed.");
        let expected = &settings.delivery_color;
        delivery_tag_check(expected, expected, DeliveryTagSource::MaterialisedExportSettings)
    });
    let mut report = json!(measured);
    report["delivery_bit_depth"] = json!(depth.bits());
    report["evidence_only"] = json!(true);
    report["visible_pixel_count"] = json!(measured.region.visible_pixel_count);
    report["transparent_pixel_count"] = json!(measured.region.transparent_pixel_count);
    report["non_finite_pixel_count"] = json!(measured.region.non_finite_pixel_count);
    report["tags"] = json!(tags);
    report["node_domains"] = json!(domains);
    // A full export may depend on footage outside this proof. Preserve
    // cancellation and admission refusals while omitting unverifiable peaks.
    let light = match analysis.programme_light_for_document(Arc::clone(document), &settings) {
        Ok(light) => light,
        Err(MediaError::Backend(_) | MediaError::OwnedExportInputUnavailable { .. }) => None,
        Err(error) => return Err(media_refusal(&error, "programme_light")),
    };
    if let Some(light) = light {
        assumptions.push("Programme peaks cover the complete source-master export at project rate and size before signal encoding. The frame ROI and matte do not restrict them.");
        report["programme_light"] = json!(light);
    }
    report["provenance"] = json!(proof.metadata);
    Ok(json!({
        "timeline_revision": revision.0, "evidence_only": true, "applied": false,
        "stage": measured.stage, "full_resolution": measured.full_resolution,
        "report": report, "assumptions": assumptions, "exceptions": [],
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kinewright_core::{
        ClipId, ColorContext, EffectId, HDR_WORKING_PROOF_ENCODING, MatteProofMetadata,
        MonitorProofMetadata, RgbaImage,
    };

    #[test]
    fn stale_or_malformed_working_proofs_cannot_satisfy_hdr_qc() {
        let mut proof = super::super::tests::measurable_proof();
        let mut document = Document {
            color_context: ColorContext::hdr_rec2020(),
            resolution: (2, 1),
            ..Document::default()
        };
        let request = hdr_qc::Request::new(DeliveryLane::YoutubeHlg, DeliveryEncodeDepth::Ten, 0);
        let refused = |doc: &Document, proof: &WorkingProof, field: &str, code: &str| {
            let error = measure(doc, proof, &request).unwrap_err();
            assert_eq!(error.code(), code);
            assert_eq!(error.details()["field"], field);
        };
        refused(&document, &proof, "encoding", "color_qc_invalid_proof");
        proof.metadata.encoding = HDR_WORKING_PROOF_ENCODING.to_owned();
        assert_eq!(
            measure(&document, &proof, &request)
                .unwrap()
                .light_estimate
                .pixel_count,
            2
        );
        document.resolution = (4, 2);
        refused(&document, &proof, "raster", "color_qc_invalid_proof");
        document.resolution = (2, 1);
        proof.metadata.render.full_resolution = false;
        refused(
            &document,
            &proof,
            "full_resolution",
            "color_qc_proxy_proof_refused",
        );
        proof.metadata.render.full_resolution = true;
        proof.image.pixels[0] = f32::NAN;
        refused(&document, &proof, "pixels", "color_qc_non_finite_sample");
    }

    #[test]
    fn matte_identity_and_scale_must_match_before_using_coverage() {
        let proof = super::super::tests::measurable_proof();
        let region = ColorQcMatteRegionArgs {
            clip_id: ClipId(1),
            effect_id: EffectId(7),
        };
        let mut matte = MatteProof {
            coverage: RgbaImage {
                width: 2,
                height: 1,
                pixels: vec![255; 8],
            },
            metadata: MatteProofMetadata {
                render: MonitorProofMetadata::test_double(),
                clip: region.clip_id,
                effect: region.effect_id,
                node_kind: "primary_correction".into(),
                coverage_encoding: MATTE_COVERAGE_ENCODING.into(),
                coverage_scale: MATTE_COVERAGE_SCALE,
                raster_aspect_millionths: proof.metadata.raster_aspect_millionths,
                matte_enabled: true,
                window_count: 1,
                qualifier_enabled: false,
            },
        };
        validate_matte(&proof, region, &matte).unwrap();
        for (query, field) in [
            (
                ColorQcMatteRegionArgs {
                    clip_id: ClipId(2),
                    ..region
                },
                "matte_region.clip_id",
            ),
            (
                ColorQcMatteRegionArgs {
                    effect_id: EffectId(8),
                    ..region
                },
                "matte_region.effect_id",
            ),
        ] {
            assert_eq!(
                validate_matte(&proof, query, &matte).unwrap_err().details()["field"],
                field
            );
        }
        matte.metadata.coverage_scale = 1;
        assert_eq!(
            validate_matte(&proof, region, &matte)
                .unwrap_err()
                .details()["field"],
            "matte_region.coverage_scale"
        );
    }

    #[test]
    fn abandoning_qc_interrupts_the_matching_programme_lookup() {
        let request = kinewright_core::AgentCancel::default();
        let settings = request.scope(|| {
            delivery_settings(
                &Document::default(),
                DeliveryLane::YoutubeHlg,
                DeliveryEncodeDepth::Ten,
            )
        });
        let unrelated = delivery_settings(
            &Document::default(),
            DeliveryLane::SdrFromHdr,
            DeliveryEncodeDepth::Ten,
        );
        assert!(!settings.cancellation.is_cancelled());
        request.cancel();
        assert!(settings.cancellation.is_cancelled());
        assert!(!unrelated.cancellation.is_cancelled());
    }
}
