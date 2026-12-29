use std::time::{Duration, Instant};

use kinewright_core::{
    AssetId, Clip, LinkId, Marker, MarkerId, MediaAsset, MediaKind, Rational, TimelineRevision,
};

use super::*;
use crate::app::in1_tests::{in1_harness, in1_shutdown, in1_silence_media_events};
use crate::app::{KinewrightApp, MaterialTab};

const V1: TrackId = TrackId(1);
const A1: TrackId = TrackId(2);

fn clip(id: u64, at: i64, link: Option<u64>) -> Clip {
    let mut clip = Clip::showing(
        ClipId(id),
        ClipContent::Media,
        TimeCode(100)..TimeCode(160),
        TimeCode(at),
    );
    clip.asset = AssetId(1);
    clip.link = link.map(LinkId);
    clip
}

fn asset(id: u64, kind: MediaKind) -> MediaAsset {
    MediaAsset {
        remote_locator: None,
        id: AssetId(id),
        path: format!("asset-{id}.mp4").into(),
        name: format!("asset-{id}.mp4"),
        duration: TimeCode(400),
        fps: Rational::new(30, 1).unwrap(),
        kind,
        resolution: Some((1_920, 1_080)),
        source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
        color_description: kinewright_core::ColorDescription::default(),
        hdr_source_metadata: Vec::new(),
        assumed_from: None,
    }
}

/// Two linked picture and sound pairs, one after the other: clips 1 and 2 at
/// frame 60, clips 3 and 4 at frame 180.
fn project() -> Document {
    let fps = Rational::new(30, 1).unwrap();
    let track = |id, kind, clips| Track {
        id,
        kind,
        name: None,
        sync_lock: true,
        clips,
    };
    let document = Document {
        tracks: vec![
            track(
                V1,
                TrackKind::Video,
                vec![clip(1, 60, Some(1)), clip(3, 180, Some(2))],
            ),
            track(
                A1,
                TrackKind::Audio,
                vec![clip(2, 60, Some(1)), clip(4, 180, Some(2))],
            ),
        ],
        media_pool: vec![asset(1, MediaKind::AudioVideo)],
        fps,
        resolution: (1_920, 1_080),
        duration: TimeCode(240),
        ..Document::default()
    };
    document.validate().expect("the fixture is a legal project");
    document
}

pub(crate) struct Bench {
    pub(crate) app: KinewrightApp,
    pub(crate) ctx: egui::Context,
    time: f64,
    rects: Vec<(String, egui::Rect)>,
    _engine: Arc<kinewright_media::FfmpegMediaEngine>,
}

impl Bench {
    pub(crate) fn new() -> Self {
        let (mut app, engine) = in1_harness(project());
        in1_silence_media_events(&mut app);
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        Self {
            app,
            ctx,
            time: 0.0,
            rects: Vec::new(),
            _engine: engine,
        }
    }

    /// A project with clips 1 and 2 made into a shot. Returns the shot.
    pub(crate) fn with_shot() -> (Self, CompositeId) {
        let mut bench = Self::new();
        bench.app.focused_mut().select_clip(ClipId(1));
        bench.app.make_composite_shot();
        bench.settle();
        let shot = bench.real().composites[0].id;
        (bench, shot)
    }

    /// Let the core answer until it has been quiet for a while.
    pub(crate) fn settle(&mut self) {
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

    pub(crate) fn open(&mut self, shot: CompositeId) {
        self.app.open_shot(shot);
        self.app.take_timeline_step(&self.ctx);
        assert_eq!(self.app.focused().open_timeline(), shot);
    }

    /// The project itself, whatever is on screen.
    pub(crate) fn real(&self) -> &Document {
        &self.app.focused().document
    }

    pub(crate) fn view(&self) -> &Document {
        self.app.focused().view()
    }

    fn send(&mut self, command: Command) {
        self.app
            .focused_mut()
            .send_manual_command(command)
            .expect("the core takes the command");
        self.settle();
    }

    pub(crate) fn frame(
        &mut self,
        events: Vec<egui::Event>,
        draw: impl Fn(&mut KinewrightApp, &mut egui::Ui),
    ) {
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
            |ui| {
                app.take_timeline_step(ui.ctx());
                draw(app, ui);
            },
        );
        self.rects = crate::mixer_ui::take_strip_rects();
    }

