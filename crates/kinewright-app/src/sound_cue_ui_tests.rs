use std::time::{Duration, Instant};

use kinewright_core::{
    Clip, ClipContent, ClipId, MAIN_TIMELINE, Marker, MarkerId, Operation, Rational, Track,
    TrackId, TrackKind,
};

use super::*;
use crate::app::in1_tests::{in1_harness, in1_shutdown, in1_silence_media_events};

const PICTURE: AssetId = AssetId(1);
const SOUND: AssetId = AssetId(2);

fn asset(id: AssetId, kind: MediaKind, frames: i64) -> MediaAsset {
    MediaAsset {
        remote_locator: None,
        id,
        path: format!("asset-{id}").into(),
        name: format!("asset-{id}"),
        duration: TimeCode(frames),
        fps: Rational::new(30, 1).unwrap(),
        kind,
        resolution: (kind == MediaKind::Video).then_some((1_920, 1_080)),
        source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
        color_description: kinewright_core::ColorDescription::default(),
        hdr_source_metadata: Vec::new(),
        assumed_from: None,
    }
}

/// One picture clip with a cut at frame 60, and a one second sound in the bin.
fn project() -> Document {
    let clip = |id, source: std::ops::Range<i64>, at| {
        let mut clip = Clip::showing(
            ClipId(id),
            ClipContent::Media,
            TimeCode(source.start)..TimeCode(source.end),
            TimeCode(at),
        );
        clip.asset = PICTURE;
        clip
    };
    let document = Document {
        tracks: vec![Track {
            id: TrackId(1),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![clip(1, 0..60, 0), clip(2, 100..220, 60)],
        }],
        media_pool: vec![
            asset(PICTURE, MediaKind::Video, 400),
            asset(SOUND, MediaKind::Audio, 30),
        ],
        fps: Rational::new(30, 1).unwrap(),
        resolution: (1_920, 1_080),
        duration: TimeCode(180),
        ..Document::default()
    };
    document.validate().expect("the fixture is a legal project");
    document
}

struct Bench {
    app: KinewrightApp,
    ctx: egui::Context,
    time: f64,
    _engine: Arc<kinewright_media::FfmpegMediaEngine>,
}

impl Bench {
    /// The dialog open for the sound, with the playhead on the cut.
    fn open() -> Self {
        Self::with_project(project())
    }

    fn with_project(project: Document) -> Self {
        let (mut app, engine) = in1_harness(project);
        in1_silence_media_events(&mut app);
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        app.focused_mut().position = TimeCode(60);
        app.open_sound_cue_dialog(SOUND);
        Self {
            app,
            ctx,
            time: 0.0,
            _engine: engine,
        }
    }

    fn settle(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut quiet = 0;
        while quiet < 6 {
            let before = self.app.focused().revision;
            std::thread::sleep(Duration::from_millis(10));
            self.app.poll_background(&self.ctx);
            quiet = if self.app.focused().revision == before {
                quiet + 1
            } else {
                0
            };
            assert!(Instant::now() < deadline, "the core never settled");
        }
        self.app.take_timeline_step(&self.ctx);
    }

