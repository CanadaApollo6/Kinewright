use std::{
    collections::BTreeMap,
    error::Error,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::{Duration, Instant},
};

use kinewright_core::{
    Analysis, Clip, ClipId, Document, Effect, EffectId, Export, ExportCancellation, ExportSettings,
    MediaEvent, ParamValue, Playback, Rational, TimeCode, Track, TrackId, TrackKind, Transition,
};
use kinewright_media::FfmpegMediaEngine;
use kinewright_project::{load_document, write_project_document};

// This manual verifier deliberately keeps its complete preview/export scenario together.
#[allow(clippy::too_many_lines)]
fn main() -> Result<(), Box<dyn Error>> {
    let output_dir = std::env::args_os()
        .nth(1)
        .map_or_else(|| PathBuf::from("target/m4-manual"), PathBuf::from);
    fs::create_dir_all(&output_dir)?;
    let ffmpeg_name = if cfg!(windows) {
        "ffmpeg-testgen.exe"
    } else {
        "ffmpeg-testgen"
    };
    let ffmpeg = std::env::var_os("KINEWRIGHT_FFMPEG_TESTGEN_DIR").map_or_else(
        || {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../third_party/ffmpeg-testgen/bin")
                .join(ffmpeg_name)
        },
        |directory| PathBuf::from(directory).join("bin").join(ffmpeg_name),
    );
    let red_path = output_dir.join("red-source.mp4");
    let blue_path = output_dir.join("blue-source.mp4");
    generate_source(&ffmpeg, &red_path, "red", 440)?;
    generate_source(&ffmpeg, &blue_path, "blue", 660)?;

    let backend = Arc::new(FfmpegMediaEngine::new()?);
    let engine = backend.legacy_media(
        kinewright_core::MediaSourceOrigin::new_project()
            .legacy_media()
            .unwrap(),
        Arc::new(Document::default()),
    );
    let red = engine.probe(&red_path)?;
    let blue = engine.probe(&blue_path)?;
    let mut document = Document {
        investigator: None,
        imported_from: Vec::new(),
        motion_tracks: std::collections::BTreeMap::new(),
        composites: Vec::new(),
        opened: None,
        catalog: kinewright_core::MediaCatalog::default(),
        audio_mix: kinewright_core::AudioMix::default(),
        color_context: kinewright_core::ColorContext::default(),
        lut_assets: Vec::new(),
        model_assets: Vec::new(),
        blender_scenes: Vec::new(),
        tracks: vec![
            Track {
                id: TrackId(1),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![Clip {
                    enabled: true,
                    enabled_curve: None,
                    id: ClipId(1),
                    asset: red.id,
                    source_range: TimeCode(0)..TimeCode(60),
                    content: kinewright_core::ClipContent::Media,
                    timeline_start: TimeCode::ZERO,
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
                }],
            },
            Track {
                id: TrackId(2),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![Clip {
                    enabled: true,
                    enabled_curve: None,
                    id: ClipId(2),
                    asset: blue.id,
                    source_range: TimeCode(0)..TimeCode(60),
                    content: kinewright_core::ClipContent::Media,
                    timeline_start: TimeCode::ZERO,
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
                }],
            },
        ],
        media_pool: vec![red, blue],
        markers: Vec::new(),
        fps: Rational::new(30, 1)?,
        resolution: (128, 72),
        duration: TimeCode(60),
    };
    kinewright_core::Operation::AddEffect {
        clip: ClipId(2),
        effect: Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(1),
            name: "opacity".to_owned(),
            parameters: BTreeMap::from([("percent".to_owned(), ParamValue::Integer(65))]),
            keyframes: BTreeMap::new(),
        },
    }
    .apply(&mut document)?;
    kinewright_core::Operation::AddTransition {
        clip: ClipId(2),
        transition: Transition {
            name: "crossfade".into(),
            duration: TimeCode(15),
        },
    }
    .apply(&mut document)?;
    if write_fixture(&document, &output_dir.join("two-track.kinewright"))? != 1 {
        return Err("the pre-MO2 two-track fixture must stay v1".into());
    }
    // The MO2 fixture assertion: a blend on the same fixture stamps v2 and
    // survives the round trip, so this writer cannot mislabel MO2 content.
    let mut blended = document.clone();
    kinewright_core::Operation::SetClipBlendMode {
        clip: ClipId(2),
        blend_mode: kinewright_core::BlendMode::Screen,
    }
    .apply(&mut blended)?;
    if write_fixture(&blended, &output_dir.join("two-track-mo2.kinewright"))? != 2 {
        return Err("an MO2 fixture must stamp v2".into());
    }

    let frames = engine.frames();
    let events = engine.events();
    engine.set_document(Arc::new(document.clone()));
    for at in [TimeCode(0), TimeCode(7), TimeCode(30)] {
        engine.request_frame(at);
        let frame = receive_frame(&frames, &events, at)?;
        let center = usize::try_from(frame.width * (frame.height / 2) + frame.width / 2)? * 4;
        println!(
            "preview frame {} center={:?}",
            at.0,
            &frame.rgba[center..center + 4]
        );
    }

    engine.play(TimeCode::ZERO);
    let playback = wait_for_playback(engine.as_ref(), &events, TimeCode(8));
    engine.pause();
    match playback {
        Ok(()) => println!(
            "preview playback advanced through frame {}",
            engine.position().0
        ),
        Err(error) => println!("preview playback unavailable: {error}"),
    }

    let export_path = output_dir.join("two-track-export.mp4");
    let (progress, updates) = crossbeam_channel::unbounded();
    engine.export(
        &export_path,
        ExportSettings {
            fps: document.fps,
            resolution: document.resolution,
            delivery_color: kinewright_core::ColorContext::sdr_rec709().delivery,
            video_codec: "libx264".to_owned(),
            audio_codec: "aac".to_owned(),
            video_bitrate: 2_000_000,
            audio_bitrate: 192_000,
            loudness_normalization: None,
            cancellation: ExportCancellation::default(),
        },
        progress,
    )?;
    let final_progress = updates.try_iter().last().ok_or("no export progress")?;
    println!(
        "exported {} frames to {}",
        final_progress.completed_frames,
        export_path.display()
    );
    Ok(())
}