    /// Click a control `draw` lays out under `name`.
    pub(crate) fn click(&mut self, name: &str, draw: impl Fn(&mut KinewrightApp, &mut egui::Ui)) {
        self.frame(Vec::new(), &draw);
        let at = self
            .rects
            .iter()
            .find(|(held, _)| held == name)
            .unwrap_or_else(|| panic!("{name} is drawn: {:?}", self.rects))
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
        self.frame(Vec::new(), &draw);
        self.settle();
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        in1_shutdown(&mut self.app);
    }
}

/// Notes which timeline the preview was given each time.
#[derive(Default)]
struct Shown(std::sync::Mutex<Vec<(CompositeId, TimeCode)>>);

impl kinewright_core::Playback for Shown {
    fn set_document(&self, document: Arc<Document>) {
        self.0
            .lock()
            .unwrap()
            .push((document.timeline_id(), document.duration));
    }
    fn request_frame(&self, _: TimeCode) {}
    fn frames(&self) -> crossbeam_channel::Receiver<kinewright_core::PreviewFrame> {
        crossbeam_channel::never()
    }
    fn events(&self) -> crossbeam_channel::Receiver<kinewright_core::MediaEvent> {
        crossbeam_channel::never()
    }
    fn play(&self, _: TimeCode) {}
    fn pause(&self) {}
    fn seek(&self, _: TimeCode) {}
    fn position(&self) -> TimeCode {
        TimeCode::ZERO
    }
    fn output_peaks(&self) -> [f32; 2] {
        [0.0; 2]
    }
}

#[test]
fn the_preview_is_given_the_timeline_on_screen() {
    let (mut bench, shot) = Bench::with_shot();
    let shown = Arc::new(Shown::default());
    let ports = bench.app.focused().media();
    bench.app.focused_mut().media_backend = crate::media_access::MediaBackend::Stub {
        playback: Arc::clone(&shown) as Arc<dyn kinewright_core::Playback>,
        analysis: ports.analysis,
        exporter: ports.exporter,
    };
    let taken = || std::mem::take(&mut *shown.0.lock().unwrap());
    bench.open(shot);
    assert_eq!(taken(), [(shot, TimeCode(60))]);

    let inside = bench.view().tracks[0].clips[0].id;
    bench
        .app
        .send_operation(Operation::DeleteClip { clip: inside });
    bench.settle();
    let after_edit = taken();
    assert!(!after_edit.is_empty());
    assert!(after_edit.iter().all(|(timeline, _)| *timeline == shot));

    // The view is kept, not rebuilt, while nothing changes.
    let held = Arc::clone(bench.app.focused().view());
    bench.frame(Vec::new(), KinewrightApp::timeline);
    bench.frame(Vec::new(), KinewrightApp::timeline);
    assert!(Arc::ptr_eq(&held, bench.app.focused().view()));

    // The shot goes while it is open: the preview follows the person out.
    bench.app.undo();
    bench.settle();
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.app.focused().open_timeline(), MAIN_TIMELINE);
    assert_eq!(taken().last(), Some(&(MAIN_TIMELINE, TimeCode(240))));
}

fn marker(id: u64) -> Operation {
    Operation::AddMarker {
        marker: Marker {
            id: MarkerId(id),
            position: TimeCode(1),
            label: format!("Marker {id}"),
            color_token: 0,
        },
    }
}

fn marker_ids(markers: &[Marker]) -> Vec<u64> {
    markers.iter().map(|marker| marker.id.0).collect()
}

#[test]
fn every_way_to_send_an_edit_reaches_the_open_shot_and_not_the_main_timeline() {
    let (mut bench, shot) = Bench::with_shot();
    bench.open(shot);
    let main = bench.real().tracks.clone();

    bench.app.send_operation(marker(1));
    bench.settle();
    bench.app.send_operations(vec![marker(2)]);
    bench.settle();
    bench
        .app
        .send_operations_coalesced(vec![marker(3)], "drag#1".to_owned());
    bench.settle();
    let expected = bench.app.focused().revision;
    bench.send(Command::DoIfRevision {
        expected,
        operation: marker(4),
        token: None,
    });
    let expected = bench.app.focused().revision;
    bench.send(Command::DoBatchIfRevision {
        expected,
        operations: vec![marker(5)],
    });
    bench.send(Command::Do(marker(6)));

    assert_eq!(
        marker_ids(&bench.real().composite(shot).unwrap().markers),
        [1, 2, 3, 4, 5, 6]
    );
    assert_eq!(marker_ids(&bench.view().markers), [1, 2, 3, 4, 5, 6]);
    assert!(bench.real().markers.is_empty(), "none reached the main one");
    assert_eq!(bench.real().tracks, main);
}

