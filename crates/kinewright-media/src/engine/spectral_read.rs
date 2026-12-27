//! Source-clock reads for the spectral editor. The DSP alone pads physical edges.

use std::{ops::Range, os::fd::AsRawFd, path::Path};

use kinewright_core::{ExportCancellation, MediaAsset, MediaError};

use super::{MediaAuthority, SessionMedia};
use crate::{
    audio::{MAX_SEEK_FRAME, read_positioned_stereo},
    decode::backend,
    owned_io::CertifiedSource,
    sha256::{FileStamp, open_regular_file},
    spectral::{BINS, MAX_QUERY_FRAMES, StereoExcerpt},
};

// The widest synthesis window touching an output frame extends at most
// one window minus one frame past it. BINS includes DC and Nyquist.
const GUARD: u64 = 2 * (BINS as u64 - 1) - 1;

/// One bounded stereo decode, with context shared by analysis and repair.
#[derive(Debug)]
pub struct SpectralAudio {
    frames: Range<u64>,
    start: u64,
    samples: Vec<f32>,
    source_frames: Option<u64>,
}

impl SpectralAudio {
    /// The requested half-open view, clipped to available audio.
    #[must_use]
    pub fn frames(&self) -> Range<u64> {
        self.frames.clone()
    }

    /// Decoded length when the reader reached physical EOF. Includes the
    /// resampler tail and any padding the codec did not trim. The document's
    /// video-frame duration can round either side of this sample count.
    #[must_use]
    pub fn source_frames(&self) -> Option<u64> {
        self.source_frames
    }

    /// Pass this and [`Self::frames`] to [`crate::spectral::spectrogram`] or
    /// [`crate::spectral::SpectralRepair::apply`]. Clip edits to a known EOF.
    /// An unknown end uses `u64::MAX` so the DSP never treats an internal
    /// buffer boundary as silence or skips a fade there.
    #[must_use]
    pub fn excerpt(&self) -> StereoExcerpt<'_> {
        StereoExcerpt {
            start: self.start,
            samples: &self.samples,
            source_frames: self.source_frames.unwrap_or(u64::MAX),
        }
    }
}

impl SessionMedia {
    /// Read up to 30 seconds of absolute, half-open 48 kHz stereo frames.
    /// Run on a worker. The reader adds both FFT guards and checks the source.
    /// Frame zero is the selected picture's origin, or the selected audio
    /// stream's origin without picture. Packet gaps occupy silent frames.
    ///
    /// # Errors
    /// Rejects invalid or wholly out-of-source ranges, lost admission, changed
    /// media, missing audio, decode failures and cancellation.
    pub fn read_spectral_audio(
        &self,
        asset: &MediaAsset,
        frames: Range<u64>,
        cancellation: &ExportCancellation,
    ) -> Result<SpectralAudio, MediaError> {
        check_cancel(cancellation)?;
        if frames.is_empty()
            || frames.end - frames.start > MAX_QUERY_FRAMES
            || frames.end > MAX_SEEK_FRAME - GUARD
        {
            return Err(MediaError::Backend("Invalid spectral audio range".into()));
        }
        let read = if let MediaAuthority::Certified(inputs) = &self.authority {
            self.check_spectral_asset(asset)?;
            let source = self.dialogue_source(asset)?;
            source.check_read_authority()?;
            source.verify_unchanged().map_err(backend)?;
            let read = decode(&asset.path, Some(&source), frames, cancellation)?;
            inputs.check_read_authority()?;
            source.check_read_authority()?;
            source.verify_unchanged().map_err(backend)?;
            self.check_spectral_asset(asset)?;
            read
        } else {
            let _access = self.locator_access()?;
            self.check_spectral_asset(asset)?;
            let read = read_legacy(asset, frames, cancellation)?;
            self.check_spectral_asset(asset)?;
            read
        };
        check_cancel(cancellation)?;
        Ok(read)
    }

    fn check_spectral_asset(&self, asset: &MediaAsset) -> Result<(), MediaError> {
        let document = self
            .document
            .read()
            .map_err(|_| MediaError::MediaAdmissionRequired)?;
        if document.asset(asset.id) != Some(asset) {
            return Err(MediaError::MediaAdmissionRequired);
        }
        Ok(())
    }
}

fn check_cancel(cancel: &ExportCancellation) -> Result<(), MediaError> {
    if cancel.is_cancelled() {
        Err(MediaError::Cancelled)
    } else {
        Ok(())
    }
}

fn read_legacy(
    asset: &MediaAsset,
    frames: Range<u64>,
    cancellation: &ExportCancellation,
) -> Result<SpectralAudio, MediaError> {
    crate::locator::before_file_open()?;
    let (mut file, _) = open_regular_file(&asset.path)?;
    let stamp = FileStamp::read(&file).map_err(backend)?;
    let changed = || MediaError::Backend("Spectral audio source changed".into());
    if asset.source_fingerprint.byte_len != Some(stamp.length) {
        return Err(changed());
    }
    let hash = kinewright_hash::sha256_reader_observed(
        &mut file,
        |_| {
            check_cancel(cancellation)?;
            crate::locator::check()
        },
        backend,
    )?;
    if asset.source_fingerprint.content_sha256.as_deref() != Some(&hash) {
        return Err(changed());
    }
    // Keep FFmpeg on the same inode we verified, even if a symlink changes
    // between the hash and a decoder or packet-index reopen.
    let pinned = format!("/proc/self/fd/{}", file.as_raw_fd());
    let read = decode(Path::new(&pinned), None, frames, cancellation)?;
    let (current, _) = open_regular_file(&asset.path)?;
    if FileStamp::read(&current).map_err(backend)? != stamp {
        return Err(changed());
    }
    Ok(read)
}

fn decode(
    path: &Path,
    source: Option<&CertifiedSource>,
    mut frames: Range<u64>,
    cancellation: &ExportCancellation,
) -> Result<SpectralAudio, MediaError> {
    let start = frames.start.saturating_sub(GUARD);
    let end = frames.end + GUARD;
    let read = read_positioned_stereo(path, source, start..end, cancellation)?;
    if let Some(eof) = read.source_frames {
        frames.end = frames.end.min(eof);
    }
    if frames.is_empty() {
        return Err(MediaError::Backend(
            "No audio in the requested range".into(),
        ));
    }
    Ok(SpectralAudio {
        frames,
        start,
        source_frames: read.source_frames,
        samples: read.samples,
    })
}

#[cfg(test)]
mod tests;
