mod spectrum;
mod voice;

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use super::review_c2_inspector::texts;
use crate::app::{
    KinewrightApp,
    in1_tests::{in1_harness_with_engine, in1_shutdown, in1_silence_media_events},
};
use eframe::egui::{self, Event, Modifiers, PointerButton};
use kinewright_core::{
    AssetId, Clip, ClipContent, ClipId, Command, Document, LinkId, MediaAsset, MediaKind, Query,
    Rational, SampleAudio, TimeCode, Track, TrackId, TrackKind,
};
use kinewright_media::{
    FfmpegMediaEngine,
    test_support::{TempDirectory, wav_f32},
};

const AUDIO: ClipId = ClipId(2);
const PICTURE: ClipId = ClipId(1);

fn linked(root: &TempDirectory) -> Document {
    let fps = Rational::new(30_000, 1_001).unwrap();
    let path = root.path("take.wav");
    let mut samples = vec![0.0; 2 * 7_987];
    samples[2 * 3204] = 0.875;
    samples[2 * 3205 + 1] = -0.75;
    std::fs::write(&path, wav_f32(&samples, 48_000, 2)).unwrap();
    let track = |kind, id: ClipId| {
        let mut clip = Clip::showing(
            id,
            ClipContent::Media,
            TimeCode(2)..TimeCode(5),
            TimeCode(2),
        );
        clip.link = Some(LinkId(1));
        clip.picture_only = kind == TrackKind::Video;
        clip.asset = AssetId(1);
        Track {
            id: TrackId(id.0),
            kind,
            name: None,
            sync_lock: true,
            clips: vec![clip],
        }
    };
    let document = Document {
        tracks: vec![
            track(TrackKind::Video, PICTURE),
            track(TrackKind::Audio, AUDIO),
        ],
        media_pool: vec![MediaAsset {
            remote_locator: None,
            id: AssetId(1),
            name: "Take".into(),
            source_fingerprint: kinewright_media::source_fingerprint(&path).unwrap(),
            path,
            duration: TimeCode(5),
            fps,
            kind: MediaKind::AudioVideo,
            resolution: Some((160, 90)),
            color_description: kinewright_core::ColorDescription::default(),
            hdr_source_metadata: Vec::new(),
            assumed_from: None,
        }],
        fps,
        resolution: (160, 90),
        duration: TimeCode(5),
        ..Document::default()
    };
    document.validate().unwrap();
    document
}

struct Inspector {
    app: KinewrightApp,
    ctx: egui::Context,
    time: f64,
    _retire: crate::studio::tests::Retire,
    root: TempDirectory,
}

impl Inspector {
    fn new(change: impl FnOnce(&mut Document)) -> Self {
        let root = TempDirectory::new("sample-inspector");
        let mut document = linked(&root);
        change(&mut document);
        let engine = FfmpegMediaEngine::new_with_paced_test_audio(
            FfmpegMediaEngine::test_gpu_context().unwrap(),
            root.path("engine"),
        )
        .unwrap();
        let (mut app, engine) = in1_harness_with_engine(document, Arc::new(engine));
        let mut retire = crate::studio::tests::Retire::default();
        retire.arm(&engine);
        in1_silence_media_events(&mut app);
        let selected = if app.focused().view().clip(PICTURE).is_some() {
            PICTURE
        } else {
            AUDIO
        };
        app.focused_mut().select_clip(selected);
        app.focused_mut().position = TimeCode(2);
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut inspector = Self {
            app,
            ctx,
            time: 0.0,
            _retire: retire,
            root,
        };
        inspector.frame(vec![]);
        drop(std::mem::take(&mut inspector.app.media_workers));
        inspector.settle();
        inspector
    }

