use super::*;
use kinewright_agent::writer_host::{ProtocolFixture, ProtocolFixtureMode, SessionRoots};
use kinewright_core::{ClipId, MAIN_TIMELINE, Operation, Track, TrackId, TrackKind};
use kinewright_media::{
    test_support::{TempDirectory, workspace_target_dir},
    voice_take::wav,
};
use kinewright_project::bundle::{BundleWriteAdmission, LoadedBundle};

fn document(app: &Ja1Attachment) -> Arc<Document> {
    let Event::QueryResult(QueryResult::Document(document)) = app
        .owner
        .core()
        .request(Command::Query(Query::Document))
        .unwrap()
    else {
        panic!("document query failed")
    };
    document
}

fn fixture(hosted: bool) -> (TempDirectory, Ja1Attachment, VoiceTakeTarget) {
    let temp = TempDirectory::new_in(&workspace_target_dir(), "voice-action");
    let core = Core::for_test(Document {
        tracks: vec![Track {
            id: TrackId(1),
            kind: TrackKind::Audio,
            name: None,
            sync_lock: true,
            clips: vec![],
        }],
        ..Document::default()
    })
    .unwrap();
    let mut owner = Ja1EditingSession::activate(
        &temp.path("voice.kinewright"),
        BundleWriteAdmission::new_document(),
        &core,
        None,
    )
    .unwrap();
    owner.save_active().unwrap();
    let mut app = Ja1Attachment::new(owner).unwrap();
    if hosted {
        let fixture = ProtocolFixture::new(temp.root(), ProtocolFixtureMode::Dormant);
        app.fixture_host = Some(
            app.launch_protocol_fixture(
                SessionRoots {
                    read: vec![temp.root().into()],
                    write: vec![temp.root().into()],
                },
                temp.path("settings"),
                &fixture,
            )
            .unwrap(),
        );
    }
    let path = temp.path("recording.wav");
    std::fs::write(&path, recording_wav()).unwrap();
    app.apply(Action::ImportMedia(path.clone())).unwrap();
    std::fs::remove_file(path).unwrap();
    let asset = document(&app).media_pool[0].clone();
    assert_eq!(app.imported_media.take(), Some(asset.id));
    let frames = 101..4902;
    let add = Command::Do(Operation::AddSampleAudio {
        track: TrackId(1),
        asset: asset.id,
        at: 3203,
        source: frames.clone(),
        decoded_frames: 9600,
    });
    if hosted {
        app.send_manual(add).unwrap();
        app.settle_manual_for_test();
    } else {
        assert!(matches!(
            app.owner.core().request(add).unwrap(),
            Event::DocumentChanged { .. }
        ));
    }
    app.apply(Action::Save).unwrap();
    let target = VoiceTakeTarget {
        revision: app.owner.core().change_id().unwrap().revision,
        timeline: MAIN_TIMELINE,
        clip: ClipId(1),
        source: asset.id,
        frames,
        fingerprint: asset.source_fingerprint,
    };
    (temp, app, target)
}

fn recording_wav() -> Vec<u8> {
    wav(&vec![0.25; 19_200]).unwrap()
}

fn take_wav() -> Vec<u8> {
    wav(&vec![-0.125; 9602]).unwrap()
}

fn take(target: &VoiceTakeTarget) -> Action {
    Action::ApplyVoiceTake {
        target: target.clone(),
        wav: Arc::new(take_wav()),
    }
}

