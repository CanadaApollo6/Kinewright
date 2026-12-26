//! Only the engine's successful encodes publish measurements. Keep neither
//! the project nor its access leases alive for subsequent QC requests.
use super::{MediaAuthority, SessionMedia};
use crate::{
    OwnedExport, legacy_programme_light_matches, owned_io::PlaybackInputs, sha256::FileStamp,
};
use kinewright_core::{
    Document, ExportReport, ExportSettings, LegacyMediaGrant, LegacyMediaIdentity, MediaError,
    ProgrammeLight, TimeCode,
};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

#[cfg(test)]
mod tests;

const CAPACITY: usize = 4;

#[derive(PartialEq, Eq)]
enum Source {
    Legacy(LegacyMediaIdentity),
    Certified([u8; 32]),
}

// The report already binds the certified bytes and selected streams. Also
// require the original descriptors' file identities across a fresh admission.
fn certified_files(inputs: &PlaybackInputs) -> Result<Source, MediaError> {
    let mut digest = kinewright_hash::Sha256::new();
    for (id, source) in &inputs.sources {
        source.check_quarantine().map_err(crate::decode::backend)?;
        let stamp = FileStamp::read(source.sandbox_descriptor()).map_err(crate::decode::backend)?;
        source.verify_unchanged().map_err(crate::decode::backend)?;
        if !stamp.supports_digest_reuse() {
            return Err(MediaError::MediaAdmissionRequired);
        }
        digest.update(&id.0.to_le_bytes());
        digest.update(&serde_json::to_vec(&stamp).map_err(crate::decode::backend)?);
    }
    // A renewed lease has a new ID. Keep leased and local jobs separate
    // and check the current owner on each read.
    digest.update(&[u8::from(inputs.read_authority.is_some())]);
    Ok(Source::Certified(digest.finalize()))
}

#[derive(PartialEq, Eq)]
struct Key {
    source: Source,
    // Compare the in-memory job before checking external file identities.
    job: [u8; 32],
}

fn job(
    document: &Document,
    settings: &ExportSettings,
    pinned: Option<[u8; 32]>,
) -> Option<[u8; 32]> {
    ProgrammeLight::for_export(
        document,
        settings,
        TimeCode::ZERO..document.duration,
        pinned,
    )
    .ok()
    .map(|report| report.binding.content_sha256)
}

#[derive(Default)]
pub(super) struct Cache(Mutex<VecDeque<(Key, ProgrammeLight)>>);

impl Cache {
    fn is_empty(&self) -> bool {
        self.0.lock().map_or(true, |entries| entries.is_empty())
    }

    fn insert(
        &self,
        key: Key,
        document: &Document,
        settings: &ExportSettings,
        light: &ProgrammeLight,
    ) {
        if !light.complete
            || light.frames_measured != light.binding.frames_expected
            || light.binding.range != (TimeCode::ZERO..document.duration)
            || settings.cancellation.is_cancelled()
        {
            return;
        }
        let Ok(mut entries) = self.0.lock() else {
            return;
        };
        entries.retain(|(existing, _)| *existing != key);
        entries.truncate(CAPACITY - 1);
        entries.push_front((key, light.clone()));
    }

    fn has_certified_job(&self, job: &[u8; 32]) -> bool {
        self.0.lock().is_ok_and(|entries| {
            entries
                .iter()
                .any(|(key, _)| matches!(key.source, Source::Certified(_)) && &key.job == job)
        })
    }

    fn candidate(&self, key: &Key) -> Option<ProgrammeLight> {
        self.0
            .lock()
            .ok()?
            .iter()
            .find(|(entry, _)| entry == key)
            .map(|(_, light)| light.clone())
    }

    pub(super) fn record_legacy(
        &self,
        document: &Document,
        settings: &ExportSettings,
        grant: &LegacyMediaGrant,
        report: &ExportReport,
    ) {
        let Some(light) = report.programme_light.as_deref() else {
            return;
        };
        let Some(job) = job(document, settings, None) else {
            return;
        };
        // No file binding is valid only for an entirely generated picture.
        if grant.check().is_err()
            || (light.binding.content_sha256 == job
                && !light.is_complete_for(document, settings, None))
        {
            return;
        }
        self.insert(
            Key {
                source: Source::Legacy(grant.identity()),
                job,
            },
            document,
            settings,
            light,
        );
    }

    pub(super) fn record_owned(
        &self,
        inputs: &PlaybackInputs,
        settings: &ExportSettings,
        outcome: &OwnedExport,
    ) {
        let (OwnedExport::Clean(receipt) | OwnedExport::Cleanup { receipt, .. }) = outcome;
        let Some(light) = receipt.report.programme_light.as_deref() else {
            return;
        };
        if inputs.check_local_grant().is_ok()
            && let Ok(source) = certified_files(inputs)
        {
            self.insert(
                Key {
                    source,
                    job: light.binding.content_sha256,
                },
                inputs.document(),
                settings,
                light,
            );
        }
    }
}

impl SessionMedia {
    pub(super) fn cached_programme_light(
        &self,
        document: &Arc<Document>,
        settings: &ExportSettings,
    ) -> Result<Option<ProgrammeLight>, MediaError> {
        if settings.cancellation.is_cancelled() {
            return Err(MediaError::Cancelled);
        }
        if self.programme_light.is_empty() {
            return Ok(None);
        }
        let matched = if let MediaAuthority::Certified(inputs) = &self.authority {
            self.certified_programme_light(document, settings, inputs)?
        } else {
            let grant = self.legacy_grant()?;
            let Some(job) = job(document, settings, None) else {
                return Ok(None);
            };
            let key = Key {
                source: Source::Legacy(grant.identity()),
                job,
            };
            let Some(light) = self.programme_light.candidate(&key) else {
                return Ok(None);
            };
            let _access = crate::locator::LocatorAccess::enter(&grant)?;
            let current = legacy_programme_light_matches(&light, document, settings)?;
            grant.check()?;
            current.then_some(light)
        };
        if settings.cancellation.is_cancelled() {
            return Err(MediaError::Cancelled);
        }
        Ok(matched)
    }

    fn certified_programme_light(
        &self,
        document: &Arc<Document>,
        settings: &ExportSettings,
        admitted: &PlaybackInputs,
    ) -> Result<Option<ProgrammeLight>, MediaError> {
        let pinned = Some(admitted.programme_light_source_digest());
        let Some(job) = job(document, settings, pinned) else {
            return Ok(None);
        };
        if !self.programme_light.has_certified_job(&job) {
            return Ok(None);
        }
        let inputs = self
            .inputs_for(Arc::clone(document))?
            .ok_or(MediaError::MediaAdmissionRequired)?;
        inputs.fonts.check_export(document)?;
        for source in inputs.sources.values() {
            source.check_read_authority()?;
        }
        let source = certified_files(&inputs)?;
        let candidate = self.programme_light.candidate(&Key { source, job });
        let matched = candidate.filter(|light| light.is_complete_for(document, settings, pinned));
        if matched.is_some() {
            for source in inputs.sources.values() {
                source.check_read_authority()?;
            }
            inputs.check_read_authority()?;
        }
        Ok(matched)
    }
}