    /// Draw one frame and return where the named controls are.
    fn frame(
        &mut self,
        events: Vec<egui::Event>,
        draw: impl Fn(&mut KinewrightApp, &mut egui::Ui),
    ) -> Vec<(String, egui::Rect)> {
        self.time += 0.05;
        let _ = crate::mixer_ui::take_strip_rects();
        let app = &mut self.app;
        let _ = self.ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 700.0),
                )),
                time: Some(self.time),
                events,
                ..Default::default()
            },
            |ui| draw(app, ui),
        );
        crate::mixer_ui::take_strip_rects()
    }

    fn dialog_frame(&mut self) {
        self.frame(Vec::new(), |app, ui| app.show_sound_cue_dialog(ui.ctx()));
    }

    fn click(&mut self, name: &str, draw: impl Fn(&mut KinewrightApp, &mut egui::Ui)) {
        // A window's first frames only measure and place it.
        self.frame(Vec::new(), &draw);
        self.frame(Vec::new(), &draw);
        let rects = self.frame(Vec::new(), &draw);
        let at = rects
            .iter()
            .find(|(held, _)| held == name)
            .unwrap_or_else(|| panic!("{name} is drawn: {rects:?}"))
            .1
            .center();
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        self.frame(vec![egui::Event::PointerMoved(at)], &draw);
        self.frame(vec![button(true)], &draw);
        self.frame(vec![button(false)], &draw);
        self.settle();
    }

    fn await_plan(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            self.dialog_frame();
            if self
                .app
                .sound_cue_dialog
                .as_ref()
                .unwrap()
                .planned
                .is_some()
            {
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn place(&mut self) {
        self.press_place();
        self.finish_place();
    }

    fn place_signal(&self) -> ExportCancellation {
        self.planned().verification.as_ref().unwrap().cancel.clone()
    }

    fn finish_place(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while self
            .app
            .sound_cue_dialog
            .as_ref()
            .and_then(|dialog| dialog.planned.as_ref()?.verification.as_ref())
            .is_some_and(|check| check.result.is_none())
        {
            self.dialog_frame();
            assert!(Instant::now() < deadline, "placement never finished");
            std::thread::sleep(Duration::from_millis(5));
        }
        self.settle();
    }

    fn press_place(&mut self) {
        self.click("sound_cue_place", |app, ui| {
            app.show_sound_cue_dialog(ui.ctx());
        });
    }

    fn settings(&mut self) -> &mut Settings {
        &mut self.app.sound_cue_dialog.as_mut().unwrap().settings
    }

    fn planned(&self) -> &Planned {
        let dialog = self.app.sound_cue_dialog.as_ref().unwrap();
        dialog.planned.as_ref().expect("the dialog has planned")
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        in1_shutdown(&mut self.app);
    }
}

fn sounds(document: &Document) -> Vec<&Clip> {
    document
        .tracks
        .iter()
        .flat_map(|track| &track.clips)
        .filter(|clip| clip.asset == SOUND)
        .collect()
}

#[test]
fn importing_a_sound_to_the_bin_leaves_only_the_placement_on_the_timeline() {
    let mut bench = Bench::open();
    let before = bench.app.focused().document.tracks.clone();
    let sound_id = AssetId(3);
    for kind in [MediaKind::Video, MediaKind::Audio] {
        let file = asset(sound_id, kind, 30);
        bench
            .app
            .probe_tx
            .send((
                bench.app.focused().id,
                file.path.clone(),
                Ok(file),
                crate::app::ImportSource::SoundForBin,
            ))
            .unwrap();
        bench.settle();
        let document = &bench.app.focused().document;
        assert_eq!(document.tracks, before);
        assert_eq!(document.asset(sound_id).is_some(), kind == MediaKind::Audio);
    }
    bench.app.open_sound_cue_dialog(sound_id);
    bench.place();
    let placed: Vec<_> = bench
        .app
        .focused()
        .document
        .tracks
        .iter()
        .flat_map(|track| &track.clips)
        .filter(|clip| clip.asset == sound_id)
        .collect();
    assert_eq!(placed.len(), 1);
    assert_eq!(placed[0].timeline_start, TimeCode(60));
}

#[test]
fn place_lands_the_impact_on_the_cut_and_one_undo_takes_it_all_back() {
    let mut bench = Bench::open();
    let before = bench.app.focused().document.tracks.clone();
    // 100 ms is three frames at 30 fps.
    bench.settings().impact_sample = sample_at(100.0);
    bench.settings().fade_out_frames = TimeCode(6);
    bench.place();
    assert!(bench.app.sound_cue_dialog.is_none());
    let document = Arc::clone(&bench.app.focused().document);
    let placed = sounds(&document);
    assert_eq!(placed.len(), 1, "{}", bench.app.status);
    assert_eq!(placed[0].timeline_start, TimeCode(57));
    assert_eq!(placed[0].source_range, TimeCode(0)..TimeCode(30));
    assert_eq!(placed[0].audio_gain_tenth_db, -140);
    assert_eq!(placed[0].audio_fade_out_frames, TimeCode(6));

    bench.app.undo();
    bench.settle();
    assert_eq!(bench.app.focused().document.tracks, before);
}

#[test]
fn a_refused_plan_and_playback_leave_place_disabled() {
    let mut bench = Bench::open();
    bench.app.focused_mut().position = TimeCode::ZERO;
    bench.settings().impact_sample = sample_at(500.0);
    let before = bench.app.focused().revision;
    bench.place();
    assert!(bench.planned().plan.is_err(), "it would start before zero");
    assert_eq!(bench.app.focused().revision, before);

    bench.app.focused_mut().position = TimeCode(60);
    bench.dialog_frame();
    assert!(bench.planned().plan.is_ok());
    bench.app.playing = true;
    assert!(bench.app.sound_cue_block().is_some());
    bench.place();
    assert!(bench.app.sound_cue_dialog.is_some());
    assert_eq!(bench.app.focused().revision, before);
}

#[test]
fn the_plan_follows_the_playhead_and_the_document() {
    let mut bench = Bench::open();
    bench.dialog_frame();
    assert_eq!(bench.planned().target, TimeCode(60));
    let first = Arc::clone(&bench.planned().document);

    bench.app.focused_mut().position = TimeCode(90);
    bench.dialog_frame();
    assert_eq!(bench.planned().target, TimeCode(90));

    bench.app.send_operation(Operation::AddMarker {
        marker: Marker {
            id: MarkerId(1),
            position: TimeCode(1),
            label: "Marker 1".to_owned(),
            color_token: 0,
        },
    });
    bench.settle();
    bench.dialog_frame();
    assert!(!Arc::ptr_eq(&first, &bench.planned().document));
    assert!(Arc::ptr_eq(
        bench.app.focused().view(),
        &bench.planned().document
    ));
}

#[test]
fn an_edit_that_lands_first_refuses_the_older_plan() {
    let mut bench = Bench::open();
    bench.dialog_frame();
    let stale = bench.app.focused().revision;
    bench.app.send_operation(Operation::AddMarker {
        marker: Marker {
            id: MarkerId(1),
            position: TimeCode(1),
            label: "Marker 1".to_owned(),
            color_token: 0,
        },
    });
    // The app has not heard of the marker yet, so it sends the plan it shows.
    assert_eq!(bench.app.focused().revision, stale);
    let dialog = bench.app.sound_cue_dialog.take().unwrap();
    bench.app.place_sound_cue(dialog, "asset-2");
    bench.settle();
    let document = &bench.app.focused().document;
    assert_eq!(document.markers.len(), 1);
    assert!(sounds(document).is_empty());
}

#[test]
fn another_project_timeline_or_studio_closes_the_dialog() {
    let mut bench = Bench::open();
    bench.app.sound_cue_dialog.as_mut().unwrap().session = u64::MAX;
    bench.dialog_frame();
    assert!(bench.app.sound_cue_dialog.is_none());

    bench.app.open_sound_cue_dialog(SOUND);
    bench.app.focused_mut().studio.mode = Mode::Studio;
    bench.dialog_frame();
    assert!(bench.app.sound_cue_dialog.is_none());
    bench.app.focused_mut().studio.mode = Mode::Editor;

    bench.app.open_sound_cue_dialog(SOUND);
    open_new_shot(&mut bench);
    bench.dialog_frame();
    assert!(bench.app.sound_cue_dialog.is_none());
}

fn open_new_shot(bench: &mut Bench) {
    let shot = bench.app.focused().document.next_composite_id().unwrap();
    bench.app.send_operation(Operation::AddComposite {
        composite: shot,
        name: "Shot".to_owned(),
    });
    bench.settle();
    bench.app.open_shot(shot);
    bench.app.take_timeline_step(&bench.ctx);
    assert_eq!(bench.app.focused().open_timeline(), shot);
}

#[test]
fn a_sound_placed_in_an_open_shot_stays_in_that_shot() {
    let mut bench = Bench::open();
    let main = bench.app.focused().document.tracks.clone();
    open_new_shot(&mut bench);
    bench.app.open_sound_cue_dialog(SOUND);
    bench.place();
    assert_eq!(sounds(bench.app.focused().view()).len(), 1);
    assert_eq!(bench.app.focused().document.tracks, main);
}

#[test]
fn the_media_bin_offers_placement_for_a_sound_and_not_for_a_picture() {
    let mut bench = Bench::open();
    bench.app.sound_cue_dialog = None;
    bench.app.focused_mut().cue_source_asset(PICTURE);
    let rects = bench.frame(Vec::new(), KinewrightApp::media_bin);
    assert!(rects.iter().all(|(name, _)| name != "media_place_sound"));

    bench.app.focused_mut().cue_source_asset(SOUND);
    bench.click("media_place_sound", KinewrightApp::media_bin);
    let dialog = bench.app.sound_cue_dialog.as_ref().expect("it opens");
    assert_eq!(dialog.asset, SOUND);
    assert_eq!(dialog.timeline, MAIN_TIMELINE);
    assert_eq!(dialog.settings.gain_tenth_db, -140);
}

#[test]
fn milliseconds_and_samples_agree_at_48_khz() {
    assert_eq!(sample_at(0.0), 0);
    assert_eq!(sample_at(-5.0), 0);
    assert_eq!(sample_at(100.0), 4_800);
    for sample in [1, 47, 4_801, 47_999] {
        assert_eq!(sample_at(milliseconds(sample)), sample);
    }
    assert_eq!(file_samples(&asset(SOUND, MediaKind::Audio, 30)), 48_000);
}

#[test]
fn rounding_is_named_only_when_the_hit_misses_the_frame() {
    assert_eq!(rounding_text(0), None);
    let late = rounding_text(48).unwrap();
    assert!(late.contains("1.00 ms late (48 samples)"), "{late}");
    let early = rounding_text(-1).unwrap();
    assert!(early.contains("0.02 ms early (1 sample)"), "{early}");
}

fn measured_bench() -> (Bench, kinewright_media::test_support::GeneratedMedia) {
    use kinewright_media::test_support::{GeneratedMedia, wav_f32};
    let file = GeneratedMedia::from_bytes("place", "wav", &wav_f32(&vec![0.25; 48_013], 48_000, 1));
    let mut document = project();
    let sound = &mut document.media_pool[1];
    sound.path = file.path().to_owned();
    sound.source_fingerprint = kinewright_media::source_fingerprint(file.path()).unwrap();
    (Bench::with_project(document), file)
}

#[test]
fn sample_button_places_the_measured_sound_without_moving_picture() {
    let (mut bench, _file) = measured_bench();
    let before = bench.app.focused().document.clone();
    bench.settings().impact_sample = 2_304;
    bench.click("sound_cue_exact", |app, ui| {
        app.show_sound_cue_dialog(ui.ctx());
    });
    bench.settings().fade_out_samples = 321;
    bench.await_plan();
    bench.place();
    let placed = &bench.app.focused().document;
    assert_eq!(placed.tracks[0], before.tracks[0]);
    let clips = sounds(placed);
    assert_eq!(clips.len(), 1);
    let audio = clips[0].sample_audio().unwrap();
    assert_eq!(audio.at + 2_304, 96_000);
    assert_eq!(audio.source, 0..48_013);
    assert_eq!(audio.envelope().unwrap().fade_out, 321);
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.app.focused().document, before);
}

