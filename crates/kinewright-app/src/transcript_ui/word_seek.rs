use super::*;
use crate::app::in1_tests::{in1_harness_with_engine, in1_shutdown};
use kinewright_core::{
    AudioEdit, Clip, ClipContent, MediaKind, Operation, Rational, Track, TrackId, TrackKind,
    dialogue::Word,
};
use kinewright_media::{
    FfmpegMediaEngine,
    test_support::{GeneratedMedia, TempDirectory},
};

fn delayed_recording(path: &std::path::Path) -> Document {
    let fps = Rational::new(25, 1).unwrap();
    let mut clip = Clip::showing(
        ClipId(1),
        ClipContent::Media,
        TimeCode::ZERO..TimeCode(25),
        TimeCode::ZERO,
    );
    clip.asset = AssetId(1);
    let mut document = Document {
        fps,
        duration: TimeCode(25),
        resolution: (32, 32),
        media_pool: vec![MediaAsset {
            id: AssetId(1),
            name: "Dialogue".into(),
            path: path.to_owned(),
            remote_locator: None,
            source_fingerprint: kinewright_media::source_fingerprint(path).unwrap(),
            duration: TimeCode(25),
            fps,
            kind: MediaKind::AudioVideo,
            resolution: Some((32, 32)),
            color_description: kinewright_core::ColorDescription::default(),
            hdr_source_metadata: Vec::new(),
            assumed_from: None,
        }],
        tracks: vec![Track {
            id: TrackId(1),
            name: None,
            kind: TrackKind::Audio,
            clips: vec![clip],
            sync_lock: true,
        }],
        ..Document::default()
    };
    for edit in [
        AudioEdit::Convert {
            decoded_frames: 38_400,
        },
        AudioEdit::Trim {
            source: 9600..38400,
        },
    ] {
        Operation::EditSampleAudio {
            clip: ClipId(1),
            edit,
        }
        .apply(&mut document)
        .unwrap();
    }
    document.validate().unwrap();
    document
}

#[test]
fn selected_asset_seeks_each_repeated_word_after_trimming_a_picture_offset() {
    let movie = GeneratedMedia::ffmpeg(
        "word-seek",
        &[
            "-f",
            "lavfi",
            "-i",
            "color=black:s=32x32:r=25:d=1",
            "-itsoffset",
            "0.2",
            "-f",
            "lavfi",
            "-i",
            "aevalsrc=0.25|-0.25:s=48000:n=960:d=0.6",
            "-c:v",
            "libx264",
            "-c:a",
            "pcm_s16le",
        ],
        "mkv",
    );
    let doc = delayed_recording(movie.path());
    let asset = doc.media_pool[0].clone();
    let data = TempDirectory::new("word-seek");
    let words = [0, 200_000].map(|start_micros| Word {
        text: "again".into(),
        start_micros,
        end_micros: start_micros + 160_000,
    });
    kinewright_media::test_store_source_transcript(
        data.root(),
        &kinewright_media::sha256_file(movie.path()).unwrap(),
        asset.fps,
        asset.duration,
        1,
        &words,
    )
    .unwrap();
    let engine = FfmpegMediaEngine::new_with_test_data_dir(
        FfmpegMediaEngine::test_gpu_context().unwrap(),
        data,
    )
    .unwrap();
    let (mut app, _engine) = in1_harness_with_engine(doc, Arc::new(engine));
    app.focused_mut().selected_clip = Some(ClipId(1));
    let analysis = app.focused().analysis();
    analysis.request_transcription(asset.clone());
    let transcript =
        kinewright_media::test_support::wait_for_transcript(analysis.as_ref(), &asset, false);
    let mapped = analysis
        .timeline_transcript(app.focused().view(), None)
        .unwrap();
    assert_eq!(
        transcript
            .words
            .iter()
            .map(|word| word.source_start.0)
            .collect::<Vec<_>>(),
        [0, 5]
    );
    assert_eq!(
        mapped
            .iter()
            .map(|word| word.project_start.0)
            .collect::<Vec<_>>(),
        [5, 10]
    );

    let ctx = egui::Context::default();
    let output = ctx.run_ui(egui::RawInput::default(), |ui| app.asset_transcript_ui(ui));
    let positions = output
        .shapes
        .iter()
        .filter_map(|shape| match &shape.shape {
            egui::epaint::Shape::Text(text) if text.galley.text() == "again" => {
                Some(text.pos + text.galley.size() * 0.5)
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(positions.len(), 2);
    for (index, expected) in [(1, 10), (0, 5)] {
        crate::ix1_tests::click_text(&ctx, positions[index], egui::PointerButton::Primary, |ui| {
            app.asset_transcript_ui(ui);
        });
        assert_eq!(app.program_position(), TimeCode(expected));
    }
    in1_shutdown(&mut app);
}
