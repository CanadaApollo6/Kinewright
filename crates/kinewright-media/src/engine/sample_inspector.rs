use kinewright_core::{ExportCancellation, MediaAsset, MediaError, ProbeEvent, ProbeObserver};

use super::{MediaAuthority, SessionMedia};

struct Observer<'a>(&'a ExportCancellation);

impl ProbeObserver for Observer<'_> {
    fn observe(&self, _: ProbeEvent) -> bool {
        !self.0.is_cancelled()
    }
}

impl SessionMedia {
    /// Check the recording on a worker without decoding it or consulting the UI cache.
    ///
    /// # Errors
    /// Refuses cancellation, lost read authority and changes to the admitted source.
    pub fn verify_sample_source(
        &self,
        asset: &MediaAsset,
        cancel: &ExportCancellation,
    ) -> Result<(), MediaError> {
        if cancel.is_cancelled() {
            return Err(MediaError::Cancelled);
        }
        if matches!(self.authority, MediaAuthority::Certified(_)) {
            let source = self.dialogue_source(asset)?;
            source.check_read_authority()?;
            return source
                .verify_unchanged()
                .map_err(|e| MediaError::Backend(e.to_string()));
        }
        let _access = self.locator_access()?;
        let observed = crate::sha256::source_fingerprint_observed(&asset.path, &Observer(cancel))?;
        if observed != asset.source_fingerprint {
            return Err(MediaError::Backend("The recording has changed.".into()));
        }
        crate::locator::check()
    }
}