#[test]
fn changing_project_cancels_pending_measurement_and_keeps_place_disabled() {
    let (mut bench, _file) = measured_bench();
    let hold = bench.app.focused().legacy_media().unwrap().hold_work();
    bench.click("sound_cue_exact", |app, ui| {
        app.show_sound_cue_dialog(ui.ctx());
    });
    bench.dialog_frame();
    hold.wait(1);
    bench.place();
    assert!(sounds(bench.app.focused().view()).is_empty());
    let dialog = bench.app.sound_cue_dialog.as_mut().unwrap();
    let cancel = dialog.measurement.as_ref().unwrap().cancel.clone();
    dialog.session = u64::MAX;
    bench.dialog_frame();
    assert!(bench.app.sound_cue_dialog.is_none());
    assert!(cancel.is_cancelled());
    drop(hold);
}

#[test]
fn sample_placement_refuses_unverified_audio_and_discards_a_stale_result() {
    let mut unverified = Bench::open();
    unverified.click("sound_cue_exact", |app, ui| {
        app.show_sound_cue_dialog(ui.ctx());
    });
    unverified.await_plan();
    assert!(unverified.planned().plan.is_err());
    unverified.place();
    assert!(sounds(unverified.app.focused().view()).is_empty());
    drop(unverified);

    let (mut bench, _file) = measured_bench();
    bench.click("sound_cue_exact", |app, ui| {
        app.show_sound_cue_dialog(ui.ctx());
    });
    bench.await_plan();
    assert!(bench.planned().plan.is_ok());
    let before = bench
        .app
        .sound_cue_dialog
        .as_ref()
        .unwrap()
        .measurement
        .as_ref()
        .unwrap()
        .cancel
        .clone();
    bench.app.send_operation(Operation::AddMarker {
        marker: Marker {
            id: MarkerId(1),
            position: TimeCode(10),
            label: "Marker".into(),
            color_token: 0,
        },
    });
    bench.settle();
    bench.dialog_frame();
    assert!(before.is_cancelled());
    bench.await_plan();
    assert!(bench.planned().plan.is_ok());
    assert!(Arc::ptr_eq(
        bench.app.focused().view(),
        &bench.planned().document
    ));
}

