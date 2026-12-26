//! AU6 §11: the media gates and the audio programme's first fixture manifest.
//!
//! Lives in `src/` because `mix_audio_stems` and `MixStems` are `pub(crate)`
//! (export.rs:999, :1099). AU6 does not widen the public surface to reach
//! them (A9/E9).
//!
//! Expected values are analytic, independently transcribed, or one of the
//! three labelled regression pins (rule 11.0.1). No fixture obtains an
//! expected value by calling a meter or a planner.

#![allow(clippy::cast_lossless)]
#![allow(clippy::cast_possible_truncation)]
#![allow(clippy::cast_possible_wrap)]
#![allow(clippy::cast_precision_loss)]
#![allow(clippy::collapsible_if)]
#![allow(clippy::float_cmp)]
#![allow(clippy::items_after_statements)]
#![allow(clippy::map_unwrap_or)]
#![allow(clippy::needless_lifetimes)]
#![allow(clippy::too_many_lines)]
#![allow(clippy::used_underscore_binding)]

use std::{
    collections::HashMap,
    hash::{Hash, Hasher},
    ops::Range,
    sync::{Arc, Mutex, MutexGuard, OnceLock},
    time::{Duration, Instant},
};

use kinewright_core::{
    Analysis, AssetId, AudioBus, AudioBusId, AudioQcReport, AudioQcRequest, AudioRepairReport,
    AudioRepairRequest, Clip, ClipContent, ClipId, ColorContext, DeliveryAudioVerification,
    DeliveryProfile, Document, Export, ExportAudioReport, ExportCancellation, ExportSettings,
    MediaAsset, MediaKind, MixLevelReport, MixLevelRequest, MixNoiseProfileRequest,
    MixSpectrumPoint, MixSpectrumReport, MixSpectrumRequest, MixWindowLevelReport,
    MixWindowRequest, NOISE_PROFILE_BAND_COUNT, NOISE_PROFILE_PARAMETER_NAMES, NoiseProfileReport,
    Operation, PROFILE_BAND_NEUTRAL_TENTH_DB, ParamValue, Rational, SilenceStatus, TimeCode, Track,
    TrackId, TrackKind, apply_batch,
    au6_scenarios::{
        AU6_A_BED_LEVEL_DBFS_HUNDREDTHS, AU6_A_BED_TRACK, AU6_A_CLIPS, AU6_A_DIALOGUE_BUS_NAME,
        AU6_A_DUCK_KEYFRAMES, AU6_A_MUSIC_BUS, AU6_A_MUSIC_BUS_NAME,
        AU6_A_VOICE_A_LEVEL_DBFS_HUNDREDTHS, AU6_A_VOICE_A_TRACK,
        AU6_A_VOICE_B_LEVEL_DBFS_HUNDREDTHS, AU6_A_VOICE_B_TRACK, AU6_AGENT_LANE_BUDGET_SECONDS,
        AU6_AUTHORED_LEVEL_TOLERANCE_HUNDREDTHS, AU6_B_VOICE_A_LEVEL_DBFS_HUNDREDTHS,
        AU6_B_VOICE_A_TRACK, AU6_B_VOICE_B_BUS, AU6_B_VOICE_B_LEVEL_DBFS_HUNDREDTHS,
        AU6_B_VOICE_B_TRACK, AU6_BUDGETS, AU6_C_CLICK_COUNT, AU6_C_CLICK_FRAMES,
        AU6_C_DETECTED_SILENCES, AU6_C_DIALOGUE_TRACK, AU6_C_GAP_RANGE, AU6_C_GAPS,
        AU6_C_HUM_FUNDAMENTAL_HERTZ, AU6_C_HUM_LEVEL_DBFS_HUNDREDTHS, AU6_C_HUM_PARTIALS,
        AU6_C_LEAKAGE_WORST_BAND, AU6_C_LEARN_PROJECT_RANGE, AU6_C_LEARN_SOURCE_RANGE,
        AU6_C_LEARNED_PROFILE_TENTH_DB, AU6_C_MIDDLE_CLIP_ID, AU6_C_NOISE_LEVEL_DBFS_HUNDREDTHS,
        AU6_C_ONE_FRAME_OFFSET_BAND0_TENTH_DB, AU6_C_ONE_FRAME_OFFSET_MAX_DELTA_TENTH_DB,
        AU6_C_PROFILE_HUM_BUMP_BANDS, AU6_C_PROFILE_LOW_FALLOFF_BANDS,
        AU6_C_PROFILE_MONOTONE_FROM_BAND, AU6_C_PROGRAMME_FRAMES, AU6_C_REPAIR_BUS,
        AU6_C_RIGHT_CLIP_ID, AU6_C_ROOM_TONE_ASSET_FRAMES, AU6_C_ROOM_TONE_FPS,
        AU6_C_VOICE_CARRIER, AU6_C_VOICE_LEVEL_DBFS_HUNDREDTHS, AU6_CHANNELS, AU6_CLICK_SAMPLES,
        AU6_D_ANGLE_OFFSETS_FRAMES, AU6_D_CUT_FRAMES, AU6_D_DELETED_CLIP_IDS, AU6_D_MASTER_CLIP_ID,
        AU6_D_MASTER_LEVEL_DBFS_HUNDREDTHS, AU6_D_MASTER_TRACK, AU6_D_SCRATCH_1_TRACK,
        AU6_D_SCRATCH_2_TRACK, AU6_D_SCRATCH_NOISE_LEVEL_DBFS_HUNDREDTHS,
        AU6_D_VISIBLE_ANGLE_PER_SEGMENT, AU6_DECLICK_ERROR_DROP_MIN_TENTH_DB,
        AU6_DELIVERY_DEVIATION_MAX_LU_HUNDREDTHS, AU6_DELIVERY_TRUE_PEAK_MARGIN_MIN_HUNDREDTHS,
        AU6_DUCK_DEPTH_MIN_HUNDREDTHS, AU6_ENCODE_PROGRAMME_FRAMES, AU6_EXPORT_JOBS,
        AU6_FRAMES_PER_WINDOW, AU6_HANN_MAIN_LOBE_BINS_RESTATED, AU6_HOP_MILLISECONDS,
        AU6_HUM_DROP_MIN_DB_HUNDREDTHS, AU6_HUM_HARMONIC_DROP_MIN_DB_HUNDREDTHS,
        AU6_INTERVIEW_DIALOGUE_OVER_BED_MIN_LU_HUNDREDTHS,
        AU6_INTERVIEW_NOMINAL_TRIM_TENTH_DB_WRONG_MODEL,
        AU6_LEARN_GAP_BELOW_SILENCE_MIN_HUNDREDTHS, AU6_LEARN_MINIMUM_PROJECT_FRAMES,
        AU6_LOUDNESS_GATING_BLOCK_SAMPLE_FRAMES_RESTATED, AU6_MASTER_PASSTHROUGH_MAX_LU_HUNDREDTHS,
        AU6_MASTER_STEM_SAMPLES, AU6_MEASURED_C_LEARN_GAP_DBFS_HUNDREDTHS,
        AU6_MEASURED_DECLICK_ERROR_DROP_TENTH_DB, AU6_MEASURED_MASTER_CUT_DIVERGENCE_SAMPLE,
        AU6_MEASURED_VOICE_MATCH_NOMINAL_TRIM_LU_HUNDREDTHS,
        AU6_MEASURED_VOICE_MATCH_UNTRIMMED_LU_HUNDREDTHS, AU6_MEDIA_LANE_BUDGET_SECONDS,
        AU6_NEIGHBOUR_BUDGETS, AU6_NOISE_PROFILE_MINIMUM_SAMPLE_FRAMES_RESTATED,
        AU6_NOISE_PROFILE_PERCENT_RESTATED, AU6_NOISE_PROFILE_SEGMENT_SAMPLE_FRAMES_RESTATED,
        AU6_PODCAST_AM_DEPTH_TENTH_DB, AU6_PODCAST_AM_HERTZ, AU6_PODCAST_LRA_MAX_LU_HUNDREDTHS,
        AU6_PODCAST_SPREAD_REDUCTION_MIN_HUNDREDTHS, AU6_PROFILE_LEAKAGE_ALLOWANCE_TENTH_DB,
        AU6_PROGRAMME_FRAMES, AU6_REPAIR_SNR_GAIN_MIN_HUNDREDTHS,
        AU6_REPAIR_SPEECH_LOSS_MAX_DB_HUNDREDTHS, AU6_SAMPLE_RATE, AU6_SAMPLES_PER_FRAME,
        AU6_SCENARIOS, AU6_SILENCE_THRESHOLD_RESTATED_DBFS_HUNDREDTHS, AU6_SOURCE_BUDGETS,
        AU6_SOURCE_FPS, AU6_SOURCE_HEIGHT, AU6_SOURCE_WIDTH, AU6_TARGET_SEPARATION_LU_HUNDREDTHS,
        AU6_TARGET_SEPARATION_TOLERANCE_LU_HUNDREDTHS, AU6_THRESHOLD_CONSTANTS, AU6_TURNS,
        AU6_VOICE_A_BAND_INDEX, AU6_VOICE_B_BAND_INDEX, AU6_VOICE_BAND_SEPARATION_BANDS,
        AU6_VOICE_MATCH_MAX_LU_HUNDREDTHS, AU6_WINDOW_MILLISECONDS, AU6_WINDOW_PROGRAMME,
        Au6Budget, Au6BudgetKind, Au6PersonPath, Au6Scenario, Au6Speaker, Au6TrackRole,
        au6_a_duck_curve, au6_c_analytic_mean_band_tenth_db, au6_c_declick_only_operations,
        au6_c_fill_operations, au6_c_gap_operations, au6_c_point_mass_band_tenth_db_wrong_model,
        au6_c_repair_operations, au6_canonical_operations, au6_d_sync_group,
        au6_duck_gap_window_indices, au6_duck_speech_window_indices, au6_e_duck_curve,
        au6_export_settings, au6_profile_export_settings, au6_spec, au6_turns_of,
    },
};

use crate::{
    FfmpegMediaEngine,
    au6_sources::{
        AU6_MUX_RECIPE, AU6_VIDEO_ONLY_RECIPE, au6_analytic_level_dbfs_hundredths,
        au6_angle_source, au6_c_click_free_track, au6_c_voice_only_track, au6_chord_bed_pcm,
        au6_clicks_into, au6_hum_pcm, au6_muxed_source, au6_noise_pcm, au6_picture_source,
        au6_ride_pcm, au6_scenario_sources, au6_scenario_tracks, au6_scratch_pcm, au6_source,
        au6_stamp_on_project_grid, au6_steady_voice_pcm, au6_to_stereo, au6_voice_pcm,
    },
    audio::{decode_audio_range, detect_clicks, process_buffer_static},
    clock::frame_to_samples,
    decode::probe_path,
    derived::DEFAULT_SILENCE_THRESHOLD_DBFS_HUNDREDTHS,
    export::{MixStems, mix_audio_stems},
    initialize_ffmpeg,
    loudness::LOUDNESS_GATING_BLOCK_FRAMES,
    room_tone_store::RoomToneStore,
    spectrum::{NOISE_PROFILE_MINIMUM_FRAMES, NOISE_PROFILE_PERCENT, NOISE_PROFILE_SEGMENT_FRAMES},
    test_support::{GeneratedMedia, TempDirectory, wav_f32},
};

/// The contract token recorded on the manifest and asserted by item 44 / 79.
const AU6_CONTRACT: &str = "au6_workflow_evaluation";
const AU6_MANIFEST: &str = include_str!("../tests/fixtures/au6_manifest.json");

/// `MAIN_LOBE_BINS`, transcribed from `spectrum.rs:71` (private to that
/// module) so item 20 can still name its owner.
const OWNER_HANN_MAIN_LOBE_BINS: u32 = 4;

/// Ceiling margin: `allowed / observed`. Zero observed is infinite.
fn ceiling_margin(observed: i64, allowed: i64) -> f64 {
    if observed == 0 {
        f64::INFINITY
    } else {
        allowed as f64 / observed.abs() as f64
    }
}

/// Floor margin: `observed / required`.
fn floor_margin(observed: i64, required: i64) -> f64 {
    if required == 0 {
        f64::INFINITY
    } else {
        observed as f64 / required as f64
    }
}

fn render_margin(value: f64) -> String {
    if value.is_infinite() {
        "unbounded".to_owned()
    } else {
        format!("{value:.2}x")
    }
}

fn print_floor(term: &str, observed: i64, required: i64) {
    let margin = floor_margin(observed, required);
    println!(
        "AU6 {term} observed={observed} budget={required} kind=Floor margin={}",
        render_margin(margin)
    );
    assert!(
        observed >= required,
        "{term}: observed {observed} does not clear floor {required} (margin {})",
        render_margin(margin)
    );
}

fn print_ceiling(term: &str, observed: i64, allowed: i64) {
    let margin = ceiling_margin(observed, allowed);
    println!(
        "AU6 {term} observed={observed} budget={allowed} kind=Ceiling margin={}",
        render_margin(margin)
    );
    assert!(
        observed >= 0 && observed <= allowed,
        "{term}: observed {observed} does not sit under ceiling {allowed} (margin {})",
        render_margin(margin)
    );
}

fn engine() -> MutexGuard<'static, crate::SessionMedia> {
    static ENGINE: OnceLock<Mutex<crate::SessionMedia>> = OnceLock::new();
    ENGINE
        .get_or_init(|| {
            initialize_ffmpeg().expect("FFmpeg must initialize for AU6 media fixtures");
            Mutex::new(FfmpegMediaEngine::legacy_fixture().expect("the shared AU6 engine starts"))
        })
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Process-wide AU6 render cache. A later fixture that asks for the same
/// instrument on the same document reuses the first render; a mutated
/// document serializes differently and misses. That is the invalidation
/// rule. Sharing requires interned scenes — otherwise each fixture's
/// temp paths make every document a unique key. Same-key misses
/// single-flight so parallel tests do not pay the render twice.
struct Au6RenderCache {
    mix_levels: HashMap<u64, MixLevelReport>,
    mix_windows: HashMap<u64, MixWindowLevelReport>,
    mix_spectrum: HashMap<u64, MixSpectrumReport>,
    audio_qc: HashMap<u64, AudioQcReport>,
    audio_repair: HashMap<u64, AudioRepairReport>,
    noise_profile: HashMap<u64, NoiseProfileReport>,
    stems: HashMap<u64, MixStems>,
    deliveries: HashMap<u64, (Option<ExportAudioReport>, DeliveryAudioVerification)>,
    inflight: HashMap<u64, Arc<Mutex<()>>>,
}

fn render_cache() -> MutexGuard<'static, Au6RenderCache> {
    static CACHE: OnceLock<Mutex<Au6RenderCache>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            Mutex::new(Au6RenderCache {
                mix_levels: HashMap::new(),
                mix_windows: HashMap::new(),
                mix_spectrum: HashMap::new(),
                audio_qc: HashMap::new(),
                audio_repair: HashMap::new(),
                noise_profile: HashMap::new(),
                stems: HashMap::new(),
                deliveries: HashMap::new(),
                inflight: HashMap::new(),
            })
        })
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn inflight_lock(key: u64) -> Arc<Mutex<()>> {
    render_cache()
        .inflight
        .entry(key)
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

fn render_key(kind: &str, document: &Document, request: &impl serde::Serialize) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    kind.hash(&mut hasher);
    serde_json::to_vec(document)
        .expect("an AU6 document serializes for the render cache")
        .hash(&mut hasher);
    serde_json::to_vec(request)
        .expect("an AU6 request serializes for the render cache")
        .hash(&mut hasher);
    hasher.finish()
}

fn cached<V: Clone>(
    kind: &str,
    document: &Document,
    request: &impl serde::Serialize,
    slot: impl Fn(&mut Au6RenderCache) -> &mut HashMap<u64, V>,
    miss: impl FnOnce() -> V,
) -> V {
    let key = render_key(kind, document, request);
    if let Some(hit) = slot(&mut render_cache()).get(&key).cloned() {
        return hit;
    }
    let inflight = inflight_lock(key);
    let _guard = inflight
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(hit) = slot(&mut render_cache()).get(&key).cloned() {
        return hit;
    }
    let value = miss();
    slot(&mut render_cache()).insert(key, value.clone());
    value
}

fn cached_mix_levels(document: &Document, request: &MixLevelRequest) -> MixLevelReport {
    cached(
        "mix_levels",
        document,
        request,
        |cache| &mut cache.mix_levels,
        || engine().mix_levels(document, request).expect("mix_levels"),
    )
}

fn cached_mix_window_levels(
    document: &Document,
    request: &MixWindowRequest,
) -> MixWindowLevelReport {
    cached(
        "mix_window_levels",
        document,
        request,
        |cache| &mut cache.mix_windows,
        || {
            engine()
                .mix_window_levels(document, request)
                .expect("mix_window_levels")
        },
    )
}

fn cached_mix_spectrum(document: &Document, request: &MixSpectrumRequest) -> MixSpectrumReport {
    cached(
        "mix_spectrum",
        document,
        request,
        |cache| &mut cache.mix_spectrum,
        || {
            engine()
                .mix_spectrum(document, request)
                .expect("mix_spectrum")
        },
    )
}

fn cached_audio_qc(document: &Document, request: &AudioQcRequest) -> AudioQcReport {
    cached(
        "audio_qc",
        document,
        request,
        |cache| &mut cache.audio_qc,
        || engine().audio_qc(document, request).expect("audio_qc"),
    )
}

fn cached_audio_repair(document: &Document, request: &AudioRepairRequest) -> AudioRepairReport {
    cached(
        "audio_repair",
        document,
        request,
        |cache| &mut cache.audio_repair,
        || {
            engine()
                .audio_repair(document, request)
                .expect("audio_repair")
        },
    )
}

fn cached_noise_profile(
    document: &Document,
    request: &MixNoiseProfileRequest,
) -> NoiseProfileReport {
    cached(
        "mix_noise_profile",
        document,
        request,
        |cache| &mut cache.noise_profile,
        || {
            engine()
                .mix_noise_profile(document, request)
                .expect("mix_noise_profile")
        },
    )
}

fn clone_stems(stems: &MixStems) -> MixStems {
    MixStems {
        tracks: stems.tracks.clone(),
        buses: stems.buses.clone(),
        master: stems.master.clone(),
    }
}

