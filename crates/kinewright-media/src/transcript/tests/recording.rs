use super::*;
use crate::test_support::GeneratedMedia;
use kinewright_core::{AudioEdit, Operation, caption_cues, dialogue::Word};

fn movie(early: bool) -> GeneratedMedia {
    crate::initialize_ffmpeg().unwrap();
    GeneratedMedia::ffmpeg(
        "speech-clock",
        &[
            "-itsoffset",
            if early { "0.2" } else { "0" },
            "-f",
            "lavfi",
            "-i",
            "color=black:s=32x32:r=25:d=1",
            "-itsoffset",
            if early { "0" } else { "0.2" },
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
    )
}

fn mixed(file: &GeneratedMedia, source: Range<u64>) -> Document {
    let fps = Rational::new(25, 1).unwrap();
    let mut doc = fixture_document(fps);
    doc.media_pool[0].path = file.path().into();
    doc.media_pool[0].duration = TimeCode(25);
    doc.fps = fps;
    doc.tracks[0].kind = TrackKind::Audio;
    let clip = &mut doc.tracks[0].clips[0];
    clip.source_range = TimeCode::ZERO..TimeCode(25);
    clip.timeline_start = TimeCode::ZERO;
    let mut frame = clip.clone();
    frame.id = ClipId(10);
    frame.timeline_start = TimeCode(25);
    doc.tracks[0].clips.push(frame);
    doc.duration = TimeCode(50);
    let decoded_frames =
        crate::audio::decoded_audio_frames(file.path(), &ExportCancellation::default()).unwrap();
    for edit in [
        AudioEdit::Convert { decoded_frames },
        AudioEdit::Trim { source },
    ] {
        Operation::EditSampleAudio {
            clip: ClipId(9),
            edit,
        }
        .apply(&mut doc)
        .unwrap();
    }
    doc.validate().unwrap();
    doc
}

fn cached_words(doc: &Document, words: &[Word]) -> Vec<TimelineTranscriptWord> {
    let data = TempDirectory::new("recording-transcript");
    let service = TranscriptService::new(data.root().into()).unwrap();
    let asset = &doc.media_pool[0];
    let mut job = worker_job(&service.requests, &asset.path, asset.id.0);
    job.asset = asset.clone();
    test_store_source_transcript(
        data.root(),
        &sha256_file(&asset.path).unwrap(),
        asset.fps,
        asset.duration,
        crate::sound_profile::audio_stream(&asset.path).unwrap(),
        words,
    )
    .unwrap();
    let mut worker = TranscriptWorker::new(
        data.root().into(),
        service.root.clone(),
        service.requests.clone(),
    );
    let (arrived, _) = crossbeam_channel::bounded(1);
    let (_, released) = crossbeam_channel::bounded(1);
    *worker.inference_gate.lock().unwrap() = Some((arrived, released));
    worker.transcribe_asset(&job).unwrap();
    let _deny = crate::locator::DenyLocatorOpens::enter();
    service.timeline_words(doc, None).unwrap()
}

#[test]
fn recording_clock_keeps_delayed_speech_after_trim_and_frame_captions() {
    let file = movie(false);
    let doc = mixed(&file, 9_600..17_280);
    let settings =
        kinewright_core::output_review_default_settings(&doc, ExportCancellation::default());
    let mix = crate::export::mix_audio(&doc, &settings).unwrap();
    assert!(mix[..2 * 9_600].iter().all(|&x| x == 0.));
    assert!(
        mix[2 * 9_600..2 * 17_280]
            .chunks_exact(2)
            .all(|p| p == [0.25, -0.25])
    );
    let words = cached_words(
        &doc,
        &[Word {
            text: "here".into(),
            start_micros: 0,
            end_micros: 160_000,
        }],
    );
    assert_eq!(
        words
            .iter()
            .map(|w| (w.clip, w.project_start.0..w.project_end.0))
            .collect::<Vec<_>>(),
        [(ClipId(9), 5..9), (ClipId(10), 25..29)]
    );
    let cues = caption_cues(&words, doc.fps);
    assert_eq!(cues[0].start, TimeCode(5));
    assert_eq!(cues[1].start, TimeCode(25));
}
