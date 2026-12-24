use super::*;
use crate::{bundle_copy::CopyStatus, operation_history::HistoryPool};
use kinewright_core::{
    AssetId, Command, Event, LutAssetId, Operation, TimeCode, Title, Track, TrackId, TrackKind,
};
use kinewright_media::test_support::{
    TempDirectory, run_ffmpeg, single_clip_document, workspace_target_dir,
};
use std::{path::PathBuf, sync::atomic::AtomicBool};

const CUBE: &str = "TITLE \"Fixture look\"\nLUT_3D_SIZE 2\n\
    0 0 0\n0.5 0 0\n0 0.5 0\n0.5 0.5 0\n0 0 0.5\n0.5 0 0.5\n0 0.5 0.5\n1 1 1\n";

fn wav(sample: i16) -> Vec<u8> {
    let length = 9600_u32;
    let mut out = Vec::new();
    out.extend(b"RIFF");
    out.extend((length + 36).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16_u32.to_le_bytes());
    out.extend(1_u16.to_le_bytes());
    out.extend(1_u16.to_le_bytes());
    out.extend(48000_u32.to_le_bytes());
    out.extend(96000_u32.to_le_bytes());
    out.extend(2_u16.to_le_bytes());
    out.extend(16_u16.to_le_bytes());
    out.extend(b"data");
    out.extend(length.to_le_bytes());
    for _ in 0..length / 2 {
        out.extend(sample.to_le_bytes());
    }
    out
}

/// Every file below `root`, with its bytes.
fn tree(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                files.insert(path.clone(), std::fs::read(&path).unwrap());
            }
        }
    }
    files
}

/// An ordinary project on disk, apart from the folder that holds sessions.
struct Fixture {
    temp: TempDirectory,
    project: PathBuf,
    sessions: PathBuf,
}
impl Fixture {
    fn new(label: &str) -> Self {
        let temp = TempDirectory::new_in(&workspace_target_dir(), label);
        let originals = temp.path("originals");
        let sessions = temp.path("sessions");
        std::fs::create_dir(&originals).unwrap();
        std::fs::create_dir(&sessions).unwrap();
        Self {
            project: originals.join("edit.kinewright"),
            temp,
            sessions,
        }
    }
    fn originals(&self) -> &Path {
        self.project.parent().unwrap()
    }
    fn looks(&self) -> LutStore {
        LutStore::for_project(&self.project).unwrap()
    }
    fn save(&self, document: &Document) {
        std::fs::write(
            &self.project,
            crate::serialize_project_document(document).unwrap(),
        )
        .unwrap();
        std::fs::write(self.originals().join("edit.kinewright.history"), b"kept").unwrap();
    }
    fn prepare(&self, document: &Document) -> Result<OrdinaryCopy, OrdinaryCopyError> {
        OrdinaryCopy::prepare(
            &self.sessions,
            Arc::new(document.clone()),
            Some(&self.looks()),
            StorageLimits::default(),
        )
    }
    fn assert_no_session_residue(&self) {
        assert_eq!(
            std::fs::read_dir(&self.sessions).unwrap().count(),
            0,
            "a session store was left behind"
        );
    }
    /// A project with one sound file, as the ordinary editor probes it.
    fn with_media(&self) -> (Document, PathBuf) {
        let path = self.originals().join("sound.wav");
        std::fs::write(&path, wav(1234)).unwrap();
        let mut asset = kinewright_media::probe_fixture_observed(&path, &()).unwrap();
        asset.id = AssetId(7);
        let document = Document {
            media_pool: vec![asset],
            ..Document::default()
        };
        self.save(&document);
        (document, path)
    }
    /// A project with a title, a built-in look and an imported look.
    fn with_title_and_looks(&self) -> Document {
        let source = self.temp.path("look.cube");
        std::fs::write(&source, CUBE).unwrap();
        let imported = self.looks().import_lut_asset(&source).unwrap();
        let core = Core::for_test(Document {
            tracks: vec![Track {
                id: TrackId(1),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![],
            }],
            lut_assets: vec![
                BuiltinLook::Warm.to_lut_asset(LutAssetId(1)),
                imported.into_lut_asset(LutAssetId(2)),
            ],
            ..Document::default()
        })
        .unwrap();
        assert!(matches!(
            core.request(Command::Do(Operation::AddTitle {
                track: TrackId(1),
                at: TimeCode(0),
                duration: TimeCode(30),
                title: Title::default(),
            }))
            .unwrap(),
            Event::DocumentChanged { .. }
        ));
        let document = (*core.export_history().unwrap().history().document).clone();
        self.save(&document);
        document
    }
    /// A project whose timeline plays half a second of red video with a 440 Hz
    /// tone. The colour and pitch identify the footage after decoding.
    fn with_footage(&self) -> Document {
        let path = self.originals().join("scene.mov");
        run_ffmpeg(
            &[
                "-f",
                "lavfi",
                "-i",
                "color=c=red:s=32x24:r=24:d=0.5",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000:duration=0.5",
                "-c:v",
                "libx264",
                "-qp",
                "0",
                "-preset",
                "ultrafast",
                "-x264-params",
                "colorprim=bt709:transfer=bt709:colormatrix=bt709",
                "-pix_fmt",
                "yuv420p",
                "-colorspace",
                "bt709",
                "-color_primaries",
                "bt709",
                "-color_trc",
                "bt709",
                "-c:a",
                "pcm_s16le",
            ],
            &path,
        );
        let mut asset = kinewright_media::probe_fixture_observed(&path, &()).unwrap();
        asset.id = AssetId(7);
        let document = single_clip_document(asset);
        self.save(&document);
        document
    }
    /// Copy and first-save to `name`, then close the session.
    fn first_save(&self, document: &Document, name: &str) -> PathBuf {
        let copy = self.prepare(document).unwrap();
        let core = Core::for_test(Arc::clone(copy.document())).unwrap();
        let mut session = copy.open(&core).unwrap();
        let destination = self.temp.path(name);
        assert!(matches!(
            session
                .first_save(&destination, StorageLimits::default())
                .unwrap(),
            CopyStatus::Committed(_)
        ));
        destination
    }
    /// Copy, first-save to `name` and reopen; the reopened document.
    fn round_trip(&self, document: &Document, name: &str) -> Document {
        let destination = self.first_save(document, name);
        let pool = HistoryPool::new(crate::operation_history::PoolLimits::default());
        let reopened = Ja1EditingSession::open(&destination, &pool).unwrap();
        (*reopened.current_document().unwrap()).clone()
    }
}

