//! Permanently save the selected stereo material as an ordinary project asset.

use std::path::Path;

use kinewright_core::{ExportCancellation, MediaAsset, MediaError};

/// Write a 48 kHz stereo selection without rounding the cut to video frames.
///
/// # Errors
/// Refuses malformed or cancelled takes and inaccessible or conflicting project storage.
pub fn store(
    _project: &Path,
    _samples: &[f32],
    _cancellation: &ExportCancellation,
) -> Result<MediaAsset, MediaError> {
    Err(MediaError::Backend("Voice take storage unavailable".into()))
}

#[cfg(test)]
mod tests;