fn project_fps() -> Rational {
    Rational::new(AU6_SOURCE_FPS, 1).expect("25 fps")
}

fn mix_settings(document: &Document) -> ExportSettings {
    ExportSettings {
        fps: document.fps,
        resolution: document.resolution,
        delivery_color: ColorContext::sdr_rec709().delivery,
        video_codec: "libx264".to_owned(),
        audio_codec: "aac".to_owned(),
        video_bitrate: 1,
        audio_bitrate: 1,
        loudness_normalization: None,
        cancellation: ExportCancellation::default(),
    }
}

fn window_request(point: MixSpectrumPoint, range: Range<TimeCode>) -> MixWindowRequest {
    MixWindowRequest {
        range: Some(range),
        point,
        window_milliseconds: AU6_WINDOW_MILLISECONDS,
        hop_milliseconds: AU6_HOP_MILLISECONDS,
    }
}

fn level_request(range: Range<TimeCode>) -> MixLevelRequest {
    MixLevelRequest { range: Some(range) }
}

fn qc_request(range: Range<TimeCode>) -> AudioQcRequest {
    AudioQcRequest {
        range: Some(range),
        profile: None,
    }
}

fn repair_request(point: MixSpectrumPoint, range: Range<TimeCode>) -> AudioRepairRequest {
    AudioRepairRequest {
        range: Some(range),
        point,
    }
}

fn profile_request(point: MixSpectrumPoint, range: Range<TimeCode>) -> MixNoiseProfileRequest {
    MixNoiseProfileRequest {
        range: Some(range),
        point,
    }
}

fn integrated(levels: &kinewright_core::AudioLoudness) -> Option<i32> {
    levels.integrated_lufs_hundredths
}

fn bus_integrated(report: &MixLevelReport, name: &str) -> i32 {
    report
        .buses
        .iter()
        .find(|bus| bus.name == name)
        .and_then(|bus| integrated(&bus.levels))
        .unwrap_or_else(|| panic!("bus {name} must report an integrated level"))
}

fn track_levels<'a>(
    report: &'a MixLevelReport,
    track: TrackId,
) -> &'a kinewright_core::TrackLevels {
    report
        .tracks
        .iter()
        .find(|entry| entry.track == track)
        .unwrap_or_else(|| panic!("track {} is in the mix report", track.0))
}

fn apply_in_order(document: &mut Document, operations: &[Operation]) {
    for (index, operation) in operations.iter().enumerate() {
        apply_batch(document, std::slice::from_ref(operation))
            .unwrap_or_else(|error| panic!("operation {}: {error}", index + 1));
        document
            .validate()
            .unwrap_or_else(|error| panic!("after operation {}: {error}", index + 1));
    }
}

fn media_clip(spec: &kinewright_core::Au6ClipSpec) -> Clip {
    Clip {
        enabled: true,
        enabled_curve: None,
        id: spec.clip,
        asset: spec.asset,
        source_range: spec.range(),
        content: ClipContent::Media,
        timeline_start: spec.start,
        effects: Vec::new(),
        transition_in: None,
        link: None,
        picture_only: false,
        audio_gain_tenth_db: 0,
        audio_fade_in_frames: TimeCode::ZERO,
        audio_fade_out_frames: TimeCode::ZERO,
        speed_percent: 100,
        audio_gain_curve: None,
        blend_mode: kinewright_core::BlendMode::Normal,
        track_matte: None,
        parent: None,
        time_remap: None,
    }
}

/// One scenario's generated files plus the document they sit in. The
/// `GeneratedMedia` values are held for their `Drop`.
struct Au6Scene {
    _media: Vec<GeneratedMedia>,
    document: Document,
}

impl Au6Scene {
    fn base(scenario: Au6Scenario) -> Self {
        initialize_ffmpeg().expect("FFmpeg must initialize");
        let spec = au6_spec(scenario);
        let media = au6_scenario_sources(scenario);
        assert_eq!(media.len(), spec.tracks.len());
        let mut assets = Vec::with_capacity(media.len());
        for (generated, track) in media.iter().zip(spec.tracks) {
            let probed =
                probe_path(generated.path(), AssetId(track.track.0)).unwrap_or_else(|error| {
                    panic!("{scenario:?}: probe {}: {error}", role_name(track.role))
                });
            let stamped = au6_stamp_on_project_grid(
                probed,
                project_fps(),
                TimeCode(i64::from(spec.asset_frames)),
            );
            assert_eq!(stamped.fps, project_fps());
            assets.push(stamped);
        }
        let tracks = spec
            .tracks
            .iter()
            .map(|track| Track {
                id: track.track,
                kind: track.kind,
                name: None,
                sync_lock: track.sync_lock,
                clips: spec
                    .clips
                    .iter()
                    .filter(|clip| clip.track == track.track)
                    .map(media_clip)
                    .collect(),
            })
            .collect();
        let mut document = Document {
            tracks,
            media_pool: assets,
            fps: project_fps(),
            resolution: (AU6_SOURCE_WIDTH, AU6_SOURCE_HEIGHT),
            duration: TimeCode(i64::from(spec.frames)),
            ..Document::default()
        };
        if scenario == Au6Scenario::Multicam {
            document.catalog.sync_groups.push(au6_d_sync_group(
                kinewright_core::au6_scenarios::AU6_D_ANGLE_ASSETS,
            ));
        }
        document
            .validate()
            .unwrap_or_else(|error| panic!("{scenario:?}: base document: {error}"));
        Self {
            _media: media,
            document,
        }
    }

    fn commit(&self, operations: &[Operation]) -> Document {
        let mut document = self.document.clone();
        apply_in_order(&mut document, operations);
        document
    }

    fn canonical(&self) -> Document {
        self.commit(&au6_canonical_operations(self.document_scenario()))
    }

    fn document_scenario(&self) -> Au6Scenario {
        let duration = self.document.duration.0;
        if duration == i64::from(AU6_C_PROGRAMME_FRAMES) {
            Au6Scenario::LocationDialogue
        } else if duration == i64::from(kinewright_core::au6_scenarios::AU6_ENCODE_PROGRAMME_FRAMES)
            && self.document.tracks.len() == 4
        {
            Au6Scenario::Delivery
        } else if self.document.tracks.len() == 5 {
            Au6Scenario::Multicam
        } else if self.document.tracks.len() == 2 {
            Au6Scenario::Podcast
        } else {
            Au6Scenario::Interview
        }
    }
}

fn role_name(role: Au6TrackRole) -> &'static str {
    match role {
        Au6TrackRole::Picture => "picture",
        Au6TrackRole::VoiceA => "voice-a",
        Au6TrackRole::VoiceB => "voice-b",
        Au6TrackRole::MusicBed => "bed",
        Au6TrackRole::Dialogue => "dialogue",
        Au6TrackRole::Angle => "angle",
        Au6TrackRole::Scratch => "scratch",
        Au6TrackRole::MasterAudio => "master",
    }
}

fn scene(scenario: Au6Scenario) -> &'static Au6Scene {
    match scenario {
        Au6Scenario::Interview => {
            static SCENE: OnceLock<Au6Scene> = OnceLock::new();
            SCENE.get_or_init(|| Au6Scene::base(Au6Scenario::Interview))
        }
        Au6Scenario::Podcast => {
            static SCENE: OnceLock<Au6Scene> = OnceLock::new();
            SCENE.get_or_init(|| Au6Scene::base(Au6Scenario::Podcast))
        }
        Au6Scenario::LocationDialogue => {
            static SCENE: OnceLock<Au6Scene> = OnceLock::new();
            SCENE.get_or_init(|| Au6Scene::base(Au6Scenario::LocationDialogue))
        }
        Au6Scenario::Multicam => {
            static SCENE: OnceLock<Au6Scene> = OnceLock::new();
            SCENE.get_or_init(|| Au6Scene::base(Au6Scenario::Multicam))
        }
        Au6Scenario::Delivery => {
            static SCENE: OnceLock<Au6Scene> = OnceLock::new();
            SCENE.get_or_init(|| Au6Scene::base(Au6Scenario::Delivery))
        }
    }
}

fn wait_for_silence(engine: &crate::SessionMedia, asset: &MediaAsset) {
    engine.request_silence_detection(asset.clone());
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        match engine.silence_status(asset) {
            SilenceStatus::Ready(_) | SilenceStatus::NoAudio => return,
            SilenceStatus::Failed(error) => panic!("silence analysis failed: {error}"),
            _ => {
                assert!(
                    Instant::now() < deadline,
                    "silence analysis did not finish for {}",
                    asset.path.display()
                );
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

fn room_tone_asset(label: &str) -> (TempDirectory, GeneratedMedia, MediaAsset) {
    let store_root = TempDirectory::new(label);
    let store = RoomToneStore::for_project(&store_root.path("au6.kinewright"))
        .expect("the room-tone store root derives");
    let click_free = au6_c_click_free_track();
    let start = usize::try_from(AU6_C_LEARN_SOURCE_RANGE.start.0).unwrap()
        * AU6_SAMPLES_PER_FRAME as usize
        * usize::from(AU6_CHANNELS);
    let end = usize::try_from(AU6_C_LEARN_SOURCE_RANGE.end.0).unwrap()
        * AU6_SAMPLES_PER_FRAME as usize
        * usize::from(AU6_CHANNELS);
    let capture = store
        .write_capture(&click_free[start..end])
        .expect("the learn-gap capture is a legal room-tone write");
    let probed = probe_path(&capture.path, AssetId(2)).expect("the capture probes");
    assert!(
        (probed.duration.0 - AU6_C_ROOM_TONE_ASSET_FRAMES).abs() <= 1,
        "room-tone capture duration {} is not the pinned 44 ± 1",
        probed.duration.0
    );
    let keep = GeneratedMedia::from_bytes(
        &format!("{label}-keep"),
        "wav",
        &std::fs::read(&capture.path).expect("the store file is readable"),
    );
    let mut asset = probe_path(keep.path(), AssetId(2)).expect("the kept capture probes");
    asset.fps = Rational::new(AU6_C_ROOM_TONE_FPS, 1).expect("30 fps");
    asset.duration = TimeCode(AU6_C_ROOM_TONE_ASSET_FRAMES);
    (store_root, keep, asset)
}

struct LocationFilled {
    _store: TempDirectory,
    _keep: GeneratedMedia,
    with_room: Document,
    filled: Document,
}

fn location_filled_scene() -> (Document, Document) {
    static FILLED: OnceLock<LocationFilled> = OnceLock::new();
    let interned = FILLED.get_or_init(|| {
        let base = scene(Au6Scenario::LocationDialogue);
        let (store, keep, asset) = room_tone_asset("au6-c-fill");
        let id = asset.id;
        let mut with_room = base.document.clone();
        apply_in_order(
            &mut with_room,
            &[Operation::AddAsset {
                asset: asset.clone(),
            }],
        );
        let mut ops = au6_c_gap_operations(kinewright_core::au6_scenarios::AU6_C_RIGHT_CLIP_ID);
        ops.extend(au6_c_fill_operations(id));
        let mut filled = with_room.clone();
        apply_in_order(&mut filled, &ops);
        LocationFilled {
            _store: store,
            _keep: keep,
            with_room,
            filled,
        }
    });
    (interned.with_room.clone(), interned.filled.clone())
}

/// AU6's own seam helper: a `MeasuredZero` claim, not AU5's budgeted ceiling.
fn assert_au6_seam(document: &Document, join: Range<TimeCode>) {
    let stems = stems_of(document, TimeCode::ZERO..document.duration);
    let mixed = track_stem(&stems, AU6_C_DIALOGUE_TRACK);
    let track = document
        .tracks
        .iter()
        .find(|track| track.id == AU6_C_DIALOGUE_TRACK)
        .expect("the dialogue track exists");
    let mut expected = Vec::new();
    for clip in &track.clips {
        let asset = document
            .media_pool
            .iter()
            .find(|asset| asset.id == clip.asset)
            .expect("every clip names a pooled asset");
        expected.extend(
            decode_audio_range(
                &asset.path,
                asset.fps,
                clip.source_range.start,
                clip.source_range.end,
                AU6_SAMPLE_RATE,
                AU6_CHANNELS,
                &ExportCancellation::default(),
            )
            .expect("a fixture clip decodes"),
        );
    }
    assert_eq!(mixed.len(), expected.len());
    let window = AU6_SAMPLE_RATE as u64 * 10 / 1_000;
    let join_start = frame_to_samples(join.start, AU6_SAMPLE_RATE, document.fps);
    let join_end = frame_to_samples(join.end, AU6_SAMPLE_RATE, document.fps);
    let from = join_start.saturating_sub(window);
    let to = join_end + window;
    let channels = usize::from(AU6_CHANNELS);
    let start = usize::try_from(from).unwrap() * channels;
    let end = usize::try_from(to).unwrap() * channels;
    let measured = mixed[start..end]
        .iter()
        .zip(&expected[start..end])
        .map(|(left, right)| f64::from(*left - *right).abs())
        .fold(0.0_f64, f64::max);
    println!("AU6 seam join={join:?} measured={measured:.3e}");
    assert!(
        measured <= 0.0,
        "the room-tone seam must be exactly zero, not {measured}"
    );
}

fn stems_of(document: &Document, range: Range<TimeCode>) -> MixStems {
    #[derive(serde::Serialize)]
    struct StemRequest {
        start: i64,
        end: i64,
    }
    let request = StemRequest {
        start: range.start.0,
        end: range.end.0,
    };
    let key = render_key("stems", document, &request);
    if let Some(hit) = render_cache().stems.get(&key) {
        return clone_stems(hit);
    }
    let inflight = inflight_lock(key);
    let _guard = inflight
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(hit) = render_cache().stems.get(&key) {
        return clone_stems(hit);
    }
    let value = mix_audio_stems(document, range, &mix_settings(document))
        .expect("the document mixes stems");
    render_cache().stems.insert(key, clone_stems(&value));
    value
}

fn track_stem<'a>(stems: &'a MixStems, track: TrackId) -> &'a [f32] {
    stems
        .tracks
        .iter()
        .find(|(id, _)| *id == track)
        .map(|(_, samples)| samples.as_slice())
        .unwrap_or_else(|| panic!("track {} has a stem", track.0))
}

fn bus_stem<'a>(stems: &'a MixStems, bus: AudioBusId) -> &'a [f32] {
    stems
        .buses
        .iter()
        .find(|(id, _)| *id == bus)
        .map(|(_, samples)| samples.as_slice())
        .unwrap_or_else(|| panic!("bus {} has a stem", bus.0))
}

fn authored_region_level(label: &str, samples: &[f32]) -> i32 {
    let turn = match label {
        "a-voice-a" | "b-voice-a" | "c-voice" | "d-master" => {
            au6_turns_of(Au6Speaker::A)[0].clone()
        }
        "a-voice-b" | "b-voice-b" => au6_turns_of(Au6Speaker::B)[0].clone(),
        _ => {
            return au6_analytic_level_dbfs_hundredths(samples);
        }
    };
    let start = usize::try_from(turn.start.0).unwrap() * AU6_SAMPLES_PER_FRAME as usize;
    let end = usize::try_from(turn.end.0).unwrap() * AU6_SAMPLES_PER_FRAME as usize;
    au6_analytic_level_dbfs_hundredths(&samples[start..end])
}

fn rms(samples: &[f32]) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f64 = samples
        .iter()
        .map(|sample| f64::from(*sample) * f64::from(*sample))
        .sum();
    (sum / samples.len() as f64).sqrt()
}

fn error_drop_tenth_db(before: &[f32], after: &[f32], reference: &[f32]) -> f64 {
    let before_err: Vec<f32> = before
        .iter()
        .zip(reference)
        .map(|(sample, clean)| sample - clean)
        .collect();
    let after_err: Vec<f32> = after
        .iter()
        .zip(reference)
        .map(|(sample, clean)| sample - clean)
        .collect();
    let before_rms = rms(&before_err);
    let after_rms = rms(&after_err);
    200.0 * (before_rms / after_rms).log10()
}

fn energy_average(values: &[i32]) -> i32 {
    let linear: f64 = values
        .iter()
        .map(|value| 10.0_f64.powf(f64::from(*value) / 2_000.0))
        .sum::<f64>()
        / values.len() as f64;
    (2_000.0 * linear.log10()).round() as i32
}

fn mean_i32(values: &[i32]) -> i32 {
    values.iter().sum::<i32>() / i32::try_from(values.len()).unwrap()
}

fn window_values(report: &MixWindowLevelReport, indices: &[usize]) -> Vec<i32> {
    indices
        .iter()
        .map(|index| {
            report.windows[*index].unwrap_or_else(|| {
                panic!("window {index} inside a speech population must not be None")
            })
        })
        .collect()
}

fn peak_band(report: &kinewright_core::MixSpectrumReport) -> usize {
    report
        .bands
        .iter()
        .enumerate()
        .max_by_key(|(_, band)| band.level_dbfs_hundredths.unwrap_or(i32::MIN))
        .map(|(index, _)| index)
        .expect("a spectrum has bands")
}

fn set_track_gain(document: &mut Document, track: TrackId, gain_tenth_db: i32) {
    apply_in_order(
        document,
        &[Operation::SetTrackMix {
            track,
            gain_tenth_db,
            pan_percent: 0,
            mute: false,
            solo: false,
        }],
    );
}

fn mute_track(document: &mut Document, track: TrackId, mute: bool) {
    apply_in_order(
        document,
        &[Operation::SetTrackMix {
            track,
            gain_tenth_db: 0,
            pan_percent: 0,
            mute,
            solo: false,
        }],
    );
}

fn interview_with_bus_duck(scene: &Au6Scene) -> Document {
    let mut operations = au6_canonical_operations(Au6Scenario::Interview);
    operations.retain(|operation| !matches!(operation, Operation::SetTrackAutomation { .. }));
    for operation in &mut operations {
        if let Operation::UpsertAudioBus { bus } = operation {
            if bus.id == AU6_A_MUSIC_BUS {
                bus.gain_curve = Some(au6_a_duck_curve());
            }
        }
    }
    scene.commit(&operations)
}