#[test]
fn addressing_wraps_edits_once_and_leaves_undo_redo_and_queries_alone() {
    let shot = CompositeId(7);
    let other = CompositeId(8);
    let wrapped = marker(1).inside(shot);
    assert!(matches!(wrapped, Operation::InComposite { composite, .. } if composite == shot));

    let batch = addressed(
        Command::DoBatch(vec![marker(1), marker(1).inside(other)]),
        shot,
    );
    let Command::DoBatch(operations) = batch else {
        panic!("a batch stays a batch");
    };
    assert_eq!(operations, [wrapped, marker(1).inside(other)]);

    assert!(matches!(addressed(Command::Undo, shot), Command::Undo));
    assert!(matches!(addressed(Command::Redo, shot), Command::Redo));
    assert!(matches!(
        addressed(Command::Query(kinewright_core::Query::Snapshot), shot),
        Command::Query(kinewright_core::Query::Snapshot)
    ));
    let Command::DoIfRevision {
        expected,
        operation,
        token,
    } = addressed(
        Command::DoIfRevision {
            expected: TimelineRevision(4),
            operation: marker(1),
            token: Some(kinewright_core::CommandToken(9)),
        },
        MAIN_TIMELINE,
    )
    else {
        panic!("the command keeps its shape");
    };
    assert_eq!(expected, TimelineRevision(4));
    assert_eq!(operation, marker(1), "the main timeline needs no address");
    assert_eq!(token, Some(kinewright_core::CommandToken(9)));
}

#[test]
fn work_that_finishes_late_reaches_the_timeline_it_was_planned_for() {
    let (mut bench, shot) = Bench::with_shot();
    bench.open(shot);
    bench
        .app
        .send_operations_to(MAIN_TIMELINE, vec![marker(1)], None);
    bench.settle();
    assert_eq!(marker_ids(&bench.real().markers), [1]);

    bench.app.step_out_of_shot();
    bench.settle();
    bench
        .app
        .send_operations_to(shot, vec![marker(2)], Some("late#1".to_owned()));
    bench.settle();
    assert_eq!(marker_ids(&bench.real().markers), [1]);
    assert_eq!(
        marker_ids(&bench.real().composite(shot).unwrap().markers),
        [2]
    );
}

