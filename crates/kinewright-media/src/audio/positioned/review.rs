use std::{ops::Range, path::Path};

use kinewright_core::{AUDIO_EDIT_RATE, ExportCancellation, MediaError, SpectralCorrection};

use crate::audio::{
    AudioDecoder, ReadOptions, recording_bytes,
    spectral_mix::{Recording, Selection},
};
use crate::owned_io::CertifiedSource;

impl AudioDecoder {
    /// Stream a pinned sample edit in bounded blocks at the meter's rate.
    /// The visitor can stop early when its hop budget is full.
    pub(crate) fn review_recording(
        path: &Path,
        source: &CertifiedSource,
        mut range: Range<u64>,
        (rate, channels): (u32, u16),
        repair: Option<&SpectralCorrection>,
        cancellation: &ExportCancellation,
        mut visit: impl FnMut(Vec<f32>) -> Result<bool, MediaError>,
    ) -> Result<(), MediaError> {
        let options = ReadOptions {
            source: Some(source),
            cancel: Some(cancellation.shared_signal()),
            ..ReadOptions::default()
        };
        // Cancellable delivery reserves cursors up front. Review holds one
        // only while this segment or profile window is being measured.
        let selection = Selection::for_review(repair, &range, rate)?;
        let _reservation = source.charge(recording_bytes(
            rate == AUDIO_EDIT_RATE && channels == 2,
            selection.is_some(),
        ))?;
        let mut recording = Recording::new(selection);
        while !range.is_empty() {
            let chunk =
                recording.render(path, &options, range.clone(), range.start, rate, channels)?;
            range.start += chunk.len() as u64 / u64::from(channels);
            if !visit(chunk)? {
                break;
            }
        }
        Ok(())
    }
}