fn check_publication(app: &mut Ja1Attachment, before: &Document) {
    let after = document(app);
    assert_eq!(after.media_pool.len(), 2);
    assert_eq!(after.media_pool[0], before.media_pool[0]);
    assert_eq!(after.every_clip().count(), 1);
    let clip = after.clip(ClipId(1)).unwrap();
    assert_eq!(clip.asset, after.media_pool[1].id);
    let audio = clip.sample_audio().unwrap();
    assert_eq!(audio.at, 3203);
    assert_eq!(audio.source, 0..4801);
    assert_eq!(audio.decoded_frames, 4801);
    assert!(app.imported_media.is_none());
    if app.host_attached() {
        app.apply(Action::Save).unwrap();
    } else {
        assert_eq!(app.view.as_ref().unwrap().document, after);
    }
    assert!(!app.is_dirty());
    let reopened = LoadedBundle::read(
        &app.project_path().unwrap(),
        app.owner.core().history_pool(),
    )
    .unwrap()
    .open_manual()
    .unwrap();
    assert_eq!(reopened.export_history().unwrap().history().document, after);
    assert!(matches!(
        reopened.request(Command::Undo).unwrap(),
        Event::DocumentChanged { .. }
    ));
    assert_eq!(
        reopened
            .export_history()
            .unwrap()
            .history()
            .document
            .as_ref(),
        before
    );
    assert!(app.close());
}

#[test]
fn saved_writer_replaces_the_cut_as_one_undoable_edit() {
    let (_temp, mut app, target) = fixture(false);
    let before = document(&app);
    app.apply(take(&target)).unwrap();
    check_publication(&mut app, &before);
}

#[test]
fn hosted_retry_after_a_lost_grant_replaces_the_cut_once() {
    let (_temp, mut app, target) = fixture(true);
    let before = document(&app);
    let proxy = app
        .host
        .as_mut()
        .unwrap()
        .drop_http_reply("prepare_voice_take", false);
    assert!(app.apply(take(&target)).is_err());
    assert!(proxy.dropped.load(std::sync::atomic::Ordering::Acquire));
    app.poll_host();
    assert!(app.read_only());
    assert_eq!(document(&app), before);
    app.apply(Action::Retry).unwrap();
    check_publication(&mut app, &before);
}

#[derive(Clone, Copy)]
enum VoiceInput {
    Recording,
    Take,
}

impl VoiceInput {
    fn bytes(self) -> Vec<u8> {
        match self {
            Self::Recording => recording_wav(),
            Self::Take => take_wav(),
        }
    }

    fn object(self, project: &std::path::Path) -> PathBuf {
        project
            .with_extension("kinewright-assets")
            .join("studio/objects")
            .join(kinewright_media::sha256_bytes(&self.bytes()))
    }

    fn change(self, project: &std::path::Path) {
        let object = self.object(project);
        let mut changed = std::fs::read(&object).unwrap();
        assert_eq!(changed, self.bytes());
        changed[44] ^= 1;
        std::fs::write(object, changed).unwrap();
    }
}

fn check_changed_input(input: VoiceInput, lost_reply: bool) {
    let (_temp, mut app, target) = fixture(true);
    let before = document(&app);
    let history = serde_json::to_value(app.owner.core().export_history().unwrap()).unwrap();
    let project = app.project_path().unwrap();
    let proxy = lost_reply.then(|| app.drop_host_reply("prepare_voice_take", false));
    let result = if let Some(proxy) = &proxy {
        assert!(app.apply(take(&target)).is_err());
        assert!(proxy.dropped.load(std::sync::atomic::Ordering::Acquire));
        input.change(&project);
        app.apply(Action::Retry)
    } else {
        app.before_host_reply = Some(match input {
            VoiceInput::Recording => {
                |reply| VoiceInput::Recording.change(reply.status.association.as_ref().unwrap())
            }
            VoiceInput::Take => {
                |reply| VoiceInput::Take.change(reply.status.association.as_ref().unwrap())
            }
        });
        app.apply(take(&target))
    };
    assert!(
        matches!(result, Err(BundleError::Identity(_))),
        "{result:?}"
    );
    app.poll_host();
    assert!(app.read_only());
    assert_eq!(document(&app), before);
    assert_eq!(
        serde_json::to_value(app.owner.core().export_history().unwrap()).unwrap(),
        history
    );
    assert!(app.imported_media.is_none());
    assert_eq!(app.host.as_ref().unwrap().pending_count(), 0);
    std::fs::write(input.object(&project), input.bytes()).unwrap();
    app.apply(Action::Retry).unwrap();
    check_publication(&mut app, &before);
}

