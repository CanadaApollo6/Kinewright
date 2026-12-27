use super::super::{AUDIO_CHANNELS, LegacyRenderContext, export_document_with_luts};
use super::*;
use crate::LutLibrary;
use crate::{
    LutStore,
    cc1_fixtures::{fallback_gpu, simple_document},
    decode::probe_path,
    owned_io::{CHUNK_BYTES, CertifiedSource, ReadAuthority},
    test_support::{TempDirectory, run_ffmpeg},
};
use kinewright_core::{
    AssetId, ClipContent, ClipId, DeliveryEncodeDepth, DeliveryProfile, Effect, EffectId,
    ExportCancellation, ExportProgress, LoudnessTarget, LutAssetId, MediaAsset, MediaSourceOrigin,
    Operation, ParamValue, TimeCode, Title, Track, TrackId, TrackKind,
};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

const RESOLUTION: (u32, u32) = (320, 180);
const STAGING_BYTES: u64 = 1 << 20;
const IDENTITY_LUT: &str =
    "LUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n";
const BLACK_LUT: &str = "LUT_3D_SIZE 2\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n";

#[derive(Default)]
struct Ledger {
    acquires: AtomicU64,
    live: AtomicU64,
}

impl Ledger {
    fn reserve(self: &Arc<Self>, bytes: u64) -> LifetimeGuard {
        self.live.fetch_add(bytes, Relaxed);
        self.acquires.fetch_add(1, Relaxed);
        Arc::new(Charge(Arc::clone(self), bytes))
    }
}

struct Charge(Arc<Ledger>, u64);
impl Drop for Charge {
    fn drop(&mut self) {
        self.0.live.fetch_sub(self.1, Relaxed);
    }
}

fn pin(path: &Path, ledger: &Arc<Ledger>) -> CertifiedSource {
    use kinewright_hash::Sha256;
    fn hash(bytes: &[u8]) -> [u8; 32] {
        let mut hash = Sha256::new();
        hash.update(bytes);
        hash.finalize()
    }

    let bytes = fs::read(path).unwrap();
    let chunks: Vec<_> = bytes.chunks(CHUNK_BYTES).map(hash).collect();
    let table = chunks.as_flattened();
    let ledger = Arc::clone(ledger);
    CertifiedSource::verify(
        File::open(path).unwrap(),
        hash(&bytes),
        bytes.len() as u64,
        hash(table),
        chunks.into(),
        Arc::new(()),
        Arc::new(move |bytes| Ok(ledger.reserve(bytes))),
    )
    .unwrap()
}

fn generate_av(path: &Path, color: &str, frequency: &str) {
    run_ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            &format!("color=c={color}:s=320x180:r=24:d=0.75"),
            "-f",
            "lavfi",
            "-i",
            &format!("sine=frequency={frequency}:sample_rate=48000:duration=0.75"),
            "-c:v",
            "libx264",
            "-threads",
            "1",
            "-c:a",
            "aac",
            "-colorspace",
            "bt709",
            "-color_trc",
            "bt709",
            "-color_primaries",
            "bt709",
        ],
        path,
    );
}

fn generate_still(path: &Path, color: &str) {
    run_ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            &format!("color=c={color}:s=320x180"),
            "-frames:v",
            "1",
            "-threads",
            "1",
            "-c:v",
            "png",
        ],
        path,
    );
}

fn probed(path: &Path, id: u64) -> MediaAsset {
    let mut asset = probe_path(path, AssetId(id)).unwrap();
    let Operation::SetAssetColorDescription {
        color_description, ..
    } = kinewright_core::assume_rec709_operation(asset.id, &asset.color_description)
    else {
        unreachable!()
    };
    asset.color_description = color_description;
    asset
}

struct Fixture {
    dir: TempDirectory,
    document: Arc<Document>,
    sources: BTreeMap<AssetId, CertifiedSource>,
    library: Arc<LutLibrary>,
    store: LutStore,
    lut_locator: PathBuf,
    av_reads: Arc<Ledger>,
    still_reads: Arc<Ledger>,
}

impl Fixture {
    #[allow(
        clippy::too_many_lines,
        reason = "Build one document spanning every owned input kind"
    )]
    fn new() -> Self {
        let dir = TempDirectory::new("s5-owned-export");
        let av = dir.path("av.mp4");
        let still = dir.path("still.png");
        generate_av(&av, "red", "440");
        generate_still(&still, "yellow");
        let av_reads = Arc::new(Ledger::default());
        let still_reads = Arc::new(Ledger::default());
        let sources = [
            (
                AssetId(1),
                pin(&av, &av_reads)
                    .with_selected_streams(Some(0), Some(1))
                    .unwrap(),
            ),
            (
                AssetId(2),
                pin(&still, &still_reads)
                    .with_selected_streams(Some(0), None)
                    .unwrap(),
            ),
        ]
        .into();

        let mut document = simple_document(probed(&av, 1), RESOLUTION);
        assert_eq!(document.duration, TimeCode(18));
        document.media_pool.push(probed(&still, 2));
        let store = LutStore::for_project(&dir.path("project.kinewright")).unwrap();
        let lut_locator = dir.path("look.cube");
        fs::write(&lut_locator, IDENTITY_LUT).unwrap();
        let asset = store
            .import_lut_asset(&lut_locator)
            .unwrap()
            .into_lut_asset(LutAssetId(1));
        document.lut_assets.push(asset);
        let (library, _) = LutLibrary::build(&document.lut_assets, Some(&store));
        let video = &mut document.tracks[0].clips[0];
        video.audio_gain_tenth_db = -25;
        video.audio_fade_in_frames = TimeCode(2);
        video.audio_fade_out_frames = TimeCode(3);
        video.effects.push(Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(1),
            name: "creative_look".into(),
            parameters: BTreeMap::from([("lut_asset_id".into(), ParamValue::Integer(1))]),
            keyframes: BTreeMap::new(),
        });
        let mut still_clip = video.clone();
        still_clip.id = ClipId(2);
        still_clip.asset = AssetId(2);
        still_clip.effects.clear();
        still_clip.audio_gain_tenth_db = 0;
        still_clip.audio_fade_in_frames = TimeCode::ZERO;
        still_clip.audio_fade_out_frames = TimeCode::ZERO;
        still_clip.timeline_start = TimeCode(12);
        still_clip.source_range = TimeCode::ZERO..TimeCode(1);
        let mut title_clip = still_clip.clone();
        title_clip.id = ClipId(3);
        title_clip.asset = AssetId(0);
        title_clip.timeline_start = TimeCode::ZERO;
        title_clip.source_range = TimeCode::ZERO..document.duration;
        title_clip.content = ClipContent::Title(Title {
            text: "Pinned export".into(),
            ..Title::default()
        });
        for clip in [still_clip, title_clip] {
            document.tracks.push(Track {
                id: TrackId(clip.id.0),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![clip],
            });
        }
        document.audio_mix.master.effects.push(Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(2),
            name: "audio_true_peak_limiter".into(),
            parameters: BTreeMap::from([("lookahead_milliseconds".into(), ParamValue::Integer(5))]),
            keyframes: BTreeMap::new(),
        });
        document.validate().unwrap();
        Self {
            dir,
            document: Arc::new(document),
            sources,
            library: Arc::new(library),
            store,
            lut_locator,
            av_reads,
            still_reads,
        }
    }

    fn inputs(&self) -> PlaybackInputs {
        let bytes = kinewright_core::title_font_bytes();
        self.inputs_with_fonts(crate::owned_io::ManifestFonts::bind([(
            "font:Inter",
            crate::sha256_bytes(bytes).as_str(),
            bytes.len() as u64,
        )]))
    }

    fn inputs_with_fonts(&self, fonts: crate::owned_io::ManifestFonts) -> PlaybackInputs {
        PlaybackInputs::admit(
            Arc::clone(&self.document),
            self.sources.clone(),
            Arc::clone(&self.library),
            Arc::new(()),
            fonts,
        )
        .unwrap()
    }

    fn settings(&self) -> ExportSettings {
        let mut settings = DeliveryProfile::SourceMaster.export_settings(
            &self.document,
            DeliveryEncodeDepth::Eight,
            ExportCancellation::default(),
        );
        settings.loudness_normalization = Some(LoudnessTarget {
            integrated_lufs_hundredths: -1_600,
            true_peak_ceiling_dbtp_hundredths: -100,
            tolerance_lu_hundredths: 100,
            loudness_range_max_lu_hundredths: None,
        });
        settings
    }

    fn replace(&self, asset: usize, generate: impl FnOnce(&Path)) {
        let locator = &self.document.media_pool[asset].path;
        fs::rename(locator, locator.with_extension("pinned")).unwrap();
        generate(locator);
    }
}

