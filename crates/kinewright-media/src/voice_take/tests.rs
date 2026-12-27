use kinewright_core::{AssetId, MediaKind, TimeCode};
use std::{fs, os::unix::fs::symlink};

use super::*;
use crate::test_support::TempDirectory;

fn project(dir: &TempDirectory) -> std::path::PathBuf {
    let file = dir.path("First cut.kinewright");
    fs::write(&file, b"unchanged").unwrap();
    file
}

fn stereo() -> Vec<f32> {
    let mut pcm = vec![0.0; 2 * 4_801];
    pcm[0] = -0.125;
    pcm[1] = 0.625;
    pcm[9_600] = 0.25;
    pcm[9_601] = -0.75;
    pcm
}

#[test]
fn a_voice_take_ends_on_the_last_stereo_pair_and_reopens_as_normal_media() {
    crate::initialize_ffmpeg().unwrap();
    let dir = TempDirectory::new("voice-length");
    let project = project(&dir);
    let pcm = stereo();
    let cancel = ExportCancellation::default();
    let asset = store(&project, &pcm, &cancel).unwrap();
    let digest = asset.source_fingerprint.content_sha256.as_ref().unwrap();
    assert_eq!(
        asset.path,
        dir.path("First cut.kinewright-assets/voice")
            .join(format!("{digest}.wav"))
    );
    assert_eq!(asset.id, AssetId(0));
    assert_eq!(asset.kind, MediaKind::Audio);
    assert_eq!(asset.duration, TimeCode(4));
    assert_eq!(asset.source_fingerprint.byte_len, Some(44 + 8 * 4_801));
    let mut copy = crate::decode::probe_path(&asset.path, AssetId(0)).unwrap();
    assert_eq!(copy.source_fingerprint, asset.source_fingerprint);
    copy.name.clone_from(&asset.name);
    assert_eq!(copy, asset);
    let actual =
        crate::audio::read_positioned_stereo(&asset.path, None, 0..4_802, &cancel).unwrap();
    assert_eq!(actual.source_frames, Some(4_801));
    assert_eq!(&actual.samples[..2 * 4_801], &pcm);
    assert_eq!(fs::read(&asset.path).unwrap(), wav(&pcm).unwrap());
    assert_eq!(fs::read(&project).unwrap(), b"unchanged");
}

#[test]
fn identical_concurrent_takes_share_one_file_and_cannot_replace_different_bytes() {
    let dir = TempDirectory::new("voice-collision");
    let project = project(&dir);
    let pcm = stereo();
    let save = || store(&project, &pcm, &ExportCancellation::default()).unwrap();
    let a = std::thread::scope(|scope| {
        let handle = scope.spawn(save);
        let first = save();
        assert_eq!(first, handle.join().unwrap());
        first
    });
    let meta = fs::metadata(&a.path).unwrap();
    let reopened = save();
    assert_eq!(meta.ino(), fs::metadata(&reopened.path).unwrap().ino());
    let mut bytes = fs::read(&reopened.path).unwrap();
    bytes[50] ^= 1;
    fs::write(&reopened.path, &bytes).unwrap();
    assert!(store(&project, &pcm, &ExportCancellation::default()).is_err());
    assert_eq!(fs::read(&reopened.path).unwrap(), bytes);
    assert_eq!(
        fs::read_dir(reopened.path.parent().unwrap())
            .unwrap()
            .count(),
        1
    );
}

#[test]
fn cancelled_invalid_and_out_of_range_takes_make_no_files() {
    let dir = TempDirectory::new("voice-invalid");
    let file = project(&dir);
    for (len, sample) in [
        (0, 0.0),
        (9_598, 0.0),
        (9_601, 0.0),
        (2_880_002, 0.0),
        (9_600, f32::NAN),
        (9_600, 1.01),
        (9_600, -1.01),
    ] {
        let pcm = vec![sample; len];
        assert!(wav(&pcm).is_err());
        assert!(store(&file, &pcm, &ExportCancellation::default()).is_err());
    }
    let cancel = ExportCancellation::default();
    cancel.cancel();
    assert!(matches!(
        store(&file, &stereo(), &cancel),
        Err(MediaError::Cancelled)
    ));
    assert_eq!(fs::read_dir(dir.root()).unwrap().count(), 1);
}

#[test]
fn existing_links_never_redirect_or_supply_the_derived_recording() {
    let dir = TempDirectory::new("voice-redirect");
    let other = TempDirectory::new("voice-other");
    let project = project(&dir);
    let sample = stereo();
    let write = || store(&project, &sample, &ExportCancellation::default());
    let base = dir.path("First cut.kinewright-assets");
    for path in [&base, &base.join("voice")] {
        symlink(other.root(), path).unwrap();
        assert!(write().is_err());
        assert_eq!(fs::read_dir(other.root()).unwrap().count(), 0);
        fs::remove_file(path).unwrap();
        fs::create_dir(path).unwrap();
    }
    let file = write().unwrap().path;
    let original = other.path("other.wav");
    fs::rename(&file, &original).unwrap();
    symlink(&original, &file).unwrap();
    assert!(write().is_err());
    assert!(file.is_symlink());
}

#[test]
fn a_saved_take_probes_consistently_at_picture_boundaries_and_the_limit() {
    crate::initialize_ffmpeg().unwrap();
    let dir = TempDirectory::new("voice-boundary");
    let project = project(&dir);
    let cancel = ExportCancellation::default();
    for frames in [4_800, 6_399, 6_400, 6_401, 8_000, 1_440_000] {
        let mut pcm = vec![0.0; 2 * frames];
        pcm[frames * 2 - 2] = -0.75;
        pcm[frames * 2 - 1] = 0.5;
        let asset = store(&project, &pcm, &cancel).unwrap();
        let copy = crate::decode::probe_path(&asset.path, AssetId(0)).unwrap();
        assert_eq!(asset.duration, copy.duration, "{frames} pairs");
        assert_eq!(asset.fps, copy.fps);
        assert_eq!(asset.source_fingerprint, copy.source_fingerprint);
        let end = frames as u64;
        let read =
            crate::audio::read_positioned_stereo(&asset.path, None, end - 1..end + 1, &cancel)
                .unwrap();
        assert_eq!(read.source_frames, Some(end));
        assert_eq!(read.samples, [-0.75, 0.5]);
    }
}

#[test]
fn an_unavailable_project_cannot_leave_an_asset_directory() {
    let dir = TempDirectory::new("voice-unsaved");
    let save = |file: &Path| store(file, &stereo(), &ExportCancellation::default());
    assert!(save(&dir.path("gone.kinewright")).is_err());
    assert!(save(dir.root()).is_err());
    assert_eq!(fs::read_dir(dir.root()).unwrap().count(), 0);
}
