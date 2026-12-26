//! Associate a transcript digest and its replay with the same open file.
//! Certified reads already have a descriptor and must never open a locator.
use super::{MediaError, PathBuf, TranscriptJob, cancelled};
use crate::{
    decode::backend,
    sha256::{FileStamp, open_regular_file},
};
use std::{fmt::Write as _, fs::File, os::fd::AsRawFd};

pub(super) struct Input {
    pub content: String,
    pub path: PathBuf,
    pinned: Option<(File, FileStamp)>,
}

fn changed() -> MediaError {
    MediaError::Backend("Transcript source changed. Check the recording.".into())
}

impl Input {
    pub fn open(job: &TranscriptJob) -> Result<Self, MediaError> {
        cancelled(&job.cancellation)?;
        let input = if let Some(source) = &job.source {
            let identity = source.identity();
            let mut content = String::with_capacity(64);
            for byte in identity.source_sha256 {
                let _ = write!(content, "{byte:02x}");
            }
            let expected = &job.asset.source_fingerprint;
            if expected.content_sha256.as_ref() != Some(&content)
                || expected.byte_len != Some(identity.source_length)
            {
                return Err(MediaError::MediaAdmissionRequired);
            }
            Self {
                content,
                path: job.asset.path.clone(),
                pinned: None,
            }
        } else {
            crate::locator::before_file_open()?;
            let (mut file, _) = open_regular_file(&job.asset.path)?;
            let stamp = FileStamp::read(&file).map_err(backend)?;
            let content = kinewright_hash::sha256_reader_observed(
                &mut file,
                |_| cancelled(&job.cancellation),
                backend,
            )?;
            let path = PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()));
            Self {
                content,
                path,
                pinned: Some((file, stamp)),
            }
        };
        input.verify(job)?;
        Ok(input)
    }

    pub fn verify(&self, job: &TranscriptJob) -> Result<(), MediaError> {
        cancelled(&job.cancellation)?;
        if let Some(source) = &job.source {
            source.check_read_authority()?;
            source.check_quarantine().map_err(backend)?;
        } else if let Some((file, stamp)) = &self.pinned {
            let (current, _) = open_regular_file(&job.asset.path)?;
            if FileStamp::read(file).map_err(backend)? != *stamp
                || FileStamp::read(&current).map_err(backend)? != *stamp
            {
                return Err(changed());
            }
        }
        Ok(())
    }

    // Filesystems with no stable file identity still support frame words.
    pub fn supports_timing(&self) -> bool {
        self.pinned
            .as_ref()
            .is_none_or(|(_, stamp)| stamp.supports_digest_reuse())
    }
}