fn target(path: &Path) -> OwnedExportTarget<'_> {
    OwnedExportTarget {
        destination: path,
        staging_bytes: STAGING_BYTES,
        reserve_staging: &|_| Ok(Arc::new(())),
        reserve_working: &|_| Ok(Arc::new(())),
        commit: &|install| install(),
    }
}

fn ordinary(
    document: &Document,
    library: &Arc<LutLibrary>,
    settings: &ExportSettings,
    out: &Path,
    gpu: &GpuContext,
) -> ExportReport {
    let (progress, _) = crossbeam_channel::bounded(0);
    export_document_with_luts(
        document,
        out,
        settings,
        &progress,
        gpu.clone(),
        LegacyRenderContext::fixture(Arc::clone(library)),
    )
    .unwrap()
}

#[derive(Debug, PartialEq)]
struct Decoded {
    pictures: Vec<u8>,
    samples: Vec<f32>,
}

fn decoded(fixture: &Fixture, path: &Path) -> Decoded {
    let raw = fixture.dir.path("output.yuv");
    let args = [
        "-i".as_ref(),
        path.as_os_str(),
        "-an".as_ref(),
        "-pix_fmt".as_ref(),
        "yuv420p".as_ref(),
        "-c:v".as_ref(),
        "rawvideo".as_ref(),
        "-threads".as_ref(),
        "1".as_ref(),
        "-f".as_ref(),
        "rawvideo".as_ref(),
    ];
    run_ffmpeg(&args, &raw);
    let pictures = fs::read(raw).unwrap();
    let frame_bytes = (RESOLUTION.0 * RESOLUTION.1 * 3 / 2) as usize;
    assert_eq!(
        pictures.len(),
        usize::try_from(fixture.document.duration.0).unwrap() * frame_bytes
    );
    let samples = crate::decode_audio_range(
        path,
        fixture.document.fps,
        TimeCode::ZERO,
        fixture.document.duration,
        AUDIO_RATE,
        AUDIO_CHANNELS,
        &ExportCancellation::default(),
    )
    .unwrap();
    assert!(samples.iter().any(|sample| sample.abs() > 0.01));
    Decoded { pictures, samples }
}

fn media_refusal(result: Result<OwnedExport, OwnedExportError>) -> Option<MediaError> {
    result.err().map(|error| match error {
        OwnedExportError::Media(error) => error,
        other => panic!("expected a media refusal, received {other:?}"),
    })
}

#[test]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
#[allow(
    clippy::too_many_lines,
    reason = "Keep the original encode and all replacements the same fixture"
)]
fn s5_owned_export_keeps_pinned_decodes_and_matches_ordinary_export() {
    let fixture = Fixture::new();
    let settings = fixture.settings();
    let gpu = fallback_gpu().context();
    let out = fixture.dir.path("staged.mp4");
    let clean = fixture.dir.path("clean.mp4");
    let replaced = fixture.dir.path("replaced.mp4");
    let (progress, _) = crossbeam_channel::bounded(0);

    // One encode per process for paired peak-RSS measurements.
    match std::env::var("KINEWRIGHT_OWNED_EXPORT_RSS_LANE").as_deref() {
        Ok("ordinary") => {
            ordinary(&fixture.document, &fixture.library, &settings, &clean, &gpu);
            assert_eq!(crate::verify::presented_frame_count(&clean).unwrap(), 18);
            return;
        }
        Ok("owned") => {
            let OwnedExport::Clean(_receipt) = export_owned_document(
                &Arc::new(fixture.inputs()),
                target(&out),
                &settings,
                &progress,
                gpu,
            )
            .unwrap() else {
                panic!("expected clean staging");
            };
            assert_eq!(crate::verify::presented_frame_count(&out).unwrap(), 18);
            return;
        }
        _ => {}
    }

    let clean_report = ordinary(&fixture.document, &fixture.library, &settings, &clean, &gpu);
    assert!(clean_report.audio.as_ref().unwrap().limiter_passes > 0);
    let baseline = decoded(&fixture, &clean);
    let inputs = Arc::new(fixture.inputs());
    let assert_pinned = |case| {
        let before_av = fixture.av_reads.acquires.load(Relaxed);
        let before_still = fixture.still_reads.acquires.load(Relaxed);
        let OwnedExport::Clean(receipt) =
            export_owned_document(&inputs, target(&out), &settings, &progress, gpu.clone())
                .unwrap_or_else(|error| panic!("{case}: {error}"))
        else {
            panic!("{case}: expected clean staging");
        };
        assert_eq!(receipt.report, clean_report, "{case}: normalization");
        assert!(
            fixture.av_reads.acquires.load(Relaxed) >= before_av + 4,
            "{case}: certified video and audio opens"
        );
        assert!(
            fixture.still_reads.acquires.load(Relaxed) >= before_still + 2,
            "{case}: certified still open"
        );
        let actual = decoded(&fixture, &out);
        assert!(
            actual.pictures == baseline.pictures,
            "{case}: pinned frames differed"
        );
        assert!(
            actual.samples == baseline.samples,
            "{case}: pinned samples differed"
        );
        fs::remove_file(&out).unwrap();
    };
    assert_pinned("equivalence");
    fixture.replace(0, |path| generate_av(path, "blue", "880"));
    ordinary(
        &fixture.document,
        &fixture.library,
        &settings,
        &replaced,
        &gpu,
    );
    let alternate = decoded(&fixture, &replaced);
    assert!(baseline.pictures != alternate.pictures && baseline.samples != alternate.samples);
    assert_pinned("replaced AV");
    let av = &fixture.document.media_pool[0].path;
    fs::remove_file(av).unwrap();
    fs::rename(av.with_extension("pinned"), av).unwrap();

    fixture.replace(1, |path| generate_still(path, "blue"));
    ordinary(
        &fixture.document,
        &fixture.library,
        &settings,
        &replaced,
        &gpu,
    );
    assert!(
        baseline.pictures != decoded(&fixture, &replaced).pictures,
        "an ordinary export must see the replaced still",
    );
    assert_pinned("replaced still");
    let still = &fixture.document.media_pool[1].path;
    fs::remove_file(still).unwrap();
    fs::rename(still.with_extension("pinned"), still).unwrap();

    fs::write(&fixture.lut_locator, BLACK_LUT).unwrap();
    // Replace both the import locator and the store copy behind the original hash.
    fs::write(
        fixture
            .store
            .path_for(&fixture.document.lut_assets[0].sha256)
            .unwrap(),
        BLACK_LUT,
    )
    .unwrap();
    let alternative = fixture
        .store
        .import_lut_asset(&fixture.lut_locator)
        .unwrap()
        .into_lut_asset(LutAssetId(1));
    let mut replacement_doc = (*fixture.document).clone();
    replacement_doc.lut_assets[0] = alternative;
    let (library, _) = LutLibrary::build(&replacement_doc.lut_assets, Some(&fixture.store));
    ordinary(
        &replacement_doc,
        &Arc::new(library),
        &settings,
        &replaced,
        &gpu,
    );
    assert!(
        baseline.pictures != decoded(&fixture, &replaced).pictures,
        "an ordinary export must see the replacement LUT",
    );
    assert_pinned("replaced LUT");
}