#[test]
fn ordinary_copy_keeps_titles_and_looks_and_never_touches_the_original() {
    let fixture = Fixture::new("ordinary-copy-looks");
    let document = fixture.with_title_and_looks();
    let before = tree(fixture.originals());

    for name in ["first.kinewright", "second.kinewright"] {
        assert_eq!(fixture.round_trip(&document, name), document);
        assert_eq!(tree(fixture.originals()), before);
    }
    fixture.assert_no_session_residue();
    let (original, ..) = crate::load_document(&fixture.project).unwrap();
    assert_eq!(original, document, "the original is still an ordinary file");
}

#[test]
fn ordinary_copy_owns_its_media_and_never_touches_the_original() {
    let fixture = Fixture::new("ordinary-copy-media");
    let (document, media) = fixture.with_media();
    let before = tree(fixture.originals());

    assert_eq!(
        fixture.round_trip(&document, "saved.kinewright"),
        document,
        "ids, locators and interpretation survive the copy"
    );
    assert_eq!(tree(fixture.originals()), before);
    fixture.assert_no_session_residue();

    // The saved copy holds the bytes: it opens without the external file.
    std::fs::remove_file(media).unwrap();
    let pool = HistoryPool::new(crate::operation_history::PoolLimits::default());
    let session = Ja1EditingSession::open(&fixture.temp.path("saved.kinewright"), &pool).unwrap();
    assert_eq!(*session.current_document().unwrap(), document);
}

#[test]
fn ordinary_copy_plays_its_own_footage_after_the_original_is_gone() {
    let fixture = Fixture::new("ordinary-copy-footage");
    let document = fixture.with_footage();
    let before = tree(fixture.originals());

    let saved = fixture.first_save(&document, "saved.kinewright");
    assert_eq!(tree(fixture.originals()), before);
    fixture.assert_no_session_residue();

    // Only the saved project and its assets remain before the first reopen.
    std::fs::remove_dir_all(fixture.originals()).unwrap();
    std::fs::remove_dir(&fixture.sessions).unwrap();
    let files = tree(fixture.temp.root());
    let naming = |needle: &str| {
        files
            .iter()
            .filter(|(path, bytes)| {
                path.to_string_lossy().contains(needle)
                    || bytes
                        .windows(needle.len())
                        .any(|window| window == needle.as_bytes())
            })
            .map(|(path, _)| path)
            .collect::<Vec<_>>()
    };
    assert!(
        naming("scene.mov").contains(&&saved),
        "the search can see a path that a saved record does hold"
    );
    assert_eq!(
        naming(".kinewright-session-"),
        Vec::<&PathBuf>::new(),
        "a saved file names the temporary session store"
    );

    let pool = HistoryPool::new(crate::operation_history::PoolLimits::default());
    let session = Ja1EditingSession::open(&saved, &pool).unwrap();
    assert_eq!(*session.current_document().unwrap(), document);
    let store = session.store().unwrap();
    let inputs = session.current_inputs_ref().clone();
    let manifest = store.read_input_manifest(&inputs).unwrap();
    assert!(manifest.project_id.is_some());
    assert_eq!(
        (manifest.project_id.clone(), manifest.session_id.clone()),
        store.input_owner(),
        "the saved project owns its media, not the session that copied it"
    );
    let asset = &document.media_pool[0];
    let entry = manifest
        .entries
        .iter()
        .find(|entry| entry.matches_media_asset(asset))
        .unwrap()
        .clone();
    let source = store
        .certify_media_input_until_deadline(&OwnedInputRef {
            manifest_ref: inputs,
            entry,
        })
        .unwrap();

    let mut video = source.open_video(Arc::new(AtomicBool::new(false))).unwrap();
    let mut frames = 0;
    while let Some(frame) = video.next_frame().unwrap() {
        assert_eq!(frame.data(0)[0], 62, "BT.709 red luma in frame {frames}");
        frames += 1;
    }
    assert_eq!(TimeCode(frames), asset.duration, "every frame decodes");

    let mut audio = source.open_audio(Arc::new(AtomicBool::new(false))).unwrap();
    let mut samples = vec![];
    while let Some(frame) = audio.next_frame().unwrap() {
        samples.extend(
            frame.data(0)[..frame.samples() * 2]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|sample| i16::from_le_bytes(*sample)),
        );
    }
    assert_eq!(samples.len(), 24_000, "every sample decodes");
    let cycles = samples
        .windows(2)
        .filter(|pair| pair[0] <= 0 && pair[1] > 0)
        .count();
    assert!(cycles.abs_diff(220) <= 1, "440 Hz for 0.5 s, got {cycles}");
}