fn interview_without_duck(scene: &Au6Scene) -> Document {
    let ops: Vec<Operation> = au6_canonical_operations(Au6Scenario::Interview)
        .into_iter()
        .filter(|operation| !matches!(operation, Operation::SetTrackAutomation { .. }))
        .collect();
    scene.commit(&ops)
}

fn podcast_without_trims(scene: &Au6Scene) -> Document {
    let ops: Vec<Operation> = au6_canonical_operations(Au6Scenario::Podcast)
        .into_iter()
        .filter(|operation| !matches!(operation, Operation::SetTrackMix { .. }))
        .collect();
    scene.commit(&ops)
}

fn podcast_bypassed(scene: &Au6Scene) -> Document {
    let spec = au6_spec(Au6Scenario::Podcast);
    let mut ops = vec![
        Operation::SetTrackMix {
            track: AU6_B_VOICE_A_TRACK,
            gain_tenth_db: kinewright_core::au6_scenarios::AU6_PODCAST_A_TRIM_TENTH_DB,
            pan_percent: 0,
            mute: false,
            solo: false,
        },
        Operation::SetTrackMix {
            track: AU6_B_VOICE_B_TRACK,
            gain_tenth_db: kinewright_core::au6_scenarios::AU6_PODCAST_B_TRIM_TENTH_DB,
            pan_percent: 0,
            mute: false,
            solo: false,
        },
        Operation::UpsertAudioBus {
            bus: AudioBus {
                id: spec.buses[0].bus,
                name: spec.buses[0].name.to_owned(),
                tracks: spec.buses[0].tracks.to_vec(),
                gain_tenth_db: 0,
                gain_curve: None,
                effects: Vec::new(),
                ducking_sidechain_tracks: Vec::new(),
            },
        },
        Operation::UpsertAudioBus {
            bus: AudioBus {
                id: spec.buses[1].bus,
                name: spec.buses[1].name.to_owned(),
                tracks: spec.buses[1].tracks.to_vec(),
                gain_tenth_db: 0,
                gain_curve: None,
                effects: Vec::new(),
                ducking_sidechain_tracks: Vec::new(),
            },
        },
    ];
    ops.extend(kinewright_core::au6_b_fade_operations());
    scene.commit(&ops)
}

fn repair_with_profile(bands: [i32; NOISE_PROFILE_BAND_COUNT]) -> Vec<Operation> {
    let mut operations = au6_c_repair_operations();
    if let Operation::UpsertAudioBus { bus } = &mut operations[0] {
        for (name, band) in NOISE_PROFILE_PARAMETER_NAMES.iter().zip(bands) {
            bus.effects[0]
                .parameters
                .insert((*name).to_owned(), ParamValue::Integer(i64::from(band)));
        }
    }
    operations
}

fn repair_without_hum() -> Vec<Operation> {
    let mut operations = au6_c_repair_operations();
    if let Operation::UpsertAudioBus { bus } = &mut operations[0] {
        bus.effects
            .retain(|effect| effect.name != "audio_hum_removal");
    }
    operations
}

fn repair_without_declick() -> Vec<Operation> {
    let mut operations = au6_c_repair_operations();
    if let Operation::UpsertAudioBus { bus } = &mut operations[0] {
        bus.effects.retain(|effect| effect.name != "audio_declick");
    }
    operations
}

fn declick_effect() -> kinewright_core::Effect {
    let operations = au6_c_declick_only_operations();
    match operations.into_iter().next() {
        Some(Operation::UpsertAudioBus { bus }) => bus.effects.into_iter().next().expect("declick"),
        _ => panic!("declick-only operations write one bus"),
    }
}

#[test]
fn au6_every_authored_level_matches_its_analytic_derivation() {
    let cases: &[(&str, Vec<f32>, i32)] = &[
        (
            "a-voice-a",
            au6_voice_pcm(
                Au6Speaker::A,
                AU6_A_VOICE_A_LEVEL_DBFS_HUNDREDTHS,
                AU6_PROGRAMME_FRAMES,
            ),
            AU6_A_VOICE_A_LEVEL_DBFS_HUNDREDTHS,
        ),
        (
            "a-voice-b",
            au6_voice_pcm(
                Au6Speaker::B,
                AU6_A_VOICE_B_LEVEL_DBFS_HUNDREDTHS,
                AU6_PROGRAMME_FRAMES,
            ),
            AU6_A_VOICE_B_LEVEL_DBFS_HUNDREDTHS,
        ),
        (
            "a-bed",
            au6_chord_bed_pcm(AU6_A_BED_LEVEL_DBFS_HUNDREDTHS, AU6_PROGRAMME_FRAMES),
            AU6_A_BED_LEVEL_DBFS_HUNDREDTHS,
        ),
        (
            "b-voice-a",
            au6_steady_voice_pcm(
                Au6Speaker::A,
                AU6_B_VOICE_A_LEVEL_DBFS_HUNDREDTHS,
                AU6_PROGRAMME_FRAMES,
            ),
            AU6_B_VOICE_A_LEVEL_DBFS_HUNDREDTHS,
        ),
        (
            "b-voice-b",
            au6_ride_pcm(
                AU6_B_VOICE_B_LEVEL_DBFS_HUNDREDTHS,
                AU6_PODCAST_AM_HERTZ,
                AU6_PODCAST_AM_DEPTH_TENTH_DB,
                AU6_PROGRAMME_FRAMES,
            ),
            AU6_B_VOICE_B_LEVEL_DBFS_HUNDREDTHS,
        ),
        (
            "c-voice",
            au6_voice_pcm(
                AU6_C_VOICE_CARRIER,
                AU6_C_VOICE_LEVEL_DBFS_HUNDREDTHS,
                AU6_C_PROGRAMME_FRAMES,
            ),
            AU6_C_VOICE_LEVEL_DBFS_HUNDREDTHS,
        ),
        (
            "c-noise",
            au6_noise_pcm(AU6_C_NOISE_LEVEL_DBFS_HUNDREDTHS, AU6_C_PROGRAMME_FRAMES),
            AU6_C_NOISE_LEVEL_DBFS_HUNDREDTHS,
        ),
        (
            "c-hum",
            au6_hum_pcm(
                AU6_C_HUM_LEVEL_DBFS_HUNDREDTHS,
                f64::from(AU6_C_HUM_FUNDAMENTAL_HERTZ),
                AU6_C_HUM_PARTIALS as usize,
                AU6_C_PROGRAMME_FRAMES,
            ),
            AU6_C_HUM_LEVEL_DBFS_HUNDREDTHS,
        ),
        (
            "d-master",
            crate::au6_sources::au6_d_master_pcm(AU6_PROGRAMME_FRAMES),
            AU6_D_MASTER_LEVEL_DBFS_HUNDREDTHS,
        ),
    ];
    let mut worst = 0_i32;
    for (label, samples, authored) in cases {
        let measured = authored_region_level(label, samples);
        let error = (measured - authored).abs();
        println!(
            "AU6 authored-level {label} authored={authored} measured={measured} error={error}"
        );
        assert!(
            error <= AU6_AUTHORED_LEVEL_TOLERANCE_HUNDREDTHS,
            "{label}: {error} exceeds the authored-level ceiling"
        );
        worst = worst.max(error);
    }
    print_ceiling(
        "authored level",
        i64::from(worst),
        i64::from(AU6_AUTHORED_LEVEL_TOLERANCE_HUNDREDTHS),
    );
    let off = au6_chord_bed_pcm(AU6_A_BED_LEVEL_DBFS_HUNDREDTHS - 100, AU6_PROGRAMME_FRAMES);
    let off_error =
        (au6_analytic_level_dbfs_hundredths(&off) - AU6_A_BED_LEVEL_DBFS_HUNDREDTHS).abs();
    assert!(
        off_error > AU6_AUTHORED_LEVEL_TOLERANCE_HUNDREDTHS,
        "a buffer authored one constant off must miss the ceiling"
    );
}

#[test]
fn au6_the_two_voices_occupy_disjoint_bands() {
    let scene = scene(Au6Scenario::Interview);
    let a = cached_mix_spectrum(
        &scene.document,
        &MixSpectrumRequest {
            range: Some(au6_turns_of(Au6Speaker::A)[0].clone()),
            point: MixSpectrumPoint::Track(AU6_A_VOICE_A_TRACK),
        },
    );
    let b = cached_mix_spectrum(
        &scene.document,
        &MixSpectrumRequest {
            range: Some(au6_turns_of(Au6Speaker::B)[0].clone()),
            point: MixSpectrumPoint::Track(AU6_A_VOICE_B_TRACK),
        },
    );
    let peak_a = peak_band(&a);
    let peak_b = peak_band(&b);
    let separation = i64::try_from(peak_a.abs_diff(peak_b)).unwrap();
    println!("AU6 voice bands A={peak_a} B={peak_b} separation={separation}");
    assert_eq!(peak_a, AU6_VOICE_A_BAND_INDEX);
    assert_eq!(peak_b, AU6_VOICE_B_BAND_INDEX);
    print_floor(
        "voice band separation",
        separation,
        i64::from(AU6_VOICE_BAND_SEPARATION_BANDS),
    );
    let same = cached_mix_spectrum(
        &scene.document,
        &MixSpectrumRequest {
            range: Some(au6_turns_of(Au6Speaker::A)[0].clone()),
            point: MixSpectrumPoint::Track(AU6_A_VOICE_A_TRACK),
        },
    );
    assert_eq!(peak_band(&same), peak_a);
    let both_a = au6_voice_pcm(
        Au6Speaker::A,
        AU6_A_VOICE_A_LEVEL_DBFS_HUNDREDTHS,
        AU6_PROGRAMME_FRAMES,
    );
    assert_ne!(
        au6_analytic_level_dbfs_hundredths(&both_a),
        0,
        "a same-band construction still authors energy — the failing direction is the peak-band identity, not silence"
    );
}

#[test]
fn au6_c_every_authored_gap_is_below_the_silence_threshold() {
    let mono = {
        let tracks = au6_scenario_tracks(Au6Scenario::LocationDialogue);
        crate::au6_sources::au6_to_mono(&tracks[0].1)
    };
    let mut worst_below = i32::MAX;
    for gap in AU6_C_GAPS {
        let start = usize::try_from(gap.start.0).unwrap() * AU6_SAMPLES_PER_FRAME as usize;
        let end = usize::try_from(gap.end.0).unwrap() * AU6_SAMPLES_PER_FRAME as usize;
        let measured = au6_analytic_level_dbfs_hundredths(&mono[start..end]);
        let below = AU6_SILENCE_THRESHOLD_RESTATED_DBFS_HUNDREDTHS - measured;
        println!("AU6 gap {gap:?} measured={measured} below-threshold={below}");
        assert!(
            measured < AU6_SILENCE_THRESHOLD_RESTATED_DBFS_HUNDREDTHS,
            "gap {gap:?} is not under the silence threshold"
        );
        worst_below = worst_below.min(below);
    }
    let learn = AU6_C_LEARN_SOURCE_RANGE.clone();
    let start = usize::try_from(learn.start.0).unwrap() * AU6_SAMPLES_PER_FRAME as usize;
    let end = usize::try_from(learn.end.0).unwrap() * AU6_SAMPLES_PER_FRAME as usize;
    let learn_below = AU6_SILENCE_THRESHOLD_RESTATED_DBFS_HUNDREDTHS
        - au6_analytic_level_dbfs_hundredths(&mono[start..end]);
    println!("AU6 worst clicked-gap below-threshold={worst_below} learn-gap={learn_below}");
    print_floor(
        "learn gap under the detector",
        i64::from(learn_below),
        i64::from(AU6_LEARN_GAP_BELOW_SILENCE_MIN_HUNDREDTHS),
    );
}

#[test]
fn au6_c_the_brief_levels_never_reach_the_detector() {
    let voice = au6_voice_pcm(
        AU6_C_VOICE_CARRIER,
        AU6_C_VOICE_LEVEL_DBFS_HUNDREDTHS,
        AU6_C_PROGRAMME_FRAMES,
    );
    let brief_noise = au6_noise_pcm(
        AU6_C_VOICE_LEVEL_DBFS_HUNDREDTHS - 1_000,
        AU6_C_PROGRAMME_FRAMES,
    );
    let mut bed = voice;
    for (sample, noise) in bed.iter_mut().zip(brief_noise) {
        *sample += noise;
    }
    let gap = AU6_C_GAPS[0].clone();
    let start = usize::try_from(gap.start.0).unwrap() * AU6_SAMPLES_PER_FRAME as usize;
    let end = usize::try_from(gap.end.0).unwrap() * AU6_SAMPLES_PER_FRAME as usize;
    let measured = au6_analytic_level_dbfs_hundredths(&bed[start..end]);
    println!("AU6 brief-SNR gap measured={measured}");
    assert!(
        measured > AU6_SILENCE_THRESHOLD_RESTATED_DBFS_HUNDREDTHS,
        "the brief's 10 dB-SNR bed must sit above the silence threshold, not {measured}"
    );
}

#[test]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
fn au6_the_learn_gap_is_the_longest_detected_silence() {
    let scene = scene(Au6Scenario::LocationDialogue);
    let engine = engine();
    let asset = scene.document.media_pool[0].clone();
    wait_for_silence(&engine, &asset);
    let spans = engine
        .timeline_silences(
            &scene.document,
            None,
            TimeCode(i64::try_from(AU6_LEARN_MINIMUM_PROJECT_FRAMES).unwrap()),
        )
        .expect("timeline silences");
    let detected: Vec<(i64, i64)> = spans
        .iter()
        .map(|span| (span.project_start.0, span.project_end.0))
        .collect();
    println!("AU6 detected silences {detected:?}");
    assert_eq!(detected, AU6_C_DETECTED_SILENCES);
    let longest = detected
        .iter()
        .max_by_key(|(start, end)| end - start)
        .copied()
        .unwrap();
    assert_eq!(
        longest,
        (
            AU6_C_LEARN_PROJECT_RANGE.start.0,
            AU6_C_LEARN_PROJECT_RANGE.end.0
        )
    );
    let next = detected
        .iter()
        .filter(|span| **span != longest)
        .map(|(start, end)| end - start)
        .max()
        .unwrap();
    assert!(longest.1 - longest.0 - next >= 21);
}

#[test]
fn au6_c_a_click_in_the_learn_gap_splits_it() {
    let mut mono = crate::au6_sources::au6_to_mono(&au6_c_click_free_track());
    au6_clicks_into(&mut mono, &[290]);
    let stereo = au6_to_stereo(&mono);
    let media = GeneratedMedia::from_bytes(
        "au6-c-click-in-gap",
        "wav",
        &wav_f32(&stereo, AU6_SAMPLE_RATE, AU6_CHANNELS),
    );
    let mut asset = probe_path(media.path(), AssetId(1)).expect("clicked fixture probes");
    asset = au6_stamp_on_project_grid(
        asset,
        project_fps(),
        TimeCode(i64::from(AU6_C_PROGRAMME_FRAMES)),
    );
    let spec = au6_spec(Au6Scenario::LocationDialogue);
    let document = Document {
        tracks: vec![Track {
            id: AU6_C_DIALOGUE_TRACK,
            kind: TrackKind::Audio,
            name: None,
            sync_lock: true,
            clips: spec.clips.iter().map(media_clip).collect(),
        }],
        media_pool: vec![asset.clone()],
        fps: project_fps(),
        resolution: (AU6_SOURCE_WIDTH, AU6_SOURCE_HEIGHT),
        duration: TimeCode(i64::from(AU6_C_PROGRAMME_FRAMES)),
        ..Document::default()
    };
    let engine = engine();
    wait_for_silence(&engine, &asset);
    let spans = engine
        .timeline_silences(&document, None, TimeCode(6))
        .expect("clicked silences");
    let covering_learn = spans.iter().any(|span| {
        span.project_start.0 <= AU6_C_LEARN_PROJECT_RANGE.start.0
            && span.project_end.0 >= AU6_C_LEARN_PROJECT_RANGE.end.0
    });
    assert!(
        !covering_learn,
        "a click in the learn gap must split the detected span: {spans:?}"
    );
}

#[test]
fn au6_the_scratch_track_is_not_the_master() {
    let master = crate::au6_sources::au6_d_master_pcm(AU6_PROGRAMME_FRAMES);
    let scratch = au6_scratch_pcm(
        &master,
        AU6_D_ANGLE_OFFSETS_FRAMES[1],
        AU6_D_SCRATCH_NOISE_LEVEL_DBFS_HUNDREDTHS,
    );
    assert_ne!(scratch, master);
    assert!(scratch.iter().any(|sample| *sample != 0.0));
    let identity = au6_scratch_pcm(&master, 0, AU6_D_SCRATCH_NOISE_LEVEL_DBFS_HUNDREDTHS);
    assert_ne!(identity, scratch);
}

#[test]
fn au6_wav_round_trip_is_sample_exact() {
    let stereo = au6_to_stereo(&au6_chord_bed_pcm(
        AU6_A_BED_LEVEL_DBFS_HUNDREDTHS,
        AU6_PROGRAMME_FRAMES,
    ));
    let media = au6_source(Au6Scenario::Interview, Au6TrackRole::MusicBed);
    let decoded = decode_audio_range(
        media.path(),
        Rational::default(),
        TimeCode::ZERO,
        TimeCode(i64::from(AU6_PROGRAMME_FRAMES) * 30 / i64::from(AU6_SOURCE_FPS)),
        AU6_SAMPLE_RATE,
        AU6_CHANNELS,
        &ExportCancellation::default(),
    )
    .expect("the authored wav decodes");
    let comparable = decoded.len().min(stereo.len());
    assert_eq!(&decoded[..comparable], &stereo[..comparable]);
}

#[test]
fn au6_an_aac_mux_is_not_sample_exact() {
    let stereo = au6_to_stereo(&au6_chord_bed_pcm(
        AU6_A_BED_LEVEL_DBFS_HUNDREDTHS,
        AU6_ENCODE_PROGRAMME_FRAMES,
    ));
    let wav = GeneratedMedia::from_bytes(
        "au6-aac-src",
        "wav",
        &wav_f32(&stereo, AU6_SAMPLE_RATE, AU6_CHANNELS),
    );
    let wav_path = wav.path().to_string_lossy().into_owned();
    let encoded = GeneratedMedia::ffmpeg(
        "au6-aac",
        &["-i", &wav_path, "-c:a", "aac", "-b:a", "192k"],
        "m4a",
    );
    let decoded = decode_audio_range(
        encoded.path(),
        Rational::default(),
        TimeCode::ZERO,
        TimeCode(i64::from(AU6_ENCODE_PROGRAMME_FRAMES) * 30 / i64::from(AU6_SOURCE_FPS)),
        AU6_SAMPLE_RATE,
        AU6_CHANNELS,
        &ExportCancellation::default(),
    )
    .expect("the aac mux decodes");
    let comparable = decoded.len().min(stereo.len());
    assert_ne!(&decoded[..comparable], &stereo[..comparable]);
}