#[test]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
fn s5_owned_export_cancel_and_revocation_discard_partial_and_release_reservations() {
    let fixture = Fixture::new();
    let gpu = fallback_gpu().context();
    let origin = MediaSourceOrigin::new_project();
    for (at_retain, revoke, occupied) in [
        (false, false, false),
        (false, true, false),
        (true, false, false),
        (true, false, true),
    ] {
        let settings = fixture.settings();
        let out = fixture.dir.path("stage").with_extension("mp4");
        if occupied {
            fs::write(&out, b"earlier completed bytes").unwrap();
        }
        let (progress, events) = crossbeam_channel::unbounded::<ExportProgress>();
        let cancellation = settings.cancellation.clone();
        let finished = AtomicU64::new(0);
        let end_checks = AtomicU64::new(0);
        let last_frame = Arc::new(AtomicU64::new(0));
        let observed = Arc::clone(&last_frame);
        let authority = ReadAuthority::new(
            origin.legacy_media().unwrap(),
            "owned fixture".into(),
            Arc::new(move || {
                for event in events.try_iter() {
                    observed.store(event.completed_frames, Relaxed);
                    if event.completed_frames == event.total_frames {
                        finished.fetch_add(1, Relaxed);
                    } else if !at_retain && event.completed_frames > 0 {
                        if revoke {
                            return Err(MediaError::MediaReadTemporarilyUnavailable);
                        }
                        cancellation.cancel();
                    }
                }
                // Two terminal progress events means the muxer wrote its trailer.
                // Cancel in the last check, after the intermediate check and sync.
                if at_retain && finished.load(Relaxed) == 2 && end_checks.fetch_add(1, Relaxed) == 1
                {
                    cancellation.cancel();
                }
                Ok(())
            }),
        );
        let staging = Arc::new(Ledger::default());
        let working = Arc::new(Ledger::default());
        let disk = Arc::clone(&staging);
        let ram = Arc::clone(&working);
        let reserve_staging = move |bytes| Ok(disk.reserve(bytes));
        let reserve_working = move |bytes| Ok(ram.reserve(bytes));
        let result = export_owned_document(
            &Arc::new(fixture.inputs().with_read_authority(authority).unwrap()),
            OwnedExportTarget {
                reserve_staging: &reserve_staging,
                reserve_working: &reserve_working,
                ..target(&out)
            },
            &settings,
            &progress,
            gpu.clone(),
        );
        let expected = if revoke {
            MediaError::MediaReadTemporarilyUnavailable
        } else {
            MediaError::Cancelled
        };
        assert_eq!(media_refusal(result), Some(expected));
        if !at_retain {
            assert!(
                (1..u64::try_from(fixture.document.duration.0).unwrap())
                    .contains(&last_frame.load(Relaxed)),
                "cancellation or revocation must stop before the last submitted frame",
            );
        }
        for ledger in [&staging, &working, &fixture.av_reads, &fixture.still_reads] {
            assert_eq!(ledger.live.load(Relaxed), 0, "reservation outlived worker");
        }
        assert_eq!(staging.acquires.load(Relaxed), 1);
        assert_eq!(working.acquires.load(Relaxed), 1);
        if occupied {
            assert_eq!(fs::read(&out).unwrap(), b"earlier completed bytes");
            fs::remove_file(&out).unwrap();
        }
        assert!(!out.exists());
        assert_stage_clean(&fixture.dir);
    }
}

fn assert_stage_clean(dir: &TempDirectory) {
    assert!(!fs::read_dir(dir.root()).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".kinewright-owned-")
    }));
}

#[test]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
fn s5_owned_export_refuses_an_unrenderable_manifest_font_and_enforces_stage_limits() {
    let fixture = Fixture::new();
    let settings = fixture.settings();
    let gpu = fallback_gpu().context();
    let out = fixture.dir.path("stage.mp4");
    let (progress, _) = crossbeam_channel::bounded(0);
    let inputs = Arc::new(
        fixture.inputs_with_fonts(crate::owned_io::ManifestFonts::bind([(
            "font:Example",
            "custom-digest",
            16,
        )])),
    );
    let result = export_owned_document(&inputs, target(&out), &settings, &progress, gpu.clone());
    assert_eq!(
        media_refusal(result),
        Some(MediaError::OwnedExportInputUnavailable {
            input: "font:Example (sha256 custom-digest)".into(),
        })
    );
    let inputs = Arc::new(fixture.inputs());
    let staging = Arc::new(Ledger::default());
    let disk = Arc::clone(&staging);
    let reserve_staging = move |bytes| Ok(disk.reserve(bytes));
    let receipt = export_owned_document(
        &inputs,
        OwnedExportTarget {
            reserve_staging: &reserve_staging,
            ..target(&out)
        },
        &settings,
        &progress,
        gpu.clone(),
    )
    .unwrap();
    assert_eq!(staging.live.load(Relaxed), STAGING_BYTES);
    let complete_len = fs::metadata(&out).unwrap().len();
    fs::remove_file(&out).unwrap();
    drop(receipt);
    assert_eq!(staging.live.load(Relaxed), 0);
    let payload_refusal = export_owned_document(
        &inputs,
        OwnedExportTarget {
            staging_bytes: 2_048,
            ..target(&out)
        },
        &settings,
        &progress,
        gpu.clone(),
    );
    assert!(
        matches!(media_refusal(payload_refusal), Some(MediaError::Backend(message)) if message.contains("staging limit"))
    );
    // The packet payload fits here. The complete MP4, including its trailer, does not.
    let disk_refusal = export_owned_document(
        &inputs,
        OwnedExportTarget {
            staging_bytes: complete_len - 1,
            ..target(&out)
        },
        &settings,
        &progress,
        gpu.clone(),
    );
    assert!(
        matches!(media_refusal(disk_refusal), Some(MediaError::Backend(message)) if !message.contains("coded payload"))
    );
    assert!(!out.exists());
    assert_stage_clean(&fixture.dir);
    fs::write(&out, b"keep me").unwrap();
    let collision = export_owned_document(&inputs, target(&out), &settings, &progress, gpu);
    assert!(collision.is_err());
    assert_eq!(fs::read(&out).unwrap(), b"keep me");
    assert_stage_clean(&fixture.dir);
}

#[test]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
fn s5_owned_export_refuses_legacy_lut_before_opening_stage() {
    let fixture = Fixture::new();
    let mut document = (*fixture.document).clone();
    document.tracks[0].clips[0].effects = vec![Effect {
        enabled: true,
        enabled_curve: None,
        id: EffectId(1),
        name: "cube_lut".into(),
        parameters: BTreeMap::from([(
            "path".into(),
            ParamValue::Text(fixture.lut_locator.to_str().unwrap().into()),
        )]),
        keyframes: BTreeMap::new(),
    }];
    document.validate().unwrap();
    let inputs = Arc::new(fixture.inputs().with_document(Arc::new(document)).unwrap());
    fs::write(&fixture.lut_locator, BLACK_LUT).unwrap();
    let gpu = fallback_gpu().context();
    let out = fixture.dir.path("stage.mp4");
    let (progress, _events) = crossbeam_channel::unbounded();
    let result = export_owned_document(
        &inputs,
        OwnedExportTarget {
            reserve_staging: &|_| panic!("legacy LUT must be refused before staging"),
            ..target(&out)
        },
        &fixture.settings(),
        &progress,
        gpu.clone(),
    );
    assert_eq!(
        media_refusal(result),
        Some(MediaError::OwnedExportInputUnavailable {
            input: "clip 1 effect 1 (cube_lut)".into(),
        })
    );
    assert!(!out.exists());
    assert_stage_clean(&fixture.dir);

    // Exercise the compositor boundary separately from entry validation.
    let effects = &inputs.document().tracks[0].clips[0].effects;
    let compositor = crate::Compositor::new(gpu);
    let deny = crate::locator::DenyLocatorOpens::enter();
    assert!(matches!(
        compositor.lut_binding(effects, None),
        Err(MediaError::Backend(text)) if text.contains("locator opens are forbidden")
    ));
    drop(deny);
    compositor.lut_binding(effects, None).unwrap();
}

