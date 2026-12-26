use std::sync::{
    Arc, Weak,
    atomic::{AtomicBool, Ordering},
};

use kinewright_core::{
    Analysis, DeliveryEncodeDepth, DeliveryLane, Document, LegacyMediaIdentity,
    MATTE_COVERAGE_ENCODING, MATTE_COVERAGE_SCALE, MatteProof, MatteRegionDescription,
    MatteRegionScope, MediaError, WorkingProof, WorkingProofMetadata, hdr_qc,
    matte_coverage_statistics,
};
use kinewright_media::owned_io::PlaybackInputs;

use super::{ColorQcKey, MatteTarget, ScopeRoi, WorkerError, WorkingProofCache};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Delivery {
    Sdr(DeliveryEncodeDepth),
    YoutubeHlg,
}

impl Delivery {
    pub(super) const fn settings(self) -> (DeliveryLane, DeliveryEncodeDepth) {
        match self {
            Self::Sdr(depth) => (DeliveryLane::SdrFromHdr, depth),
            Self::YoutubeHlg => (DeliveryLane::YoutubeHlg, DeliveryEncodeDepth::Ten),
        }
    }
}

// Retaining a proof must not keep a Studio lease or a project alive.
#[derive(Clone)]
pub(crate) struct Source {
    document: Weak<Document>,
    legacy: Option<LegacyMediaIdentity>,
    studio: Weak<PlaybackInputs>,
}

impl PartialEq for Source {
    fn eq(&self, other: &Self) -> bool {
        self.document.ptr_eq(&other.document)
            && self.legacy == other.legacy
            && self.studio.ptr_eq(&other.studio)
    }
}

impl Source {
    pub(crate) fn for_session(session: &crate::project::ProjectSession) -> Self {
        Self {
            document: Arc::downgrade(session.view()),
            legacy: session.legacy_media().map(|grant| grant.identity()),
            studio: session
                .studio
                .manual_inputs
                .as_ref()
                .map(Arc::downgrade)
                .unwrap_or_default(),
        }
    }

    pub(crate) fn available(&self) -> bool {
        self.legacy.is_some()
            || self
                .studio
                .upgrade()
                .is_some_and(|inputs| inputs.check_local_grant().is_ok())
    }

    // The owner check can contact the Studio host. Only run it on the worker.
    pub(super) fn check(&self, analysis: &dyn Analysis) -> Result<(), MediaError> {
        if let Some(identity) = self.legacy {
            if analysis.visual_cache_identity() == Some(identity) {
                return Ok(());
            }
            return Err(MediaError::MediaAdmissionRequired);
        }
        self.studio
            .upgrade()
            .ok_or(MediaError::MediaAdmissionRequired)?
            .check_read_authority()
    }
}

pub(super) struct Measurement {
    pub report: hdr_qc::Report,
    pub metadata: WorkingProofMetadata,
    pub programme: Option<kinewright_core::ProgrammeLight>,
    pub domains: Option<Arc<[kinewright_core::NodeDomainReport]>>,
}

pub(super) fn measure(
    analysis: &dyn Analysis,
    cache: &WorkingProofCache,
    document: &Arc<Document>,
    source: &Source,
    key: ColorQcKey,
    cancelled: &AtomicBool,
) -> Result<Box<Measurement>, WorkerError> {
    source.check(analysis)?;
    let super::SharedProof { proof, domains } =
        cache.read_with(key.proof_key(), Some(source), || {
            analysis.working_proof_with_domains_for_document(Arc::clone(document), key.frame)
        })?;
    if cancelled.load(Ordering::Acquire) {
        return Err(MediaError::Cancelled.into());
    }
    let matte = key
        .matte
        .map(|target| {
            analysis.matte_proof_for_document(
                Arc::clone(document),
                key.frame,
                target.clip,
                target.effect,
            )
        })
        .transpose()?;
    if cancelled.load(Ordering::Acquire) {
        return Err(MediaError::Cancelled.into());
    }
    let report = estimate(document, key, &proof, matte)?;
    let programme = programme(analysis, document, key, cancelled)?;
    if cancelled.load(Ordering::Acquire) {
        return Err(MediaError::Cancelled.into());
    }
    source.check(analysis)?;
    Ok(Box::new(Measurement {
        report,
        metadata: proof.metadata.clone(),
        programme,
        domains,
    }))
}

pub(super) fn programme_settings(
    document: &Document,
    key: ColorQcKey,
    _cancelled: &AtomicBool,
) -> kinewright_core::ExportSettings {
    use kinewright_core::{ColorDescription, DeliveryProfile, ExportCancellation};
    let mut settings = DeliveryProfile::SourceMaster.export_settings(
        document,
        key.depth,
        ExportCancellation::default(),
    );
    if key.lane == Some(DeliveryLane::YoutubeHlg) {
        settings.delivery_color = ColorDescription::youtube_hlg();
    }
    settings
}

fn programme(
    analysis: &dyn Analysis,
    document: &Arc<Document>,
    key: ColorQcKey,
    cancelled: &AtomicBool,
) -> Result<Option<kinewright_core::ProgrammeLight>, MediaError> {
    let settings = programme_settings(document, key, cancelled);
    match analysis.programme_light_for_document(Arc::clone(document), &settings) {
        Err(MediaError::Backend(_) | MediaError::OwnedExportInputUnavailable { .. }) => Ok(None),
        other => other,
    }
}

fn region(
    target: MatteTarget,
    matte: MatteProof,
    proof: &WorkingProof,
) -> Result<MatteRegionScope, WorkerError> {
    let meta = &matte.metadata;
    if meta.clip != target.clip
        || meta.effect != target.effect
        || !meta.render.full_resolution
        || meta.coverage_encoding != MATTE_COVERAGE_ENCODING
        || meta.coverage_scale != MATTE_COVERAGE_SCALE
        || meta.raster_aspect_millionths != proof.metadata.raster_aspect_millionths
    {
        return Err(WorkerError::Untyped(
            "Matte does not match this frame".into(),
        ));
    }
    let stats = matte_coverage_statistics(&matte.coverage)
        .map_err(|error| WorkerError::Media(error.into()))?;
    Ok(MatteRegionScope {
        description: MatteRegionDescription::new(
            target.clip,
            target.effect,
            stats.covered_pixel_count,
        ),
        coverage: matte.coverage,
    })
}

pub(super) fn estimate(
    document: &Document,
    key: ColorQcKey,
    proof: &WorkingProof,
    matte: Option<MatteProof>,
) -> Result<hdr_qc::Report, WorkerError> {
    if (proof.image.width, proof.image.height) != document.resolution {
        return Err(WorkerError::Untyped(
            "Frame resolution differs from the project".into(),
        ));
    }
    let scope = match (key.matte, matte) {
        (None, None) => None,
        (Some(target), Some(matte)) => Some(region(target, matte, proof)?),
        _ => return Err(WorkerError::Untyped("Matte unavailable".into())),
    };
    let lane = key.lane.unwrap_or(DeliveryLane::SdrFromHdr);
    let mut request = hdr_qc::Request::new(lane, key.depth, key.frame.0);
    request.roi = key.roi.map(ScopeRoi::to_core);
    request.matte_region = scope.as_ref();
    hdr_qc::measure(proof, &document.color_context, &request)
        .map_err(|error| WorkerError::Untyped(error.to_string()))
}
