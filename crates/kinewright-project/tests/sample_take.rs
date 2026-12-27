use kinewright_core::*;
use kinewright_project::{
    bundle_records::{BatchId, BranchId},
    operation_actor::Core,
    operation_history::{CreationOrigin, HistoryPool, PoolLimits, Role},
};

fn asset(id: u64) -> MediaAsset {
    MediaAsset {
        id: AssetId(id),
        path: format!("audio-{id}.wav").into(),
        remote_locator: None,
        name: format!("Audio {id}"),
        duration: TimeCode(4),
        fps: Rational::new(30_000, 1_001).unwrap(),
        kind: MediaKind::Audio,
        resolution: None,
        source_fingerprint: MediaSourceFingerprint::default(),
        color_description: ColorDescription::default(),
        hdr_source_metadata: Vec::new(),
        assumed_from: None,
    }
}

fn replace(expected: u64, id: u64, decoded_frames: u64) -> Command {
    Command::DoBatchIfRevision {
        expected: TimelineRevision(expected),
        operations: vec![
            Operation::AddAsset { asset: asset(id) },
            Operation::EditSampleAudio {
                clip: ClipId(1),
                edit: AudioEdit::ReplaceTake {
                    asset: AssetId(id),
                    decoded_frames,
                },
            },
        ],
    }
}

#[test]
fn importing_and_replacing_a_take_is_one_revision_guarded_edit() {
    let mut before = Document {
        fps: asset(1).fps,
        media_pool: vec![asset(1)],
        tracks: vec![Track {
            id: TrackId(1),
            kind: TrackKind::Audio,
            name: None,
            sync_lock: true,
            clips: vec![],
        }],
        ..Document::default()
    };
    Operation::AddSampleAudio {
        track: TrackId(1),
        asset: AssetId(1),
        at: 3204,
        source: 123..6123,
        decoded_frames: 6300,
    }
    .apply(&mut before)
    .unwrap();
    let core = Core::spawn(
        &HistoryPool::new(PoolLimits::default()),
        Role::Ordinary,
        CreationOrigin {
            branch: BranchId::fresh().unwrap(),
            batch: BatchId::fresh().unwrap(),
        },
        before.clone(),
    )
    .unwrap();
    let send = |command| core.request(command).unwrap();
    let snapshot = || {
        let Event::QueryResult(QueryResult::Snapshot { revision, document }) =
            send(Command::Query(Query::Snapshot))
        else {
            panic!("expected snapshot");
        };
        (revision, document)
    };
    assert!(matches!(
        send(replace(0, 2, 5999)),
        Event::BatchRejected {
            error: BatchError::OperationFailed {
                op_number: 2,
                error: OpError::InvalidSampleAudio { .. }
            },
            ..
        }
    ));
    assert_eq!(snapshot(), (TimelineRevision(0), before.clone().into()));

    let Event::DocumentChanged {
        doc,
        revision: TimelineRevision(1),
        ..
    } = send(replace(0, 2, 6000))
    else {
        panic!("expected a single accepted batch");
    };
    assert_eq!(doc.asset(AssetId(2)), Some(&asset(2)));
    assert_eq!(doc.tracks[0].clips[0].asset, AssetId(2));
    assert_eq!(
        send(replace(0, 3, 6000)),
        Event::RevisionConflict {
            expected: TimelineRevision(0),
            actual: TimelineRevision(1),
            token: None
        }
    );
    assert_eq!(snapshot(), (TimelineRevision(1), doc.clone()));
    send(Command::Undo);
    assert_eq!(snapshot(), (TimelineRevision(2), before.into()));
    send(Command::Redo);
    assert_eq!(snapshot(), (TimelineRevision(3), doc));
}