/// Write a fixture through the shared R7 envelope (MO2 R7, review 2 S6), never
/// a raw `Document` serialization, and prove the stamp: the file reopens as
/// the same document at the current format version, which
/// is returned.
fn write_fixture(document: &Document, path: &Path) -> Result<u32, Box<dyn Error>> {
    write_project_document(document, path, None)?;
    let (reopened, version, _) = load_document(path)?;
    let required = kinewright_core::PROJECT_FORMAT_VERSION;
    if reopened != *document || version != required {
        return Err(format!(
            "{} reopened as v{version}, expected the same document at v{required}",
            path.display()
        )
        .into());
    }
    Ok(version)
}

fn generate_source(
    ffmpeg: &Path,
    output: &Path,
    color: &str,
    frequency: u32,
) -> Result<(), Box<dyn Error>> {
    let video = format!("color=c={color}:size=128x72:rate=30:duration=2");
    let audio = format!("sine=frequency={frequency}:sample_rate=48000:duration=2");
    let status = Command::new(ffmpeg)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            &video,
            "-f",
            "lavfi",
            "-i",
            &audio,
            "-frames:v",
            "60",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            // Managed decode refuses untagged sources (CC1), which starved
            // the preview-frame wait into `Error: Timeout`: tag BT.709.
            "-vf",
            "setparams=range=limited:color_primaries=bt709:color_trc=bt709:colorspace=bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-colorspace",
            "bt709",
            "-color_range",
            "tv",
            "-c:a",
            "aac",
            "-shortest",
        ])
        .arg(output)
        .status()?;
    if !status.success() {
        return Err(format!("source generation failed for {}", output.display()).into());
    }
    Ok(())
}

/// The frame at `requested`, or the engine's own error rather than a bare
/// `Timeout` when the preview path fails.
fn receive_frame(
    frames: &crossbeam_channel::Receiver<kinewright_core::PreviewFrame>,
    events: &crossbeam_channel::Receiver<MediaEvent>,
    requested: TimeCode,
) -> Result<kinewright_core::FrameTexture, Box<dyn Error>> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        while let Ok(event) = events.try_recv() {
            if let Some(error) = event.error() {
                return Err(format!("preview frame {}: {error}", requested.0).into());
            }
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        match frames.recv_timeout(remaining.min(Duration::from_millis(50))) {
            Ok(frame) if frame.at == requested => return Ok(frame.texture),
            Err(crossbeam_channel::RecvTimeoutError::Timeout) if !remaining.is_zero() => {}
            Ok(_) => {}
            Err(error) => return Err(error.into()),
        }
    }
}

fn wait_for_playback(
    engine: &dyn Playback,
    events: &crossbeam_channel::Receiver<MediaEvent>,
    minimum: TimeCode,
) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        while let Ok(event) = events.try_recv() {
            if let Some(error) = event.error() {
                return Err(error.to_string());
            }
        }
        if engine.position() >= minimum {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Err(format!(
        "audio clock stopped at frame {} before frame {}",
        engine.position().0,
        minimum.0
    ))
}