#[test]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
fn s5_owned_export_refuses_missing_selected_video_and_missing_title_font() {
    let mut fixture = Fixture::new();
    let gpu = fallback_gpu().context();
    let out = fixture.dir.path("stage.mp4");
    let (progress, _events) = crossbeam_channel::unbounded();
    let unbound = Arc::new(fixture.inputs_with_fonts(crate::owned_io::ManifestFonts::bind([])));
    let result = export_owned_document(
        &unbound,
        target(&out),
        &fixture.settings(),
        &progress,
        gpu.clone(),
    );
    assert_eq!(
        media_refusal(result),
        Some(MediaError::OwnedExportInputUnavailable {
            input: "font:Inter".into()
        })
    );
    let video = fixture.sources.remove(&AssetId(1)).unwrap();
    fixture.sources.insert(
        AssetId(1),
        video.with_selected_streams(None, Some(1)).unwrap(),
    );
    let result = export_owned_document(
        &Arc::new(fixture.inputs()),
        target(&out),
        &fixture.settings(),
        &progress,
        gpu,
    );
    assert_eq!(
        media_refusal(result),
        Some(MediaError::OwnedExportInputUnavailable {
            input: "media:1".into()
        })
    );
    assert!(!out.exists());
    assert_stage_clean(&fixture.dir);
}

#[test]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
#[expect(
    clippy::too_many_lines,
    reason = "The two gate orderings share a single staging fixture"
)]
fn s5_owned_export_install_serializes_with_cancellation_and_revocation() {
    use std::{
        sync::{Mutex, atomic::AtomicBool},
        thread,
        time::Duration,
    };

    let fixture = Fixture::new();
    let gpu = fallback_gpu().context();
    let out = fixture.dir.path("stage.mp4");
    let wait = Duration::from_secs(10);
    for (stop_first, revoke, repeat) in [
        (true, false, false),
        (true, true, false),
        (false, false, false),
        (false, false, true),
    ] {
        let settings = fixture.settings();
        let origin = MediaSourceOrigin::new_project();
        let revoked = Arc::new(AtomicBool::new(false));
        let owner = Arc::clone(&revoked);
        let authority = ReadAuthority::new(
            origin.legacy_media().unwrap(),
            "commit-gate fixture".into(),
            Arc::new(move || {
                if owner.load(Relaxed) {
                    return Err(MediaError::MediaReadTemporarilyUnavailable);
                }
                Ok(())
            }),
        );
        let inputs = Arc::new(fixture.inputs().with_read_authority(authority).unwrap());
        let (progress, _events) = crossbeam_channel::unbounded();
        let gate = Mutex::new(());
        let (ready, waiting) = crossbeam_channel::bounded(0);
        let (resume, paused) = crossbeam_channel::bounded(0);
        let hold = || {
            ready.send_timeout((), wait).unwrap();
            paused.recv_timeout(wait).unwrap();
        };
        let commit = |install: &mut dyn FnMut() -> Result<(), MediaError>| {
            if stop_first {
                hold();
            }
            let _gate = gate.lock().unwrap();
            if !stop_first {
                hold();
            }
            let result = install();
            assert_eq!(
                out.exists(),
                !stop_first,
                "installation must run inside the gate"
            );
            if repeat {
                assert!(matches!(
                    install(),
                    Err(MediaError::Backend(reason)) if reason.contains("invoked more than once")
                ));
            }
            result
        };
        let result = thread::scope(|scope| {
            let worker = scope.spawn(|| {
                export_owned_document(
                    &inputs,
                    OwnedExportTarget {
                        commit: &commit,
                        ..target(&out)
                    },
                    &settings,
                    &progress,
                    gpu.clone(),
                )
            });
            waiting.recv_timeout(wait).unwrap();
            if stop_first {
                {
                    let _gate = gate.lock().unwrap();
                    if revoke {
                        revoked.store(true, Relaxed);
                    } else {
                        settings.cancellation.cancel();
                    }
                }
                resume.send_timeout((), wait).unwrap();
            } else {
                let (signal, attempted) = crossbeam_channel::bounded(0);
                let gate = &gate;
                let cancellation = &settings.cancellation;
                scope.spawn(move || {
                    assert!(matches!(
                        gate.try_lock(),
                        Err(std::sync::TryLockError::WouldBlock)
                    ));
                    signal.send_timeout((), wait).unwrap();
                    let _gate = gate.lock().unwrap();
                    cancellation.cancel();
                });
                attempted.recv_timeout(wait).unwrap();
                assert!(!settings.cancellation.is_cancelled());
                resume.send_timeout((), wait).unwrap();
            }
            worker.join().unwrap()
        });
        if stop_first {
            let expected = if revoke {
                MediaError::MediaReadTemporarilyUnavailable
            } else {
                MediaError::Cancelled
            };
            assert_eq!(media_refusal(result), Some(expected));
            assert!(!out.exists());
        } else {
            let receipt = if repeat {
                let Err(OwnedExportError::RepeatedCommit(outcome)) = result else {
                    panic!("repeated callback cannot report success even if the gate returns Ok");
                };
                *outcome
            } else {
                result.unwrap()
            };
            assert!(settings.cancellation.is_cancelled());
            assert!(out.is_file());
            fs::remove_file(&out).unwrap();
            drop(receipt);
        }
        assert_stage_clean(&fixture.dir);
    }
}

#[test]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
fn s5_owned_export_returns_unremoved_staging_with_its_charge() {
    let fixture = Fixture::new();
    let gpu = fallback_gpu().context();
    let settings = fixture.settings();
    let inputs = Arc::new(fixture.inputs());
    let out = fixture.dir.path("stage.mp4");
    let (progress, _events) = crossbeam_channel::unbounded();
    let ledger = Arc::new(Ledger::default());
    let disk = Arc::clone(&ledger);
    let reserve_staging = move |bytes| Ok(disk.reserve(bytes));

    for install in [false, true] {
        let commit = |callback: &mut dyn FnMut() -> Result<(), MediaError>| {
            if install {
                callback()
            } else {
                Err(MediaError::Cancelled)
            }
        };
        let result = export_with_cleanup(
            &inputs,
            OwnedExportTarget {
                commit: &commit,
                reserve_staging: &reserve_staging,
                ..target(&out)
            },
            &settings,
            &progress,
            gpu.clone(),
            |path| {
                assert!(path.is_file());
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "test staging denial",
                ))
            },
        );
        assert_eq!(ledger.live.load(Relaxed), STAGING_BYTES);
        let mut cleanup = if install {
            let OwnedExport::Cleanup { receipt, cleanup } = result.unwrap() else {
                panic!("installed export must return the cleanup obligation");
            };
            fs::remove_file(&out).unwrap();
            drop(receipt);
            cleanup
        } else {
            let Err(OwnedExportError::Cleanup {
                error: MediaError::Cancelled,
                cleanup,
            }) = result
            else {
                panic!("cancelled export must return the cleanup obligation");
            };
            assert!(!out.exists());
            *cleanup
        };
        assert!(cleanup.path().is_file());
        assert!(
            cleanup
                .to_string()
                .contains(&cleanup.path().display().to_string())
        );
        assert_eq!(ledger.live.load(Relaxed), STAGING_BYTES);
        cleanup.retry().unwrap();
        assert!(!cleanup.path().exists());
        assert_eq!(ledger.live.load(Relaxed), 0);
        assert_stage_clean(&fixture.dir);
    }
}