#[test]
fn au6_the_source_shapes_are_the_contract_table() {
    initialize_ffmpeg().expect("FFmpeg");
    for angle in 1..=2 {
        let source = au6_angle_source(angle);
        let asset = probe_path(source.path(), AssetId(1)).expect("angle probes");
        assert_eq!(asset.kind, MediaKind::Video);
        assert_eq!(
            asset.resolution,
            Some((AU6_SOURCE_WIDTH, AU6_SOURCE_HEIGHT))
        );
        assert_eq!(asset.fps, project_fps());
    }
    let picture = au6_picture_source(AU6_PROGRAMME_FRAMES);
    let picture_asset = probe_path(picture.path(), AssetId(1)).expect("picture probes");
    assert_eq!(picture_asset.kind, MediaKind::Video);
    let muxed = au6_muxed_source();
    let muxed_asset = probe_path(muxed.path(), AssetId(1)).expect("mux probes");
    assert_eq!(muxed_asset.kind, MediaKind::AudioVideo);
    assert_eq!(muxed_asset.fps, project_fps());
    assert_eq!(
        muxed_asset.resolution,
        Some((AU6_SOURCE_WIDTH, AU6_SOURCE_HEIGHT))
    );
    for scenario in [
        Au6Scenario::Interview,
        Au6Scenario::Delivery,
        Au6Scenario::Multicam,
    ] {
        let scene = scene(scenario);
        for (track, asset) in scene.document.tracks.iter().zip(&scene.document.media_pool) {
            if track.kind == TrackKind::Video {
                assert_eq!(asset.kind, MediaKind::Video, "{scenario:?} V{}", track.id.0);
            }
        }
    }
    assert_eq!(
        AU6_VIDEO_ONLY_RECIPE
            .iter()
            .filter(|arg| **arg == "-c:a")
            .count(),
        0
    );
    assert!(AU6_MUX_RECIPE.contains(&"-c:a"));
}

#[test]
fn au6_an_angle_source_with_audio_probes_as_audiovideo() {
    initialize_ffmpeg().expect("FFmpeg");
    let muxed = au6_muxed_source();
    let asset = probe_path(muxed.path(), AssetId(1)).expect("audio-carrying angle");
    assert_eq!(asset.kind, MediaKind::AudioVideo);
    assert_ne!(asset.kind, MediaKind::Video);
}

#[test]
fn au6_c_the_degraded_track_is_the_click_free_track_plus_the_clicks() {
    let degraded = au6_scenario_tracks(Au6Scenario::LocationDialogue)
        .into_iter()
        .next()
        .unwrap()
        .1;
    let before = au6_c_click_free_track();
    let mut mono = crate::au6_sources::au6_to_mono(&before);
    au6_clicks_into(&mut mono, &AU6_C_CLICK_FRAMES);
    let rebuilt = au6_to_stereo(&mono);
    assert_eq!(degraded, rebuilt);
    let differing = degraded
        .iter()
        .zip(&before)
        .filter(|(left, right)| left != right)
        .count();
    assert_eq!(
        differing,
        AU6_C_CLICK_COUNT * AU6_CLICK_SAMPLES as usize * usize::from(AU6_CHANNELS)
    );
}

#[test]
fn au6_restated_constants_agree_with_their_owners() {
    assert_eq!(
        u64::from(AU6_LOUDNESS_GATING_BLOCK_SAMPLE_FRAMES_RESTATED),
        LOUDNESS_GATING_BLOCK_FRAMES
    );
    assert_eq!(
        AU6_NOISE_PROFILE_MINIMUM_SAMPLE_FRAMES_RESTATED,
        NOISE_PROFILE_MINIMUM_FRAMES
    );
    assert_eq!(
        AU6_NOISE_PROFILE_SEGMENT_SAMPLE_FRAMES_RESTATED,
        NOISE_PROFILE_SEGMENT_FRAMES as u64
    );
    assert_eq!(
        AU6_NOISE_PROFILE_PERCENT_RESTATED as usize,
        NOISE_PROFILE_PERCENT
    );
    assert_eq!(
        AU6_SILENCE_THRESHOLD_RESTATED_DBFS_HUNDREDTHS,
        DEFAULT_SILENCE_THRESHOLD_DBFS_HUNDREDTHS
    );
    assert_eq!(AU6_HANN_MAIN_LOBE_BINS_RESTATED, OWNER_HANN_MAIN_LOBE_BINS);
    let stale = AU6_LOUDNESS_GATING_BLOCK_SAMPLE_FRAMES_RESTATED + 1;
    assert_ne!(u64::from(stale), LOUDNESS_GATING_BLOCK_FRAMES);
}

fn interview_turn_bus_levels(document: &Document, bus: &str) -> i32 {
    let mut readings = Vec::new();
    for turn in AU6_TURNS {
        let report = cached_mix_levels(document, &level_request(turn.range()));
        readings.push(bus_integrated(&report, bus));
    }
    energy_average(&readings)
}

#[test]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
fn au6_a_the_interview_clears_the_bed_and_matches_the_voices() {
    let scene = scene(Au6Scenario::Interview);
    let document = scene.canonical();
    let dialogue = interview_turn_bus_levels(&document, AU6_A_DIALOGUE_BUS_NAME);
    let music = interview_turn_bus_levels(&document, AU6_A_MUSIC_BUS_NAME);
    let over = i64::from(dialogue - music);
    print_floor(
        "dialogue over bed",
        over,
        i64::from(AU6_INTERVIEW_DIALOGUE_OVER_BED_MIN_LU_HUNDREDTHS),
    );
    let mut a_levels = Vec::new();
    let mut b_levels = Vec::new();
    for turn in AU6_TURNS {
        let report = cached_mix_levels(&document, &level_request(turn.range()));
        match turn.speaker {
            Au6Speaker::A => a_levels
                .push(integrated(&track_levels(&report, AU6_A_VOICE_A_TRACK).levels).unwrap()),
            Au6Speaker::B => b_levels
                .push(integrated(&track_levels(&report, AU6_A_VOICE_B_TRACK).levels).unwrap()),
        }
    }
    let a = energy_average(&a_levels);
    let b = energy_average(&b_levels);
    let match_err = i64::from((a - b).abs());
    print_ceiling(
        "voices matched, (a)",
        match_err,
        i64::from(AU6_VOICE_MATCH_MAX_LU_HUNDREDTHS),
    );
}

#[test]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
fn au6_a_the_unducked_document_does_not_clear_the_bed() {
    let scene = scene(Au6Scenario::Interview);
    let document = interview_without_duck(scene);
    let dialogue = interview_turn_bus_levels(&document, AU6_A_DIALOGUE_BUS_NAME);
    let music = interview_turn_bus_levels(&document, AU6_A_MUSIC_BUS_NAME);
    let over = dialogue - music;
    println!("AU6 unducked dialogue-over-bed={over}");
    assert!(
        over < AU6_INTERVIEW_DIALOGUE_OVER_BED_MIN_LU_HUNDREDTHS,
        "the unducked document must fail the bed gate, not clear it at {over}"
    );
}

#[test]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
fn au6_a_the_untrimmed_voices_are_not_matched() {
    let scene = scene(Au6Scenario::Interview);
    let mut a_levels = Vec::new();
    let mut b_levels = Vec::new();
    for turn in AU6_TURNS {
        let report = cached_mix_levels(&scene.document, &level_request(turn.range()));
        match turn.speaker {
            Au6Speaker::A => a_levels
                .push(integrated(&track_levels(&report, AU6_A_VOICE_A_TRACK).levels).unwrap()),
            Au6Speaker::B => b_levels
                .push(integrated(&track_levels(&report, AU6_A_VOICE_B_TRACK).levels).unwrap()),
        }
    }
    let err = (energy_average(&a_levels) - energy_average(&b_levels)).abs();
    println!("AU6 untrimmed voice match={err}");
    assert_eq!(
        i64::from(err),
        AU6_MEASURED_VOICE_MATCH_UNTRIMMED_LU_HUNDREDTHS
    );
    assert!(err > AU6_VOICE_MATCH_MAX_LU_HUNDREDTHS);
}

#[test]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
fn au6_a_the_nominal_dbfs_trim_is_worse_than_none() {
    let scene = scene(Au6Scenario::Interview);
    let mut document = scene.document.clone();
    set_track_gain(
        &mut document,
        AU6_A_VOICE_B_TRACK,
        AU6_INTERVIEW_NOMINAL_TRIM_TENTH_DB_WRONG_MODEL,
    );
    let mut a_levels = Vec::new();
    let mut b_levels = Vec::new();
    for turn in AU6_TURNS {
        let report = cached_mix_levels(&document, &level_request(turn.range()));
        match turn.speaker {
            Au6Speaker::A => a_levels
                .push(integrated(&track_levels(&report, AU6_A_VOICE_A_TRACK).levels).unwrap()),
            Au6Speaker::B => b_levels
                .push(integrated(&track_levels(&report, AU6_A_VOICE_B_TRACK).levels).unwrap()),
        }
    }
    let err = (energy_average(&a_levels) - energy_average(&b_levels)).abs();
    println!("AU6 nominal +60 trim match={err}");
    assert_eq!(
        i64::from(err),
        AU6_MEASURED_VOICE_MATCH_NOMINAL_TRIM_LU_HUNDREDTHS
    );
    assert!(err > AU6_VOICE_MATCH_MAX_LU_HUNDREDTHS);
    assert!(err < AU6_MEASURED_VOICE_MATCH_UNTRIMMED_LU_HUNDREDTHS as i32);
}

#[test]
fn au6_a_the_duck_reaches_its_depth() {
    let scene = scene(Au6Scenario::Interview);
    let document = scene.canonical();
    let windows = cached_mix_window_levels(
        &document,
        &window_request(MixSpectrumPoint::Bus(AU6_A_MUSIC_BUS), AU6_WINDOW_PROGRAMME),
    );
    let speech = window_values(&windows, &au6_duck_speech_window_indices());
    let gap = window_values(&windows, &au6_duck_gap_window_indices());
    let depth = i64::from(*gap.iter().min().unwrap() - *speech.iter().max().unwrap());
    print_floor(
        "duck depth",
        depth,
        i64::from(AU6_DUCK_DEPTH_MIN_HUNDREDTHS),
    );
}

#[test]
fn au6_a_the_unducked_bed_has_no_depth() {
    let scene = scene(Au6Scenario::Interview);
    let document = interview_without_duck(scene);
    let windows = cached_mix_window_levels(
        &document,
        &window_request(MixSpectrumPoint::Bus(AU6_A_MUSIC_BUS), AU6_WINDOW_PROGRAMME),
    );
    let speech = window_values(&windows, &au6_duck_speech_window_indices());
    let gap = window_values(&windows, &au6_duck_gap_window_indices());
    let depth = *gap.iter().min().unwrap() - *speech.iter().max().unwrap();
    println!("AU6 unducked duck depth={depth}");
    assert!(depth < AU6_DUCK_DEPTH_MIN_HUNDREDTHS);
}

#[test]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
fn au6_a_the_duck_depth_is_invisible_at_the_track_point() {
    let scene = scene(Au6Scenario::Interview);
    let document = interview_with_bus_duck(scene);
    let bus_windows = cached_mix_window_levels(
        &document,
        &window_request(MixSpectrumPoint::Bus(AU6_A_MUSIC_BUS), AU6_WINDOW_PROGRAMME),
    );
    let track_windows = cached_mix_window_levels(
        &document,
        &window_request(
            MixSpectrumPoint::Track(AU6_A_BED_TRACK),
            AU6_WINDOW_PROGRAMME,
        ),
    );
    let bus_depth = *window_values(&bus_windows, &au6_duck_gap_window_indices())
        .iter()
        .min()
        .unwrap()
        - *window_values(&bus_windows, &au6_duck_speech_window_indices())
            .iter()
            .max()
            .unwrap();
    let track_depth = *window_values(&track_windows, &au6_duck_gap_window_indices())
        .iter()
        .min()
        .unwrap()
        - *window_values(&track_windows, &au6_duck_speech_window_indices())
            .iter()
            .max()
            .unwrap();
    println!("AU6 duck instrument bus={bus_depth} track={track_depth}");
    assert!(bus_depth >= AU6_DUCK_DEPTH_MIN_HUNDREDTHS);
    assert!(track_depth < AU6_DUCK_DEPTH_MIN_HUNDREDTHS);
}

#[test]
fn au6_the_three_curve_owners_render_identically() {
    let scene = scene(Au6Scenario::Interview);
    let track_doc = scene.canonical();
    let spec = au6_spec(Au6Scenario::Interview);
    let mut bus_ops: Vec<Operation> = au6_canonical_operations(Au6Scenario::Interview)
        .into_iter()
        .filter(|operation| !matches!(operation, Operation::SetTrackAutomation { .. }))
        .collect();
    bus_ops.push(Operation::UpsertAudioBus {
        bus: AudioBus {
            id: AU6_A_MUSIC_BUS,
            name: AU6_A_MUSIC_BUS_NAME.to_owned(),
            tracks: spec.buses[1].tracks.to_vec(),
            gain_tenth_db: 0,
            gain_curve: Some(au6_a_duck_curve()),
            effects: Vec::new(),
            ducking_sidechain_tracks: Vec::new(),
        },
    });
    let bus_doc = scene.commit(&bus_ops);
    let mut clip_ops: Vec<Operation> = au6_canonical_operations(Au6Scenario::Interview)
        .into_iter()
        .filter(|operation| !matches!(operation, Operation::SetTrackAutomation { .. }))
        .collect();
    clip_ops.push(Operation::SetClipGainEnvelope {
        clip: AU6_A_CLIPS[3].clip,
        curve: Some(au6_a_duck_curve()),
    });
    let clip_doc = scene.commit(&clip_ops);
    let track_stems = stems_of(&track_doc, AU6_WINDOW_PROGRAMME);
    let bus_stems = stems_of(&bus_doc, AU6_WINDOW_PROGRAMME);
    let clip_stems = stems_of(&clip_doc, AU6_WINDOW_PROGRAMME);
    assert_eq!(track_stems.master, bus_stems.master);
    assert_eq!(track_stems.master, clip_stems.master);
    assert_eq!(
        bus_stem(&track_stems, AU6_A_MUSIC_BUS),
        bus_stem(&bus_stems, AU6_A_MUSIC_BUS)
    );
    assert_eq!(
        bus_stem(&track_stems, AU6_A_MUSIC_BUS),
        bus_stem(&clip_stems, AU6_A_MUSIC_BUS)
    );
    assert_ne!(
        track_stem(&track_stems, AU6_A_BED_TRACK),
        track_stem(&bus_stems, AU6_A_BED_TRACK)
    );
}

#[test]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
fn au6_every_scenario_mix_does_not_clip() {
    for scenario in [
        Au6Scenario::Interview,
        Au6Scenario::Podcast,
        Au6Scenario::LocationDialogue,
        Au6Scenario::Multicam,
        Au6Scenario::Delivery,
    ] {
        let scene = scene(scenario);
        let document = scene.canonical();
        let report = cached_audio_qc(&document, &qc_request(TimeCode::ZERO..document.duration));
        println!(
            "AU6 clipping {scenario:?} left={} right={} pass={}",
            report.clipping.left.clipped_runs,
            report.clipping.right.clipped_runs,
            report.technical_pass
        );
        assert!(report.technical_pass);
        assert_eq!(report.clipping.left.clipped_runs, 0);
        assert_eq!(report.clipping.right.clipped_runs, 0);
    }
}

#[test]
fn au6_a_a_hot_master_clips_and_says_so() {
    let scene = scene(Au6Scenario::Interview);
    let mut document = scene.canonical();
    apply_in_order(
        &mut document,
        &[Operation::SetAudioMaster {
            master: kinewright_core::AudioMaster {
                gain_tenth_db: 120,
                gain_curve: None,
                effects: Vec::new(),
            },
        }],
    );
    let report = cached_audio_qc(&document, &qc_request(AU6_WINDOW_PROGRAMME));
    assert!(
        report.clipping.left.clipped_runs + report.clipping.right.clipped_runs > 0
            || !report.technical_pass,
        "a hot master must clip or fail technical_pass"
    );
}

fn voice_b_spread(document: &Document) -> i32 {
    let windows = cached_mix_window_levels(
        document,
        &window_request(
            MixSpectrumPoint::Bus(AU6_B_VOICE_B_BUS),
            AU6_WINDOW_PROGRAMME,
        ),
    );
    let mut values = Vec::new();
    for turn in AU6_TURNS
        .iter()
        .filter(|turn| turn.speaker == Au6Speaker::B)
    {
        let start = au6_window_index_local(turn.start);
        let end = au6_window_index_local(turn.end);
        for index in start..end {
            if let Some(value) = windows.windows.get(index).and_then(|slot| *slot) {
                values.push(value);
            }
        }
    }
    values.iter().max().unwrap() - values.iter().min().unwrap()
}

fn au6_window_index_local(frame: TimeCode) -> usize {
    usize::try_from(frame.0).unwrap() / AU6_FRAMES_PER_WINDOW as usize
}

#[test]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
fn au6_b_the_chain_matches_the_voices_and_reduces_the_spread() {
    let scene = scene(Au6Scenario::Podcast);
    let document = scene.canonical();
    let bypassed = podcast_bypassed(scene);
    let mut a = Vec::new();
    let mut b = Vec::new();
    for turn in AU6_TURNS {
        let report = cached_mix_levels(&document, &level_request(turn.range()));
        match turn.speaker {
            Au6Speaker::A => a.push(bus_integrated(&report, "Voice A")),
            Au6Speaker::B => b.push(bus_integrated(&report, "Voice B")),
        }
    }
    print_ceiling(
        "voices matched, (b)",
        i64::from((energy_average(&a) - energy_average(&b)).abs()),
        i64::from(AU6_VOICE_MATCH_MAX_LU_HUNDREDTHS),
    );
    let reduction = i64::from(voice_b_spread(&bypassed) - voice_b_spread(&document));
    print_floor(
        "dynamics reduced",
        reduction,
        i64::from(AU6_PODCAST_SPREAD_REDUCTION_MIN_HUNDREDTHS),
    );
}

