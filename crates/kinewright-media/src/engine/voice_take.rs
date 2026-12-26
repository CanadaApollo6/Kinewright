use std::{ops::Range, path::Path};

use kinewright_core::{ExportCancellation, MediaAsset, MediaError, TrackKind};

use super::{SessionMedia, spectral_read::check_cancel};
use crate::{audio::MAX_SEEK_FRAME, decode::backend, export::AUDIO_RATE, voice_isolation};

const RATE: u64 = AUDIO_RATE as u64;
const PREROLL: u64 = 2 * RATE;
const POSTROLL: u64 = RATE / 10;

impl SessionMedia {
    /// Render a half-open selection of 4,800 to 1,440,000 source frames on a worker.
    /// Returns only the selected interleaved 48 kHz stereo samples. Frame zero
    /// follows the same picture or audio origin as [`Self::read_spectral_audio`].
    /// Pass the explicitly approved local executable to [`voice_isolation::isolate`].
    /// A zero mix preserves the decoded samples and never opens the executable.
    ///
    /// # Errors
    /// Rejects invalid or truncated selections, changed or unavailable sources,
    /// cancellation, and any decode or isolation error.
    pub fn render_voice_take(
        &self,
        asset: &MediaAsset,
        frames: Range<u64>,
        model: &Path,
        mix_percent: u8,
        cancellation: &ExportCancellation,
    ) -> Result<Vec<f32>, MediaError> {
        check_cancel(cancellation)?;
        if mix_percent > 100 {
            return Err(MediaError::Backend("Invalid voice mix".into()));
        }
        self.with_voice_audio(asset, frames, cancellation, |pcm, selection| {
            voice_isolation::isolate(
                model,
                pcm,
                selection,
                mix_percent,
                &cancellation.shared_signal(),
            )
        })
    }

    fn with_voice_audio(
        &self,
        asset: &MediaAsset,
        frames: Range<u64>,
        cancellation: &ExportCancellation,
        isolate: impl FnOnce(&[f32], Range<usize>) -> Result<Vec<f32>, MediaError>,
    ) -> Result<Vec<f32>, MediaError> {
        let length = frames.end.saturating_sub(frames.start);
        if !(RATE / 10..=30 * RATE).contains(&length) || frames.end > MAX_SEEK_FRAME - POSTROLL {
            return Err(MediaError::Backend("Invalid voice take range".into()));
        }
        if !asset.kind.supports(TrackKind::Audio) {
            return Err(MediaError::Backend("The recording has no audio.".into()));
        }
        let start = frames.start.saturating_sub(PREROLL);
        let audio = self.read_edit_audio(asset, start..frames.end + POSTROLL, cancellation)?;
        if audio.source_frames.is_some_and(|eof| frames.end > eof) {
            return Err(MediaError::Backend(
                "The take extends past the recording.".into(),
            ));
        }
        let selection = usize::try_from(frames.start - start).map_err(backend)?
            ..usize::try_from(frames.end - start).map_err(backend)?;
        let result = isolate(&audio.samples, selection)?;
        self.check_edit_audio(asset, &audio, cancellation)?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests;