#[test]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
fn s5_owned_export_mix_cancellation_stops_between_mix_chunks() {
    use super::super::{MixCollect, MixObserver, mix_pass_with_checks};

    struct Observer<'a> {
        cancellation: &'a ExportCancellation,
        chunks: usize,
    }
    impl MixObserver for Observer<'_> {
        fn master(&mut self, samples: &[f32]) -> Result<(), MediaError> {
            assert!(!samples.is_empty());
            self.chunks += 1;
            self.cancellation.cancel();
            Ok(())
        }
    }

    let fixture = Fixture::new();
    let inputs = fixture.inputs();
    let settings = fixture.settings();
    let checks = ExportChecks::owned(&settings, &inputs, STAGING_BYTES);
    let mut observer = Observer {
        cancellation: &settings.cancellation,
        chunks: 0,
    };
    let result = mix_pass_with_checks(
        inputs.document(),
        TimeCode::ZERO..inputs.document().duration,
        &checks,
        MixCollect {
            stems: false,
            master: true,
        },
        &mut observer,
    );
    assert_eq!(observer.chunks, 1);
    assert_eq!(result.err(), Some(MediaError::Cancelled));
}

#[test]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
fn s5_owned_export_reserves_peak_generated_layers_before_rendering() {
    use kinewright_core::{AutomationCurve, Keyframe, KeyframeInterpolation, Rational, SolidColor};

    let mut fixture = Fixture::new();
    let document = Arc::get_mut(&mut fixture.document).unwrap();
    let title = document.tracks[2].clips[0].clone();
    for n in 0..7 {
        let mut clip = title.clone();
        let id = 100 + n;
        clip.id = ClipId(id);
        clip.content = ClipContent::Solid(SolidColor {
            r: 12,
            g: 34,
            b: 56,
        });
        if n >= 5 {
            let value = i64::from(n == 5);
            clip.enabled_curve = Some(Box::new(AutomationCurve {
                motion: None,
                keyframes: vec![
                    Keyframe {
                        at: TimeCode::ZERO,
                        value,
                        interpolation: KeyframeInterpolation::Linear,
                        tangent_in: 0,
                        tangent_out: 0,
                    },
                    Keyframe {
                        at: document.duration,
                        value: 1 - value,
                        interpolation: KeyframeInterpolation::Linear,
                        tangent_in: 0,
                        tangent_out: 0,
                    },
                ],
            }));
        }
        document.tracks.push(Track {
            id: TrackId(id),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![clip],
        });
    }
    let mut settings = fixture.settings();
    settings.fps = Rational::new(12, 1).unwrap();
    let baseline = working_bytes(&fixture.document, &settings, STAGING_BYTES);
    let generated_layers = 7_u32;
    let generated_bytes =
        8 * u64::from(RESOLUTION.0) * u64::from(RESOLUTION.1) * u64::from(generated_layers);
    let gpu = fallback_gpu().context();
    let out = fixture.dir.path("stage.mp4");
    let inputs = Arc::new(fixture.inputs());
    let (progress, events) = crossbeam_channel::unbounded();

    let reserve_small = move |bytes| {
        if bytes > baseline {
            Err("test quota".to_owned())
        } else {
            Ok(Arc::new(()) as LifetimeGuard)
        }
    };
    let result = export_owned_document(
        &inputs,
        OwnedExportTarget {
            reserve_working: &reserve_small,
            ..target(&out)
        },
        &settings,
        &progress,
        gpu.clone(),
    );
    assert!(matches!(
        result,
        Err(OwnedExportError::WorkingReservation { generated_layers: 7, bytes, reason })
            if bytes == baseline + generated_bytes && reason == "test quota"
    ));
    assert!(events.is_empty());
    assert!(!out.exists());
    assert_stage_clean(&fixture.dir);

    let reserve_enough = move |bytes| {
        assert_eq!(bytes, baseline + generated_bytes);
        Ok(Arc::new(()) as LifetimeGuard)
    };
    let receipt = export_owned_document(
        &inputs,
        OwnedExportTarget {
            reserve_working: &reserve_enough,
            ..target(&out)
        },
        &settings,
        &progress,
        gpu,
    )
    .unwrap();
    assert_eq!(crate::verify::presented_frame_count(&out).unwrap(), 9);
    fs::remove_file(out).unwrap();
    drop(receipt);
}

#[test]
#[allow(
    clippy::too_many_lines,
    reason = "Measures single-decoder budget and verifies certified two-layer fallback end to end"
)]
fn certified_offset_same_source_export_reuses_primary_decoder_under_tight_budget() {
    use kinewright_hash::Sha256;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct DropCharge {
        live: Arc<AtomicU64>,
        bytes: u64,
    }
    impl Drop for DropCharge {
        fn drop(&mut self) {
            self.live.fetch_sub(self.bytes, Ordering::AcqRel);
        }
    }

    fn hash(bytes: &[u8]) -> [u8; 32] {
        let mut h = Sha256::new();
        h.update(bytes);
        h.finalize()
    }

    let gpu = fallback_gpu().context();
    let dir = TempDirectory::new("s5-owned-offset-budget");
    let av = dir.path("av.mp4");
    generate_av(&av, "blue", "440");
    let bytes = fs::read(&av).unwrap();
    let chunks: Vec<_> = bytes.chunks(CHUNK_BYTES).map(hash).collect();
    let table = chunks.as_flattened().to_vec();

    // First measure the exact live cursor/decoder peak of a single-layer certified export.
    let live = Arc::new(AtomicU64::new(0));
    let peak = Arc::new(AtomicU64::new(0));
    let live_measure = Arc::clone(&live);
    let peak_measure = Arc::clone(&peak);
    let single_source = CertifiedSource::verify(
        File::open(&av).unwrap(),
        hash(&bytes),
        bytes.len() as u64,
        hash(&table),
        chunks.clone().into(),
        Arc::new(()),
        Arc::new(move |n| {
            let after = live_measure.fetch_add(n, Ordering::AcqRel) + n;
            peak_measure.fetch_max(after, Ordering::AcqRel);
            Ok(Arc::new(DropCharge {
                live: Arc::clone(&live_measure),
                bytes: n,
            }) as LifetimeGuard)
        }),
    )
    .unwrap()
    .with_selected_streams(Some(0), Some(1))
    .unwrap();

    let asset = probed(&av, 1);
    let mut single_doc = simple_document(asset, RESOLUTION);
    single_doc.tracks[0].clips[0].source_range = TimeCode(0)..TimeCode(14);
    single_doc.duration = TimeCode(14);
    single_doc.validate().unwrap();
    let fonts = crate::owned_io::ManifestFonts::bind([]);
    let single_inputs = Arc::new(
        PlaybackInputs::admit(
            Arc::new(single_doc.clone()),
            BTreeMap::from([(AssetId(1), single_source)]),
            Arc::new(LutLibrary::default()),
            Arc::new(()),
            fonts.clone(),
        )
        .unwrap(),
    );
    let settings = DeliveryProfile::SourceMaster.export_settings(
        &single_doc,
        DeliveryEncodeDepth::Eight,
        ExportCancellation::default(),
    );
    let (progress, _events) = crossbeam_channel::unbounded();
    let baseline_out = dir.path("single.mp4");
    let _baseline = export_owned_document(
        &single_inputs,
        target(&baseline_out),
        &settings,
        &progress,
        gpu.clone(),
    )
    .unwrap();
    let budget = peak.load(Ordering::Acquire);
    assert!(budget > 0);
    fs::remove_file(&baseline_out).unwrap();

    // Now export two overlapping layers of the same certified source at a 4-frame offset
    // capped at the single-decoder peak budget. Opening a second decoder slot must hit
    // capacity, fall back to slot 0, and complete the export cleanly.
    let capped_live = Arc::new(AtomicU64::new(0));
    let capacity_refusals = Arc::new(AtomicU64::new(0));
    let capped_live_cb = Arc::clone(&capped_live);
    let refusals_cb = Arc::clone(&capacity_refusals);
    let capped_source = CertifiedSource::verify(
        File::open(&av).unwrap(),
        hash(&bytes),
        bytes.len() as u64,
        hash(&table),
        chunks.into(),
        Arc::new(()),
        Arc::new(move |n| {
            let mut current = capped_live_cb.load(Ordering::Acquire);
            loop {
                let next = current.saturating_add(n);
                if next > budget {
                    refusals_cb.fetch_add(1, Ordering::AcqRel);
                    return Err(format!("budget {budget} exceeded by {next}"));
                }
                match capped_live_cb.compare_exchange_weak(
                    current,
                    next,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => {
                        return Ok(Arc::new(DropCharge {
                            live: Arc::clone(&capped_live_cb),
                            bytes: n,
                        }) as LifetimeGuard);
                    }
                    Err(actual) => current = actual,
                }
            }
        }),
    )
    .unwrap()
    .with_selected_streams(Some(0), Some(1))
    .unwrap();

    let mut offset_doc = single_doc;
    let mut upper = offset_doc.tracks[0].clips[0].clone();
    upper.id = ClipId(2);
    upper.source_range = TimeCode(4)..TimeCode(18);
    offset_doc.tracks.push(Track {
        id: TrackId(2),
        kind: TrackKind::Video,
        name: None,
        sync_lock: true,
        clips: vec![upper],
    });
    offset_doc.validate().unwrap();
    let offset_inputs = Arc::new(
        PlaybackInputs::admit(
            Arc::new(offset_doc),
            BTreeMap::from([(AssetId(1), capped_source)]),
            Arc::new(LutLibrary::default()),
            Arc::new(()),
            fonts,
        )
        .unwrap(),
    );
    let offset_out = dir.path("offset.mp4");
    let _offset = export_owned_document(
        &offset_inputs,
        target(&offset_out),
        &settings,
        &progress,
        gpu,
    )
    .expect("second decoder slot capacity refusal should fall back to slot 0");
    assert_eq!(
        crate::verify::presented_frame_count(&offset_out).unwrap(),
        14
    );
    assert_eq!(
        capacity_refusals.load(Ordering::Acquire),
        1,
        "extra slot should refuse once and cache single-slot fallback for remaining frames"
    );
    fs::remove_file(&offset_out).unwrap();
}