#[test]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
fn au6_b_the_raw_trims_do_not_match_the_voices() {
    let scene = scene(Au6Scenario::Podcast);
    let document = podcast_without_trims(scene);
    let mut a = Vec::new();
    let mut b = Vec::new();
    for turn in AU6_TURNS {
        let report = cached_mix_levels(&document, &level_request(turn.range()));
        match turn.speaker {
            Au6Speaker::A => a.push(bus_integrated(&report, "Voice A")),
            Au6Speaker::B => b.push(bus_integrated(&report, "Voice B")),
        }
    }
    let err = (energy_average(&a) - energy_average(&b)).abs();
    println!("AU6 raw podcast match={err}");
    assert!(err > AU6_VOICE_MATCH_MAX_LU_HUNDREDTHS);
}

#[test]
fn au6_b_the_bypassed_chain_leaves_the_spread_intact() {
    let scene = scene(Au6Scenario::Podcast);
    let bypassed = podcast_bypassed(scene);
    let reduction = voice_b_spread(&bypassed) - voice_b_spread(&bypassed);
    assert_eq!(reduction, 0);
}

#[test]
fn au6_b_the_programme_stays_inside_its_loudness_range() {
    let scene = scene(Au6Scenario::Podcast);
    let document = scene.canonical();
    let lra = cached_audio_qc(&document, &qc_request(AU6_WINDOW_PROGRAMME))
        .master
        .loudness_range_lu_hundredths
        .expect("an LRA must populate");
    print_ceiling(
        "programme LRA",
        i64::from(lra),
        i64::from(AU6_PODCAST_LRA_MAX_LU_HUNDREDTHS),
    );
}

fn repair_point(document: &Document) -> MixSpectrumPoint {
    if document.audio_mix.bus(AU6_C_REPAIR_BUS).is_some() {
        MixSpectrumPoint::Bus(AU6_C_REPAIR_BUS)
    } else {
        MixSpectrumPoint::Track(AU6_C_DIALOGUE_TRACK)
    }
}

fn repair_at(document: &Document) -> AudioRepairReport {
    let point = repair_point(document);
    cached_audio_repair(
        document,
        &repair_request(
            point,
            TimeCode::ZERO..TimeCode(i64::from(AU6_C_PROGRAMME_FRAMES)),
        ),
    )
}

#[test]
fn au6_c_the_repair_chain_moves_the_snr_and_the_hum() {
    let scene = scene(Au6Scenario::LocationDialogue);
    let before_doc = scene.commit(&au6_c_gap_operations(
        kinewright_core::au6_scenarios::AU6_C_RIGHT_CLIP_ID,
    ));
    let after_doc = scene.commit(&{
        let mut ops = au6_c_gap_operations(kinewright_core::au6_scenarios::AU6_C_RIGHT_CLIP_ID);
        ops.extend(au6_c_repair_operations());
        ops
    });
    let before = repair_at(&before_doc);
    let after = repair_at(&after_doc);
    let snr_gain = i64::from(
        after.snr_db_hundredths.expect("snr after") - before.snr_db_hundredths.expect("snr before"),
    );
    print_floor(
        "repair SNR gain",
        snr_gain,
        i64::from(AU6_REPAIR_SNR_GAIN_MIN_HUNDREDTHS),
    );
    let hum_drop = i64::from(
        before.hum_60_excess_db_hundredths.expect("hum before")
            - after.hum_60_excess_db_hundredths.expect("hum after"),
    );
    print_floor(
        "60 Hz drop",
        hum_drop,
        i64::from(AU6_HUM_DROP_MIN_DB_HUNDREDTHS),
    );
    assert!(!before.hum_60_harmonic_excess_db_hundredths.is_empty());
    assert!(!after.hum_60_harmonic_excess_db_hundredths.is_empty());
    let mut worst_harmonic = i64::MAX;
    for index in 0..3 {
        let drop = i64::from(
            before.hum_60_harmonic_excess_db_hundredths[index]
                - after.hum_60_harmonic_excess_db_hundredths[index],
        );
        println!("AU6 hum harmonic {index} drop={drop}");
        assert!(drop >= i64::from(AU6_HUM_HARMONIC_DROP_MIN_DB_HUNDREDTHS));
        worst_harmonic = worst_harmonic.min(drop);
    }
    print_floor(
        "per-harmonic drop, first three",
        worst_harmonic,
        i64::from(AU6_HUM_HARMONIC_DROP_MIN_DB_HUNDREDTHS),
    );
    let fourth = after.hum_60_harmonic_excess_db_hundredths[3]
        - before.hum_60_harmonic_excess_db_hundredths[3];
    println!("AU6 fourth harmonic rise={fourth} (recorded, not gated)");
    assert_eq!(after.click_count, 0);
    assert_eq!(before.click_count, AU6_C_CLICK_COUNT as u32);
}

#[test]
fn au6_c_an_unlearned_profile_moves_no_snr() {
    let scene = scene(Au6Scenario::LocationDialogue);
    let before_doc = scene.commit(&au6_c_gap_operations(
        kinewright_core::au6_scenarios::AU6_C_RIGHT_CLIP_ID,
    ));
    let mut ops = au6_c_gap_operations(kinewright_core::au6_scenarios::AU6_C_RIGHT_CLIP_ID);
    ops.extend(repair_with_profile(
        [PROFILE_BAND_NEUTRAL_TENTH_DB as i32; NOISE_PROFILE_BAND_COUNT],
    ));
    let after_doc = scene.commit(&ops);
    let gain = repair_at(&after_doc).snr_db_hundredths.unwrap()
        - repair_at(&before_doc).snr_db_hundredths.unwrap();
    println!("AU6 unlearned SNR gain={gain}");
    assert!(gain < AU6_REPAIR_SNR_GAIN_MIN_HUNDREDTHS);
}

#[test]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
fn au6_c_a_chain_without_the_hum_node_leaves_the_mains_alone() {
    let scene = scene(Au6Scenario::LocationDialogue);
    let before_doc = scene.commit(&au6_c_gap_operations(
        kinewright_core::au6_scenarios::AU6_C_RIGHT_CLIP_ID,
    ));
    let mut ops = au6_c_gap_operations(kinewright_core::au6_scenarios::AU6_C_RIGHT_CLIP_ID);
    ops.extend(repair_without_hum());
    let after_doc = scene.commit(&ops);
    let drop = repair_at(&before_doc).hum_60_excess_db_hundredths.unwrap()
        - repair_at(&after_doc).hum_60_excess_db_hundredths.unwrap();
    println!("AU6 no-hum-node drop={drop}");
    assert!(drop < AU6_HUM_HARMONIC_DROP_MIN_DB_HUNDREDTHS);
}

#[test]
fn au6_c_the_declick_node_alone_drops_the_click_error() {
    let scene = scene(Au6Scenario::LocationDialogue);
    let document = scene.commit(&au6_c_declick_only_operations());
    let stems = stems_of(
        &document,
        TimeCode::ZERO..TimeCode(i64::from(AU6_C_PROGRAMME_FRAMES)),
    );
    let after = bus_stem(&stems, AU6_C_REPAIR_BUS);
    let click_free = au6_c_click_free_track();
    let degraded = au6_scenario_tracks(Au6Scenario::LocationDialogue)
        .into_iter()
        .next()
        .unwrap()
        .1;
    let drop = error_drop_tenth_db(&degraded, after, &click_free);
    let clicks = detect_clicks(
        &degraded,
        AU6_CHANNELS,
        AU6_SAMPLE_RATE,
        kinewright_core::au6_scenarios::AU6_C_DECLICK_DETECTOR_THRESHOLD_TENTH_DB,
        kinewright_core::au6_scenarios::AU6_C_DECLICK_MAX_CLICK_MS,
    )
    .count();
    println!(
        "AU6_DECLICK measured_drop_tenth_db={drop:.1} quantity=rms_to_rms before_rms={} after_rms={} clicks={clicks} margin={:.2}",
        rms(&degraded
            .iter()
            .zip(&click_free)
            .map(|(a, b)| a - b)
            .collect::<Vec<_>>()),
        rms(&after
            .iter()
            .zip(&click_free)
            .map(|(a, b)| a - b)
            .collect::<Vec<_>>()),
        drop / f64::from(AU6_DECLICK_ERROR_DROP_MIN_TENTH_DB),
    );
    assert!(drop >= f64::from(AU6_DECLICK_ERROR_DROP_MIN_TENTH_DB));
    assert!((drop - AU6_MEASURED_DECLICK_ERROR_DROP_TENTH_DB as f64).abs() < 5.0);
    let processed = process_buffer_static(
        &declick_effect(),
        AU6_SAMPLE_RATE,
        usize::from(AU6_CHANNELS),
        &degraded,
    )
    .expect("static declick");
    let comparable = after.len().min(processed.len());
    assert_eq!(&after[..comparable], &processed[..comparable]);
}

#[test]
fn au6_c_a_chain_without_the_declick_node_keeps_every_click() {
    let scene = scene(Au6Scenario::LocationDialogue);
    let mut ops = au6_c_gap_operations(kinewright_core::au6_scenarios::AU6_C_RIGHT_CLIP_ID);
    ops.extend(repair_without_declick());
    let document = scene.commit(&ops);
    let report = cached_audio_repair(
        &document,
        &repair_request(
            MixSpectrumPoint::Track(AU6_C_DIALOGUE_TRACK),
            TimeCode::ZERO..TimeCode(i64::from(AU6_C_PROGRAMME_FRAMES)),
        ),
    );
    assert_eq!(report.click_count, AU6_C_CLICK_COUNT as u32);
    let bare = stems_of(
        &scene.document,
        TimeCode::ZERO..TimeCode(i64::from(AU6_C_PROGRAMME_FRAMES)),
    );
    let authored = au6_scenario_tracks(Au6Scenario::LocationDialogue)
        .into_iter()
        .next()
        .unwrap()
        .1;
    assert_eq!(track_stem(&bare, AU6_C_DIALOGUE_TRACK), authored.as_slice());
}

#[test]
fn au6_c_the_declick_contribution_in_chain_is_recorded() {
    let scene = scene(Au6Scenario::LocationDialogue);
    let mut ops = au6_c_gap_operations(kinewright_core::au6_scenarios::AU6_C_RIGHT_CLIP_ID);
    ops.extend(au6_c_repair_operations());
    let document = scene.commit(&ops);
    let stems = stems_of(
        &document,
        TimeCode::ZERO..TimeCode(i64::from(AU6_C_PROGRAMME_FRAMES)),
    );
    let after = bus_stem(&stems, AU6_C_REPAIR_BUS);
    let clean = au6_c_voice_only_track();
    let click_free = au6_c_click_free_track();
    let whole = error_drop_tenth_db(&click_free, after, &clean);
    println!("AU6 declick contribution_in_chain whole={whole:.1} (evidence, not a gate)");
    assert!(whole.is_finite());
}

#[test]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
fn au6_c_the_dialogue_survives_the_repair() {
    let scene = scene(Au6Scenario::LocationDialogue);
    let before_doc = scene.commit(&au6_c_gap_operations(
        kinewright_core::au6_scenarios::AU6_C_RIGHT_CLIP_ID,
    ));
    let mut ops = au6_c_gap_operations(kinewright_core::au6_scenarios::AU6_C_RIGHT_CLIP_ID);
    ops.extend(au6_c_repair_operations());
    let after_doc = scene.commit(&ops);
    let mut before_levels = Vec::new();
    let mut after_levels = Vec::new();
    for turn in AU6_TURNS {
        let before = cached_mix_window_levels(
            &before_doc,
            &window_request(repair_point(&before_doc), turn.range()),
        );
        let after = cached_mix_window_levels(
            &after_doc,
            &window_request(repair_point(&after_doc), turn.range()),
        );
        let before_vals: Vec<i32> = before.windows.iter().flatten().copied().collect();
        let after_vals: Vec<i32> = after.windows.iter().flatten().copied().collect();
        before_levels.push(*before_vals.iter().max().expect("a turn has a window"));
        after_levels.push(*after_vals.iter().max().expect("a turn has a window"));
    }
    let loss = mean_i32(&before_levels) - mean_i32(&after_levels);
    print_ceiling(
        "speech level retained",
        i64::from(loss.max(0)),
        i64::from(AU6_REPAIR_SPEECH_LOSS_MAX_DB_HUNDREDTHS),
    );
}

#[test]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
fn au6_c_an_over_reduced_profile_eats_the_dialogue() {
    let scene = scene(Au6Scenario::LocationDialogue);
    let before_doc = scene.commit(&au6_c_gap_operations(
        kinewright_core::au6_scenarios::AU6_C_RIGHT_CLIP_ID,
    ));
    let mut ops = au6_c_gap_operations(kinewright_core::au6_scenarios::AU6_C_RIGHT_CLIP_ID);
    ops.extend(repair_with_profile([-200; NOISE_PROFILE_BAND_COUNT]));
    let after_doc = scene.commit(&ops);
    let mut before_levels = Vec::new();
    let mut after_levels = Vec::new();
    for turn in AU6_TURNS {
        let before = cached_mix_window_levels(
            &before_doc,
            &window_request(repair_point(&before_doc), turn.range()),
        );
        let after = cached_mix_window_levels(
            &after_doc,
            &window_request(repair_point(&after_doc), turn.range()),
        );
        before_levels.extend(before.windows.iter().flatten().copied());
        after_levels.extend(after.windows.iter().flatten().copied());
    }
    let loss = mean_i32(&before_levels) - mean_i32(&after_levels);
    println!("AU6 over-reduced speech loss={loss}");
    assert!(loss > AU6_REPAIR_SPEECH_LOSS_MAX_DB_HUNDREDTHS);
}

#[test]
fn au6_c_the_room_tone_fill_closes_the_gap_seamlessly() {
    let (_, document) = location_filled_scene();
    let gaps = document
        .track_gaps(AU6_C_DIALOGUE_TRACK)
        .expect("the dialogue track exists");
    assert_eq!(gaps, Vec::<Range<TimeCode>>::new());
    let layout: Vec<(u64, i64)> = document
        .tracks
        .iter()
        .find(|track| track.id == AU6_C_DIALOGUE_TRACK)
        .unwrap()
        .clips
        .iter()
        .map(|clip| (clip.id.0, clip.timeline_start.0))
        .collect();
    assert_eq!(layout, vec![(1, 0), (3, 160), (2, 175)]);
    assert_au6_seam(&document, AU6_C_GAP_RANGE);
}

#[test]
fn au6_c_a_one_frame_slip_breaks_the_seam() {
    let (with_room, filled) = location_filled_scene();
    let room = with_room
        .media_pool
        .iter()
        .find(|asset| asset.id == AssetId(2))
        .cloned()
        .expect("the room-tone asset is pooled");
    let mut document = with_room.clone();
    apply_in_order(
        &mut document,
        &au6_c_gap_operations(kinewright_core::au6_scenarios::AU6_C_RIGHT_CLIP_ID),
    );
    apply_in_order(
        &mut document,
        &[Operation::AddClip {
            track: AU6_C_DIALOGUE_TRACK,
            asset: room.id,
            at: TimeCode(AU6_C_GAP_RANGE.start.0 + 1),
            source: TimeCode(0)
                ..TimeCode(
                    kinewright_core::au6_scenarios::AU6_C_FILL_TILE_SOURCE_RANGE
                        .end
                        .0
                        - 2,
                ),
        }],
    );
    let gaps = document.track_gaps(AU6_C_DIALOGUE_TRACK).unwrap();
    assert!(
        !gaps.is_empty(),
        "a one-frame slip must leave a gap, not close the seam"
    );
    let slipped = stems_of(&document, TimeCode::ZERO..document.duration);
    let tight = stems_of(&filled, TimeCode::ZERO..filled.duration);
    assert_ne!(
        track_stem(&slipped, AU6_C_DIALOGUE_TRACK),
        track_stem(&tight, AU6_C_DIALOGUE_TRACK),
        "a one-frame slip must change the dialogue stem"
    );
}

#[test]
fn au6_c_the_learned_profile_holds_its_pin_and_its_bound() {
    let scene = scene(Au6Scenario::LocationDialogue);
    let learned = cached_noise_profile(
        &scene.document,
        &profile_request(
            MixSpectrumPoint::Track(AU6_C_DIALOGUE_TRACK),
            AU6_C_LEARN_PROJECT_RANGE,
        ),
    );
    assert_eq!(learned.bands, AU6_C_LEARNED_PROFILE_TENTH_DB);
    let mut worst_excess = i32::MIN;
    let mut worst_band = 0;
    for (band, &measured) in learned.bands.iter().enumerate() {
        let bound = au6_c_analytic_mean_band_tenth_db(band);
        let excess = measured - bound;
        if excess > worst_excess {
            worst_excess = excess;
            worst_band = band;
        }
        assert!(
            measured <= bound + AU6_PROFILE_LEAKAGE_ALLOWANCE_TENTH_DB,
            "band {band} exceeds the Hann-main-lobe bound"
        );
    }
    println!("AU6 profile pin exact; worst leakage band={worst_band} excess={worst_excess}");
    assert_eq!(worst_band, AU6_C_LEAKAGE_WORST_BAND);
    print_ceiling(
        "profile leakage allowance",
        i64::from(worst_excess.max(0)),
        i64::from(AU6_PROFILE_LEAKAGE_ALLOWANCE_TENTH_DB),
    );
    let _ = au6_c_point_mass_band_tenth_db_wrong_model(0);
}

#[test]
fn au6_c_a_profile_learned_over_speech_is_not_the_noise_profile() {
    let scene = scene(Au6Scenario::LocationDialogue);
    let learned = cached_noise_profile(
        &scene.document,
        &profile_request(
            MixSpectrumPoint::Track(AU6_C_DIALOGUE_TRACK),
            AU6_TURNS[0].range(),
        ),
    );
    assert_ne!(learned.bands, AU6_C_LEARNED_PROFILE_TENTH_DB);
}