#[test]
fn place_sound_rechecks_the_wav_and_accepts_the_original_again() {
    use kinewright_media::test_support::wav_f32;

    let (mut bench, file) = measured_bench();
    let original = std::fs::read(file.path()).unwrap();
    let before = bench.app.focused().document.clone();
    let revision = bench.app.focused().revision;
    bench.app.focused_mut().position = TimeCode(65);
    bench.settings().impact_sample = 2_304;
    bench.click("sound_cue_exact", |app, ui| {
        app.show_sound_cue_dialog(ui.ctx());
    });
    bench.await_plan();
    assert_eq!(
        bench.planned().plan.as_ref().unwrap().at_sample,
        Some(101_696)
    );

    for length in [128, 48_013] {
        std::fs::write(file.path(), wav_f32(&vec![0.5; length], 48_000, 1)).unwrap();
        bench.place();
        assert_eq!(
            bench.app.focused().revision,
            revision,
            "placed replacement of {length} samples"
        );
        assert_eq!(bench.app.focused().document, before);
        assert!(bench.app.sound_cue_dialog.is_some());
    }
    std::fs::write(file.path(), original).unwrap();
    bench.place();
    let clips = sounds(bench.app.focused().view());
    assert_eq!(clips.len(), 1);
    let audio = clips[0].sample_audio().unwrap();
    assert_eq!(audio.at + 2_304, 104_000);
    assert_eq!(audio.source, 0..48_013);
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.app.focused().document, before);
}