#[test]
#[allow(
    clippy::too_many_lines,
    reason = "Verifies S13: a late-entering primary decoder reclaims earlier optional slots"
)]
fn certified_late_entering_asset_releases_earlier_optional_slot_under_tight_budget() {
    use kinewright_hash::Sha256;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct DropCharge {
        live: Arc<AtomicU64>,
        bytes: u64,
    }
    impl Drop for DropCharge {
        fn drop(&mut self) {
            self.live.fetch_sub(self.bytes, Ordering::AcqRel);
        }
    }

    fn hash(bytes: &[u8]) -> [u8; 32] {
        let mut h = Sha256::new();
        h.update(bytes);
        h.finalize()
    }

    fn verify_with_budget(
        path: &Path,
        live: &Arc<AtomicU64>,
        peak: Option<&Arc<AtomicU64>>,
        cap: Option<(u64, &Arc<AtomicU64>)>,
    ) -> CertifiedSource {
        let bytes = fs::read(path).unwrap();
        let chunks: Vec<_> = bytes.chunks(CHUNK_BYTES).map(hash).collect();
        let table = chunks.as_flattened().to_vec();
        let live_cb = Arc::clone(live);
        let peak_cb = peak.map(Arc::clone);
        let cap_cb = cap.map(|(limit, refusals)| (limit, Arc::clone(refusals)));
        CertifiedSource::verify(
            File::open(path).unwrap(),
            hash(&bytes),
            bytes.len() as u64,
            hash(&table),
            chunks.into(),
            Arc::new(()),
            Arc::new(move |n| {
                let mut current = live_cb.load(Ordering::Acquire);
                loop {
                    let next = current.saturating_add(n);
                    if let Some((limit, refusals)) = &cap_cb
                        && next > *limit
                    {
                        refusals.fetch_add(1, Ordering::AcqRel);
                        return Err(format!("budget {limit} exceeded by {next}"));
                    }
                    match live_cb.compare_exchange_weak(
                        current,
                        next,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    ) {
                        Ok(_) => {
                            if let Some(peak) = &peak_cb {
                                peak.fetch_max(next, Ordering::AcqRel);
                            }
                            return Ok(Arc::new(DropCharge {
                                live: Arc::clone(&live_cb),
                                bytes: n,
                            }) as LifetimeGuard);
                        }
                        Err(actual) => current = actual,
                    }
                }
            }),
        )
        .unwrap()
        .with_selected_streams(Some(0), Some(1))
        .unwrap()
    }

    let gpu = fallback_gpu().context();
    let dir = TempDirectory::new("s13-owned-late-asset-budget");
    let av_a = dir.path("a.mp4");
    let av_b = dir.path("b.mp4");
    generate_av(&av_a, "blue", "440");
    generate_av(&av_b, "green", "660");

    // Measure single-decoder peak so a 2-decoder cap allows A0+A1 on frames 0..6,
    // then forces B0 at frame 6 to reclaim A1 and continue in single-slot mode.
    let measure_live = Arc::new(AtomicU64::new(0));
    let measure_peak = Arc::new(AtomicU64::new(0));
    let single_source = verify_with_budget(&av_a, &measure_live, Some(&measure_peak), None);
    let asset_a = probed(&av_a, 1);
    let asset_b = probed(&av_b, 2);
    let mut single_doc = simple_document(asset_a.clone(), RESOLUTION);
    single_doc.tracks[0].clips[0].source_range = TimeCode(0)..TimeCode(14);
    single_doc.duration = TimeCode(14);
    single_doc.validate().unwrap();
    let fonts = crate::owned_io::ManifestFonts::bind([]);
    let single_inputs = Arc::new(
        PlaybackInputs::admit(
            Arc::new(single_doc.clone()),
            BTreeMap::from([(AssetId(1), single_source)]),
            Arc::new(LutLibrary::default()),
            Arc::new(()),
            fonts.clone(),
        )
        .unwrap(),
    );
    let settings = DeliveryProfile::SourceMaster.export_settings(
        &single_doc,
        DeliveryEncodeDepth::Eight,
        ExportCancellation::default(),
    );
    let (progress, _events) = crossbeam_channel::unbounded();
    let baseline_out = dir.path("single.mp4");
    let _baseline = export_owned_document(
        &single_inputs,
        target(&baseline_out),
        &settings,
        &progress,
        gpu.clone(),
    )
    .unwrap();
    let two_decoder_budget = measure_peak.load(Ordering::Acquire).saturating_mul(2);
    assert!(two_decoder_budget > 0);
    fs::remove_file(&baseline_out).unwrap();

    // Shared budget across A and B: enough for 2 decoders (A0+A1 or A0+B0), not 3 (A0+A1+B0).
    let shared_live = Arc::new(AtomicU64::new(0));
    let refusals = Arc::new(AtomicU64::new(0));
    let source_a = verify_with_budget(
        &av_a,
        &shared_live,
        None,
        Some((two_decoder_budget, &refusals)),
    );
    let source_b = verify_with_budget(
        &av_b,
        &shared_live,
        None,
        Some((two_decoder_budget, &refusals)),
    );

    let mut doc = single_doc;
    doc.media_pool.push(asset_b);
    let mut upper_a = doc.tracks[0].clips[0].clone();
    upper_a.id = ClipId(2);
    upper_a.source_range = TimeCode(4)..TimeCode(18);
    let mut late_b = doc.tracks[0].clips[0].clone();
    late_b.id = ClipId(3);
    late_b.asset = AssetId(2);
    late_b.timeline_start = TimeCode(6);
    late_b.source_range = TimeCode(0)..TimeCode(8);
    doc.tracks.push(Track {
        id: TrackId(2),
        kind: TrackKind::Video,
        name: None,
        sync_lock: true,
        clips: vec![upper_a],
    });
    doc.tracks.push(Track {
        id: TrackId(3),
        kind: TrackKind::Video,
        name: None,
        sync_lock: true,
        clips: vec![late_b],
    });
    doc.validate().unwrap();
    let inputs = Arc::new(
        PlaybackInputs::admit(
            Arc::new(doc),
            BTreeMap::from([(AssetId(1), source_a), (AssetId(2), source_b)]),
            Arc::new(LutLibrary::default()),
            Arc::new(()),
            fonts,
        )
        .unwrap(),
    );
    let out = dir.path("late_b.mp4");
    let _export = export_owned_document(&inputs, target(&out), &settings, &progress, gpu)
        .expect("primary open for late asset B should reclaim optional slot A1 and succeed");
    assert_eq!(crate::verify::presented_frame_count(&out).unwrap(), 14);
    assert_eq!(
        refusals.load(Ordering::Acquire),
        1,
        "B0 should refuse once against A1, evict A1, and succeed on retry"
    );
    fs::remove_file(&out).unwrap();
}