#[test]
fn a_new_shot_is_selected_and_its_name_is_ready_to_edit() {
    let (mut bench, shot) = Bench::with_shot();
    assert_eq!(bench.real().composite_name(shot), Some("Composite shot 1"));
    let selected = bench
        .app
        .focused()
        .selection
        .main()
        .expect("it is selected");
    assert_eq!(
        bench.view().clip(selected).unwrap().content.composite(),
        Some(shot)
    );
    assert_eq!(
        bench.app.focused().selected_clips().len(),
        2,
        "with its sound"
    );
    assert!(bench.app.naming_in_inspector());

    // The field takes the keyboard with the whole name selected.
    let draw = |app: &mut KinewrightApp, ui: &mut egui::Ui| {
        app.shot_name_field(ui, NameField::Inspector, shot, 200.0);
    };
    bench.frame(Vec::new(), draw);
    bench.frame(vec![egui::Event::Text("Lower third".to_owned())], draw);
    let enter = |pressed| egui::Event::Key {
        key: egui::Key::Enter,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    bench.frame(vec![enter(true), enter(false)], draw);
    bench.settle();
    assert_eq!(bench.real().composite_name(shot), Some("Lower third"));
}

#[test]
fn a_shot_opens_at_the_moment_shown_and_stepping_out_returns_to_where_the_person_was() {
    let (mut bench, shot) = Bench::with_shot();
    let shown = bench.app.focused().selection.main().unwrap();
    // The shot starts at frame 60 of the main timeline.
    bench.app.focused_mut().position = TimeCode(75);
    bench.app.open_shot_in_clip(shown);
    assert_eq!(
        bench.app.focused().open_timeline(),
        MAIN_TIMELINE,
        "a frame is drawn from one timeline, so the step waits for the next"
    );
    bench.app.take_timeline_step(&bench.ctx);
    assert_eq!(bench.app.focused().open_timeline(), shot);
    assert_eq!(bench.app.focused().position, TimeCode(15));
    assert_eq!(bench.view().duration, TimeCode(60));

    bench.app.focused_mut().position = TimeCode(40);
    bench.app.step_out_of_shot();
    bench.app.take_timeline_step(&bench.ctx);
    assert_eq!(bench.app.focused().open_timeline(), MAIN_TIMELINE);
    assert_eq!(bench.app.focused().position, TimeCode(75));
    assert_eq!(bench.app.focused().selection.main(), Some(shown));

    // From the media bin there is no moment to match, so it opens as it was.
    bench.open(shot);
    assert_eq!(bench.app.focused().position, TimeCode(40));
}

#[test]
fn an_edit_inside_a_shot_can_be_undone_from_the_main_timeline() {
    let (mut bench, shot) = Bench::with_shot();
    bench.open(shot);
    let inside = bench.view().tracks[0].clips[0].id;
    let before = bench.real().clone();
    bench.app.send_operation(Operation::TrimClip {
        clip: inside,
        new_source: TimeCode(100)..TimeCode(130),
    });
    bench.settle();
    assert_ne!(*bench.real(), before);
    assert_eq!(
        bench.view().clip(inside).unwrap().source_range.end,
        TimeCode(130)
    );

    bench.app.step_out_of_shot();
    bench.settle();
    bench.app.undo();
    bench.settle();
    assert_eq!(*bench.real(), before);
    assert_eq!(bench.app.focused().open_timeline(), MAIN_TIMELINE);
    bench.app.redo();
    bench.settle();
    bench.open(shot);
    assert_eq!(
        bench.view().clip(inside).unwrap().source_range.end,
        TimeCode(130)
    );
    // Undone from inside, the shot stays open.
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.app.focused().open_timeline(), shot);
    assert_eq!(*bench.real(), before);
}

#[test]
fn saving_while_a_shot_is_open_writes_the_main_timeline() {
    let (mut bench, shot) = Bench::with_shot();
    bench.open(shot);
    bench.app.send_operation(marker(1));
    bench.settle();
    let folder = kinewright_media::test_support::TempDirectory::new("shots-save");
    let path = folder.path("open-shot.kinewright");
    bench.app.write_project(&path).expect("the project saves");

    let mut saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).expect("the file is there")).unwrap();
    saved.as_object_mut().unwrap().remove("format_version");
    let written: Document = serde_json::from_value(saved).expect("a readable project");
    assert_eq!(written.timeline_id(), MAIN_TIMELINE);
    assert_eq!(written.tracks, bench.real().tracks);
    assert_eq!(written.composites, bench.real().composites);
    assert_ne!(
        written.tracks,
        bench.view().tracks,
        "the shot stays open on screen"
    );
}

#[test]
fn when_the_open_shot_goes_the_person_is_back_on_the_nearest_timeline_left() {
    let (mut bench, outer) = Bench::with_shot();
    bench.open(outer);
    bench.app.focused_mut().selection = Selection::one(bench.view().tracks[0].clips[0].id);
    bench.app.make_composite_shot();
    bench.settle();
    let inner_clip = bench.app.focused().selection.main().unwrap();
    let inner = bench
        .view()
        .clip(inner_clip)
        .unwrap()
        .content
        .composite()
        .expect("the inner shot is selected");
    bench.app.open_shot_in_clip(inner_clip);
    bench.app.take_timeline_step(&bench.ctx);
    assert_eq!(bench.app.focused().open_path(), [outer, inner]);

    // Undoing the inner shot leaves the outer one open.
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.app.focused().open_path(), [outer]);
    assert_eq!(bench.app.focused().open_timeline(), outer);
    // Undoing that too leaves the main timeline, as it first was.
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.app.focused().open_timeline(), MAIN_TIMELINE);
    assert_eq!(*bench.real(), project());
    // An edit now goes where the person can see it.
    bench.app.send_operation(marker(1));
    bench.settle();
    assert_eq!(marker_ids(&bench.real().markers), [1]);
}