#[test]
fn ordinary_copy_refuses_media_it_cannot_prove_and_leaves_nothing_behind() {
    let fixture = Fixture::new("ordinary-copy-refusals");
    let (document, media) = fixture.with_media();
    let project = std::fs::read(&fixture.project).unwrap();
    let refused = |document: &Document, expected: &str| {
        let error = fixture.prepare(document).err().expect(expected);
        assert!(
            matches!(&error, OrdinaryCopyError::Media { name, .. } if name == "sound.wav"),
            "{error:?}"
        );
        assert!(error.to_string().contains(expected), "{error}");
        fixture.assert_no_session_residue();
        assert_eq!(std::fs::read(&fixture.project).unwrap(), project);
    };

    let mut unknown = document.clone();
    unknown.media_pool[0].source_fingerprint = kinewright_core::MediaSourceFingerprint::default();
    refused(&unknown, "has no recorded fingerprint");

    let mut reinterpreted = document.clone();
    reinterpreted.media_pool[0].duration.0 += 1;
    refused(&reinterpreted, "is read differently by Studio");

    std::fs::write(&media, wav(4321)).unwrap();
    refused(&document, "has changed since the project recorded it");
    std::fs::write(&media, b"short").unwrap();
    refused(&document, "has changed since the project recorded it");
    std::fs::remove_file(&media).unwrap();
    refused(&document, "cannot be read at");
}

#[test]
fn ordinary_copy_refuses_changed_missing_or_unlocated_looks() {
    let fixture = Fixture::new("ordinary-copy-look-refusals");
    let document = fixture.with_title_and_looks();
    let stored = fixture
        .looks()
        .path_for(&document.lut_assets[1].sha256)
        .unwrap();
    let refused = |looks: Option<&LutStore>, expected: &str| {
        let error = OrdinaryCopy::prepare(
            &fixture.sessions,
            Arc::new(document.clone()),
            looks,
            StorageLimits::default(),
        )
        .err()
        .expect(expected);
        assert!(matches!(error, OrdinaryCopyError::Look { .. }), "{error:?}");
        assert!(error.to_string().contains(expected), "{error}");
        fixture.assert_no_session_residue();
    };
    refused(None, "has no look store");
    std::fs::write(&stored, CUBE.replace("0.5", "0.4")).unwrap();
    refused(Some(&fixture.looks()), "has changed since");
    std::fs::remove_file(&stored).unwrap();
    refused(Some(&fixture.looks()), "cannot be read at");
}

#[test]
fn ordinary_copy_opens_only_on_a_new_actor_with_the_same_document() {
    let fixture = Fixture::new("ordinary-copy-actor");
    let document = fixture.with_title_and_looks();

    let other = Core::for_test(Document::default()).unwrap();
    assert!(matches!(
        fixture.prepare(&document).unwrap().open(&other),
        Err(BundleError::HistoryChanged)
    ));

    let edited = Core::for_test(document.clone()).unwrap();
    edited
        .request(Command::Do(Operation::SetTrackSyncLock {
            track: TrackId(1),
            locked: false,
        }))
        .unwrap();
    assert!(matches!(
        fixture.prepare(&document).unwrap().open(&edited),
        Err(BundleError::HistoryChanged)
    ));
    fixture.assert_no_session_residue();
}