/// Some demuxers take a source that is away for a moment for the end of the
/// file, and the rest of the clip would be delivered silent.
#[test]
fn an_interrupted_export_is_never_padded_with_silence() {
    use crate::audio::interruption_tests::{Lease, counted, interrupt_everywhere, tone};

    for (file, step) in [(tone("mkv"), 3), (tone("wav"), 11)] {
        let lease = Lease::default();
        let source = lease.source(file.path());
        counted(file.path(), &source);
        let mut document =
            crate::test_support::single_clip_document(probe_path(file.path(), AssetId(1)).unwrap());
        let second = i64::from(document.fps.numerator() / document.fps.denominator());
        document.duration = TimeCode(2 * second);
        document.tracks[0].kind = TrackKind::Audio;
        document.tracks[0].clips[0].source_range = TimeCode(2 * second)..TimeCode(4 * second);
        document.validate().unwrap();
        let settings = DeliveryProfile::SourceMaster.export_settings(
            &document,
            DeliveryEncodeDepth::Eight,
            ExportCancellation::default(),
        );
        let inputs = PlaybackInputs::admit(
            Arc::new(document),
            BTreeMap::from([(AssetId(1), source)]),
            Arc::new(LutLibrary::default()),
            Arc::new(()),
            crate::owned_io::ManifestFonts::bind([]),
        )
        .unwrap();
        let wrong = interrupt_everywhere(&lease, step, || {
            super::super::mix_pass_with_checks(
                inputs.document(),
                TimeCode::ZERO..inputs.document().duration,
                &ExportChecks::owned(&settings, &inputs, STAGING_BYTES),
                super::super::MixCollect {
                    stems: false,
                    master: true,
                },
                &mut super::super::NoObserver,
            )
            .map(|mix| mix.master)
        });
        let kind = file.path().extension().unwrap();
        assert!(wrong.is_empty(), "{kind:?} interrupted after {wrong:#?}");
    }
}

fn aac_packets(path: &Path) -> Vec<Vec<u8>> {
    use ffmpeg_next as ffmpeg;
    let mut input = ffmpeg::format::input(path).unwrap();
    let index = input
        .streams()
        .best(ffmpeg::media::Type::Audio)
        .unwrap()
        .index();
    let packets: Vec<_> = input
        .packets()
        .filter(|(stream, _)| stream.index() == index)
        .map(|(_, packet)| packet.data().unwrap().to_vec())
        .collect();
    assert!(!packets.is_empty());
    packets
}

#[test]
fn cc8_s4_owned_hlg_retains_audio_and_matches_ordinary() {
    let mut fixture = Fixture::new();
    let legacy = Arc::clone(&fixture.document);
    let doc = Arc::make_mut(&mut fixture.document);
    doc.color_context = kinewright_core::ColorContext::hdr_rec2020();
    let still = &mut doc.media_pool[1].color_description;
    still.matrix = kinewright_core::ColorMatrix::Rgb;
    still.transfer = kinewright_core::ColorTransfer::Srgb;
    let gpu = fallback_gpu().context();
    let out = fixture.dir.path("ordinary.mp4");
    let baseline = fixture.dir.path("baseline.mp4");
    let mut audio = Vec::new();
    for normalize in [false, true] {
        let mut settings = fixture.settings();
        if !normalize {
            settings.loudness_normalization = None;
        }
        let control = ordinary(&legacy, &fixture.library, &settings, &baseline, &gpu);
        settings.delivery_color = kinewright_core::ColorDescription::youtube_hlg();
        let report = ordinary(&fixture.document, &fixture.library, &settings, &out, &gpu);
        assert_eq!(report.audio, control.audio);
        assert_eq!(report.audio.is_some(), normalize);
        let packets = aac_packets(&out);
        assert_eq!(packets, aac_packets(&baseline));
        audio.push(packets);
        let probe = probe_path(&out, AssetId(90)).unwrap();
        assert_eq!(
            probe.color_description.transfer,
            kinewright_core::ColorTransfer::AribStdB67
        );
        let pinned = fixture.dir.path(&format!("pinned-{normalize}.mp4"));
        let (progress, _) = crossbeam_channel::bounded(0);
        let inputs = Arc::new(fixture.inputs());
        let OwnedExport::Clean(receipt) =
            export_owned_document(&inputs, target(&pinned), &settings, &progress, gpu.clone())
                .unwrap()
        else {
            panic!("expected clean staging")
        };
        assert_eq!(receipt.report.audio, report.audio);
        let ordinary_light = report.programme_light.unwrap();
        let pinned_light = receipt.report.programme_light.unwrap();
        assert!(
            crate::legacy_programme_light_matches(&ordinary_light, &fixture.document, &settings)
                .unwrap()
        );
        assert!(pinned_light.is_complete_for(
            &fixture.document,
            &settings,
            Some(inputs.programme_light_source_digest())
        ));
        assert!(!pinned_light.is_complete_for(&fixture.document, &settings, None));
        assert_ne!(
            ordinary_light.binding.content_sha256,
            pinned_light.binding.content_sha256
        );
        assert_eq!(
            ordinary_light.max_cll_nits.to_bits(),
            pinned_light.max_cll_nits.to_bits()
        );
        assert_eq!(fs::read(&out).unwrap(), fs::read(pinned).unwrap());
    }
    assert_ne!(audio[0], audio[1]);
}

#[test]
fn particle_cut_matches_uncut_movie_and_keeps_the_same_audio_in_studio() {
    let mut fixture = Fixture::new();
    let gpu = fallback_gpu().context();
    let settings = fixture.settings();
    let plate = fixture.dir.path("plate.mp4");
    let flat = fixture.dir.path("particles.mp4");
    let split = fixture.dir.path("studio.mp4");
    ordinary(&fixture.document, &fixture.library, &settings, &plate, &gpu);

    let doc = Arc::make_mut(&mut fixture.document);
    let track = TrackId(4);
    Operation::AddTrack {
        track: Track {
            id: track,
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: Vec::new(),
        },
    }
    .apply(doc)
    .unwrap();
    Operation::AddParticleClip {
        track,
        timeline_start: TimeCode(2),
        duration: TimeCode(14),
        preset: kinewright_core::ParticlePreset::Confetti,
        effects: vec![],
    }
    .apply(doc)
    .unwrap();
    let field = &mut doc.tracks.last_mut().unwrap().clips[0];
    let clip = field.id;
    field.effects[0]
        .parameters
        .insert("size_basis_points".into(), ParamValue::Integer(400));
    doc.validate().unwrap();
    ordinary(doc, &fixture.library, &settings, &flat, &gpu);

    Operation::SplitClip {
        clip,
        at: TimeCode(9),
    }
    .apply(doc)
    .unwrap();
    doc.validate().unwrap();
    let (progress, _) = crossbeam_channel::bounded(0);
    let inputs = Arc::new(fixture.inputs());
    let OwnedExport::Clean(_receipt) =
        export_owned_document(&inputs, target(&split), &settings, &progress, gpu).unwrap()
    else {
        panic!("expected a completed Studio export")
    };
    let actual = decoded(&fixture, &split);
    let reference = decoded(&fixture, &flat);
    let control = decoded(&fixture, &plate);
    assert!(reference.pictures != control.pictures, "missing emitter");
    assert!(
        actual.pictures == reference.pictures,
        "the split changed an encoded frame"
    );
    assert_eq!(aac_packets(&split), aac_packets(&plate));
}