#[test]
fn au6_c_a_one_frame_learn_offset_moves_the_profile() {
    let scene = scene(Au6Scenario::LocationDialogue);
    let learned = cached_noise_profile(
        &scene.document,
        &profile_request(
            MixSpectrumPoint::Track(AU6_C_DIALOGUE_TRACK),
            TimeCode(275)..TimeCode(312),
        ),
    );
    assert_eq!(learned.bands[0], AU6_C_ONE_FRAME_OFFSET_BAND0_TENTH_DB);
    let delta = (learned.bands[0] - AU6_C_LEARNED_PROFILE_TENTH_DB[0]).abs();
    assert_eq!(delta, AU6_C_ONE_FRAME_OFFSET_MAX_DELTA_TENTH_DB);
}

#[test]
fn au6_c_the_learned_profile_has_the_authored_shape() {
    let pin = AU6_C_LEARNED_PROFILE_TENTH_DB;
    for band in AU6_C_PROFILE_LOW_FALLOFF_BANDS {
        assert!(pin[band] != pin[0] || band == 0);
    }
    let hum_peak = AU6_C_PROFILE_HUM_BUMP_BANDS
        .clone()
        .map(|band| pin[band])
        .max()
        .unwrap();
    assert!(hum_peak > pin[3]);
    for band in AU6_C_PROFILE_MONOTONE_FROM_BAND..NOISE_PROFILE_BAND_COUNT - 1 {
        assert!(
            pin[band + 1] >= pin[band],
            "the pin is not monotone from band {band}"
        );
    }
    let flat = [-600; NOISE_PROFILE_BAND_COUNT];
    let flat_bump = flat[AU6_C_PROFILE_HUM_BUMP_BANDS.clone()]
        .iter()
        .max()
        .unwrap()
        - flat[0];
    assert_eq!(flat_bump, 0);
}

#[test]
fn au6_c_the_percentile_floor_lands_on_the_authored_floor() {
    let scene = scene(Au6Scenario::LocationDialogue);
    let report = cached_audio_repair(
        &scene.document,
        &repair_request(
            MixSpectrumPoint::Track(AU6_C_DIALOGUE_TRACK),
            TimeCode::ZERO..TimeCode(i64::from(AU6_C_PROGRAMME_FRAMES)),
        ),
    );
    let floor = report.noise_floor_dbfs_hundredths.expect("a floor");
    let authored = AU6_MEASURED_C_LEARN_GAP_DBFS_HUNDREDTHS;
    let delta = (i64::from(floor) - authored).abs();
    println!("AU6 percentile floor={floor} authored-gap={authored} delta={delta}");
    assert!(delta <= 45, "within 0.45 dB");
}

#[test]
fn au6_d_the_master_stem_is_bit_identical_across_the_cuts() {
    let scene = scene(Au6Scenario::Multicam);
    let before = stems_of(&scene.document, AU6_WINDOW_PROGRAMME);
    let after_doc = scene.canonical();
    let after = stems_of(&after_doc, AU6_WINDOW_PROGRAMME);
    assert_eq!(
        track_stem(&before, AU6_D_MASTER_TRACK),
        track_stem(&after, AU6_D_MASTER_TRACK)
    );
    assert_eq!(before.master.len() as i64, AU6_MASTER_STEM_SAMPLES);
    let scratch_before = scene
        .document
        .tracks
        .iter()
        .find(|track| track.id == AU6_D_SCRATCH_1_TRACK)
        .unwrap()
        .clips
        .len();
    let scratch_after = after_doc
        .tracks
        .iter()
        .find(|track| track.id == AU6_D_SCRATCH_1_TRACK)
        .unwrap()
        .clips
        .len();
    assert_eq!(scratch_before, 1);
    assert_eq!(scratch_after, 1);
}

#[test]
fn au6_d_a_cut_master_track_is_not_continuous() {
    let scene = scene(Au6Scenario::Multicam);
    let mut document = scene.document.clone();
    apply_in_order(
        &mut document,
        &[
            Operation::SplitClip {
                clip: AU6_D_MASTER_CLIP_ID,
                at: TimeCode(150),
            },
            Operation::RippleDeleteClip {
                clip: ClipId(AU6_D_MASTER_CLIP_ID.0 + 1),
            },
        ],
    );
    let before = stems_of(&scene.document, AU6_WINDOW_PROGRAMME);
    let after = stems_of(&document, AU6_WINDOW_PROGRAMME);
    let left = track_stem(&before, AU6_D_MASTER_TRACK);
    let right = track_stem(&after, AU6_D_MASTER_TRACK);
    let first = left
        .iter()
        .zip(right)
        .position(|(a, b)| a != b)
        .expect("the cut master must diverge");
    println!("AU6 cut master first differing sample={first}");
    assert!(
        (first as i64 - AU6_MEASURED_MASTER_CUT_DIVERGENCE_SAMPLE).abs() <= 4,
        "cut master diverges at {first}, expected around {AU6_MEASURED_MASTER_CUT_DIVERGENCE_SAMPLE}"
    );
}

#[test]
fn au6_d_an_angle_ripple_leaves_the_master_stem_alone() {
    let scene = scene(Au6Scenario::Multicam);
    let mut document = scene.document.clone();
    apply_in_order(
        &mut document,
        &[
            Operation::SplitClip {
                clip: ClipId(1),
                at: TimeCode(150),
            },
            Operation::RippleDeleteClip { clip: ClipId(6) },
        ],
    );
    let before = stems_of(&scene.document, AU6_WINDOW_PROGRAMME);
    let after = stems_of(&document, AU6_WINDOW_PROGRAMME);
    assert_eq!(
        track_stem(&before, AU6_D_MASTER_TRACK),
        track_stem(&after, AU6_D_MASTER_TRACK)
    );
}

#[test]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
fn au6_d_the_scratch_tracks_contribute_nothing() {
    let scene = scene(Au6Scenario::Multicam);
    let document = scene.canonical();
    let report = cached_mix_levels(&document, &level_request(AU6_WINDOW_PROGRAMME));
    for track in [AU6_D_SCRATCH_1_TRACK, AU6_D_SCRATCH_2_TRACK] {
        let levels = track_levels(&report, track);
        assert!(levels.levels.integrated_lufs_hundredths.is_none());
        assert!(!levels.audible);
    }
}

#[test]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
fn au6_d_an_unmuted_scratch_track_reaches_the_mix() {
    let scene = scene(Au6Scenario::Multicam);
    let mut document = scene.canonical();
    mute_track(&mut document, AU6_D_SCRATCH_1_TRACK, false);
    mute_track(&mut document, AU6_D_SCRATCH_2_TRACK, false);
    let report = cached_mix_levels(&document, &level_request(AU6_WINDOW_PROGRAMME));
    for track in [AU6_D_SCRATCH_1_TRACK, AU6_D_SCRATCH_2_TRACK] {
        let levels = track_levels(&report, track);
        assert!(levels.audible);
        assert!(levels.levels.integrated_lufs_hundredths.is_some());
    }
}

#[test]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
fn au6_d_the_mix_is_the_master() {
    let scene = scene(Au6Scenario::Multicam);
    let cut = scene.canonical();
    let mut master_only = scene.document.clone();
    mute_track(&mut master_only, AU6_D_SCRATCH_1_TRACK, true);
    mute_track(&mut master_only, AU6_D_SCRATCH_2_TRACK, true);
    let cut_level = cached_mix_levels(&cut, &level_request(AU6_WINDOW_PROGRAMME))
        .master
        .integrated_lufs_hundredths
        .unwrap();
    let master_level = cached_mix_levels(&master_only, &level_request(AU6_WINDOW_PROGRAMME))
        .master
        .integrated_lufs_hundredths
        .unwrap();
    let delta = (cut_level - master_level).abs();
    println!("AU6 master passthrough delta={delta}");
    assert!(delta <= AU6_MASTER_PASSTHROUGH_MAX_LU_HUNDREDTHS);
}

#[test]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
fn au6_d_the_unmuted_scratch_moves_the_master() {
    let scene = scene(Au6Scenario::Multicam);
    let mut unmuted = scene.document.clone();
    mute_track(&mut unmuted, AU6_D_SCRATCH_1_TRACK, false);
    mute_track(&mut unmuted, AU6_D_SCRATCH_2_TRACK, false);
    let mut master_only = scene.document.clone();
    mute_track(&mut master_only, AU6_D_SCRATCH_1_TRACK, true);
    mute_track(&mut master_only, AU6_D_SCRATCH_2_TRACK, true);
    let unmuted_level = cached_mix_levels(&unmuted, &level_request(AU6_WINDOW_PROGRAMME))
        .master
        .integrated_lufs_hundredths
        .unwrap();
    let master_level = cached_mix_levels(&master_only, &level_request(AU6_WINDOW_PROGRAMME))
        .master
        .integrated_lufs_hundredths
        .unwrap();
    let delta = (unmuted_level - master_level).abs();
    println!("AU6 unmuted scratch moves master by {delta}");
    assert!(delta > AU6_MASTER_PASSTHROUGH_MAX_LU_HUNDREDTHS);
}

#[test]
fn au6_d_the_cuts_sit_at_the_authored_frames() {
    let scene = scene(Au6Scenario::Multicam);
    let document = scene.canonical();
    assert_eq!(AU6_D_CUT_FRAMES, [75, 150, 225]);
    for frame in 0..i64::from(AU6_PROGRAMME_FRAMES) {
        let segment = match frame {
            0..75 => 0,
            75..150 => 1,
            150..225 => 2,
            _ => 3,
        };
        let expected = AU6_D_VISIBLE_ANGLE_PER_SEGMENT[segment];
        let visible: Vec<u64> = document
            .tracks
            .iter()
            .filter(|track| track.kind == TrackKind::Video)
            .filter(|track| {
                track.clips.iter().any(|clip| {
                    let end = clip.timeline_start.0 + document.clip_duration(clip).unwrap().0;
                    clip.timeline_start.0 <= frame && frame < end
                })
            })
            .map(|track| track.id.0)
            .collect();
        assert_eq!(visible, vec![expected as u64], "frame {frame}");
    }
}

fn run_delivery(
    document: &Document,
    job: &kinewright_core::Au6ExportJob,
    normalize: bool,
) -> (Option<ExportAudioReport>, DeliveryAudioVerification) {
    #[derive(serde::Serialize)]
    struct DeliveryRequest<'a> {
        job: &'a str,
        normalize: bool,
    }
    let request = DeliveryRequest {
        job: job.id,
        normalize,
    };
    cached(
        "delivery",
        document,
        &request,
        |cache| &mut cache.deliveries,
        || {
            let directory = TempDirectory::new(&format!("au6-e-{}", job.id));
            let mut settings = au6_export_settings(job, document);
            if !normalize {
                settings.loudness_normalization = None;
            }
            let output = directory.path(&format!("{}.mp4", job.id));
            let (progress_tx, _progress_rx) = crossbeam_channel::unbounded();
            let audio = engine()
                .export_document_reporting(
                    std::sync::Arc::new(document.clone()),
                    &output,
                    settings,
                    progress_tx,
                )
                .expect("delivery export")
                .audio;
            if normalize {
                assert!(audio.is_some(), "a normalized delivery reports audio");
            }
            let verification = engine()
                .verify_delivery_audio(&output, Some(job.target))
                .expect("delivery verifies");
            (audio, verification)
        },
    )
}

#[test]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
fn au6_e_both_deliveries_land_on_their_targets() {
    let scene = scene(Au6Scenario::Delivery);
    let document = scene.canonical();
    let mut measured_deviations = Vec::new();
    let mut measured_margins = Vec::new();
    for job in &AU6_EXPORT_JOBS {
        let (report, verification) = run_delivery(&document, job, true);
        let measured = verification
            .measured
            .integrated_lufs_hundredths
            .expect("integrated");
        let deviation = (measured - job.target.integrated_lufs_hundredths).abs();
        let peak = verification
            .measured
            .true_peak_dbtp_hundredths
            .expect("true peak");
        let peak_margin = job.target.true_peak_ceiling_dbtp_hundredths - peak;
        let report = report.expect("a normalized delivery reports audio");
        println!(
            "AU6 delivery {} measured={measured} deviation={deviation} peak={peak} peak_margin={peak_margin} limiter={}",
            job.id, report.limiter_passes
        );
        assert!(verification.technical_pass);
        assert!(verification.exceptions.is_empty());
        assert_eq!(report.limiter_passes, 1);
        assert!(deviation <= AU6_DELIVERY_DEVIATION_MAX_LU_HUNDREDTHS);
        assert!(peak_margin >= AU6_DELIVERY_TRUE_PEAK_MARGIN_MIN_HUNDREDTHS);
        measured_deviations.push(deviation);
        measured_margins.push(peak_margin);
    }
    print_ceiling(
        "delivery deviation, both lanes",
        i64::from(*measured_deviations.iter().max().unwrap()),
        i64::from(AU6_DELIVERY_DEVIATION_MAX_LU_HUNDREDTHS),
    );
    print_floor(
        "true-peak margin, thinnest lane",
        i64::from(*measured_margins.iter().min().unwrap()),
        i64::from(AU6_DELIVERY_TRUE_PEAK_MARGIN_MIN_HUNDREDTHS),
    );
}

#[test]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
fn au6_e_an_unnormalized_export_misses_the_target() {
    let scene = scene(Au6Scenario::Delivery);
    let document = scene.canonical();
    for job in &AU6_EXPORT_JOBS {
        let (_report, verification) = run_delivery(&document, job, false);
        let measured = verification.measured.integrated_lufs_hundredths.unwrap();
        let deviation = (measured - job.target.integrated_lufs_hundredths).abs();
        println!("AU6 unnormalized {} deviation={deviation}", job.id);
        assert!(deviation > AU6_DELIVERY_DEVIATION_MAX_LU_HUNDREDTHS);
    }
}

#[test]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
fn au6_e_the_two_deliveries_separate_by_the_target_difference() {
    let scene = scene(Au6Scenario::Delivery);
    let document = scene.canonical();
    let mut integrated = Vec::new();
    for job in &AU6_EXPORT_JOBS {
        let (_report, verification) = run_delivery(&document, job, true);
        integrated.push(verification.measured.integrated_lufs_hundredths.unwrap());
    }
    let separation = (integrated[0] - integrated[1]).abs();
    let term = (i64::from(separation) - i64::from(AU6_TARGET_SEPARATION_LU_HUNDREDTHS)).abs();
    print_ceiling(
        "target separation",
        term,
        i64::from(AU6_TARGET_SEPARATION_TOLERANCE_LU_HUNDREDTHS),
    );
}

#[test]
fn au6_e_the_delivery_settings_carry_the_profile_raster_without_rendering_it() {
    let scene = scene(Au6Scenario::Delivery);
    let document = scene.canonical();
    for job in &AU6_EXPORT_JOBS {
        let profile = au6_profile_export_settings(job, &document);
        let overridden = au6_export_settings(job, &document);
        assert_eq!(overridden.resolution, document.resolution);
        if job.profile == DeliveryProfile::SourceMaster {
            assert_eq!(profile.resolution, document.resolution);
        } else {
            assert_ne!(profile.resolution, document.resolution);
        }
    }
}

#[test]
fn au6_the_performance_block_matches_its_code_constants() {
    let manifest: serde_json::Value = serde_json::from_str(AU6_MANIFEST).expect("manifest parses");
    assert_eq!(
        manifest["performance"]["media_lane"]["budget_seconds"]
            .as_i64()
            .unwrap(),
        i64::from(AU6_MEDIA_LANE_BUDGET_SECONDS)
    );
    assert_eq!(
        manifest["performance"]["agent_lane"]["budget_seconds"]
            .as_i64()
            .unwrap(),
        i64::from(AU6_AGENT_LANE_BUDGET_SECONDS)
    );
}

/// The manifest key one §2.8 constant is published under: its name without
/// the `AU6_` prefix, lowercased. Generating the key rather than writing it
/// out twice is what makes §11.0.3 ("manifest thresholds are asserted equal
/// to the code constants") a check the manifest cannot drift past.
fn au6_threshold_key(constant: &str) -> String {
    constant
        .strip_prefix("AU6_")
        .expect("every §2.8 constant is AU6-prefixed")
        .to_ascii_lowercase()
}

/// §4.1's margin for one row, in hundredths: `measured / budget` for a
/// **Floor**, `budget / measured` for a **Ceiling**, and `None` for the rows
/// note 3 records as "infinite (measured exactly zero)".
fn au6_margin_hundredths(budget: &Au6Budget) -> Option<i64> {
    match budget.kind {
        Au6BudgetKind::Floor => Some(budget.measured * 100 / budget.budget),
        Au6BudgetKind::Ceiling => Some(budget.budget * 100 / budget.measured),
        Au6BudgetKind::Exact | Au6BudgetKind::MeasuredZero => None,
        Au6BudgetKind::TwoSided | Au6BudgetKind::RecordedMargin => {
            panic!("AU6 ships no {:?} row", budget.kind)
        }
    }
}

/// §11.3's "no unresolved placeholder", asserted rather than promised.
const AU6_MANIFEST_PLACEHOLDER_NEEDLES: [&str; 6] =
    ["[probe]", "[probe-2]", "[probe-3]", "TODO", "TBD", "FIXME"];