#[test]
fn new_clips_and_tracks_never_reuse_an_id_from_another_timeline() {
    let (mut bench, shot) = Bench::with_shot();
    // The shot holds clips with higher ids than any left on the main timeline
    // would suggest, and the other way round.
    bench.app.focused_mut().position = TimeCode(0);
    bench.app.add_asset_to_timeline(AssetId(1));
    bench.settle();
    bench.app.add_title_at_playhead();
    bench.settle();
    bench.open(shot);
    bench.app.add_asset_to_timeline(AssetId(1));
    bench.settle();
    bench.app.add_title_at_playhead();
    bench.settle();

    let document = bench.real();
    document.validate().expect("the project is legal");
    let clips: Vec<ClipId> = document.every_clip().map(|clip| clip.id).collect();
    let unique: BTreeSet<ClipId> = clips.iter().copied().collect();
    assert_eq!(unique.len(), clips.len());
    let inside = document.composite(shot).unwrap();
    assert_eq!(
        inside
            .tracks
            .iter()
            .map(|track| track.clips.len())
            .sum::<usize>(),
        5,
        "the pair it was made from, the added pair and the title"
    );
    // The pair added inside is linked to each other and to nothing else.
    let added: Vec<_> = inside
        .tracks
        .iter()
        .flat_map(|track| &track.clips)
        .filter(|clip| clip.timeline_start == TimeCode(60) && clip.content.is_media())
        .collect();
    assert_eq!(added.len(), 2);
    assert!(added[0].link.is_some());
    assert_eq!(added[0].link, added[1].link);
}

#[test]
fn an_empty_shot_takes_media_a_track_and_a_title_with_the_ordinary_tools() {
    let mut bench = Bench::new();
    bench.click("shot_new", KinewrightApp::shot_list);
    let shot = bench.real().composites[0].id;
    bench.open(shot);
    assert!(bench.view().tracks.is_empty());

    bench.click("Add video track", KinewrightApp::timeline);
    assert_eq!(bench.view().tracks.len(), 1);
    bench.app.undo();
    bench.settle();

    bench.app.add_asset_to_timeline(AssetId(1));
    bench.settle();
    let kinds: Vec<_> = bench.view().tracks.iter().map(|track| track.kind).collect();
    assert_eq!(kinds, [TrackKind::Video, TrackKind::Audio]);
    assert_eq!(bench.view().duration, TimeCode(400));
    bench.app.undo();
    bench.settle();
    assert!(
        bench.view().tracks.is_empty(),
        "the track and the clip went in as one step"
    );

    bench.app.add_title_at_playhead();
    bench.settle();
    assert_eq!(bench.view().tracks[0].clips.len(), 1);
    assert_eq!(*bench.real().tracks, project().tracks);
}

#[test]
fn a_shot_from_the_bin_brings_its_sound_and_unused_shots_can_be_deleted() {
    let (mut bench, shot) = Bench::with_shot();
    bench.app.focused_mut().position = TimeCode(0);
    bench.app.add_shot_to_timeline(shot);
    bench.settle();
    let main = bench.real();
    assert_eq!(
        times_used(main, shot),
        2,
        "a picture and its sound are one use"
    );
    let placed: Vec<_> = main
        .tracks
        .iter()
        .flat_map(|track| track.clips.iter().map(move |clip| (track.kind, clip)))
        .filter(|(_, clip)| clip.timeline_start == TimeCode(0))
        .collect();
    assert_eq!(placed.len(), 2);
    assert_ne!(placed[0].0, placed[1].0, "a picture and a sound");
    assert_eq!(placed[0].1.link, placed[1].1.link);
    assert!(placed[0].1.link.is_some());

    // A used shot stays: its button is off, and core refuses in plain words.
    bench.click(&format!("shot_delete:{}", shot.0), KinewrightApp::shot_list);
    assert!(bench.real().has_composite(shot));
    let refused = refusal(bench.real(), &OpError::CompositeInUse(shot));
    assert!(refused.contains("Composite shot 1"), "{refused}");
    assert!(refused.contains("still used"), "{refused}");
    let looped = OpError::InvalidTrackMatte {
        clip: ClipId(902),
        reason: "a track cannot be the matte for its own clips",
    };
    assert!(!refusal(bench.real(), &looped).contains("902"));

    bench.app.new_empty_shot();
    bench.settle();
    let empty = bench.real().composites[1].id;
    bench.click(
        &format!("shot_delete:{}", empty.0),
        KinewrightApp::shot_list,
    );
    assert!(!bench.real().has_composite(empty));
    bench.click(&format!("shot_open:{}", shot.0), KinewrightApp::shot_list);
    assert_eq!(bench.app.focused().open_timeline(), shot);
}

