use std::{
    fs::{self, File, Metadata},
    path::Path,
};

use kinewright_core::{MediaError, MediaSourceFingerprint, ProbeEvent, ProbeObserver};

#[cfg(test)]
pub(crate) use kinewright_hash::Sha256;
pub use kinewright_hash::{sha256_bytes, sha256_reader};

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FileStamp {
    pub(crate) length: u64,
    identity: [u64; 2],
    modified: [i64; 2],
    changed: [i64; 2],
}
impl FileStamp {
    pub(crate) fn supports_digest_reuse(&self) -> bool {
        self.identity[1] != 0 && self.changed != [0, 0]
    }

    pub(crate) fn without_device(&self) -> impl Iterator<Item = u8> {
        let times = [self.modified, self.changed].concat();
        [self.length, self.identity[1]]
            .into_iter()
            .chain(times.into_iter().map(i64::cast_unsigned))
            .flat_map(u64::to_le_bytes)
    }

    pub(crate) fn read(file: &File) -> std::io::Result<Self> {
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(std::io::Error::other("expected a regular file"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            Ok(Self {
                length: metadata.len(),
                identity: [metadata.dev(), metadata.ino()],
                modified: [metadata.mtime(), metadata.mtime_nsec()],
                changed: [metadata.ctime(), metadata.ctime_nsec()],
            })
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt as _;
            let info = winapi_util::file::information(file)?;
            let modified = i64::try_from(metadata.last_write_time())
                .map_err(|_| std::io::Error::other("file modification time overflowed"))?;
            Ok(Self {
                length: metadata.len(),
                identity: [info.volume_serial_number(), info.file_index()],
                modified: [modified, 0],
                changed: [crate::nemo::file_change_time(file)?, 0],
            })
        }
    }
}

pub(crate) fn open_regular_file(path: &Path) -> Result<(File, Metadata), MediaError> {
    crate::locator::check()?;
    let path_metadata = fs::metadata(path).map_err(|error| {
        MediaError::Backend(format!(
            "could not inspect {} before hashing: {error}",
            path.display()
        ))
    })?;
    if !path_metadata.is_file() {
        return Err(MediaError::Backend(format!(
            "cannot hash {}: path is not a regular file",
            path.display()
        )));
    }
    let file = File::open(path).map_err(|error| {
        MediaError::Backend(format!("could not hash {}: {error}", path.display()))
    })?;
    let file_metadata = file.metadata().map_err(|error| {
        MediaError::Backend(format!(
            "could not inspect {} after opening: {error}",
            path.display()
        ))
    })?;
    if !file_metadata.is_file() {
        return Err(MediaError::Backend(format!(
            "cannot hash {}: opened path is not a regular file",
            path.display()
        )));
    }
    Ok((file, file_metadata))
}

fn metadata_changed(before: &Metadata, after: &Metadata) -> bool {
    before.len() != after.len() || before.modified().ok() != after.modified().ok()
}

pub(crate) fn hash_reader(file: &mut File, path: &Path) -> Result<String, MediaError> {
    sha256_reader(file)
        .map_err(|error| MediaError::Backend(format!("could not hash {}: {error}", path.display())))
}
/// Stream a regular file through the repository's deterministic SHA-256 implementation.
///
/// # Errors
///
/// Returns a media error when the path is not a regular file, cannot be opened,
/// or cannot be read completely.
pub fn sha256_file(path: &Path) -> Result<String, MediaError> {
    let (mut file, metadata) = open_regular_file(path)?;
    let digest = hash_reader(&mut file, path)?;
    let after = file.metadata().map_err(|error| {
        MediaError::Backend(format!(
            "could not inspect {} after hashing: {error}",
            path.display()
        ))
    })?;
    if metadata_changed(&metadata, &after) {
        return Err(MediaError::Backend(format!(
            "media {} changed while hashing",
            path.display()
        )));
    }
    Ok(digest)
}

/// Compute the persisted source identity used by relink and derived-data
/// verification. The byte length and digest are obtained from one regular-file
/// handle, and hashing fails if that handle's size or modification time changes.
///
/// # Errors
///
/// Returns a media error when the source metadata or bytes cannot be read.
pub fn source_fingerprint(path: &Path) -> Result<MediaSourceFingerprint, MediaError> {
    source_fingerprint_observed(path, &())
}

pub(crate) fn source_fingerprint_observed(
    path: &Path,
    observer: &dyn ProbeObserver,
) -> Result<MediaSourceFingerprint, MediaError> {
    use std::os::unix::fs::MetadataExt as _;
    if !observer.observe(ProbeEvent::HashedBytes(0)) {
        return Err(MediaError::Cancelled);
    }
    let (mut file, metadata) = open_regular_file(path)?;
    let byte_len = metadata.len();
    let content_sha256 = kinewright_hash::sha256_reader_observed(
        &mut file,
        |bytes| {
            if observer.observe(ProbeEvent::HashedBytes(bytes)) {
                Ok(())
            } else {
                Err(MediaError::Cancelled)
            }
        },
        |error| MediaError::Backend(format!("could not hash {}: {error}", path.display())),
    )?;
    let after = file.metadata().map_err(|error| {
        MediaError::Backend(format!(
            "could not inspect {} after fingerprinting: {error}",
            path.display()
        ))
    })?;
    // An atomic replacement can leave the open descriptor unchanged. Verify
    // that the location still names that recording before publishing the hash.
    crate::locator::check()?;
    let current = fs::metadata(path).map_err(|error| {
        MediaError::Backend(format!(
            "could not confirm {} after fingerprinting: {error}",
            path.display()
        ))
    })?;
    if metadata_changed(&metadata, &after)
        || metadata_changed(&after, &current)
        || (metadata.dev(), metadata.ino()) != (current.dev(), current.ino())
        || (metadata.ctime(), metadata.ctime_nsec()) != (current.ctime(), current.ctime_nsec())
    {
        return Err(MediaError::Backend(format!(
            "media {} changed while fingerprinting",
            path.display()
        )));
    }
    Ok(MediaSourceFingerprint {
        content_sha256: Some(content_sha256),
        byte_len: Some(byte_len),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write as _;

    fn encode(bytes: [u8; 32]) -> String {
        let mut encoded = String::with_capacity(64);
        for byte in bytes {
            let _ = write!(encoded, "{byte:02x}");
        }
        encoded
    }

    #[test]
    fn matches_standard_sha256_vectors_and_streaming_boundaries() {
        let mut empty = Sha256::new();
        empty.update(b"");
        assert_eq!(
            encode(empty.finalize()),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );

        let mut abc = Sha256::new();
        for byte in b"abc" {
            abc.update(&[*byte]);
        }
        assert_eq!(
            encode(abc.finalize()),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        let mut long = Sha256::new();
        long.update(&vec![b'a'; 1_000_000]);
        assert_eq!(
            encode(long.finalize()),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }

    #[test]
    fn source_fingerprint_contains_hash_and_byte_length() {
        let directory = crate::test_support::TempDirectory::new("source-fingerprint");
        let path = directory.path("fixture.bin");
        std::fs::write(&path, b"fingerprinted").unwrap();
        let fingerprint = source_fingerprint(&path).unwrap();
        let hash = sha256_file(&path).unwrap();
        assert_eq!(fingerprint.byte_len, Some(13));
        assert_eq!(fingerprint.content_sha256.as_deref(), Some(hash.as_str()));
    }

    #[test]
    fn a_replacement_during_hashing_does_not_verify_the_previous_recording() {
        struct Replace<'a>(&'a Path, &'a Path);
        impl ProbeObserver for Replace<'_> {
            fn observe(&self, event: ProbeEvent) -> bool {
                if matches!(event, ProbeEvent::HashedBytes(1..)) {
                    fs::rename(self.0, self.1).unwrap();
                }
                true
            }
        }
        // Move the symlink so the opened file itself keeps all its metadata.
        let dir = crate::test_support::TempDirectory::new("changed-source");
        let original = dir.path("original.wav");
        let replacement = dir.path("replacement.wav");
        let link = dir.path("current.wav");
        fs::write(&original, b"first").unwrap();
        fs::write(&replacement, b"other").unwrap();
        std::os::unix::fs::symlink(&original, &link).unwrap();
        let result = source_fingerprint_observed(&link, &Replace(&replacement, &link));
        assert_eq!(fs::read(&link).unwrap(), b"other");
        assert!(matches!(result, Err(MediaError::Backend(message)) if message.contains("changed")));
        assert_eq!(source_fingerprint(&link).unwrap().byte_len, Some(5));
    }

    #[test]
    fn source_fingerprint_rejects_non_regular_paths() {
        let directory = crate::test_support::TempDirectory::new("source-fingerprint-directory");
        assert!(source_fingerprint(directory.root()).is_err());
        assert!(sha256_file(directory.root()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn source_fingerprint_rejects_fifo_without_opening_or_blocking() {
        use std::os::unix::fs::FileTypeExt as _;
        use std::process::Command;

        let directory = crate::test_support::TempDirectory::new("source-fingerprint-fifo");
        let fifo = directory.path("fixture.pipe");
        let status = Command::new("mkfifo").arg(&fifo).status().unwrap();
        assert!(status.success());
        assert!(
            std::fs::symlink_metadata(&fifo)
                .unwrap()
                .file_type()
                .is_fifo()
        );
        assert!(source_fingerprint(&fifo).is_err());
    }
}