fn ready_sample(bench: &mut Bench) {
    bench.settings().exact = true;
    bench.await_plan();
    assert!(bench.planned().plan.is_ok());
}

#[test]
fn a_revision_change_or_cancel_during_place_discards_the_pending_click() {
    let (mut bench, _file) = measured_bench();
    ready_sample(&mut bench);
    let grant = bench.app.focused().legacy_media().unwrap();
    let hold = grant.hold_work();
    bench.press_place();
    hold.wait(1);
    let signal = bench.place_signal();
    bench.app.send_operation(Operation::AddMarker {
        marker: Marker {
            id: MarkerId(1),
            position: TimeCode(10),
            label: "Marker".into(),
            color_token: 0,
        },
    });
    bench.settle();
    bench.dialog_frame();
    assert!(signal.is_cancelled());
    drop(hold);
    bench.await_plan();
    assert_eq!(bench.app.focused().document.markers.len(), 1);
    assert!(sounds(bench.app.focused().view()).is_empty());

    let hold = grant.hold_work();
    bench.press_place();
    hold.wait(1);
    let signal = bench.place_signal();
    bench.click("sound_cue_cancel", |app, ui| {
        app.show_sound_cue_dialog(ui.ctx());
    });
    assert!(bench.app.sound_cue_dialog.is_none());
    assert!(signal.is_cancelled());
    drop(hold);
    bench.settle();
    assert!(sounds(bench.app.focused().view()).is_empty());
}

#[test]
fn placement_in_a_shot_rechecks_the_recording_and_playhead_after_the_click() {
    use kinewright_media::test_support::wav_f32;
    let (mut bench, file) = measured_bench();
    open_new_shot(&mut bench);
    bench.app.open_sound_cue_dialog(SOUND);
    ready_sample(&mut bench);
    let before = bench.app.focused().document.clone();
    let original = std::fs::read(file.path()).unwrap();
    let hold = bench.app.focused().legacy_media().unwrap().hold_work();
    bench.press_place();
    hold.wait(1);
    std::fs::write(file.path(), wav_f32(&vec![0.5; 48_013], 48_000, 1)).unwrap();
    drop(hold);
    bench.finish_place();
    assert_eq!(bench.app.focused().document, before);
    std::fs::write(file.path(), original).unwrap();

    bench.press_place();
    let signal = bench.place_signal();
    bench.app.focused_mut().position = TimeCode(1);
    bench.dialog_frame();
    assert!(signal.is_cancelled());
    bench.settle();
    assert_eq!(bench.app.focused().document, before);
    bench.place();
    let clips = sounds(bench.app.focused().view());
    assert_eq!(clips.len(), 1);
    assert_eq!(clips[0].sample_audio().unwrap().at, 1_600);
    assert_eq!(bench.app.focused().document.tracks, before.tracks);
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.app.focused().document, before);
}