#[test]
fn a_shot_is_not_put_on_a_track_that_shapes_a_clip_then() {
    let mut document = project();
    let (shape, shot) = (TrackId(30), CompositeId(1));
    for operation in [
        Operation::AddComposite {
            composite: shot,
            name: "Shot".to_owned(),
        },
        new_track(shape, TrackKind::Video),
        Operation::SetClipTrackMatte {
            clip: ClipId(1),
            matte: Some(kinewright_core::TrackMatte {
                track: shape,
                channel: kinewright_core::MatteChannel::Alpha,
                invert: true,
            }),
        },
    ] {
        operation.apply(&mut document).unwrap();
    }
    let track_at = |frame| {
        let steps = place_operations(&document, shot, TimeCode(frame)).unwrap();
        let added = matches!(steps[0], Operation::AddTrack { .. });
        let track = steps.iter().find_map(|step| match step {
            Operation::AddCompositeClip { track, .. } => Some(*track),
            _ => None,
        });
        (track.unwrap(), added)
    };
    // The top track is empty, but it shapes clip 1 from frame 60 to 120.
    let (track, added) = track_at(119);
    assert!(added && track != shape, "{track:?}");
    assert_eq!(track_at(120), (shape, false));
}

#[test]
fn a_shot_cannot_be_placed_inside_itself() {
    let (mut bench, shot) = Bench::with_shot();
    bench.open(shot);
    assert!(bench.view().composite_shows(shot, shot));
    let before = bench.real().clone();
    bench.app.add_shot_to_timeline(shot);
    bench.settle();
    assert_eq!(*bench.real(), before);
    assert!(
        bench.app.status.contains("inside itself"),
        "{}",
        bench.app.status
    );
}

#[test]
fn a_shot_without_its_sound_offers_to_add_it() {
    let (mut bench, shot) = Bench::with_shot();
    assert!(
        unheard(bench.view()).next().is_none(),
        "made with its sound"
    );
    let sound = bench.view().tracks[1]
        .clips
        .iter()
        .find(|clip| clip.content.composite() == Some(shot))
        .unwrap()
        .id;
    bench
        .app
        .send_operation(Operation::DeleteClip { clip: sound });
    bench.settle();
    let (picture, quiet) = unheard(bench.view()).next().expect("now it is not heard");
    assert_eq!(quiet, shot);

    bench.click("shot_add_sound", KinewrightApp::shot_row);
    assert!(unheard(bench.view()).next().is_none());
    let picture = bench.view().clip(picture).unwrap();
    let heard = bench.view().tracks[1]
        .clips
        .iter()
        .find(|clip| clip.content.composite() == Some(shot))
        .expect("on the sound track");
    assert_eq!(heard.timeline_start, picture.timeline_start);
    assert_eq!(heard.source_range, picture.source_range);
    assert_eq!(heard.link, picture.link);
    assert!(heard.link.is_some());
}

#[test]
fn breaking_apart_restores_the_clips_or_says_why_it_cannot() {
    let (mut bench, _) = Bench::with_shot();
    let shown = bench.app.focused().selection.main().unwrap();
    bench.app.send_operation(Operation::SetClipSpeed {
        clip: shown,
        speed_percent: 200,
    });
    bench.settle();
    let before = bench.real().clone();
    bench.app.break_shot_apart(shown);
    bench.settle();
    assert_eq!(*bench.real(), before);
    assert!(
        bench
            .app
            .status
            .starts_with("This shot cannot be broken apart: "),
        "{}",
        bench.app.status
    );

    bench.app.undo();
    bench.settle();
    bench.app.break_shot_apart(shown);
    bench.settle();
    let starts: Vec<_> = bench
        .view()
        .tracks
        .iter()
        .flat_map(|track| &track.clips)
        .map(|clip| (clip.content.is_media(), clip.timeline_start.0))
        .collect();
    assert_eq!(starts, [(true, 60), (true, 180), (true, 60), (true, 180)]);
}