#[test]
fn hosted_retry_refuses_a_changed_take_until_restored() {
    check_changed_input(VoiceInput::Take, true);
}

#[test]
fn hosted_apply_refuses_a_changed_take_until_restored() {
    check_changed_input(VoiceInput::Take, false);
}

#[test]
fn hosted_retry_refuses_a_changed_recording_until_restored() {
    check_changed_input(VoiceInput::Recording, true);
}

#[test]
fn hosted_apply_refuses_a_changed_recording_until_restored() {
    check_changed_input(VoiceInput::Recording, false);
}

#[test]
fn stale_take_is_refused_before_freezing_either_writer() {
    for hosted in [false, true] {
        let (_temp, mut app, mut target) = fixture(hosted);
        let before = document(&app);
        target.revision.0 += 1;
        assert!(matches!(
            app.apply(take(&target)),
            Err(BundleError::HistoryChanged)
        ));
        assert!(!app.read_only());
        assert_eq!(document(&app), before);
        assert!(app.close());
    }
}

#[test]
fn an_incomplete_or_misdirected_grant_cannot_import_or_edit() {
    type AlterReply = fn(&mut kinewright_agent::writer_host::HostReply);
    let (_temp, mut app, target) = fixture(true);
    let before = document(&app);
    let changes: [AlterReply; 5] = [
        |reply| reply.owned_voice_take = None,
        |reply| reply.owned_voice_take.as_mut().unwrap().clip = ClipId(2),
        |reply| {
            reply
                .owned_media
                .as_mut()
                .unwrap()
                .source_fingerprint
                .content_sha256 = Some("0".repeat(64));
        },
        |reply| reply.status.frozen = true,
        |reply| reply.manual_lease.as_mut().unwrap().generation += 1,
    ];
    for change in changes {
        app.before_host_reply = Some(change);
        let action = if app.read_only() {
            Action::Retry
        } else {
            take(&target)
        };
        assert!(matches!(
            app.apply(action),
            Err(BundleError::HistoryChanged)
        ));
        assert!(app.read_only());
        assert_eq!(document(&app), before);
        assert!(app.imported_media.is_none());
    }
    app.apply(Action::Retry).unwrap();
    check_publication(&mut app, &before);
}

#[test]
fn an_unsaved_or_frozen_writer_refuses_apply() {
    let (temp, mut app, target) = fixture(true);
    let before = document(&app);
    let core = Core::for_test(Document::default()).unwrap();
    let owner = Ja1EditingSession::new(temp.root(), &core, StorageLimits::default()).unwrap();
    let mut unsaved = Ja1Attachment::new(owner).unwrap();
    assert!(matches!(
        unsaved.apply(take(&target)),
        Err(BundleError::Unsettled)
    ));
    assert!(unsaved.close());
    app.host.as_mut().unwrap().status.frozen = true;
    assert!(matches!(
        app.apply(take(&target)),
        Err(BundleError::Unsettled)
    ));
    assert_eq!(document(&app), before);
    app.host.as_mut().unwrap().status.frozen = false;
    assert!(app.close());
}

#[test]
fn refused_voice_take_leaves_the_host_editable_for_colour_and_voice() {
    let (_temp, mut app, mut target) = fixture(true);
    let before = document(&app);
    let invalid = Action::ApplyVoiceTake {
        target: target.clone(),
        wav: Arc::new(Vec::new()),
    };
    assert!(app.apply(invalid).is_err());
    assert!(!app.read_only());
    assert_eq!(document(&app), before);
    let operation = crate::color_ui::assume_sdr_rec709_operation(&before.media_pool[0]);
    app.apply(Action::ChangeMediaInterpretation(Box::new(operation)))
        .unwrap();
    assert!(app.imported_media.is_none());
    let interpreted = document(&app);
    assert_ne!(interpreted.media_pool[0], before.media_pool[0]);
    target.revision = app.owner.core().change_id().unwrap().revision;
    app.apply(take(&target)).unwrap();
    check_publication(&mut app, &interpreted);
}