    fn frame(&mut self, events: Vec<Event>) -> egui::FullOutput {
        self.time += 0.05;
        self.ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(276.0, 1800.0),
                )),
                time: Some(self.time),
                events,
                ..Default::default()
            },
            |ui| {
                let _ = crate::mixer_ui::take_strip_rects();
                self.app.keyboard_shortcuts(ui.ctx());
                self.app.inspector(ui);
                self.app.sample_editor.finish_frame(ui.ctx());
            },
        )
    }

    fn settle(&mut self) {
        self.app
            .focused()
            .core
            .request(Command::Query(Query::Snapshot))
            .unwrap();
        self.app.poll_background(&self.ctx);
    }

    fn click_at(&mut self, pos: egui::Pos2) {
        self.frame(vec![Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            self.frame(vec![Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            }]);
        }
    }

    fn start_click(&mut self, name: &str) {
        self.frame(vec![]);
        let rows = texts(&self.frame(vec![]));
        let pos = rows
            .iter()
            .find(|(label, _)| label == name)
            .unwrap_or_else(|| {
                panic!(
                    "missing {name:?} among {:?}",
                    rows.iter().map(|row| &row.0).collect::<Vec<_>>()
                )
            })
            .1
            .center();
        self.click_at(pos);
        self.settle();
    }

    fn finish_worker(&mut self) -> egui::FullOutput {
        drop(std::mem::take(&mut self.app.media_workers));
        let out = self.frame(vec![]);
        self.settle();
        out
    }

    fn click(&mut self, name: &str) {
        self.start_click(name);
        self.finish_worker();
    }

    fn assert_cursor(&mut self, expected: &str) {
        let field = self.rect("sample_cursor");
        let rows = texts(&self.frame(vec![]));
        assert!(
            rows.iter()
                .any(|(text, rect)| text == expected && field.contains(rect.center())),
            "expected cursor {expected} in {field:?}, got {rows:?}"
        );
    }

    fn assert_changed(&mut self) -> egui::FullOutput {
        drop(std::mem::take(&mut self.app.media_workers));
        self.settle();
        let out = self.frame(vec![]);
        let rows = texts(&out);
        assert!(
            rows.iter()
                .any(|(s, _)| s.contains("recording has changed")),
            "{rows:?}"
        );
        out
    }

    fn replace_wav(&self, frames: usize) {
        let path = &self.doc().media_pool[0].path;
        let replacement = path.with_extension("replacement.wav");
        std::fs::write(&replacement, wav_f32(&vec![0.5; 2 * frames], 48_000, 2)).unwrap();
        std::fs::rename(replacement, path).unwrap();
    }

    fn rect(&mut self, name: &str) -> egui::Rect {
        self.frame(vec![]);
        crate::mixer_ui::take_strip_rects()
            .into_iter()
            .find(|(id, _)| id == name)
            .unwrap_or_else(|| panic!("missing {name}"))
            .1
    }

    fn enter(&mut self, field: &str, value: &str) {
        let pos = self.rect(field).center();
        self.click_at(pos);
        assert!(self.ctx.text_edit_focused());
        self.frame(vec![
            Event::Key {
                key: egui::Key::A,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::COMMAND,
            },
            Event::Paste(value.into()),
        ]);
    }

    fn convert(&mut self) {
        self.click("Edit in samples");
        let deadline = Instant::now() + Duration::from_secs(8);
        while self.doc().clip(AUDIO).unwrap().sample_audio().is_none() {
            let out = self.frame(vec![]);
            self.settle();
            assert!(
                Instant::now() < deadline,
                "conversion stalled: {}. Inspector: {:?}",
                self.app.status,
                texts(&out)
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn doc(&self) -> &Document {
        self.app.focused().view()
    }

    fn audio(&self, index: usize) -> &SampleAudio {
        self.doc().tracks[1].clips[index].sample_audio().unwrap()
    }
}

impl Drop for Inspector {
    fn drop(&mut self) {
        in1_shutdown(&mut self.app);
    }
}

#[test]
fn sample_editor_converts_the_linked_recording_and_splits_twice_inside_one_frame() {
    let mut ui = Inspector::new(|_| {});
    let picture = ui.doc().tracks[0].clone();
    let frames = ui.doc().tracks[1].clone();
    assert!(ui.doc().clip(AUDIO).unwrap().sample_audio().is_none());
    ui.convert();
    assert_eq!(ui.audio(0).source, 3203..7987);
    assert_eq!(ui.audio(0).decoded_frames, 7987);
    ui.app.undo();
    ui.settle();
    assert_eq!(ui.doc().tracks[1], frames);
    assert_eq!(ui.doc().tracks[0], picture);
    ui.app.redo();
    ui.settle();
    assert_eq!(ui.audio(0).source, 3203..7987);
    ui.click("+1");
    ui.click("Split");
    ui.click("Next");
    assert_eq!(ui.app.focused().selection.main(), Some(ClipId(3)));
    ui.click("+1");
    ui.click("Split");
    assert_eq!(ui.audio(0).project().unwrap(), 3203..3204);
    assert_eq!(ui.audio(1).project().unwrap(), 3204..3205);
    assert_eq!(ui.audio(2).project().unwrap(), 3205..7987);
    assert!(
        ui.doc().tracks[1]
            .clips
            .iter()
            .all(|c| c.timeline_start == TimeCode(2))
    );
    let bytes = serde_json::to_vec(ui.doc()).unwrap();
    let loaded: Document = serde_json::from_slice(&bytes).unwrap();
    loaded.validate().unwrap();
    assert_eq!(loaded.tracks[1], ui.doc().tracks[1]);
    ui.click("Prev");
    ui.click("Join next");
    assert_eq!(ui.audio(0).source, 3203..3205);
    ui.app.undo();
    ui.settle();
    assert_eq!(ui.doc().tracks[1], loaded.tracks[1]);
    ui.app.redo();
    ui.settle();
    assert_eq!(ui.audio(0).source, 3203..3205);
    assert_eq!(ui.doc().tracks[0], picture);
}

#[test]
fn sample_editor_moves_slips_trims_and_shapes_without_replacing_an_inherited_clock() {
    use kinewright_core::SampleGain;
    let mut ui = Inspector::new(|_| {});
    ui.convert();
    ui.click("1 →");
    assert_eq!(ui.audio(0).at, 3204);
    ui.click("← 1");
    assert_eq!(ui.audio(0).at, 3203);
    ui.enter("sample_move", "3217");
    ui.click("Move");
    assert_eq!(ui.audio(0).at, 3217);
    ui.enter("sample_in", "7");
    ui.click("Slip to in");
    assert_eq!(ui.audio(0).source, 7..4791);
    ui.enter("sample_in", "9");
    ui.enter("sample_out", "42");
    ui.click("Trim");
    assert_eq!(ui.audio(0).project().unwrap(), 3219..3252);
    assert_eq!(ui.audio(0).source, 9..42);
    ui.enter("sample_db", "-3.5");
    ui.click("Gain");
    assert_eq!(ui.doc().clip(AUDIO).unwrap().audio_gain_tenth_db, -35);
    ui.enter("sample_cursor", "3220");
    ui.enter("sample_db", "-6.1");
    ui.click("Set key");
    ui.enter("sample_fade_in", "4");
    ui.enter("sample_fade_out", "6");
    ui.click("Set fades");
    ui.enter("sample_cursor", "3224");
    ui.enter("sample_db", "-0.2");
    ui.click("Set key");
    let full = ui.audio(0).envelope().unwrap().clone();
    assert_eq!((full.fade_in, full.fade_out), (4, 6));
    assert_eq!(
        full.gain,
        [
            SampleGain {
                at: 1,
                tenth_db: -61
            },
            SampleGain {
                at: 5,
                tenth_db: -2
            }
        ]
    );
    ui.click("Prev key");
    ui.assert_cursor("3220");
    ui.click("Next key");
    ui.assert_cursor("3224");
    ui.click("Delete key");
    assert_eq!(ui.audio(0).envelope().unwrap().gain, full.gain[..1]);
    ui.app.undo();
    ui.settle();
    ui.enter("sample_cursor", "3221");
    ui.click("Split");
    ui.click("Next");
    ui.click("Set fades");
    ui.click("Set key");
    let mut right = full.clone();
    right.offset = 2;
    assert_eq!(ui.audio(1).envelope(), Some(&right));
    ui.click("Prev");
    ui.click("Join next");
    assert_eq!(ui.audio(0).envelope(), Some(&full));
}

#[test]
fn sample_editor_rejects_invalid_bounds_and_playback_without_losing_focus_or_audio() {
    let mut ui = Inspector::new(|_| {});
    ui.convert();
    let original = ui.doc().tracks.clone();
    ui.enter("sample_out", "7988");
    ui.click("Trim");
    let rows = texts(&ui.frame(vec![]));
    assert!(
        rows.iter().any(|(s, _)| s.contains("sample range")),
        "{rows:?}"
    );
    assert_eq!(ui.doc().tracks, original);
    ui.enter("sample_cursor", "3204");
    ui.frame(vec![Event::Key {
        key: egui::Key::Backspace,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    }]);
    ui.settle();
    assert_eq!(ui.doc().tracks, original);
    ui.click("Split");
    assert_eq!(ui.doc().tracks, original);
    ui.app.playing = true;
    ui.click("1 →");
    assert_eq!(ui.doc().tracks, original);
    ui.app.playing = false;
    ui.click("1 →");
    assert_eq!(ui.audio(0).at, 3204);
}

#[test]
fn sample_editor_skips_a_late_conversion_after_selection_or_revision_changes() {
    for change_selection in [true, false] {
        let mut ui = Inspector::new(|_| {});
        ui.start_click("Edit in samples");
        if change_selection {
            ui.app.focused_mut().select_clip(AUDIO);
        } else {
            ui.app
                .send_operations(vec![super::clip_audio_operation(AUDIO, -40, 0, 0)]);
            ui.settle();
            assert_eq!(ui.doc().clip(AUDIO).unwrap().audio_gain_tenth_db, -40);
        }
        let workers = std::mem::take(&mut ui.app.media_workers);
        drop(workers);
        for _ in 0..3 {
            ui.frame(vec![]);
            ui.settle();
        }
        assert!(ui.doc().clip(AUDIO).unwrap().sample_audio().is_none());
    }
}

fn converted(doc: &mut Document) {
    kinewright_core::Operation::EditSampleAudio {
        clip: AUDIO,
        edit: kinewright_core::AudioEdit::Convert {
            decoded_frames: 7987,
        },
    }
    .apply(doc)
    .unwrap();
}

#[test]
fn sample_editor_reopened_wave_draws_both_channels_and_click_hits_the_exact_sample() {
    let mut ui = Inspector::new(converted);
    for _ in 0..5 {
        ui.click("+");
    }
    let rect = ui.rect("sample_wave").shrink(4.0);
    let left = egui::pos2(
        rect.left() + rect.width() / 15.0,
        rect.top() + rect.height() * (0.25 - 0.23 * 0.875),
    );
    let right = egui::pos2(
        rect.left() + 2.0 * rect.width() / 15.0,
        rect.top() + rect.height() * (0.75 + 0.23 * 0.75),
    );
    drop(std::mem::take(&mut ui.app.media_workers));
    let out = ui.frame(vec![]);
    let rows = texts(&out);
    assert!(
        rows.iter().any(|(text, _)| text == "16 samples"),
        "{rows:?}"
    );
    for expected in [left, right] {
        assert!(
            out.shapes
                .iter()
                .any(|s| matches!(&s.shape, egui::Shape::Circle(c)
            if c.fill == crate::theme::color::ACCENT && c.center.distance(expected) < 0.1)),
            "missing stereo impulse at {expected:?}: {rows:?}"
        );
    }
    for (label, rect) in rows.iter().take_while(|(label, _)| label != "Take") {
        assert!(
            rect.left() >= -1.0 && rect.right() <= 277.0,
            "{label} at {rect:?}"
        );
    }
    ui.click_at(left);
    ui.click("Split");
    assert_eq!(ui.audio(0).source, 3203..3204);
    assert_eq!(ui.audio(1).source, 3204..7987);
}

#[test]
fn sample_editor_loop_targets_the_containing_frame_and_leaves_the_transport_in_place() {
    let mut ui = Inspector::new(|doc| {
        doc.tracks[0].clips.clear();
        doc.tracks[1].clips[0].link = None;
        doc.media_pool[0].kind = MediaKind::Audio;
        doc.media_pool[0].resolution = None;
        converted(doc);
    });
    ui.enter("sample_cursor", "6406");
    ui.click("+");
    ui.click("+");
    ui.assert_cursor("6406");
    assert!(
        texts(&ui.frame(vec![]))
            .iter()
            .any(|(s, _)| s == "299 samples")
    );
    ui.click("Loop");
    assert!(ui.app.edit_loop.is_some(), "{}", ui.app.status);
    assert!(!ui.app.playing);
    drop(std::mem::take(&mut ui.app.media_workers));
    ui.app.update_edit_loop(&ui.ctx);
    drop(std::mem::take(&mut ui.app.media_workers));
    ui.app.update_edit_loop(&ui.ctx);
    assert!(ui.app.edit_loop.is_some(), "{}", ui.app.status);
    let monitor = ui.ctx.run_ui(egui::RawInput::default(), |root| {
        ui.app.edit_loop_monitor(root);
    });
    assert!(texts(&monitor).iter().any(|(s, _)| s == "00:00:00:04"));
    assert!(monitor.shapes.iter().any(|shape| matches!(&shape.shape,
        egui::Shape::Rect(rect) if rect.fill == crate::theme::color::TEXT_SECONDARY && rect.rect.height() > 25.0
    )), "missing peak in the loop monitor");
    ui.click("1 →");
    assert_eq!(ui.audio(0).at, 3203);
    ui.click("Stop loop");
    assert!(ui.app.edit_loop.is_none());
    ui.assert_cursor("6406");
    assert!(
        texts(&ui.frame(vec![]))
            .iter()
            .any(|(s, _)| s == "299 samples")
    );
    ui.click("Split");
    assert_eq!(ui.audio(1).at, 6406);
    assert_eq!(ui.app.focused().position, TimeCode(2));
}

#[test]
fn sample_editor_rejects_incompatible_frame_fades_without_changing_the_clip() {
    let mut ui = Inspector::new(|doc| doc.tracks[1].clips[0].audio_fade_in_frames = TimeCode(1));
    let original = ui.doc().tracks.clone();
    ui.start_click("Edit in samples");
    ui.finish_worker();
    ui.finish_worker();
    let rows = texts(&ui.frame(vec![]));
    assert!(
        rows.iter().any(|(s, _)| s.contains("frame fades")),
        "{rows:?}"
    );
    assert_eq!(ui.doc().tracks, original);
}

#[test]
fn sample_editor_cancel_drops_a_pending_measurement_and_allows_a_retry() {
    let mut ui = Inspector::new(|_| {});
    let hold = ui.app.focused().legacy_media().unwrap().hold_work();
    ui.start_click("Edit in samples");
    hold.wait(1);
    ui.start_click("Cancel");
    drop(hold);
    drop(std::mem::take(&mut ui.app.media_workers));
    ui.frame(vec![]);
    ui.settle();
    assert!(ui.doc().clip(AUDIO).unwrap().sample_audio().is_none());
    ui.convert();
    assert_eq!(ui.audio(0).source, 3203..7987);
}

#[test]
fn sample_editor_rejects_a_changed_recording() {
    let mut changed = Inspector::new(|doc| {
        doc.media_pool[0].source_fingerprint.content_sha256 = Some("a".repeat(64));
    });
    changed.start_click("Edit in samples");
    drop(std::mem::take(&mut changed.app.media_workers));
    let rows = texts(&changed.frame(vec![]));
    changed.settle();
    assert!(
        rows.iter()
            .any(|(s, _)| s.contains("recording has changed")),
        "{rows:?}"
    );
    assert!(changed.doc().clip(AUDIO).unwrap().sample_audio().is_none());
}

fn studio_inspector(fixtures: &mut crate::studio::tests::Fixtures) -> Inspector {
    let mut ui = Inspector::new(|_| {});
    crate::studio::tests::attach(&mut ui.app, fixtures.owners.remove(0));
    ui.app.sync_studio_selection();
    let deadline = Instant::now() + Duration::from_secs(30);
    while ui.app.focused().ja1.is_none() || ui.app.focused().studio.manual_inputs.is_none() {
        ui.app.poll_background(&ui.ctx);
        assert!(
            Instant::now() < deadline,
            "manual playback unavailable: {}",
            ui.app.status
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    drop(std::mem::take(&mut ui.app.media_workers));
    ui.settle();
    ui.app.focused_mut().select_clip(AUDIO);
    ui
}

#[test]
fn sample_editor_uses_certified_audio_and_locks_the_frozen_studio_version() {
    // The fixture replaces its external file with a different recording after admission.
    let mut fixtures = crate::studio::tests::fixtures();
    let context = Arc::clone(&fixtures.contexts[0]);
    let mut ui = studio_inspector(&mut fixtures);
    let picture = ui.doc().tracks[0].clone();
    ui.convert();
    assert_eq!(ui.audio(0).decoded_frames, 24_000);
    assert_eq!(ui.doc().tracks[0], picture);
    let status = texts(&ui.frame(vec![]));
    assert!(!status.iter().any(|(label, _)| label == "UNREADABLE"));
    for _ in 0..6 {
        ui.click("+");
    }
    drop(std::mem::take(&mut ui.app.media_workers));
    let plot = ui.rect("sample_wave");
    let out = ui.frame(vec![]);
    assert!(
        out.shapes
            .iter()
            .any(|shape| matches!(&shape.shape, egui::Shape::Circle(c)
        if c.fill == crate::theme::color::ACCENT && plot.contains(c.center))),
        "{:?}",
        texts(&out)
    );
    let original = ui.doc().tracks.clone();
    ui.app.install_studio_context(context).unwrap();
    ui.click("1 →");
    assert_eq!(ui.doc().tracks, original);
}

fn paged_recording(doc: &mut Document) {
    let mut samples = vec![0.; 57_023 * 2];
    samples[51_204 * 2] = 0.5;
    let asset = &mut doc.media_pool[0];
    std::fs::write(&asset.path, wav_f32(&samples, 48_000, 2)).unwrap();
    asset.source_fingerprint = kinewright_media::source_fingerprint(&asset.path).unwrap();
    asset.duration = TimeCode(36);
    for track in &mut doc.tracks {
        track.clips[0].source_range.end = TimeCode(36);
    }
    doc.duration = TimeCode(36);
    kinewright_core::Operation::EditSampleAudio {
        clip: AUDIO,
        edit: kinewright_core::AudioEdit::Convert {
            decoded_frames: 57_023,
        },
    }
    .apply(doc)
    .unwrap();
}

#[test]
fn sample_editor_pages_beyond_one_second_and_reads_the_requested_source_slice() {
    let mut ui = Inspector::new(paged_recording);

    let rows = texts(&ui.frame(vec![]));
    assert!(rows.iter().any(|(s, _)| s == "48000 samples"));
    drop(std::mem::take(&mut ui.app.media_workers));
    ui.click("›");
    for _ in 0..6 {
        ui.click("+");
    }
    let plot = ui.rect("sample_wave").shrink(4.0);
    drop(std::mem::take(&mut ui.app.media_workers));
    let out = ui.frame(vec![]);
    let impulse = egui::pos2(
        plot.left() + 9.0 * plot.width() / 15.,
        plot.top() + 0.135 * plot.height(),
    );
    assert!(
        out.shapes
            .iter()
            .any(|s| matches!(&s.shape, egui::Shape::Circle(c)
        if c.fill == crate::theme::color::ACCENT && c.center.distance(impulse) < 0.1)),
        "{:?}",
        texts(&out)
    );
    ui.click_at(impulse);
    ui.click("Split");
    assert_eq!(ui.audio(1).source, 51_204..57_023);
}

#[test]
fn sample_editor_drag_uses_the_release_sample_for_split() {
    let mut ui = Inspector::new(converted);
    for _ in 0..5 {
        ui.click("+");
    }
    let plot = ui.rect("sample_wave").shrink(4.0);
    let at = |offset: f32| egui::pos2(plot.left() + offset * plot.width() / 15.0, plot.center().y);
    let button = |pos, pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    ui.frame(vec![Event::PointerMoved(at(0.0)), button(at(0.0), true)]);
    ui.frame(vec![Event::PointerMoved(at(1.0))]);
    ui.frame(vec![Event::PointerMoved(at(2.0)), button(at(2.0), false)]);
    ui.click("Split");
    assert_eq!(ui.audio(0).source, 3203..3205);
    assert_eq!(ui.audio(1).source, 3205..7987);
}

#[test]
fn sample_editor_checks_again_when_consuming_a_completed_measurement() {
    for frames in [4000, 7987] {
        let mut ui = Inspector::new(|_| {});
        let original = ui.doc().tracks.clone();
        ui.start_click("Edit in samples");
        drop(std::mem::take(&mut ui.app.media_workers));
        ui.replace_wav(frames);
        ui.frame(vec![]);
        ui.finish_worker();
        assert!(
            ui.doc().clip(AUDIO).unwrap().sample_audio().is_none(),
            "converted after replacement with {frames} frames"
        );
        assert_eq!(ui.doc().tracks, original);
        ui.assert_changed();
    }
}

fn has_waveform(out: &egui::FullOutput, plot: egui::Rect) -> bool {
    out.shapes.iter().any(|s| {
        matches!(&s.shape,
            egui::Shape::LineSegment { points, stroke }
            if stroke.color == crate::theme::color::ACCENT && plot.contains(points[0])
        )
    })
}

#[test]
fn sample_editor_never_displays_a_replacement_on_the_next_waveform_page() {
    for frames in [57_023, 4000] {
        let mut ui = Inspector::new(paged_recording);
        let plot = ui.rect("sample_wave");
        assert!(has_waveform(&ui.finish_worker(), plot));
        ui.replace_wav(frames);
        ui.click("›");
        ui.assert_cursor("51203");
        let out = ui.finish_worker();
        assert!(
            !has_waveform(&out, plot),
            "painted a replacement with {frames} frames"
        );
        ui.assert_changed();
        ui.click("Split");
        assert_eq!(ui.doc().tracks[1].clips.len(), 1);
    }
}

#[test]
fn sample_editor_rechecks_split_even_with_a_cached_verified_waveform() {
    for frames in [4000, 7987] {
        let mut ui = Inspector::new(converted);
        ui.click("+1");
        let plot = ui.rect("sample_wave");
        assert!(has_waveform(&ui.finish_worker(), plot));
        ui.replace_wav(frames);
        ui.click("Split");
        assert_eq!(
            ui.doc().tracks[1].clips.len(),
            1,
            "split after replacement with {frames} frames"
        );
        assert!(!has_waveform(&ui.assert_changed(), plot));
    }
}

#[test]
fn sample_editor_drops_a_checked_split_when_its_target_or_access_changes() {
    for change in [
        "selection",
        "revision",
        "session",
        "authority",
        "comparison",
        "playing",
        "cancel",
    ] {
        let mut ui = Inspector::new(converted);
        ui.click("+1");
        let hold =
            (change == "cancel").then(|| ui.app.focused().legacy_media().unwrap().hold_work());
        ui.start_click("Split");
        if let Some(hold) = &hold {
            hold.wait(1);
        } else {
            drop(std::mem::take(&mut ui.app.media_workers));
        }
        assert_eq!(ui.doc().tracks[1].clips.len(), 1, "sent before check");
        match change {
            "selection" => ui.app.focused_mut().select_clip(AUDIO),
            "revision" => {
                ui.app
                    .send_operations(vec![super::clip_audio_operation(AUDIO, -40, 0, 0)]);
                ui.settle();
                assert_eq!(ui.doc().clip(AUDIO).unwrap().audio_gain_tenth_db, -40);
            }
            "session" => ui.app.focused_mut().id += 1,
            "authority" => ui.app.focused().source_admission.revoke_legacy_media(),
            "comparison" => ui.app.branch_review_generation += 1,
            "playing" => ui.app.playing = true,
            "cancel" => ui.start_click("Cancel"),
            _ => unreachable!(),
        }
        drop(hold);
        ui.finish_worker();
        ui.app.playing = false;
        ui.finish_worker();
        assert_eq!(ui.doc().tracks[1].clips.len(), 1, "{change}");
    }
}

#[test]
fn sample_editor_refresh_during_measurement_keeps_the_conversion() {
    let mut ui = Inspector::new(|_| {});
    ui.start_click("Edit in samples");
    drop(std::mem::take(&mut ui.app.media_workers));
    let asset = ui.doc().media_pool[0].clone();
    ui.app.force_source_edit_media_revalidation(&asset).unwrap();
    ui.frame(vec![]);
    ui.finish_worker();
    ui.finish_worker();
    ui.finish_worker();
    assert!(ui.doc().clip(AUDIO).unwrap().sample_audio().is_some());
}

#[test]
fn sample_editor_refresh_during_verification_keeps_the_split() {
    let mut ui = Inspector::new(converted);
    ui.click("+1");
    ui.start_click("Split");
    drop(std::mem::take(&mut ui.app.media_workers));
    let asset = ui.doc().media_pool[0].clone();
    ui.app.force_source_edit_media_revalidation(&asset).unwrap();
    ui.frame(vec![]);
    ui.finish_worker();
    ui.finish_worker();
    ui.finish_worker();
    assert_eq!(ui.doc().tracks[1].clips.len(), 2);
}

#[test]
fn sample_editor_paint_never_contacts_the_snapshot_owner_but_conversion_does() {
    use kinewright_media::owned_io::ReadAuthority;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let mut fixtures = crate::studio::tests::fixtures();
    let mut ui = studio_inspector(&mut fixtures);
    let fixture = ui.app.focused().studio.manual_inputs.as_ref().unwrap();
    let inputs = fixture
        .with_document(ui.app.focused().document.clone())
        .unwrap();
    let origin = kinewright_core::MediaSourceOrigin::new_project();
    let ui_thread = std::thread::current().id();
    let calls = Arc::new([AtomicUsize::new(0), AtomicUsize::new(0)]);
    let observed = calls.clone();
    let authority = ReadAuthority::new(
        origin.legacy_media().unwrap(),
        "Inspector".into(),
        Arc::new(move || {
            let on_worker = usize::from(std::thread::current().id() != ui_thread);
            observed[on_worker].fetch_add(1, Ordering::SeqCst);
            Ok(())
        }),
    );
    ui.app.focused_mut().studio.manual_inputs =
        Some(Arc::new(inputs.with_read_authority(authority).unwrap()));
    calls[0].store(0, Ordering::SeqCst);
    ui.frame(vec![]);
    drop(std::mem::take(&mut ui.app.media_workers));
    ui.settle();
    assert_eq!(calls[0].load(Ordering::SeqCst), 0);
    calls[1].store(0, Ordering::SeqCst);
    ui.start_click("Edit in samples");
    drop(std::mem::take(&mut ui.app.media_workers));
    assert!(calls[1].load(Ordering::SeqCst) > 0);
    assert_eq!(calls[0].load(Ordering::SeqCst), 0);
    origin.revoke_legacy_media();
    ui.finish_worker();
    ui.finish_worker();
    assert!(ui.doc().clip(AUDIO).unwrap().sample_audio().is_none());
}

#[test]
fn sample_editor_split_finishes_when_every_check_crosses_a_refresh() {
    let mut ui = Inspector::new(converted);
    ui.click("+1");
    ui.start_click("Split");
    let asset = ui.doc().media_pool[0].clone();
    // A full source scan may take longer than the status cache lifetime.
    // Expire the status on every scan and let each refresh finish.
    for _ in 0..3 {
        drop(std::mem::take(&mut ui.app.media_workers));
        ui.app.force_source_edit_media_revalidation(&asset).unwrap();
        ui.frame(vec![]);
        ui.finish_worker();
        ui.finish_worker();
        if ui.doc().tracks[1].clips.len() == 2 {
            break;
        }
    }
    assert_eq!(ui.doc().tracks[1].clips.len(), 2);
    assert_eq!(ui.audio(1).at, 3204);
}

#[test]
fn sample_editor_rechecks_the_studio_object_after_refresh_before_splitting() {
    use std::io::Write as _;

    for damage in [false, true] {
        let mut fixtures = crate::studio::tests::fixtures();
        let mut ui = studio_inspector(&mut fixtures);
        ui.convert();
        ui.click("+1");
        let asset = ui.doc().media_pool[0].clone();
        let original = ui.doc().tracks.clone();
        let revision = ui.app.focused().revision;
        ui.start_click("Split");
        drop(std::mem::take(&mut ui.app.media_workers));
        // The worker has verified the pinned descriptor. The Inspector hasn't
        // polled its reply yet, and an availability refresh has just started.
        ui.app.force_source_edit_media_revalidation(&asset).unwrap();
        ui.frame(vec![]);
        if damage {
            let object = fixtures
                .root
                .path("c2-red.kinewright-assets/studio/objects")
                .join(asset.source_fingerprint.content_sha256.as_deref().unwrap());
            assert_eq!(
                std::fs::metadata(&object).unwrap().len(),
                asset.source_fingerprint.byte_len.unwrap()
            );
            std::fs::OpenOptions::new()
                .append(true)
                .open(object)
                .unwrap()
                .write_all(&[0])
                .unwrap();
        }
        ui.finish_worker();
        ui.finish_worker();
        let out = ui.finish_worker();
        if damage {
            assert_eq!(
                ui.app.focused().revision,
                revision,
                "Split committed despite an altered Studio recording"
            );
            assert_eq!(ui.doc().tracks, original);
            assert!(
                texts(&out)
                    .iter()
                    .any(|(label, _)| label.contains("changed") || label.contains("damaged")),
                "{:?}",
                texts(&out)
            );
        } else {
            assert_ne!(ui.app.focused().revision, revision);
            assert_eq!(ui.doc().tracks[1].clips.len(), 2);
        }
    }
}

#[test]
fn sample_editor_caption_readiness_follows_the_current_take() {
    use crate::captions::caption_readiness;
    use kinewright_core::TranscriptStatus::{NoSpeech, Queued};
    let root = TempDirectory::new("sample-caption-readiness");
    let mut doc = linked(&root);
    converted(&mut doc);
    let mut replacement = doc.media_pool[0].clone();
    replacement.id = AssetId(2);
    replacement.kind = MediaKind::Audio;
    replacement.resolution = None;
    replacement.path = root.path("replacement.wav");
    replacement.name = "Replacement".into();
    doc.media_pool.push(replacement);
    doc.tracks[1].clips[0].asset = AssetId(2);
    doc.validate().unwrap();
    assert_eq!(
        caption_readiness(&doc, &[NoSpeech, Queued]),
        Err("Transcript is not ready for Replacement".to_owned())
    );
    assert_eq!(caption_readiness(&doc, &[Queued, NoSpeech]), Ok(()));
    doc.tracks.remove(0);
    doc.tracks[0].clips[0].link = None;
    doc.validate().unwrap();
    assert_eq!(caption_readiness(&doc, &[Queued, NoSpeech]), Ok(()));
    doc.tracks[0].clips[0].asset = AssetId(1);
    assert_eq!(
        caption_readiness(&doc, &[Queued, NoSpeech]),
        Err("Transcript is not ready for Take".to_owned())
    );
}
