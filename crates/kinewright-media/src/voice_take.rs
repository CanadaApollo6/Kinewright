//! Save a processed cut alongside a local project without rounding either end
//! to a picture boundary. Stored takes outlive undo so redo can replay them.

use std::{
    ffi::OsStr,
    fs::File,
    io::{Read as _, Write as _},
    os::unix::fs::MetadataExt as _,
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

use kinewright_core::{
    AUDIO_EDIT_RATE, AssetId, ColorDescription, ExportCancellation, MediaAsset, MediaError,
    MediaKind, MediaSourceFingerprint, Rational, TimeCode,
};
use rustix::{
    fs::{self, AtFlags, Mode, OFlags},
    io::Errno,
};

use crate::{RoomToneStore, decode::backend, room_tone_store::stereo_wav_bytes, sha256_bytes};

fn check(cancel: &ExportCancellation) -> Result<(), MediaError> {
    if cancel.is_cancelled() {
        Err(MediaError::Cancelled)
    } else {
        Ok(())
    }
}

fn subdirectory(parent: &File, name: &OsStr) -> Result<File, MediaError> {
    match fs::mkdirat(parent, name, Mode::RWXU) {
        Ok(()) => parent.sync_all().map_err(backend)?,
        Err(Errno::EXIST) => {}
        Err(error) => return Err(backend(error)),
    }
    let flags = OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    Ok(fs::openat(parent, name, flags, Mode::empty())
        .map_err(backend)?
        .into())
}

fn publish(
    directory: &File,
    name: &OsStr,
    bytes: &[u8],
    cancel: &ExportCancellation,
) -> Result<(), MediaError> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let (temporary, mut file) = loop {
        check(cancel)?;
        let serial = NEXT.fetch_add(1, Ordering::Relaxed);
        let temporary = format!(".take-{}-{serial}.part", std::process::id());
        match fs::openat(directory, &temporary, flags, Mode::RUSR | Mode::WUSR) {
            Ok(fd) => break (temporary, File::from(fd)),
            Err(Errno::EXIST) => {}
            Err(error) => return Err(backend(error)),
        }
    };
    let result = (|| {
        for chunk in bytes.chunks(64 * 1024) {
            check(cancel)?;
            file.write_all(chunk).map_err(backend)?;
        }
        file.sync_all().map_err(backend)?;
        check(cancel)?;
        // Another job can finish the identical take first. Neither job owns
        // a pre-existing destination, even if it has the expected name.
        match fs::linkat(directory, &temporary, directory, name, AtFlags::empty()) {
            Ok(()) | Err(Errno::EXIST) => Ok(()),
            Err(error) => Err(backend(error)),
        }
    })();
    fs::unlinkat(directory, &temporary, AtFlags::empty()).map_err(backend)?;
    result?;
    directory.sync_all().map_err(backend)
}

fn verify(
    directory: &File,
    path: &Path,
    bytes: &[u8],
    cancel: &ExportCancellation,
) -> Result<(), MediaError> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let mut file = File::from(
        fs::openat(
            directory,
            path.file_name()
                .ok_or_else(|| backend("Missing voice filename"))?,
            flags,
            Mode::empty(),
        )
        .map_err(backend)?,
    );
    let initial = file.metadata().map_err(backend)?;
    if !initial.is_file() || initial.len() != bytes.len() as u64 {
        return Err(backend("Invalid saved voice take"));
    }
    let mut buffer = [0; 8192];
    for chunk in bytes.chunks(buffer.len()) {
        check(cancel)?;
        let read = &mut buffer[..chunk.len()];
        file.read_exact(read).map_err(backend)?;
        if read != chunk {
            return Err(backend("The saved voice take has different audio"));
        }
    }
    let current = std::fs::symlink_metadata(path).map_err(backend)?;
    if initial.dev() != current.dev()
        || initial.ino() != current.ino()
        || initial.len() != current.len()
        || initial.mtime() != current.mtime()
        || initial.mtime_nsec() != current.mtime_nsec()
    {
        return Err(backend("The saved voice take changed"));
    }
    check(cancel)
}

/// Encode a processed cut as 48 kHz stereo float WAV for project admission.
///
/// # Errors
/// Refuses partial pairs, lengths outside 100 ms to 30 seconds, nonfinite
/// samples and values outside the full-scale range.
pub fn wav(samples: &[f32]) -> Result<Vec<u8>, MediaError> {
    if !(9_600..=2_880_000).contains(&samples.len())
        || !samples.len().is_multiple_of(2)
        || !samples.iter().all(|s| (-1.0..=1.0).contains(s))
    {
        return Err(backend("Invalid voice take samples"));
    }
    Ok(stereo_wav_bytes(samples))
}

/// Save a 48 kHz interleaved stereo take for a local project. The returned
/// asset has ID zero until the editor assigns or reuses the imported ID.
///
/// # Errors
/// Refuses malformed or cancelled takes and inaccessible or conflicting project storage.
pub fn store(
    project: &Path,
    samples: &[f32],
    cancellation: &ExportCancellation,
) -> Result<MediaAsset, MediaError> {
    check(cancellation)?;
    let bytes = wav(samples)?;
    if !project.is_file() {
        return Err(backend("Save the project before isolating speech"));
    }
    let store = RoomToneStore::for_project(project)?;
    let root = store.root();
    let parent = File::open(
        root.parent()
            .ok_or_else(|| backend("Missing project folder"))?,
    )
    .map_err(backend)?;
    let digest = sha256_bytes(&bytes);
    check(cancellation)?;
    let assets = subdirectory(
        &parent,
        root.file_name()
            .ok_or_else(|| backend("Missing project asset folder"))?,
    )?;
    let directory = subdirectory(&assets, OsStr::new("voice"))?;
    let name = format!("{digest}.wav");
    let path = root.join("voice").join(&name);
    publish(&directory, OsStr::new(&name), &bytes, cancellation)?;
    verify(&directory, &path, &bytes, cancellation)?;
    let fps = Rational::default();
    // The WAV probe rounds to the nearest microsecond before taking a frame
    // ceiling. Relinking checks that same picture duration. Cuts stay in samples.
    let frames = i64::try_from(samples.len() / 2).map_err(backend)?;
    let rate = i64::from(AUDIO_EDIT_RATE);
    let micros = (frames * 1_000_000 + rate / 2) / rate;
    Ok(MediaAsset {
        id: AssetId(0),
        path,
        name: format!("Isolated voice · {}", &digest[..10]),
        duration: TimeCode(crate::decode::duration_us_to_frames(micros, fps)),
        fps,
        kind: MediaKind::Audio,
        resolution: None,
        source_fingerprint: MediaSourceFingerprint {
            content_sha256: Some(digest),
            byte_len: Some(bytes.len() as u64),
        },
        color_description: ColorDescription::unknown(),
        hdr_source_metadata: Vec::new(),
        assumed_from: None,
        remote_locator: None,
    })
}

#[cfg(test)]
mod tests;