#[test]
fn breaking_a_followed_shot_lets_its_layers_go() {
    let (mut bench, _) = Bench::with_shot();
    let shown = bench.app.focused().selection.main().unwrap();
    let track = bench.view().next_track_id().unwrap();
    let layer = bench.view().next_clip_id().unwrap();
    bench.app.send_operations(vec![
        Operation::AddTrack {
            track: crate::timeline_ui::empty_track(track, TrackKind::Video),
        },
        Operation::AddSolidClip {
            track,
            timeline_start: TimeCode(60),
            duration: TimeCode(60),
            color: kinewright_core::SolidColor { r: 9, g: 9, b: 9 },
        },
        Operation::SetClipParent {
            clip: layer,
            parent: Some(shown),
            keep_at: None,
            offset: None,
        },
    ]);
    bench.settle();
    let before = bench.real().clone();
    assert_eq!(before.clip(layer).unwrap().parent_clip(), Some(shown));
    bench.app.break_shot_apart(shown);
    bench.settle();
    let status = &bench.app.status;
    assert!(bench.real().clip(shown).is_none(), "{status}");
    assert_eq!(bench.real().clip(layer).unwrap().parent_clip(), None);
    bench.app.undo();
    bench.settle();
    assert_eq!(*bench.real(), before, "one undo step");
}

#[test]
fn the_breadcrumb_steps_out_to_the_part_clicked() {
    let (mut bench, outer) = Bench::with_shot();
    bench.open(outer);
    bench.app.focused_mut().selection = Selection::one(bench.view().tracks[0].clips[0].id);
    bench.app.make_composite_shot();
    bench.settle();
    let inner = bench.app.focused().selection.main().unwrap();
    bench.app.open_shot_in_clip(inner);
    bench.app.take_timeline_step(&bench.ctx);
    assert_eq!(bench.app.focused().open_path().len(), 2);
    bench.click("shot_breadcrumb:1", KinewrightApp::shot_row);
    assert_eq!(bench.app.focused().open_path(), [outer]);
    bench.click("shot_breadcrumb:0", KinewrightApp::shot_row);
    assert!(bench.app.focused().open_path().is_empty());
}

#[test]
fn every_panel_draws_the_open_shot() {
    let (mut bench, shot) = Bench::with_shot();
    bench.frame(Vec::new(), KinewrightApp::timeline);
    bench.frame(Vec::new(), KinewrightApp::media_bin);
    bench.frame(Vec::new(), KinewrightApp::inspector_dock);
    bench.open(shot);
    bench.app.focused_mut().selection = Selection::one(bench.view().tracks[0].clips[0].id);
    bench.app.material_tab = MaterialTab::Mixer;
    bench.frame(Vec::new(), KinewrightApp::timeline);
    let clip = bench.view().tracks[0].clips[0].id;
    assert!(
        bench
            .rects
            .iter()
            .any(|(name, _)| *name == format!("timeline_clip:{}", clip.0)),
        "{:?}",
        bench.rects
    );
    bench.frame(Vec::new(), KinewrightApp::media_bin);
    bench.frame(Vec::new(), KinewrightApp::inspector_dock);
    bench.frame(Vec::new(), KinewrightApp::mixer_panel);
    bench.frame(Vec::new(), KinewrightApp::preview);
}

#[test]
fn another_timeline_is_never_taken_for_the_same_frame() {
    let (mut bench, shot) = Bench::with_shot();
    let main = bench.app.focused().screen_id();
    assert_eq!(main, bench.app.focused().id);
    bench.open(shot);
    assert_ne!(bench.app.focused().screen_id(), main);
}

#[test]
fn model_screen_counts_as_a_use_and_refreshes_the_containing_shot() {
    use crate::inspector_ui::model_tests::{MODEL, model_project};
    use kinewright_core::ModelScreen;
    let mut doc = model_project();
    let part = format!("Display#{}", "b".repeat(32));
    doc.model_assets[0].parts = Some(vec![part.clone()]);
    let display = CompositeId(1);
    let phone = CompositeId(2);
    for edit in [
        Operation::AddComposite {
            composite: display,
            name: "Demo".into(),
        },
        Operation::SetModelScreen {
            clip: MODEL,
            screen: Some(ModelScreen {
                part,
                shot: display,
            }),
        },
        Operation::MakeComposite {
            composite: phone,
            name: "Phone".into(),
            clips: vec![MODEL],
        },
    ] {
        edit.apply(&mut doc).unwrap();
    }
    assert_eq!(times_used(&doc, display), 1);
    let mut drawn = BTreeMap::from([(phone, 1), (display, 1)]);
    let initial = drawn_stamp(&doc, &drawn, phone);
    drawn.insert(display, 2);
    assert_ne!(drawn_stamp(&doc, &drawn, phone), initial);
}
