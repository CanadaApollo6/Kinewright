//! Source-clock reads for spectral edits and voice takes. Only the DSP pads physical edges.

use std::{fs::File, ops::Range, os::fd::AsRawFd, path::Path};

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

pub(super) struct EditAudio {
    pub(super) samples: Vec<f32>,
    pub(super) source_frames: Option<u64>,
    source: EditSource,
}

enum EditSource {
    Legacy(FileStamp),
    Certified(CertifiedSource),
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
        mut frames: Range<u64>,
        cancellation: &ExportCancellation,
    ) -> Result<SpectralAudio, MediaError> {
        check_cancel(cancellation)?;
        if frames.is_empty()
            || frames.end - frames.start > MAX_QUERY_FRAMES
            || frames.end > MAX_SEEK_FRAME - GUARD
        {
            return Err(MediaError::Backend("Invalid spectral audio range".into()));
        }
        let start = frames.start.saturating_sub(GUARD);
        let read = self.read_edit_audio(asset, start..frames.end + GUARD, cancellation)?;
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

    pub(super) fn read_edit_audio(
        &self,
        asset: &MediaAsset,
        window: Range<u64>,
        cancellation: &ExportCancellation,
    ) -> Result<EditAudio, MediaError> {
        self.check_edit_asset(asset)?;
        let (read, source) = if matches!(self.authority, MediaAuthority::Certified(_)) {
            let source = self.dialogue_source(asset)?;
            source.check_read_authority()?;
            source.verify_unchanged().map_err(backend)?;
            let read = read_positioned_stereo(&asset.path, Some(&source), window, cancellation)?;
            (read, EditSource::Certified(source))
        } else {
            let _access = self.locator_access()?;
            let (file, stamp) = verified_legacy_file(asset, cancellation)?;
            // Keep decoder and packet-index reopens on the inode we hashed.
            let pinned = format!("/proc/self/fd/{}", file.as_raw_fd());
            let read = read_positioned_stereo(Path::new(&pinned), None, window, cancellation)?;
            (read, EditSource::Legacy(stamp))
        };
        let audio = EditAudio {
            samples: read.samples,
            source_frames: read.source_frames,
            source,
        };
        self.check_edit_audio(asset, &audio, cancellation)?;
        Ok(audio)
    }

    pub(super) fn check_edit_audio(
        &self,
        asset: &MediaAsset,
        audio: &EditAudio,
        cancellation: &ExportCancellation,
    ) -> Result<(), MediaError> {
        match (&self.authority, &audio.source) {
            (MediaAuthority::Certified(inputs), EditSource::Certified(source)) => {
                inputs.check_read_authority()?;
                source.check_read_authority()?;
                source.verify_unchanged().map_err(backend)?;
            }
            (MediaAuthority::Legacy(_), EditSource::Legacy(stamp)) => {
                let _access = self.locator_access()?;
                crate::locator::before_file_open()?;
                let (current, _) = open_regular_file(&asset.path)?;
                if FileStamp::read(&current).map_err(backend)? != *stamp {
                    return Err(source_changed());
                }
            }
            _ => return Err(MediaError::MediaAdmissionRequired),
        }
        self.check_edit_asset(asset)?;
        check_cancel(cancellation)
    }

    fn check_edit_asset(&self, asset: &MediaAsset) -> Result<(), MediaError> {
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

pub(super) fn check_cancel(cancel: &ExportCancellation) -> Result<(), MediaError> {
    if cancel.is_cancelled() {
        Err(MediaError::Cancelled)
    } else {
        Ok(())
    }
}

fn source_changed() -> MediaError {
    MediaError::Backend("Audio source changed".into())
}

fn verified_legacy_file(
    asset: &MediaAsset,
    cancellation: &ExportCancellation,
) -> Result<(File, FileStamp), MediaError> {
    crate::locator::before_file_open()?;
    let (mut file, _) = open_regular_file(&asset.path)?;
    let stamp = FileStamp::read(&file).map_err(backend)?;
    if asset.source_fingerprint.byte_len != Some(stamp.length) {
        return Err(source_changed());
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
        return Err(source_changed());
    }
    Ok((file, stamp))
}

#[cfg(test)]
mod tests;