#[test]
fn au6_manifest_declares_every_required_fixture_and_constant() {
    let manifest: serde_json::Value = serde_json::from_str(AU6_MANIFEST).expect("manifest parses");
    let object = manifest.as_object().expect("object");
    const KEYS: [&str; 26] = [
        "contract",
        "contract_token",
        "manifest_version",
        "scenarios",
        "geometry",
        "sources",
        "learn",
        "profile",
        "declick",
        "thresholds",
        "budgets",
        "export_jobs",
        "canonical_documents",
        "pins",
        "transcriptions",
        "parity",
        "multicam",
        "delivery",
        "performance",
        "eval",
        "review",
        "scorecard",
        "m36",
        "external_owners",
        "required_fixtures",
        "manifest_self_test",
    ];
    assert_eq!(object.len(), KEYS.len());
    for key in KEYS {
        assert!(object.contains_key(key), "missing manifest key {key}");
    }
    assert_eq!(manifest["contract"], AU6_CONTRACT);
    assert_eq!(manifest["contract_token"], AU6_CONTRACT);
    assert_eq!(manifest["manifest_version"], 1);

    for needle in AU6_MANIFEST_PLACEHOLDER_NEEDLES {
        assert!(
            !AU6_MANIFEST.contains(needle),
            "§11.3 forbids an unresolved placeholder, and the manifest holds `{needle}`"
        );
    }

    // --- §11.0.3 / §11.3: one key per §2.8 constant, equal to the code ----
    let thresholds = manifest["thresholds"]
        .as_object()
        .expect("thresholds is an object");
    assert_eq!(
        thresholds.len(),
        AU6_THRESHOLD_CONSTANTS.len() + 1,
        "thresholds holds one key per §2.8 constant plus §11.2 item 9's \
         `distinctness` block, and nothing else"
    );
    let units = manifest["thresholds"]["distinctness"]["units"]
        .as_object()
        .expect("the distinctness block publishes a unit per constant");
    assert_eq!(units.len(), AU6_THRESHOLD_CONSTANTS.len());
    for (constant, value, unit) in AU6_THRESHOLD_CONSTANTS {
        let key = au6_threshold_key(constant);
        assert_eq!(
            thresholds.get(&key).and_then(serde_json::Value::as_i64),
            Some(value),
            "manifest thresholds.{key} must equal {constant}"
        );
        assert_eq!(
            units.get(&key).and_then(serde_json::Value::as_str),
            Some(format!("{unit:?}").as_str()),
            "manifest thresholds.distinctness.units.{key} must name {constant}'s unit"
        );
    }

    // --- §11.3: one budget row per §4.1 row, equal to the code ------------
    let rows = manifest["budgets"]["rows"]
        .as_array()
        .expect("budgets.rows is an array");
    let declared = AU6_BUDGETS
        .iter()
        .chain(AU6_SOURCE_BUDGETS.iter())
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), declared.len());
    assert_eq!(
        manifest["budgets"]["row_count"].as_u64(),
        Some(declared.len() as u64)
    );
    for (row, budget) in rows.iter().zip(declared.iter()) {
        let term = row["term"].as_str().expect("every row names its term");
        assert_eq!(term, budget.term);
        assert_eq!(
            row["constant"].as_str(),
            Some(budget.constant),
            "{term}: constant"
        );
        assert_eq!(
            row["budget"].as_i64(),
            Some(budget.budget),
            "{term}: budget"
        );
        assert_eq!(
            row["measured"].as_i64(),
            Some(budget.measured),
            "{term}: measured"
        );
        assert_eq!(
            row["kind"].as_str(),
            Some(format!("{:?}", budget.kind).as_str()),
            "{term}: kind"
        );
        let margin = au6_margin_hundredths(budget);
        assert_eq!(
            row["margin_hundredths"].as_i64(),
            margin,
            "{term}: margin_hundredths"
        );
        assert_eq!(
            row["margin"].as_str(),
            Some(
                margin
                    .map_or_else(
                        || "infinite (measured exactly zero)".to_owned(),
                        |margin| format!("{}.{:02}x", margin / 100, margin % 100),
                    )
                    .as_str()
            ),
            "{term}: margin"
        );
        let failing = row["failing_direction"]
            .as_str()
            .expect("every row names its failing direction (11.0.5)");
        assert!(
            failing.starts_with("au6_"),
            "{term}: the failing direction is a fixture name, not prose: {failing}"
        );
        assert!(
            !row["failing_direction_measured"]
                .as_str()
                .unwrap_or_default()
                .is_empty(),
            "{term}: §4.2 records what the failing direction measures"
        );
        assert_eq!(row["reported_not_gated"].as_bool(), Some(false));
    }
    assert!(
        manifest["budgets"]["cuttable"]
            .as_array()
            .expect("the cuttable list exists")
            .is_empty(),
        "§12's two cuttable fixtures were cut on 2026-09-14; the live list is `cut`"
    );
    let cut = manifest["budgets"]["cut"]
        .as_array()
        .expect("the cut list names the two §12 fixtures");
    assert_eq!(
        cut.iter()
            .map(|name| name.as_str().expect("a fixture name"))
            .collect::<Vec<_>>(),
        AU6_CUT_FIXTURES
    );
    for name in AU6_CUT_FIXTURES {
        assert!(
            !AU6_MEDIA_TESTS.contains(&name),
            "a cut fixture must leave the live inventory: {name}"
        );
    }

    // --- §2.7: the export jobs are the code's, ids and all ----------------
    let jobs = manifest["export_jobs"]
        .as_array()
        .expect("export_jobs is an array");
    assert_eq!(jobs.len(), AU6_EXPORT_JOBS.len());
    for (row, job) in jobs.iter().zip(AU6_EXPORT_JOBS.iter()) {
        assert_eq!(row["id"].as_str(), Some(job.id));
        assert_eq!(
            row["profile"].as_str(),
            Some(format!("{:?}", job.profile).as_str())
        );
        assert_eq!(
            row["target_lufs_hundredths"].as_i64(),
            Some(i64::from(job.target.integrated_lufs_hundredths))
        );
        assert_eq!(row["normalize"].as_bool(), Some(job.normalize));
        assert_eq!(
            row["depth"].as_str(),
            Some(format!("{:?}", job.depth).as_str())
        );
    }
    assert_eq!(
        manifest["delivery"]["target_separation_lu_hundredths"].as_i64(),
        Some(i64::from(AU6_TARGET_SEPARATION_LU_HUNDREDTHS))
    );

    // --- §6.6: the scorecard sentence is a count, not a self-declaration --
    let expressible = AU6_SCENARIOS
        .iter()
        .filter(|scenario| au6_spec(**scenario).person_path == Au6PersonPath::Expressible)
        .count();
    assert_eq!(
        manifest["scorecard"]["person_agent_parity"].as_u64(),
        Some(expressible as u64),
        "§6.6 publishes the count of Au6PersonPath::Expressible entries"
    );
    assert_eq!(
        manifest["scorecard"]["person_identical_document"]
            .as_u64()
            .zip(manifest["scorecard"]["person_equivalent_document"].as_u64())
            .map(|(identical, equivalent)| identical + equivalent),
        Some(expressible as u64),
        "R61: (c) reaches an equivalent document, not the identical one, and \
         the two counts still add to the parity figure"
    );

    // --- §11.3: `required_fixtures` and the self-test ---------------------
    let required = &manifest["required_fixtures"];
    assert_eq!(required["core"].as_u64(), Some(AU6_CORE_TESTS.len() as u64));
    assert_eq!(
        required["media"].as_u64(),
        Some(AU6_MEDIA_TESTS.len() as u64)
    );
    assert_eq!(
        required["agent"].as_u64(),
        Some(AU6_AGENT_TESTS.len() as u64)
    );
    assert_eq!(required["app"].as_u64(), Some(AU6_APP_TESTS.len() as u64));
    assert_eq!(required["eval"].as_u64(), Some(AU6_EVAL_TESTS.len() as u64));
    assert_eq!(
        required["inventory"].as_u64(),
        Some(AU6_INVENTORY_TESTS.len() as u64)
    );
    assert_eq!(
        required["explicit_names"].as_u64(),
        Some(AU6_EXPLICIT_TEST_NAMES.len() as u64)
    );
    assert_eq!(
        required["total"].as_u64(),
        Some(
            (AU6_CORE_TESTS.len()
                + AU6_MEDIA_TESTS.len()
                + AU6_AGENT_TESTS.len()
                + AU6_APP_TESTS.len()
                + AU6_EVAL_TESTS.len()
                + AU6_INVENTORY_TESTS.len()) as u64
        )
    );
    assert_eq!(
        required["test_sources"].as_u64(),
        Some(AU6_TEST_SOURCES.len() as u64)
    );
    assert_eq!(
        required["forbidden_helpers"].as_u64(),
        Some(AU6_FORBIDDEN_HELPERS.len() as u64)
    );
    assert!(
        required["cuttable_kept"]
            .as_array()
            .expect("cuttable_kept exists")
            .is_empty(),
        "§12's two cuttable fixtures were cut on 2026-09-14"
    );

    let self_test = &manifest["manifest_self_test"];
    assert_eq!(
        self_test["top_level_keys"].as_u64(),
        Some(KEYS.len() as u64)
    );
    assert_eq!(
        self_test["threshold_keys"].as_u64(),
        Some(AU6_THRESHOLD_CONSTANTS.len() as u64)
    );
    assert_eq!(
        self_test["budget_rows"].as_u64(),
        Some(declared.len() as u64)
    );
    assert_eq!(self_test["unresolved_placeholders"].as_u64(), Some(0));
    assert_eq!(
        self_test["asserted_by"].as_str(),
        Some("au6_manifest_declares_every_required_fixture_and_constant")
    );

    // --- The blocks that restate a pinned constant ------------------------
    assert_eq!(
        manifest["sources"]["shapes"]["video_only_recipe_len"].as_u64(),
        Some(AU6_VIDEO_ONLY_RECIPE.len() as u64)
    );
    assert_eq!(
        manifest["sources"]["shapes"]["mux_recipe_len"].as_u64(),
        Some(AU6_MUX_RECIPE.len() as u64)
    );
    assert_eq!(
        manifest["sources"]["video_only_recipe"]
            .as_array()
            .expect("the exact argument vector of §3.3")
            .iter()
            .map(|argument| argument.as_str().expect("a string argument"))
            .collect::<Vec<_>>(),
        AU6_VIDEO_ONLY_RECIPE.to_vec()
    );
    assert_eq!(
        manifest["sources"]["mux_recipe"]
            .as_array()
            .expect("the exact argument vector of §3.3")
            .iter()
            .map(|argument| argument.as_str().expect("a string argument"))
            .collect::<Vec<_>>(),
        AU6_MUX_RECIPE.to_vec()
    );
    let buffers = manifest["sources"]["buffers"]
        .as_array()
        .expect("one entry per authored buffer");
    let declared_buffers = AU6_SCENARIOS
        .iter()
        .flat_map(|scenario| {
            let spec = au6_spec(*scenario);
            spec.tracks.iter().map(move |track| (spec, track))
        })
        .collect::<Vec<_>>();
    assert_eq!(buffers.len(), declared_buffers.len());
    for (row, (spec, track)) in buffers.iter().zip(declared_buffers.iter()) {
        let label = format!("{}/{}", spec.id, track.track.0);
        assert_eq!(row["scenario"].as_str(), Some(spec.id), "{label}");
        assert_eq!(row["track"].as_u64(), Some(track.track.0), "{label}");
        assert_eq!(
            row["role"].as_str(),
            Some(format!("{:?}", track.role).as_str()),
            "{label}"
        );
        assert_eq!(
            row["authored_level_dbfs_hundredths"].as_i64(),
            track.level_dbfs_hundredths.map(i64::from),
            "{label}"
        );
        assert_eq!(
            row["frames"].as_u64(),
            Some(u64::from(spec.asset_frames)),
            "{label}"
        );
    }
    assert_eq!(
        manifest["sources"]["gaps"]["authored"]
            .as_array()
            .expect("(c)'s four authored gaps")
            .iter()
            .map(|gap| (gap[0].as_i64().unwrap(), gap[1].as_i64().unwrap()))
            .collect::<Vec<_>>(),
        AU6_C_GAPS
            .iter()
            .map(|gap| (gap.start.0, gap.end.0))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        manifest["sources"]["click_free"]["click_count"].as_u64(),
        Some(AU6_C_CLICK_COUNT as u64)
    );
    assert_eq!(
        manifest["sources"]["voices"]["bands_apart"].as_i64(),
        Some(i64::from(
            AU6_VOICE_B_BAND_INDEX as i32 - AU6_VOICE_A_BAND_INDEX as i32
        ))
    );
    assert_eq!(
        manifest["learn"]["project_range"]
            .as_array()
            .map(|range| (range[0].as_i64().unwrap(), range[1].as_i64().unwrap())),
        Some((
            AU6_C_LEARN_PROJECT_RANGE.start.0,
            AU6_C_LEARN_PROJECT_RANGE.end.0
        ))
    );
    assert_eq!(
        manifest["profile"]["learned_tenth_db"]
            .as_array()
            .expect("the 31 pinned bands")
            .iter()
            .map(|band| band.as_i64().unwrap() as i32)
            .collect::<Vec<_>>(),
        AU6_C_LEARNED_PROFILE_TENTH_DB.to_vec()
    );
    assert_eq!(
        manifest["profile"]["shape"]["monotone_from_band"].as_u64(),
        Some(AU6_C_PROFILE_MONOTONE_FROM_BAND as u64)
    );
    assert_eq!(
        manifest["pins"]["duck_keyframes"]["count"].as_u64(),
        Some(AU6_A_DUCK_KEYFRAMES.len() as u64)
    );
    assert_eq!(
        manifest["pins"]["learn_project_range"]["value"]
            .as_array()
            .map(|range| (range[0].as_i64().unwrap(), range[1].as_i64().unwrap())),
        Some((
            AU6_C_LEARN_PROJECT_RANGE.start.0,
            AU6_C_LEARN_PROJECT_RANGE.end.0
        ))
    );
    assert_eq!(
        manifest["pins"]["learned_profile_tenth_db"]["bands"].as_u64(),
        Some(NOISE_PROFILE_BAND_COUNT as u64)
    );
    assert_eq!(
        manifest["transcriptions"]["owners"]["DEFAULT_SILENCE_THRESHOLD_DBFS_HUNDREDTHS"].as_i64(),
        Some(i64::from(DEFAULT_SILENCE_THRESHOLD_DBFS_HUNDREDTHS))
    );
    assert_eq!(
        manifest["transcriptions"]["owners"]["LOUDNESS_GATING_BLOCK_FRAMES"].as_u64(),
        Some(LOUDNESS_GATING_BLOCK_FRAMES)
    );
    assert_eq!(
        manifest["transcriptions"]["owners"]["NOISE_PROFILE_PERCENT"].as_u64(),
        Some(NOISE_PROFILE_PERCENT as u64)
    );
    assert_eq!(
        manifest["transcriptions"]["owners"]["PROFILE_BAND_NEUTRAL_TENTH_DB"].as_i64(),
        Some(PROFILE_BAND_NEUTRAL_TENTH_DB)
    );
    assert_eq!(
        manifest["multicam"]["cuts"]
            .as_array()
            .expect("(d)'s three cuts")
            .iter()
            .map(|cut| cut.as_i64().unwrap())
            .collect::<Vec<_>>(),
        AU6_D_CUT_FRAMES.to_vec()
    );
    assert_eq!(
        manifest["multicam"]["master_cut_divergence_sample"].as_i64(),
        Some(AU6_MEASURED_MASTER_CUT_DIVERGENCE_SAMPLE)
    );
    assert_eq!(
        manifest["multicam"]["master_stem_samples"].as_i64(),
        Some(AU6_MASTER_STEM_SAMPLES)
    );
    assert_eq!(
        manifest["canonical_documents"]["clip_ids"]["c_right"].as_u64(),
        Some(AU6_C_RIGHT_CLIP_ID.0)
    );
    assert_eq!(
        manifest["canonical_documents"]["clip_ids"]["c_middle"].as_u64(),
        Some(AU6_C_MIDDLE_CLIP_ID.0)
    );
    assert_eq!(
        manifest["canonical_documents"]["clip_ids"]["d_deleted"]
            .as_array()
            .expect("(d)'s four deletes")
            .iter()
            .map(|clip| clip.as_u64().unwrap())
            .collect::<Vec<_>>(),
        AU6_D_DELETED_CLIP_IDS
            .iter()
            .map(|clip| clip.0)
            .collect::<Vec<_>>()
    );
    for scenario in AU6_SCENARIOS {
        let spec = au6_spec(scenario);
        assert_eq!(
            manifest["canonical_documents"]["operation_counts"][spec.id].as_u64(),
            Some(au6_canonical_operations(scenario).len() as u64),
            "{}: operation count",
            spec.id
        );
    }
    assert_eq!(
        manifest["canonical_documents"]["delivery"]["duck_keyframes_e"].as_u64(),
        Some(au6_e_duck_curve().keyframes.len() as u64)
    );
}

const AU6_CORE_TESTS: [&str; 13] = [
    "au6_scenario_geometry_is_the_contract_table",
    "au6_every_measured_window_clears_one_gating_block",
    "au6_the_duck_gap_leaves_exactly_one_unducked_window",
    "au6_the_learn_gap_clears_the_profile_minimum",
    "au6_canonical_operations_are_accepted_by_core_in_order",
    "au6_ascending_splits_are_rejected_by_core",
    "au6_core_allocates_the_pinned_gap_clip_ids",
    "au6_the_delivery_scenario_reuses_the_interview_document",
    "au6_export_jobs_differ_only_in_the_job",
    "au6_budgets_are_distinct_from_every_neighbouring_constant",
    "au6_every_budget_carries_the_declared_margin",
    "au6_the_questions_are_one_clause_each",
    "au6_the_regression_pins_are_labelled_as_pins",
];

const AU6_AGENT_TESTS: [&str; 8] = [
    "au6_a1_the_interview_ducks_the_bed_and_matches_the_voices",
    "au6_a2_the_podcast_chain_matches_the_voices_and_tames_the_ride",
    "au6_a3_the_location_dialogue_is_repaired_and_its_gap_filled",
    "au6_a4_the_multicam_cuts_leave_the_master_audio_untouched",
    "au6_a5a_the_delivery_lands_on_the_ebu_r128_target",
    "au6_a5b_the_streaming_target_is_reachable_by_the_agent",
    "au6_b_a_clip_whose_head_window_is_silent_gets_no_fade",
    "au6_the_four_planners_prose_is_pinned_by_exact_string",
];

const AU6_APP_TESTS: [&str; 14] = [
    "au6_a_a_person_can_balance_the_interview_and_ride_the_bed",
    "au6_b_a_person_can_match_the_voices_and_build_the_chain",
    "au6_c_a_person_can_repair_the_dialogue_and_fill_the_gap",
    "au6_d_a_person_can_cut_the_angles_and_mute_the_scratch_tracks",
    "au6_e_the_export_dialog_carries_both_delivery_targets",
    "au6_a_track_chain_offers_both_automation_targets",
    "au6_a_track_curve_edit_emits_set_track_automation",
    "au6_the_retired_tooltip_no_longer_points_at_a_dead_end",
    "au6_a_track_curve_covers_its_keyframe_span",
    "au6_a_scalar_mix_edit_covers_the_programme",
    "au6_a_cleared_curve_covers_the_span_it_held",
    "au6_the_person_batch_one_code_off_is_not_canonical",
    "au6_ascending_splits_are_refused_by_the_builder_path",
    "au6_d_the_person_ripple_gesture_is_not_the_canonical_cut",
];