#[test]
fn exact_cue_paint_never_contacts_the_snapshot_owner_and_observes_local_revocation() {
    use kinewright_media::owned_io::{ManifestFonts, PlaybackInputs, ReadAuthority};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (mut bench, _file) = measured_bench();
    let origin = kinewright_core::MediaSourceOrigin::new_project();
    let ui_thread = std::thread::current().id();
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    let authority = ReadAuthority::new(
        origin.legacy_media().unwrap(),
        "sound cue".into(),
        Arc::new(move || {
            if std::thread::current().id() == ui_thread {
                observed.fetch_add(1, Ordering::SeqCst);
            }
            Ok(())
        }),
    );
    // No source is admitted. The worker must report the missing admission
    // independently of the local check that gates the Place button.
    let inputs = PlaybackInputs::admit(
        Arc::new(Document::default()),
        std::collections::BTreeMap::new(),
        Arc::new(kinewright_media::LutLibrary::default()),
        Arc::new(()),
        ManifestFonts::bind([]),
    )
    .unwrap()
    .with_read_authority(authority)
    .unwrap();
    bench.app.focused_mut().studio.manual_inputs = Some(Arc::new(inputs));
    calls.store(0, Ordering::SeqCst);
    bench.settings().exact = true;
    bench.dialog_frame();
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let signal = bench
        .app
        .sound_cue_dialog
        .as_ref()
        .unwrap()
        .measurement
        .as_ref()
        .unwrap()
        .cancel
        .clone();
    origin.revoke_legacy_media();
    bench.dialog_frame();
    assert!(signal.is_cancelled());
    assert!(
        bench
            .app
            .sound_cue_dialog
            .as_ref()
            .unwrap()
            .measurement
            .is_none()
    );
    assert!(sounds(bench.app.focused().view()).is_empty());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn suspended_measurement(compared: bool) {
        let (mut bench, file) = measured_bench();
        bench.settle();
        ready_sample(&mut bench);
        bench.press_place();
        let plan = bench.planned();
        assert_eq!(plan.target, bench.app.focused().position);
        assert!(Arc::ptr_eq(&plan.document, bench.app.focused().view()));
        // A/B advances the generation and suspends the dialog until review ends.
        if compared {
            bench.app.branch_review_generation += 1;
        }
        let dialog = bench.app.sound_cue_dialog.as_mut().unwrap();
        let check = dialog
            .planned
            .as_mut()
            .unwrap()
            .verification
            .as_mut()
            .unwrap();
        let reply = check.reply.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(reply.is_ok());
        check.result = Some(reply);
        let signal = check.cancel.clone();
        let original = std::fs::read(file.path()).unwrap();
        if compared {
            std::fs::write(file.path(), vec![0_u8; original.len()]).unwrap();
        }
        bench.dialog_frame();
        bench.settle();
        if compared {
            assert!(signal.is_cancelled());
            assert!(sounds(bench.app.focused().view()).is_empty());
            assert!(bench.app.sound_cue_dialog.is_some());
            bench.await_plan();
            assert!(bench.planned().plan.is_err());
            std::fs::write(file.path(), original).unwrap();
            bench.click("sound_cue_retry", |app, ui| {
                app.show_sound_cue_dialog(ui.ctx());
            });
            bench.await_plan();
            assert!(bench.planned().plan.is_ok());
            assert!(sounds(bench.app.focused().view()).is_empty());
            bench.place();
        }
        assert_eq!(sounds(bench.app.focused().view()).len(), 1);
    }

    #[test]
    fn a_verified_placement_cannot_resume_after_comparison() {
        suspended_measurement(false);
        suspended_measurement(true);
    }
}
