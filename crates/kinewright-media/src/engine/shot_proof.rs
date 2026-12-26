//! A grade can outlive the monitor image used to choose it. Keep the decoder
//! on the recording whose bytes we checked, including when a path is relinked.

use std::{os::fd::AsRawFd, path::Path, sync::Arc};

use kinewright_core::{
    Analysis, Document, MediaError, MediaSourceFingerprint, MonitorProof, TimeCode,
};

use super::{MediaAuthority, SessionMedia};
use crate::{
    decode::backend,
    sha256::{FileStamp, hash_reader, open_regular_file},
    timeline::{TimelineVisualLayer, visual_layers_at},
};

impl SessionMedia {
    /// Render a single visible recording for shot matching. Run on a worker.
    ///
    /// # Errors
    ///
    /// Refuses an ambiguous frame, a missing or changed source, or a failed render.
    pub fn shot_match_proof(
        &self,
        mut document: Arc<Document>,
        at: TimeCode,
    ) -> Result<MonitorProof, MediaError> {
        let layers = visual_layers_at(&document, at)?;
        let [TimelineVisualLayer::Video(layer)] = layers.as_slice() else {
            return Err(MediaError::Backend("Choose one visible recording.".into()));
        };
        let asset = document
            .asset(layer.source.asset)
            .ok_or(MediaError::MediaAdmissionRequired)?;
        if self
            .document
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .asset(asset.id)
            != Some(asset)
        {
            return Err(MediaError::MediaAdmissionRequired);
        }
        if matches!(self.authority, MediaAuthority::Certified(_)) {
            // Retained media already verifies its own reads. Never open its locator.
            return self.monitor_proof_for_document(document, at);
        }
        let _access = self.locator_access()?;
        let path = asset.path.clone();
        let expected = asset.source_fingerprint.clone();
        with_verified_recording(&path, &expected, |pinned| {
            let bound = Arc::make_mut(&mut document)
                .media_pool
                .iter_mut()
                .find(|entry| entry.id == layer.source.asset)
                .ok_or(MediaError::MediaAdmissionRequired)?;
            pinned.clone_into(&mut bound.path);
            self.monitor_proof_for_document(document, at)
        })
    }
}

fn with_verified_recording<T>(
    path: &Path,
    expected: &MediaSourceFingerprint,
    render: impl FnOnce(&Path) -> Result<T, MediaError>,
) -> Result<T, MediaError> {
    crate::locator::before_file_open()?;
    let (mut file, _) = open_regular_file(path)?;
    let stamp = FileStamp::read(&file).map_err(backend)?;
    let changed = || MediaError::Backend("Shot source changed. Check the recording.".into());
    if !stamp.supports_digest_reuse()
        || expected.byte_len != Some(stamp.length)
        || expected.content_sha256.as_deref() != Some(&hash_reader(&mut file, path)?)
        || FileStamp::read(&file).map_err(backend)? != stamp
    {
        return Err(changed());
    }
    let pinned = format!("/proc/self/fd/{}", file.as_raw_fd());
    let result = render(Path::new(&pinned)).map_err(|mut error| {
        // Keep the incident type and name the file an editor can actually relink.
        let restore = |text: &mut String| {
            *text = text.replace(&pinned, &path.to_string_lossy());
        };
        match &mut error {
            MediaError::SourceColorForAsset(refusal) => path.clone_into(&mut refusal.path),
            MediaError::UnsupportedDecoderFormat {
                path: source,
                reason,
                ..
            } => {
                *source = path.into();
                restore(reason);
            }
            MediaError::Backend(message) => restore(message),
            _ => {}
        }
        error
    })?;
    let (current, _) = open_regular_file(path)?;
    if FileStamp::read(&file).map_err(backend)? != stamp
        || FileStamp::read(&current).map_err(backend)? != stamp
    {
        return Err(changed());
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{sha256::source_fingerprint, test_support::TempDirectory};
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn relinking_then_restoring_during_render_cannot_substitute_a_shot() {
        let dir = TempDirectory::new("match-relink");
        let original = dir.path("a");
        let other = dir.path("b");
        let source = dir.path("current");
        fs::write(&original, b"green").unwrap();
        fs::write(&other, b"black").unwrap();
        symlink(&original, &source).unwrap();
        let expected = source_fingerprint(&source).unwrap();
        let rendered = with_verified_recording(&source, &expected, |pinned| {
            fs::remove_file(&source).unwrap();
            symlink(&other, &source).unwrap();
            assert_eq!(fs::read(&source).unwrap(), b"black");
            let pixels = fs::read(pinned).unwrap();
            fs::remove_file(&source).unwrap();
            symlink(&original, &source).unwrap();
            Ok(pixels)
        })
        .unwrap();
        assert_eq!(rendered, b"green");
    }

    #[test]
    fn changing_the_verified_recording_during_render_invalidates_the_proof() {
        let dir = TempDirectory::new("match-overwrite");
        let source = dir.path("current");
        fs::write(&source, b"green").unwrap();
        let expected = source_fingerprint(&source).unwrap();
        let mut rendered = false;
        let result = with_verified_recording(&source, &expected, |pinned| {
            fs::write(&source, b"black").unwrap();
            assert_eq!(fs::read(pinned).unwrap(), b"black");
            rendered = true;
            Ok(())
        });
        assert!(rendered);
        assert!(result.is_err());
        with_verified_recording(&source, &expected, |_| -> Result<(), MediaError> {
            panic!("replacement reached the renderer")
        })
        .unwrap_err();
    }

    #[test]
    fn a_decode_refusal_names_the_original_recording() {
        use kinewright_core::{AssetId, ColorDescription, ColorPrimaries, ColorSourceError};

        let dir = TempDirectory::new("match-diagnostics");
        let source = dir.path("camera-b.mov");
        fs::write(&source, b"green").unwrap();
        let expected = source_fingerprint(&source).unwrap();
        for reason in [
            MediaError::SourceColor(ColorSourceError::UnsupportedPrimaries(
                ColorPrimaries::Unknown,
            )),
            MediaError::UnsupportedDecoderFormat {
                path: source.clone().into_boxed_path(),
                format: "unsupported".into(),
                declared_bit_depth: None,
                decoder_bit_depth: None,
                reason: "unknown format".into(),
            },
            MediaError::Backend("read failed".into()),
        ] {
            let result = with_verified_recording(&source, &expected, |pinned| {
                let mut reason = reason.clone();
                if let MediaError::UnsupportedDecoderFormat { path, .. } = &mut reason {
                    *path = pinned.into();
                }
                Err::<(), _>(crate::render::contextual_managed_decode_error(
                    AssetId(7),
                    pinned,
                    &ColorDescription::unknown(),
                    None,
                    reason,
                ))
            })
            .unwrap_err();
            let message = result.to_string();
            assert!(message.contains(&source.display().to_string()), "{message}");
            assert!(!message.contains("/proc/self/fd/"), "{message}");
            match (reason, result) {
                (MediaError::SourceColor(cause), MediaError::SourceColorForAsset(refusal)) => {
                    assert_eq!(refusal.error, cause);
                    assert_eq!(refusal.path, source);
                }
                (
                    MediaError::UnsupportedDecoderFormat { .. },
                    MediaError::UnsupportedDecoderFormat { path, .. },
                ) => {
                    assert_eq!(path.as_ref(), source);
                }
                (MediaError::Backend(_), MediaError::Backend(_)) => (),
                (before, after) => panic!("{before} became {after}"),
            }
        }
    }
}