#[test]
fn sample_split_retains_aac_across_sdr_and_owned_hlg_delivery() {
    let mut fixture = Fixture::new();
    let gpu = fallback_gpu().context();
    let mut settings = fixture.settings();
    settings.loudness_normalization = None;
    let ordinary_audio = |doc: &Document, name: &str| {
        let path = fixture.dir.path(name);
        ordinary(doc, &fixture.library, &settings, &path, &gpu);
        aac_packets(&path)
    };

    let mut doc = (*fixture.document).clone();
    let track = TrackId(4);
    doc.tracks.push(Track {
        id: track,
        kind: TrackKind::Audio,
        name: None,
        sync_lock: true,
        clips: Vec::new(),
    });
    let cue = |at| Operation::AddSampleAudio {
        track,
        asset: AssetId(1),
        at,
        source: 37..24_037,
        decoded_frames: 36_000,
    };
    let mut shifted = doc.clone();
    cue(3204).apply(&mut shifted).unwrap();
    cue(3203).apply(&mut doc).unwrap();
    let reference = ordinary_audio(&doc, "unsplit.mp4");
    let moved = ordinary_audio(&shifted, "one-sample-late.mp4");
    assert!(moved != reference, "one sample must change the encoded mix");

    Operation::EditSampleAudio {
        clip: last_track_clip_ids(&doc)[0],
        edit: kinewright_core::AudioEdit::Split { at: 8008 },
    }
    .apply(&mut doc)
    .unwrap();
    let pieces: Vec<_> = doc
        .tracks
        .last()
        .unwrap()
        .clips
        .iter()
        .map(|clip| {
            let audio = clip.sample_audio().unwrap();
            (audio.at, audio.source.clone())
        })
        .collect();
    assert_eq!(pieces, [(3203, 37..4842), (8008, 4842..24_037)]);
    doc.color_context = kinewright_core::ColorContext::hdr_rec2020();
    let still = &mut doc.media_pool[1].color_description;
    still.matrix = kinewright_core::ColorMatrix::Rgb;
    still.transfer = kinewright_core::ColorTransfer::Srgb;
    fixture.document = Arc::new(doc);
    settings.delivery_color = kinewright_core::ColorDescription::youtube_hlg();
    let out = fixture.dir.path("split.mp4");
    let (progress, _) = crossbeam_channel::bounded(0);
    let inputs = Arc::new(fixture.inputs());
    let OwnedExport::Clean(_) =
        export_owned_document(&inputs, target(&out), &settings, &progress, gpu).unwrap()
    else {
        panic!("expected a clean owned export")
    };
    assert_eq!(
        probe_path(&out, AssetId(90))
            .unwrap()
            .color_description
            .transfer,
        kinewright_core::ColorTransfer::AribStdB67
    );
    assert!(
        aac_packets(&out) == reference,
        "the split changed the encoded mix"
    );
}

fn last_track_clip_ids(timeline: &Document) -> Vec<ClipId> {
    timeline
        .tracks
        .last()
        .unwrap()
        .clips
        .iter()
        .map(|clip| clip.id)
        .collect()
}

fn budget_gain() -> kinewright_core::AudioEdit {
    kinewright_core::AudioEdit::Shape {
        fade_in: 0,
        fade_out: 0,
        gain: (0..1024)
            .map(|at| kinewright_core::SampleGain { at, tenth_db: -20 })
            .collect(),
    }
}

const GAIN_BYTES: u64 = 1024 * size_of::<(u64, f32)>() as u64;

#[test]
fn sample_review_budget_reserves_gain_anchors_for_each_sound_in_a_shot() {
    check_sample_reservation(&[budget_gain()], GAIN_BYTES);
}

#[test]
fn spectral_review_budget_reserves_synthesis_only_for_active_repairs() {
    use kinewright_core::{AudioEdit, SpectralCorrection};
    // Both projects pay for dry input. The repair replaces that reservation.
    const REPAIR_BYTES: u64 = (1024 - 384) * 1024;
    let correction = |enabled, reduction| AudioEdit::SpectralRepair {
        repair: Some(SpectralCorrection {
            frames: 0..9000,
            band_hz: 2900..3100,
            attenuation_tenth_db: reduction,
            enabled,
        }),
    };
    let active = correction(true, 300);
    check_sample_reservation(std::slice::from_ref(&active), REPAIR_BYTES);
    check_sample_reservation(&[budget_gain(), active.clone()], REPAIR_BYTES + GAIN_BYTES);
    check_sample_reservation(&[correction(false, 300)], 0);
    check_sample_reservation(&[correction(true, 0)], 0);
    for source_start in [8999, 9000] {
        check_sample_reservation(
            &[active.clone(), AudioEdit::Slip { source_start }],
            if source_start == 8999 {
                REPAIR_BYTES
            } else {
                0
            },
        );
    }
}

fn check_sample_reservation(edits: &[kinewright_core::AudioEdit], bytes: u64) {
    const CURSOR: u64 = 384 * 1024;
    let fixture = Fixture::new();
    let settings = fixture.settings();
    let mut doc = (*fixture.document).clone();
    let track = TrackId(4);
    doc.tracks.push(Track {
        id: track,
        kind: TrackKind::Audio,
        name: None,
        sync_lock: true,
        clips: Vec::new(),
    });
    for at in [0, 12000] {
        Operation::AddSampleAudio {
            track,
            asset: AssetId(1),
            at,
            source: 0..12000,
            decoded_frames: 36000,
        }
        .apply(&mut doc)
        .unwrap();
    }
    let mut reference = doc.clone();
    let ids = last_track_clip_ids(&doc);
    for &clip in &ids {
        for edit in edits {
            let operation = Operation::EditSampleAudio {
                clip,
                edit: edit.clone(),
            };
            operation.apply(&mut doc).unwrap();
            if matches!(edit, kinewright_core::AudioEdit::Slip { .. }) {
                operation.apply(&mut reference).unwrap();
            }
        }
    }
    let difference = |doc: &Document, reference: &Document| {
        working_bytes(doc, &settings, STAGING_BYTES)
            - working_bytes(reference, &settings, STAGING_BYTES)
    };
    let dry_bytes = |project: &Document| {
        sample_processing_bytes(project.timeline(), false, &mut HashMap::new())
    };
    assert_eq!(
        dry_bytes(&reference),
        CURSOR,
        "direct cursors are sequential"
    );
    let flat = difference(&doc, &reference);
    for timeline in [&mut doc, &mut reference] {
        Operation::MakeComposite {
            composite: CompositeId(1),
            name: "Sound".into(),
            clips: ids.clone(),
        }
        .apply(timeline)
        .unwrap();
        timeline.validate().unwrap();
    }
    assert_eq!(flat, bytes, "root sounds mix one at a time");
    assert_eq!(difference(&doc, &reference), 2 * bytes);
    assert_eq!(dry_bytes(&reference), 2 * CURSOR);

    for timeline in [&mut doc, &mut reference] {
        let placed = &timeline.tracks.last().unwrap().clips[0];
        Operation::AddCompositeClip {
            track,
            composite: CompositeId(1),
            at: TimeCode(32),
            source: placed.source_range.clone(),
        }
        .apply(timeline)
        .unwrap();
        let clips = last_track_clip_ids(timeline);
        Operation::MakeComposite {
            composite: CompositeId(2),
            name: "Repeated".into(),
            clips,
        }
        .apply(timeline)
        .unwrap();
        timeline.validate().unwrap();
    }
    assert_eq!(difference(&doc, &reference), 4 * bytes);
    assert_eq!(dry_bytes(&reference), 4 * CURSOR);
    for timeline in [&mut doc, &mut reference] {
        Operation::SetClipEnabled {
            clip: timeline.tracks.last().unwrap().clips[0].id,
            enabled: false,
        }
        .apply(timeline)
        .unwrap();
        timeline.validate().unwrap();
    }
    assert_eq!(difference(&doc, &reference), 0);
    assert_eq!(dry_bytes(&reference), 0);
}