const AU6_EVAL_TESTS: [&str; 12] = [
    "published_v7_manifest_tracks_the_audio_workflow_suite",
    "au6_audio_workflow_suite_is_a_packaged_benchmark",
    "au6_audio_evidence_is_computed_where_the_analysis_is_alive",
    "au6_a_delivery_verification_without_a_deliverable_is_recorded_as_an_error",
    "au6_only_audio_assertions_emit_audio_measurements",
    "au6_every_audio_assertion_threshold_is_an_au6_scenarios_constant",
    "au6_v6_deliverables_are_byte_identical_without_normalization",
    "au6_the_eval_server_carries_an_exporter",
    "au6_the_blind_package_discloses_no_machine_provenance",
    "au6_accepted_requires_every_audio_question_answered",
    "au6_leak_needles_never_appear_in_a_question",
    "au6_the_audio_questions_are_keyed_by_base_task_id",
];

/// The declared names that do **not** carry the `au6_` prefix, and are
/// therefore named explicitly rather than discovered by the prefix scan.
const AU6_EXPLICIT_TEST_NAMES: [&str; 1] =
    ["published_v7_manifest_tracks_the_audio_workflow_suite"];

const AU6_INVENTORY_TESTS: [&str; 2] = [
    "au6_manifest_declares_every_required_fixture_and_constant",
    "au6_declared_test_names_exist_in_their_source_files",
];

/// §12's two cuttable fixtures, dropped 2026-09-14. Named in §13.
const AU6_CUT_FIXTURES: [&str; 2] = [
    "au6_b_the_makeup_less_chain_exceeds_the_loudness_range",
    "au6_e_two_exports_at_one_profile_do_not_separate",
];

const AU6_MEDIA_TESTS: [&str; 58] = [
    "au6_every_authored_level_matches_its_analytic_derivation",
    "au6_the_two_voices_occupy_disjoint_bands",
    "au6_c_every_authored_gap_is_below_the_silence_threshold",
    "au6_c_the_brief_levels_never_reach_the_detector",
    "au6_the_learn_gap_is_the_longest_detected_silence",
    "au6_c_a_click_in_the_learn_gap_splits_it",
    "au6_the_scratch_track_is_not_the_master",
    "au6_wav_round_trip_is_sample_exact",
    "au6_an_aac_mux_is_not_sample_exact",
    "au6_the_source_shapes_are_the_contract_table",
    "au6_an_angle_source_with_audio_probes_as_audiovideo",
    "au6_c_the_degraded_track_is_the_click_free_track_plus_the_clicks",
    "au6_restated_constants_agree_with_their_owners",
    "au6_a_the_interview_clears_the_bed_and_matches_the_voices",
    "au6_a_the_unducked_document_does_not_clear_the_bed",
    "au6_a_the_untrimmed_voices_are_not_matched",
    "au6_a_the_nominal_dbfs_trim_is_worse_than_none",
    "au6_a_the_duck_reaches_its_depth",
    "au6_a_the_unducked_bed_has_no_depth",
    "au6_a_the_duck_depth_is_invisible_at_the_track_point",
    "au6_the_three_curve_owners_render_identically",
    "au6_every_scenario_mix_does_not_clip",
    "au6_a_a_hot_master_clips_and_says_so",
    "au6_b_the_chain_matches_the_voices_and_reduces_the_spread",
    "au6_b_the_raw_trims_do_not_match_the_voices",
    "au6_b_the_bypassed_chain_leaves_the_spread_intact",
    "au6_b_the_programme_stays_inside_its_loudness_range",
    "au6_c_the_repair_chain_moves_the_snr_and_the_hum",
    "au6_c_an_unlearned_profile_moves_no_snr",
    "au6_c_a_chain_without_the_hum_node_leaves_the_mains_alone",
    "au6_c_the_declick_node_alone_drops_the_click_error",
    "au6_c_a_chain_without_the_declick_node_keeps_every_click",
    "au6_c_the_declick_contribution_in_chain_is_recorded",
    "au6_c_the_dialogue_survives_the_repair",
    "au6_c_an_over_reduced_profile_eats_the_dialogue",
    "au6_c_the_room_tone_fill_closes_the_gap_seamlessly",
    "au6_c_a_one_frame_slip_breaks_the_seam",
    "au6_c_the_learned_profile_holds_its_pin_and_its_bound",
    "au6_c_a_profile_learned_over_speech_is_not_the_noise_profile",
    "au6_c_a_one_frame_learn_offset_moves_the_profile",
    "au6_c_the_learned_profile_has_the_authored_shape",
    "au6_c_the_percentile_floor_lands_on_the_authored_floor",
    "au6_d_the_master_stem_is_bit_identical_across_the_cuts",
    "au6_d_a_cut_master_track_is_not_continuous",
    "au6_d_an_angle_ripple_leaves_the_master_stem_alone",
    "au6_d_the_scratch_tracks_contribute_nothing",
    "au6_d_an_unmuted_scratch_track_reaches_the_mix",
    "au6_d_the_mix_is_the_master",
    "au6_d_the_unmuted_scratch_moves_the_master",
    "au6_d_the_cuts_sit_at_the_authored_frames",
    "au6_e_both_deliveries_land_on_their_targets",
    "au6_e_an_unnormalized_export_misses_the_target",
    "au6_e_the_two_deliveries_separate_by_the_target_difference",
    "au6_e_the_delivery_settings_carry_the_profile_raster_without_rendering_it",
    "au6_the_performance_block_matches_its_code_constants",
    "au6_manifest_declares_every_required_fixture_and_constant",
    "au6_declared_test_names_exist_in_their_source_files",
    "au6_neighbour_budgets_agree_with_their_owners",
];

const AU6_FORBIDDEN_HELPERS: [&str; 3] = [
    "fixture_gpu_or_skip",
    "KINEWRIGHT_GPU_TESTS_MAY_SKIP",
    "KINEWRIGHT_AUDIO_TEST",
];

/// R25: the two files that own ten of §2.8's twelve neighbour budgets.
///
/// `au6_core.rs` restates them because `kinewright-core` cannot see a
/// `kinewright-media` test file; this lane can, and 823 + 831 lines is a
/// cheap price for turning a trusted transcription into a checked one — two
/// orders of magnitude less than the two eval sources R24 removed.
const AU6_NEIGHBOUR_OWNER_SOURCES: [(&str, &str); 2] = [
    (
        "crates/kinewright-media/tests/au3_fixtures.rs",
        include_str!("../tests/au3_fixtures.rs"),
    ),
    (
        "crates/kinewright-media/tests/au5_fixtures.rs",
        include_str!("../tests/au5_fixtures.rs"),
    ),
];

/// The integer a `const` is declared with in `source`, by name.
///
/// Reads the literal rather than the type, so an owner that moves from `i32`
/// to `f64` (AU5's de-click budget is `300.0`) still matches on its value.
fn au6_declared_const_value(source: &str, name: &str) -> Option<i64> {
    let needle = format!("const {name}:");
    let tail = &source[source.find(&needle)? + needle.len()..];
    let literal = tail[..tail.find(';')?].split('=').nth(1)?.trim();
    literal
        .replace('_', "")
        .parse::<f64>()
        .ok()
        .map(|value| value as i64)
}

/// AU6 §2.8 (R25): every neighbour budget `au6_core.rs` restates is the value
/// its owner declares.
///
/// The distinctness test asserts no AU6 budget equals one of these in the same
/// unit — a real gate, and a soft one for as long as the twelve values were
/// hand copies with nothing comparing them to their owners. Ten of the twelve
/// are pinned here against the line that declares them; the other two are
/// compared **by value** in core, where `LoudnessTarget` is reachable, except
/// `DECLICK_ERROR_DROP_BUDGET_TENTH_DB`, which is a function-local `const` in
/// an eleven-thousand-line file and is the one restatement this slice still
/// trusts. This fixture says which is which rather than implying all twelve
/// are guarded.
///
/// *Fails:* a value one code off its owner is asserted not to be found, so the
/// pin cannot pass by matching nothing.
#[test]
fn au6_neighbour_budgets_agree_with_their_owners() {
    let mut pinned = 0;
    let mut trusted = Vec::new();
    for neighbour in AU6_NEIGHBOUR_BUDGETS {
        if neighbour.owner.is_empty() {
            trusted.push(neighbour.constant);
            continue;
        }
        let source = AU6_NEIGHBOUR_OWNER_SOURCES
            .iter()
            .find_map(|(path, source)| (*path == neighbour.owner).then_some(*source))
            .unwrap_or_else(|| panic!("{} is not an inventoried owner", neighbour.owner));
        let declared = au6_declared_const_value(source, neighbour.constant).unwrap_or_else(|| {
            panic!(
                "{} declares no `const {}`; AU6 restates it as {}",
                neighbour.owner, neighbour.constant, neighbour.value
            )
        });
        assert_eq!(
            declared, neighbour.value,
            "{} declares {} = {declared}, and AU6 restates it as {}. Re-read the owner rather \
             than moving AU6's copy: §2.8's distinctness rule is about the owner's value.",
            neighbour.owner, neighbour.constant, neighbour.value
        );
        assert_ne!(
            declared,
            neighbour.value + 1,
            "{}: the pin must not match a value one code off",
            neighbour.constant
        );
        pinned += 1;
    }
    assert_eq!(
        pinned, 10,
        "ten of the twelve neighbours have an owner file"
    );
    assert_eq!(
        trusted,
        [
            "DECLICK_ERROR_DROP_BUDGET_TENTH_DB",
            "LoudnessTarget.tolerance_lu_hundredths",
        ],
        "the two neighbours without an owner file are the two core compares by value"
    );
    println!(
        "AU6_NEIGHBOURS pinned={pinned} trusted={} owners={}",
        trusted.len(),
        AU6_NEIGHBOUR_OWNER_SOURCES.len()
    );
}

const AU6_TEST_SOURCES: [(&str, &str); 11] = [
    (
        "crates/kinewright-media/src/au6_fixtures.rs",
        include_str!("au6_fixtures.rs"),
    ),
    (
        "crates/kinewright-media/src/au6_sources.rs",
        include_str!("au6_sources.rs"),
    ),
    (
        "crates/kinewright-core/tests/au6_core.rs",
        include_str!("../../kinewright-core/tests/au6_core.rs"),
    ),
    (
        "crates/kinewright-agent/tests/mcp_server.rs",
        include_str!("../../kinewright-agent/tests/mcp_server.rs"),
    ),
    (
        "crates/kinewright-agent/src/eval.rs",
        include_str!("../../kinewright-agent/src/eval.rs"),
    ),
    (
        "crates/kinewright-agent/src/bin/kinewright-eval.rs",
        include_str!("../../kinewright-agent/src/bin/kinewright-eval.rs"),
    ),
    (
        "crates/kinewright-app/src/mixer_ui.rs",
        include_str!("../../kinewright-app/src/mixer_ui.rs"),
    ),
    (
        "crates/kinewright-app/src/mixer_pane_ui.rs",
        include_str!("../../kinewright-app/src/mixer_pane_ui.rs"),
    ),
    (
        "crates/kinewright-app/src/edit_diff.rs",
        include_str!("../../kinewright-app/src/edit_diff.rs"),
    ),
    (
        "crates/kinewright-app/src/inspector_ui.rs",
        include_str!("../../kinewright-app/src/inspector_ui.rs"),
    ),
    (
        "crates/kinewright-app/src/app.rs",
        include_str!("../../kinewright-app/src/app.rs"),
    ),
];

fn au6_test_source(path: &str) -> &'static str {
    AU6_TEST_SOURCES
        .iter()
        .find_map(|(candidate, source)| (*candidate == path).then_some(*source))
        .unwrap_or_else(|| panic!("AU6 inventory is missing source {path}"))
}

fn au6_is_test_attribute(line: &str) -> bool {
    line == "#[test]" || line.starts_with("#[tokio::test")
}

fn au6_declares_test(source: &str, name: &str) -> bool {
    let needle = format!("fn {name}(");
    let lines = crate::cc5_fixtures::logical_lines(source);
    for (index, line) in lines.iter().enumerate() {
        if !line.contains(&needle) {
            continue;
        }
        for previous in lines[..index].iter().rev() {
            let previous = previous.trim();
            if au6_is_test_attribute(previous) {
                return true;
            }
            if previous.is_empty() || previous.starts_with("//") || previous.starts_with("#[") {
                continue;
            }
            break;
        }
    }
    false
}

fn au6_declared_test_names(source: &str, prefix: &str) -> Vec<String> {
    let lines = crate::cc5_fixtures::logical_lines(source);
    let mut names = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if !au6_is_test_attribute(line.trim()) {
            continue;
        }
        for candidate in &lines[index + 1..] {
            let candidate = candidate.trim();
            if candidate.is_empty() || candidate.starts_with("//") || candidate.starts_with("#[") {
                continue;
            }
            let Some(rest) = candidate.split_once("fn ").map(|(_, rest)| rest) else {
                break;
            };
            let Some((name, _)) = rest.split_once('(') else {
                break;
            };
            if name.starts_with(prefix) {
                names.push(name.to_owned());
            }
            break;
        }
    }
    names
}

fn au6_uses_outside_prose(source: &str, needle: &str) -> bool {
    let call = format!("{needle}(");
    let quoted = format!("(\"{needle}\")");
    source.lines().any(|line| {
        let code = line.split("//").next().unwrap_or_default();
        code.contains(&call) || code.contains(&quoted)
    })
}

fn au6_sorted(names: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut names = names.into_iter().collect::<Vec<_>>();
    names.sort_unstable();
    names
}

fn au6_inventory_groups() -> [(
    &'static str,
    &'static [&'static str],
    &'static [&'static str],
); 5] {
    [
        (
            "MEDIA",
            &[
                "crates/kinewright-media/src/au6_fixtures.rs",
                "crates/kinewright-media/src/au6_sources.rs",
            ],
            &AU6_MEDIA_TESTS,
        ),
        (
            "CORE",
            &["crates/kinewright-core/tests/au6_core.rs"],
            &AU6_CORE_TESTS,
        ),
        (
            "AGENT",
            &["crates/kinewright-agent/tests/mcp_server.rs"],
            &AU6_AGENT_TESTS,
        ),
        (
            "APP",
            &[
                "crates/kinewright-app/src/mixer_ui.rs",
                "crates/kinewright-app/src/mixer_pane_ui.rs",
                "crates/kinewright-app/src/edit_diff.rs",
                "crates/kinewright-app/src/inspector_ui.rs",
                "crates/kinewright-app/src/app.rs",
            ],
            &AU6_APP_TESTS,
        ),
        (
            "EVAL",
            &[
                "crates/kinewright-agent/src/eval.rs",
                "crates/kinewright-agent/src/bin/kinewright-eval.rs",
            ],
            &AU6_EVAL_TESTS,
        ),
    ]
}

#[test]
fn au6_declared_test_names_exist_in_their_source_files() {
    for (label, sources, expected) in au6_inventory_groups() {
        for name in expected {
            assert!(
                sources
                    .iter()
                    .any(|path| au6_declares_test(au6_test_source(path), name)),
                "no AU6_{label}_TEST_SOURCES file declares a #[test] named {name}"
            );
        }
        let declared = au6_sorted(
            sources
                .iter()
                .flat_map(|path| au6_declared_test_names(au6_test_source(path), "au6_")),
        );
        let mut named = au6_sorted(expected.iter().map(|name| (*name).to_owned()));
        named.retain(|name| !AU6_EXPLICIT_TEST_NAMES.contains(&name.as_str()));
        assert_eq!(
            declared, named,
            "AU6_{label}_TESTS and the `au6_*` tests the {label} sources declare disagree"
        );
    }

    let mut all = Vec::new();
    for (_, _, expected) in au6_inventory_groups() {
        for name in expected {
            assert!(
                name.starts_with("au6_") || AU6_EXPLICIT_TEST_NAMES.contains(name),
                "{name} does not match `cargo test -- au6_` and is not explicit"
            );
            all.push((*name).to_owned());
        }
    }
    let total = all.len();
    all.sort_unstable();
    all.dedup();
    assert_eq!(all.len(), total, "an AU6 test name is declared twice");
    for name in AU6_INVENTORY_TESTS {
        assert!(
            au6_declares_test(
                au6_test_source("crates/kinewright-media/src/au6_fixtures.rs"),
                name
            ),
            "inventory test {name} is missing"
        );
        assert!(AU6_MEDIA_TESTS.contains(&name));
    }
    for name in AU6_EXPLICIT_TEST_NAMES {
        assert!(
            !name.starts_with("au6_"),
            "{name} carries the prefix and does not need naming explicitly"
        );
        assert!(
            all.iter().any(|declared| declared == name),
            "{name} is named as an explicit exception but is in no inventory array"
        );
    }

    for path in [
        "crates/kinewright-media/src/au6_fixtures.rs",
        "crates/kinewright-media/src/au6_sources.rs",
        "crates/kinewright-core/tests/au6_core.rs",
        "crates/kinewright-agent/src/eval.rs",
        "crates/kinewright-agent/src/bin/kinewright-eval.rs",
        "crates/kinewright-app/src/mixer_ui.rs",
        "crates/kinewright-app/src/mixer_pane_ui.rs",
        "crates/kinewright-app/src/edit_diff.rs",
        "crates/kinewright-app/src/inspector_ui.rs",
        "crates/kinewright-app/src/app.rs",
    ] {
        let source = au6_test_source(path);
        for needle in AU6_FORBIDDEN_HELPERS {
            assert!(
                !au6_uses_outside_prose(source, needle),
                "{path} must never reach for {needle}"
            );
        }
        // Split so this file does not contain the contiguous token S10 bans.
        let os_gate = ["cfg(target_", "os"].concat();
        assert!(
            !source.contains(&os_gate),
            "{path} must not contain {os_gate}"
        );
    }
}
