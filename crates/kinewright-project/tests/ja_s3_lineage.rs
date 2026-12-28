#![cfg(all(feature = "test-util", target_os = "linux"))]
use kinewright_core::{Command, Event, Operation, TimeCode, TrackId};
use kinewright_media::test_support::TempDirectory;
use kinewright_project::operation_actor::Core;
use kinewright_project::{
    bundle::{LoadedBundle, ProjectBundle},
    bundle_records::{BranchId, ObjectRef, RecordKind},
    c0_fixtures::build_c0_fixture_pair,
    feedback_mapping::{FeedbackBeatOwner, MappedFeedback, MappedFrame, RetainedPlacement},
    receipts::{CommandId, ReceiptLookup, ReceiptResult},
    store::SealedObject,
    studio_records::*,
};
use std::path::Path;

fn same_range(clip: kinewright_core::ClipId) -> RetainedPlacement {
    RetainedPlacement {
        clip,
        same_source_range: true,
    }
}

fn metadata(b: &mut ProjectBundle, scope: MetadataScope, change: MetadataChange) -> MetadataResult {
    let id = CommandId {
        issuer: b.issue_metadata_issuer().unwrap(),
        sequence: 1,
    };
    let envelope = MetadataEnvelope {
        id,
        project_id: b.project_id().clone(),
        target_branch: b.manual_branch_id().clone(),
        owner_epoch: b.store().owner_epoch(),
        expected_head: b.manual_head().cloned(),
    };
    let update = MetadataUpdate {
        expected_root_generation: b.root().unwrap().generation,
        change,
    };
    let ReceiptLookup::Committed(receipt) = b.metadata_command(&envelope, scope, &update).unwrap()
    else {
        panic!("committed metadata")
    };
    let ReceiptResult::Metadata { result } = receipt.result else {
        panic!("metadata result")
    };
    result
}
fn blob(b: &mut ProjectBundle, bytes: &[u8]) -> SealedObject {
    let reference = ObjectRef {
        sha256: kinewright_media::sha256_bytes(bytes),
        byte_length: bytes.len() as u64,
        record_kind: RecordKind::OwnedEvidence,
    };
    b.store_mut()
        .unwrap()
        .admit_blob(&mut &*bytes, &reference, &[])
        .unwrap()
}
fn publish(b: &mut ProjectBundle, branch: &BranchId) -> SnapshotKey {
    let publication = PublishSnapshot {
        version: VersionId::fresh().unwrap(),
        expected_head: b.checkpoint(branch).unwrap().head_id.clone(),
        checkpoint_ref: b.checkpoint_reference(branch).unwrap(),
        parent_version: None,
        run_provenance: None,
        revision_refs: vec![],
    };
    let MetadataResult::Snapshot(key) = metadata(
        b,
        MetadataScope::Snapshot,
        MetadataChange::PublishSnapshot(publication),
    ) else {
        panic!("snapshot")
    };
    key
}
fn feedback(b: &mut ProjectBundle, key: SnapshotKey, clip: kinewright_core::ClipId) -> ObjectRef {
    let snapshot = b.read_snapshot(&key).unwrap();
    let checkpoint = b
        .store()
        .read_record::<kinewright_project::bundle_records::BranchCheckpoint>(
            &snapshot.descriptor.checkpoint_ref,
        )
        .unwrap();
    let reader = checkpoint
        .open(b.store(), b.history_pool())
        .unwrap()
        .into_reader()
        .unwrap();
    let depth = reader.history().undo().len();
    let lineage = reader.into_boundary(depth).unwrap();
    let occurrence = lineage.lineage().occurrences[&clip].clone();
    drop(lineage);
    let text = blob(b, b"move this chart");
    let strokes = blob(b, b"[[0.25,0.75]]");
    let proof = blob(b, b"original frame six");
    let revision = FeedbackRevision {
        comment_id: CommentId::fresh().unwrap(),
        revision: 1,
        predecessor: None,
        anchor: FeedbackAnchor {
            snapshot: key,
            frame: 8,
            fps: FrameRate {
                numerator: 30,
                denominator: 1,
            },
            raster_size: [1920, 1080],
            orientation: Orientation::Upright,
            target: Some(FeedbackTarget {
                local_clip_id: clip,
                occurrence_id: Some(occurrence),
                local_frame: Some(6),
            }),
            source_ref: None,
            script_beat_id: Some("chart".into()),
        },
        original_text_ref: text.reference.clone(),
        strokes_ref: strokes.reference.clone(),
        frame_proof_ref: proof.reference.clone(),
        voice_ref: None,
        transcript_revision: None,
    };
    let MetadataResult::Feedback(reference) = metadata(
        b,
        MetadataScope::Feedback,
        MetadataChange::SaveFeedback(revision),
    ) else {
        panic!("feedback")
    };
    reference
}
fn apply(core: &Core, operation: Operation) {
    assert!(matches!(
        core.request(Command::Do(operation)).unwrap(),
        Event::DocumentChanged { .. }
    ));
}
fn request(b: &ProjectBundle, original: &ObjectRef, branch: &BranchId) -> ResolveFeedback {
    ResolveFeedback {
        comment_revision_ref: original.clone(),
        candidate_checkpoint_ref: b.checkpoint_reference(branch).unwrap(),
        beat_map_ref: None,
    }
}
struct Beats(Vec<MappedFrame>);
impl FeedbackBeatOwner for Beats {
    fn candidates(
        &self,
        _: &ResolveFeedback,
        _: &FeedbackRevision,
        _: &kinewright_project::bundle_records::BranchCheckpoint,
    ) -> Result<Vec<MappedFrame>, kinewright_project::bundle::BundleError> {
        Ok(self.0.clone())
    }
}

#[test]
fn s3_old_feedback_reverse_split_ancestry() {
    let temp = TempDirectory::new_in(Path::new(env!("CARGO_TARGET_TMPDIR")), "s3-reverse-split");
    let [fixture, _] = build_c0_fixture_pair(temp.root()).unwrap();
    let mut owner = LoadedBundle::read(
        &fixture.path,
        &kinewright_project::operation_history::HistoryPool::new(
            kinewright_project::operation_history::PoolLimits::default(),
        ),
    )
    .unwrap()
    .into_writer()
    .unwrap();
    let branch = owner.manual_branch_id().clone();
    let baseline = owner.branch_history(&branch).unwrap();
    let parent = baseline.history().document().tracks[0].clips[0].id;
    drop(baseline);
    let core = open_branch(&owner, &branch);
    apply(
        &core,
        Operation::SplitClip {
            clip: parent,
            at: TimeCode(6),
        },
    );
    owner.save_branch(&branch, &core).unwrap();
    let split = owner.branch_history(&branch).unwrap();
    let child = split.history().document().tracks[0]
        .clips
        .iter()
        .find(|clip| clip.timeline_start == TimeCode(6))
        .unwrap()
        .id;
    assert_ne!(parent, child);
    drop(split);
    let key = publish(&mut owner, &branch);
    let original = feedback(&mut owner, key, child);
    core.request(Command::Undo).unwrap();
    owner.save_branch(&branch, &core).unwrap();
    let restored = owner
        .resolve_feedback(&request(&owner, &original, &branch), None)
        .unwrap();
    assert_eq!(
        restored.resolution.temporal,
        TemporalStatus::Exact,
        "S3_REVERSE_SPLIT_IS_NOT_REMOVAL"
    );
    assert_eq!(
        restored.candidates,
        vec![MappedFrame {
            clip: parent,
            frame: 8
        }]
    );
    assert_eq!(
        restored.same_placement(),
        None,
        "S3_REJOINED_PARENT_IS_NOT_THE_MARKED_PIECE"
    );
    core.request(Command::Redo).unwrap();
    owner.save_branch(&branch, &core).unwrap();
    let redone = owner
        .resolve_feedback(&request(&owner, &original, &branch), None)
        .unwrap();
    assert_eq!(redone.resolution.temporal, TemporalStatus::Exact);
    assert_eq!(
        redone.candidates,
        vec![MappedFrame {
            clip: child,
            frame: 8
        }]
    );
    assert_eq!(redone.same_placement(), Some(same_range(child)));
    // The surviving left half predates this note on the right half.
    apply(&core, Operation::DeleteClip { clip: child });
    owner.save_branch(&branch, &core).unwrap();
    let deleted = owner
        .resolve_feedback(&request(&owner, &original, &branch), None)
        .unwrap();
    assert_eq!(deleted.resolution.temporal, TemporalStatus::Removed);
    assert!(deleted.candidates.is_empty());
}

#[test]
#[allow(
    clippy::too_many_lines,
    reason = "One saved origin is checked against each real Core operation and checkpoint"
)]
fn s3_old_feedback_mapping() {
    let temp = TempDirectory::new_in(Path::new(env!("CARGO_TARGET_TMPDIR")), "s3-lineage");
    let [fixture, _other] = build_c0_fixture_pair(temp.root()).unwrap();
    let mut b = LoadedBundle::read(
        &fixture.path,
        &kinewright_project::operation_history::HistoryPool::new(
            kinewright_project::operation_history::PoolLimits::default(),
        ),
    )
    .unwrap()
    .into_writer()
    .unwrap();
    let manual = b.manual_branch_id().clone();
    let baseline = b.branch_history(&manual).unwrap();
    let clip = baseline.history().document().tracks[0].clips[0].id;
    let asset = baseline.history().document().tracks[0].clips[0].asset;
    let key = publish(&mut b, &manual);
    let original = feedback(&mut b, key, clip);
    let original_bytes = b
        .store()
        .read_evidence(&b.read_feedback(&original).unwrap().revision.strokes_ref)
        .unwrap()
        .to_vec();
    let original_revision = b.read_feedback(&original).unwrap().revision;
    let branch = b
        .fork_branch(
            &manual,
            kinewright_project::operation_history::Role::Ordinary,
        )
        .unwrap();
    drop(baseline);
    let core = open_branch(&b, &branch);
    let mut general = original_revision.clone();
    general.comment_id = CommentId::fresh().unwrap();
    general.anchor.target = None;
    let MetadataResult::Feedback(general) = metadata(
        &mut b,
        MetadataScope::Feedback,
        MetadataChange::SaveFeedback(general),
    ) else {
        panic!("general note")
    };
    let unchosen = b
        .resolve_feedback(&request(&b, &general, &branch), None)
        .unwrap();
    assert!(unchosen.candidates.is_empty());
    assert_eq!(unchosen.same_placement(), None);
    let exact = b
        .resolve_feedback(&request(&b, &original, &branch), None)
        .unwrap();
    assert_eq!(exact.same_placement(), Some(same_range(clip)));
    assert_eq!(
        (exact.resolution.temporal, exact.resolution.spatial),
        (TemporalStatus::Exact, SpatialStatus::Exact)
    );
    apply(
        &core,
        Operation::MoveClip {
            clip,
            to_track: TrackId(1),
            to: TimeCode(30),
        },
    );
    b.save_branch(&branch, &core).unwrap();
    let moved = b
        .resolve_feedback(&request(&b, &original, &branch), None)
        .unwrap();
    assert_eq!(moved.candidates[0].frame, 38);
    assert_eq!(moved.same_placement(), Some(same_range(clip)));
    assert_eq!(
        (moved.resolution.temporal, moved.resolution.spatial),
        (TemporalStatus::Mapped, SpatialStatus::Exact)
    );
    apply(
        &core,
        Operation::TrimClip {
            clip,
            new_source: TimeCode(2)..TimeCode(12),
        },
    );
    b.save_branch(&branch, &core).unwrap();
    let trimmed = b
        .resolve_feedback(&request(&b, &original, &branch), None)
        .unwrap();
    assert_eq!(trimmed.candidates[0].frame, 38);
    assert_eq!(trimmed.resolution.temporal, TemporalStatus::Mapped);
    assert_eq!(
        trimmed.same_placement(),
        Some(RetainedPlacement {
            clip,
            same_source_range: false
        })
    );
    apply(
        &core,
        Operation::SplitClip {
            clip,
            at: TimeCode(36),
        },
    );
    b.save_branch(&branch, &core).unwrap();
    let split = b
        .resolve_feedback(&request(&b, &original, &branch), None)
        .unwrap();
    assert_eq!(split.candidates[0].frame, 38);
    assert_eq!(split.resolution.temporal, TemporalStatus::Mapped);
    assert_eq!(split.same_placement(), None);
    core.request(Command::Undo).unwrap();
    b.save_branch(&branch, &core).unwrap();
    assert_eq!(
        b.resolve_feedback(&request(&b, &original, &branch), None)
            .unwrap()
            .candidates[0]
            .clip,
        clip
    );
    core.request(Command::Redo).unwrap();
    b.save_branch(&branch, &core).unwrap();
    assert_eq!(
        b.resolve_feedback(&request(&b, &original, &branch), None)
            .unwrap()
            .candidates,
        split.candidates
    );
    drop(core);
    let geometry_branch = b
        .fork_branch(
            &manual,
            kinewright_project::operation_history::Role::Ordinary,
        )
        .unwrap();
    let geometry_core = open_branch(&b, &geometry_branch);
    let transform: kinewright_core::Effect = serde_json::from_value(serde_json::json!({
        "id": 100, "name": "transform", "parameters": {},
        "keyframes": { "scale_percent": { "keyframes": [
            { "at": 0, "value": 50, "interpolation": "linear" },
            { "at": 10, "value": 100, "interpolation": "linear" }
        ] } }
    }))
    .unwrap();
    apply(
        &geometry_core,
        Operation::AddEffect {
            clip,
            effect: transform,
        },
    );
    b.save_branch(&geometry_branch, &geometry_core).unwrap();
    let transformed = b
        .resolve_feedback(&request(&b, &original, &geometry_branch), None)
        .unwrap();
    assert_eq!(
        (
            transformed.resolution.temporal,
            transformed.resolution.spatial
        ),
        (TemporalStatus::Exact, SpatialStatus::Transformed)
    );
    let points = transformed.proposed_points.unwrap();
    assert!((points[0][0] - 0.275).abs() < 1e-6);
    assert!((points[0][1] - 0.725).abs() < 1e-6);
    let crop: kinewright_core::Effect = serde_json::from_value(serde_json::json!({
        "id": 101, "name": "crop", "parameters": { "left_percent": 25 }
    }))
    .unwrap();
    apply(&geometry_core, Operation::AddEffect { clip, effect: crop });
    b.save_branch(&geometry_branch, &geometry_core).unwrap();
    let cropped = b
        .resolve_feedback(&request(&b, &original, &geometry_branch), None)
        .unwrap();
    assert_eq!(
        (cropped.resolution.temporal, cropped.resolution.spatial),
        (TemporalStatus::Exact, SpatialStatus::Unresolved)
    );
    geometry_core.request(Command::Undo).unwrap();
    let reframe: kinewright_core::Effect = serde_json::from_value(serde_json::json!({
        "id": 102, "name": "reframe", "parameters": { "target_aspect_basis_points": 5625 }
    }))
    .unwrap();
    apply(
        &geometry_core,
        Operation::AddEffect {
            clip,
            effect: reframe,
        },
    );
    b.save_branch(&geometry_branch, &geometry_core).unwrap();
    let vertical = b
        .resolve_feedback(&request(&b, &original, &geometry_branch), None)
        .unwrap();
    assert_eq!(
        (vertical.resolution.temporal, vertical.resolution.spatial),
        (TemporalStatus::Exact, SpatialStatus::Unresolved)
    );

    drop(geometry_core);
    let sibling = b
        .fork_branch(
            &manual,
            kinewright_project::operation_history::Role::Ordinary,
        )
        .unwrap();
    let recreated = open_branch(&b, &sibling);
    let clips: Vec<_> = recreated
        .baseline_document()
        .unwrap()
        .tracks
        .iter()
        .flat_map(|track| track.clips.iter().map(|clip| clip.id))
        .collect();
    for clip in &clips {
        apply(&recreated, Operation::DeleteClip { clip: *clip });
    }
    apply(
        &recreated,
        Operation::AddClip {
            track: TrackId(1),
            asset,
            at: TimeCode::ZERO,
            source: TimeCode::ZERO..TimeCode(12),
        },
    );
    b.save_branch(&sibling, &recreated).unwrap();
    assert_eq!(
        recreated
            .export_history()
            .unwrap()
            .history()
            .document
            .tracks[0]
            .clips[0]
            .id,
        clip
    );
    let removed = b
        .resolve_feedback(&request(&b, &original, &sibling), None)
        .unwrap();
    assert_eq!(
        (removed.resolution.temporal, removed.resolution.spatial),
        (TemporalStatus::Removed, SpatialStatus::Removed)
    );
    let sibling_key = publish(&mut b, &sibling);
    let sibling_feedback = feedback(&mut b, sibling_key, clip);
    let other_sibling = b
        .fork_branch(
            &manual,
            kinewright_project::operation_history::Role::Ordinary,
        )
        .unwrap();
    drop(recreated);
    let independent = open_branch(&b, &other_sibling);
    for clip in clips {
        apply(&independent, Operation::DeleteClip { clip });
    }
    apply(
        &independent,
        Operation::AddClip {
            track: TrackId(1),
            asset,
            at: TimeCode::ZERO,
            source: TimeCode::ZERO..TimeCode(12),
        },
    );
    b.save_branch(&other_sibling, &independent).unwrap();
    drop(independent);
    let collision = b
        .resolve_feedback(&request(&b, &sibling_feedback, &other_sibling), None)
        .unwrap();
    assert_eq!(
        (collision.resolution.temporal, collision.resolution.spatial),
        (TemporalStatus::Removed, SpatialStatus::Removed)
    );
    let mut beat_request = request(&b, &original, &sibling);
    beat_request.beat_map_ref = Some(original_revision.original_text_ref.clone());
    let replacement = b
        .resolve_feedback(
            &beat_request,
            Some(&Beats(vec![MappedFrame { clip, frame: 6 }])),
        )
        .unwrap();
    assert_eq!(
        replacement.same_placement(),
        None,
        "S3_BEAT_ON_A_REUSED_CLIP_ID_IS_NOT_THE_PLACEMENT"
    );
    assert_eq!(
        (
            replacement.resolution.temporal,
            replacement.resolution.spatial
        ),
        (TemporalStatus::Mapped, SpatialStatus::Unresolved)
    );
    let repeated = b
        .resolve_feedback(
            &beat_request,
            Some(&Beats(vec![
                MappedFrame { clip, frame: 6 },
                MappedFrame { clip, frame: 7 },
            ])),
        )
        .unwrap();
    assert_eq!(
        (repeated.resolution.temporal, repeated.resolution.spatial),
        (TemporalStatus::Ambiguous, SpatialStatus::Unresolved)
    );
    assert_eq!(
        b.resolve_feedback(&beat_request, None)
            .unwrap()
            .resolution
            .temporal,
        TemporalStatus::Unresolved
    );
    // Abandoned sibling edits have no route into the accepted branch's head map.
    assert_eq!(
        b.resolve_feedback(&request(&b, &original, &branch), None)
            .unwrap()
            .candidates,
        split.candidates
    );
    assert_eq!(
        b.read_feedback(&original).unwrap().revision,
        original_revision
    );
    assert_eq!(
        &*b.store()
            .read_evidence(&original_revision.strokes_ref)
            .unwrap(),
        &original_bytes
    );
}

/// A comment on a clip follows it into composite shots, to wherever the film
/// shows it, and is never called removed while the clip may still be there.
#[test]
fn feedback_follows_a_clip_into_composite_shots() {
    use kinewright_core::CompositeId;
    let temp = TempDirectory::new_in(Path::new(env!("CARGO_TARGET_TMPDIR")), "s3-shot-mapping");
    let [fixture, _other] = build_c0_fixture_pair(temp.root()).unwrap();
    let mut b = LoadedBundle::read(
        &fixture.path,
        &kinewright_project::operation_history::HistoryPool::new(
            kinewright_project::operation_history::PoolLimits::default(),
        ),
    )
    .unwrap()
    .into_writer()
    .unwrap();
    let manual = b.manual_branch_id().clone();
    let core = open_branch(&b, &manual);
    let clip = core.export_history().unwrap().history().document.tracks[0].clips[0].id;
    let key = publish(&mut b, &manual);
    let original = feedback(&mut b, key, clip);
    let shown = |core: &Core, id: u64| {
        core.export_history()
            .unwrap()
            .history()
            .document
            .every_clip()
            .find(|clip| clip.content.composite() == Some(CompositeId(id)))
            .unwrap()
            .id
    };
    let resolve = |b: &mut ProjectBundle, core: &Core| {
        b.save_branch(&manual, core).unwrap();
        let mapped = b
            .resolve_feedback(&request(b, &original, &manual), None)
            .unwrap();
        (
            mapped.resolution.temporal,
            mapped.resolution.spatial,
            mapped
                .candidates
                .iter()
                .map(|candidate| (candidate.clip, candidate.frame))
                .collect::<Vec<_>>(),
        )
    };

    apply(
        &core,
        Operation::MakeComposite {
            composite: CompositeId(1),
            name: "Shot".into(),
            clips: vec![clip],
        },
    );
    // The frame is known; how the shot around it is framed is not.
    assert_eq!(
        resolve(&mut b, &core),
        (
            TemporalStatus::Exact,
            SpatialStatus::Unresolved,
            vec![(clip, 8)]
        )
    );
    let outer = shown(&core, 1);
    apply(
        &core,
        Operation::MakeComposite {
            composite: CompositeId(2),
            name: "Outer".into(),
            clips: vec![outer],
        },
    );
    let outer = shown(&core, 2);
    apply(
        &core,
        Operation::MoveClip {
            clip: outer,
            to_track: TrackId(1),
            to: TimeCode(300),
        },
    );
    assert_eq!(
        resolve(&mut b, &core),
        (
            TemporalStatus::Mapped,
            SpatialStatus::Unresolved,
            vec![(clip, 308)]
        )
    );
    apply(&core, Operation::DeleteClip { clip: outer });
    assert_eq!(
        resolve(&mut b, &core).0,
        TemporalStatus::Unresolved,
        "the clip is still in the project, in a shot nothing shows"
    );
}

/// The project fixture with one comment, on its first clip at frame 8.
struct Commented {
    _temp: TempDirectory,
    bundle: ProjectBundle,
    branch: BranchId,
    core: Core,
    clip: kinewright_core::ClipId,
    comment: ObjectRef,
}
impl Commented {
    fn new(name: &str) -> Self {
        let temp = TempDirectory::new_in(Path::new(env!("CARGO_TARGET_TMPDIR")), name);
        let [fixture, _other] = build_c0_fixture_pair(temp.root()).unwrap();
        let mut bundle = LoadedBundle::read(
            &fixture.path,
            &kinewright_project::operation_history::HistoryPool::new(
                kinewright_project::operation_history::PoolLimits::default(),
            ),
        )
        .unwrap()
        .into_writer()
        .unwrap();
        let branch = bundle.manual_branch_id().clone();
        let core = open_branch(&bundle, &branch);
        let clip = core.export_history().unwrap().history().document.tracks[0].clips[0].id;
        let key = publish(&mut bundle, &branch);
        let comment = feedback(&mut bundle, key, clip);
        Self {
            _temp: temp,
            bundle,
            branch,
            core,
            clip,
            comment,
        }
    }
    fn main_clip(&self) -> kinewright_core::Clip {
        let history = self.core.export_history().unwrap();
        history.history().document.tracks[0].clips[0].clone()
    }
    fn mapped(&mut self) -> MappedFeedback {
        self.bundle.save_branch(&self.branch, &self.core).unwrap();
        let request = request(&self.bundle, &self.comment, &self.branch);
        self.bundle.resolve_feedback(&request, None).unwrap()
    }
    fn resolve(&mut self) -> (TemporalStatus, Vec<i64>) {
        let mapped = self.mapped();
        let frames = mapped.candidates.iter().map(|place| place.frame).collect();
        (mapped.resolution.temporal, frames)
    }
    fn make_shot(&self, clip: kinewright_core::ClipId) {
        apply(
            &self.core,
            Operation::MakeComposite {
                composite: kinewright_core::CompositeId(1),
                name: "Shot".into(),
                clips: vec![clip],
            },
        );
    }
}

/// One frame still showing does not mean the marked placement is still whole.
#[test]
fn a_split_keeps_the_marked_frame_but_not_the_marked_placement() {
    let mut story = Commented::new("s3-split-placement");
    let clip = story.clip;
    let at = TimeCode(10);
    apply(&story.core, Operation::SplitClip { clip, at });
    let split = story.mapped();
    assert_eq!(split.resolution.temporal, TemporalStatus::Exact);
    assert_eq!(split.candidates, [MappedFrame { clip, frame: 8 }]);
    assert_eq!(
        split.same_placement(),
        None,
        "S3_ONE_FRAME_AFTER_A_SPLIT_IS_NOT_THE_PLACEMENT"
    );
    drop(split);
    core_undo(&story.core);
    assert_eq!(story.mapped().same_placement(), Some(same_range(clip)));
}

#[test]
fn a_marked_placement_is_only_known_directly_on_the_main_timeline() {
    let mut story = Commented::new("s3-nested-placement");
    let clip = story.clip;
    let check = |mapped: MappedFeedback| {
        assert_eq!(mapped.resolution.temporal, TemporalStatus::Exact);
        assert_eq!(mapped.candidates, [MappedFrame { clip, frame: 8 }]);
        assert_eq!(mapped.same_placement(), None);
    };
    story.make_shot(clip);
    check(story.mapped());
    // Marked inside the shot, then back on the main timeline as the same use.
    let key = publish(&mut story.bundle, &story.branch);
    story.comment = feedback(&mut story.bundle, key, clip);
    core_undo(&story.core);
    check(story.mapped());
}

#[test]
fn a_speed_curve_in_either_cut_can_hide_changes_between_the_same_endpoints() {
    let mut story = Commented::new("s3-remap-extremes");
    let before = story.main_clip();
    let clip = story.clip;
    // Only three source frames survive. Frame 6 still appears at timeline frame 8.
    let remap = serde_json::from_value(serde_json::json!({
        "curve": { "keyframes": [
            { "at": 0, "value": 0, "interpolation": "hold" },
            { "at": 8, "value": 6_000, "interpolation": "hold" },
            { "at": 9, "value": 11_000, "interpolation": "hold" }
        ] },
        "duration": 10
    }))
    .unwrap();
    apply(&story.core, Operation::SetClipTimeRemap { clip, remap });
    assert_eq!(story.main_clip().source_range, before.source_range);
    let check = |mapped: MappedFeedback| {
        assert_eq!(mapped.resolution.temporal, TemporalStatus::Exact);
        assert_eq!(mapped.candidates, [MappedFrame { clip, frame: 8 }]);
        assert_eq!(mapped.same_placement(), None);
    };
    check(story.mapped());
    let key = publish(&mut story.bundle, &story.branch);
    story.comment = feedback(&mut story.bundle, key, clip);
    core_undo(&story.core);
    check(story.mapped());
}

#[test]
fn replacing_footage_in_place_preserves_the_use_of_the_recording() {
    let mut story = Commented::new("s3-in-place");
    let original = story.main_clip();
    let clip = original.id;
    let asset = original.asset;
    apply(
        &story.core,
        Operation::FitToFill {
            clip,
            asset,
            source: TimeCode(2)..TimeCode(10),
        },
    );
    let fitted = story.mapped();
    assert_eq!(fitted.candidates.len(), 1);
    assert_eq!(
        fitted.same_placement(),
        Some(RetainedPlacement {
            clip,
            same_source_range: false,
        })
    );
    drop(fitted);
    apply(
        &story.core,
        Operation::ReplaceClip {
            clip,
            asset,
            source: original.source_range,
        },
    );
    let restored = story.mapped();
    assert_eq!(restored.candidates, [MappedFrame { clip, frame: 8 }]);
    assert_eq!(restored.same_placement(), Some(same_range(clip)));
}

#[test]
fn a_placement_that_shows_the_marked_frame_twice_is_ambiguous() {
    let mut story = Commented::new("s3-repeated-placement");
    let remap = serde_json::from_value(serde_json::json!({
        "curve": { "keyframes": [
            { "at": 0, "value": 0, "interpolation": "linear" },
            { "at": 10, "value": 10_000, "interpolation": "linear" },
            { "at": 20, "value": 0, "interpolation": "linear" }
        ] },
        "duration": 20
    }))
    .unwrap();
    let clip = story.clip;
    apply(&story.core, Operation::SetClipTimeRemap { clip, remap });
    let mapped = story.mapped();
    assert_eq!(mapped.resolution.temporal, TemporalStatus::Ambiguous);
    assert!(mapped.candidates.iter().all(|place| place.clip == clip));
    assert_eq!(mapped.same_placement(), None);
}

/// Breaking a shot apart leaves copies of its clips in the film, so a comment
/// on one is not on something removed when the shot goes afterwards.
#[test]
fn feedback_is_not_called_removed_after_its_shot_is_broken_apart() {
    let mut story = Commented::new("s3-shot-broken");
    let clip = story.clip;
    story.make_shot(clip);
    let shown = story.main_clip().id;
    apply(
        &story.core,
        Operation::BreakComposite { clips: vec![shown] },
    );
    let remove = Operation::RemoveComposite {
        composite: kinewright_core::CompositeId(1),
    };
    apply(&story.core, remove);
    assert_ne!(story.main_clip().id, clip, "a copy with its own id");
    assert_eq!(story.resolve(), (TemporalStatus::Unresolved, vec![]));
    // Once the copy is gone too, nothing shows the footage.
    let copy = story.main_clip().id;
    apply(&story.core, Operation::DeleteClip { clip: copy });
    assert_eq!(story.resolve(), (TemporalStatus::Removed, vec![]));
}

/// Another use of the same footage, added by hand, is not where the comment was.
#[test]
fn feedback_distinguishes_trimming_the_noted_frame_from_deleting_the_clip() {
    let mut story = Commented::new("s3-same-footage");
    let old = story.main_clip();
    apply(
        &story.core,
        Operation::AddClip {
            track: TrackId(1),
            asset: old.asset,
            at: TimeCode(300),
            source: old.source_range.clone(),
        },
    );
    // Source frame 6 now appears only in the other use of the recording.
    apply(
        &story.core,
        Operation::TrimClip {
            clip: old.id,
            new_source: old.source_range.start..TimeCode(6),
        },
    );
    let trimmed = story.mapped();
    assert_eq!(trimmed.resolution.temporal, TemporalStatus::Unresolved);
    assert!(trimmed.candidates.is_empty());
    assert_eq!(trimmed.same_placement(), None);
    core_undo(&story.core);
    let restored = story.mapped();
    assert_eq!(restored.resolution.temporal, TemporalStatus::Exact);
    assert_eq!(
        restored.candidates,
        [MappedFrame {
            clip: old.id,
            frame: 8
        }]
    );
    assert_eq!(restored.same_placement(), Some(same_range(old.id)));
    apply(&story.core, Operation::DeleteClip { clip: old.id });
    let deleted = story.mapped();
    assert_eq!(deleted.resolution.temporal, TemporalStatus::Removed);
    assert!(deleted.candidates.is_empty());
    assert_eq!(deleted.same_placement(), None);
}

#[test]
fn disabling_the_noted_clip_does_not_remove_it() {
    let mut story = Commented::new("s3-disabled-note");
    apply(
        &story.core,
        Operation::SetClipEnabled {
            clip: story.clip,
            enabled: false,
        },
    );
    assert_eq!(story.resolve(), (TemporalStatus::Unresolved, vec![]));
}

/// A slowed clip holds each source frame for several of the shot's. A shot
/// trimmed to begin on the second of them still shows it.
#[test]
fn feedback_finds_a_held_frame_a_trimmed_shot_begins_with() {
    let mut story = Commented::new("s3-shot-held-frame");
    let clip = story.clip;
    apply(
        &story.core,
        Operation::SetClipSpeed {
            clip,
            speed_percent: 50,
        },
    );
    let (_, slowed) = story.resolve();
    let [first] = slowed[..] else {
        panic!("one place: {slowed:?}")
    };
    story.make_shot(clip);
    assert_eq!(story.resolve().1, [first]);
    let shown = story.main_clip();
    // The shot begins where the clip did, so its frames count from there.
    let local = first - shown.timeline_start.0;
    let trim = |new_source| Operation::TrimClip {
        clip: shown.id,
        new_source,
    };
    apply(
        &story.core,
        trim(TimeCode(local + 1)..shown.source_range.end),
    );
    let (status, frames) = story.resolve();
    assert!(
        !frames.is_empty(),
        "{status:?}: the held frame is still shown"
    );
    let begins = story.main_clip().timeline_start.0;
    assert_eq!(frames, [begins]);
    // Past the last frame that holds it, the film no longer shows it.
    core_undo(&story.core);
    apply(
        &story.core,
        trim(TimeCode(local + 4)..shown.source_range.end),
    );
    assert_eq!(story.resolve(), (TemporalStatus::Unresolved, vec![]));
}
/// A clip shaped by another track, or shaping one, is still where it was. Which
/// part of it shows is not known, so a drawing on it is not carried over.
#[test]
fn feedback_on_a_clip_with_a_matte_keeps_its_frame_but_not_its_drawing() {
    let mut story = Commented::new("s3-track-matte");
    let clip = story.clip;
    let place = |story: &mut Commented| {
        story
            .bundle
            .save_branch(&story.branch, &story.core)
            .unwrap();
        let request = request(&story.bundle, &story.comment, &story.branch);
        let mapped = story.bundle.resolve_feedback(&request, None).unwrap();
        let frames: Vec<_> = mapped.candidates.iter().map(|place| place.frame).collect();
        (
            mapped.resolution.temporal,
            mapped.resolution.spatial,
            frames,
        )
    };
    let exact = (TemporalStatus::Exact, SpatialStatus::Exact, vec![8]);
    assert_eq!(place(&mut story), exact);
    // Each copy of the history is let go at once, so saving has room for its own.
    let document = |story: &Commented| {
        let history = story.core.export_history().unwrap();
        history.history().document.clone()
    };
    let track = document(&story).next_track_id().unwrap();
    apply(
        &story.core,
        Operation::AddTrack {
            track: kinewright_core::Track {
                id: track,
                kind: kinewright_core::TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![],
            },
        },
    );
    apply(
        &story.core,
        Operation::AddSolidClip {
            track,
            timeline_start: TimeCode(0),
            duration: TimeCode(20),
            color: kinewright_core::SolidColor { r: 9, g: 9, b: 9 },
        },
    );
    let tracks = document(&story).tracks.clone();
    let solid = tracks.last().unwrap().clips[0].id;
    let matte = |clip, track| Operation::SetClipTrackMatte {
        clip,
        matte: Some(kinewright_core::TrackMatte {
            track,
            channel: kinewright_core::MatteChannel::Alpha,
            invert: false,
        }),
    };
    let unknown = (TemporalStatus::Exact, SpatialStatus::Unresolved, vec![8]);
    for edit in [matte(clip, track), matte(solid, tracks[0].id)] {
        apply(&story.core, edit);
        assert_eq!(place(&mut story), unknown);
        core_undo(&story.core);
    }
}

fn core_undo(core: &Core) {
    core.request(Command::Undo).unwrap();
}

#[test]
#[allow(
    clippy::too_many_lines,
    reason = "The import, replacement and removal share one durable fixture owner"
)]
fn s3_old_feedback_mapping_take_replacement_and_removal() {
    use kinewright_media::test_support::GeneratedMedia;
    use kinewright_project::editing_session::Ja1EditingSession;
    let temp = TempDirectory::new_in(Path::new(env!("CARGO_TARGET_TMPDIR")), "s3-take-mapping");
    let [fixture, _other] = build_c0_fixture_pair(temp.root()).unwrap();
    let mut b = LoadedBundle::read(
        &fixture.path,
        &kinewright_project::operation_history::HistoryPool::new(
            kinewright_project::operation_history::PoolLimits::default(),
        ),
    )
    .unwrap()
    .into_writer()
    .unwrap();
    let manual = b.manual_branch_id().clone();
    let core = open_branch(&b, &manual);
    let clip = core.export_history().unwrap().history().document.tracks[0].clips[0].id;
    let key = publish(&mut b, &manual);
    let original = feedback(&mut b, key, clip);
    let inputs = b.checkpoint(&manual).unwrap().input_manifest_ref.clone();
    let mut session = Ja1EditingSession::from_bundle(b, &core, inputs).unwrap();
    let green = GeneratedMedia::ffmpeg(
        "replacement-take",
        &[
            "-f",
            "lavfi",
            "-i",
            "color=c=green:s=32x24:r=24:d=0.5",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=990:sample_rate=48000:duration=0.5",
            "-c:v",
            "libx264",
            "-qp",
            "0",
            "-x264-params",
            "colorprim=bt709:transfer=bt709:colormatrix=bt709",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuv420p",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-colorspace",
            "bt709",
            "-c:a",
            "pcm_s16le",
            "-shortest",
        ],
        "mkv",
    );
    let (take, _) = session.import_owned_media(green.path()).unwrap();
    apply(
        &core,
        Operation::ReplaceClip {
            clip,
            asset: take.id,
            source: TimeCode::ZERO..take.duration,
        },
    );
    session.save_active().unwrap();
    drop(session);
    drop(core);
    let mut b = LoadedBundle::read(
        &fixture.path,
        &kinewright_project::operation_history::HistoryPool::new(
            kinewright_project::operation_history::PoolLimits::default(),
        ),
    )
    .unwrap()
    .into_writer()
    .unwrap();
    let manual = b.manual_branch_id().clone();
    let mut target = request(&b, &original, &manual);
    assert_eq!(
        b.resolve_feedback(&target, None)
            .unwrap()
            .resolution
            .temporal,
        TemporalStatus::Removed
    );
    target.beat_map_ref = Some(
        b.read_feedback(&original)
            .unwrap()
            .revision
            .original_text_ref,
    );
    let meaning = b
        .resolve_feedback(&target, Some(&Beats(vec![MappedFrame { clip, frame: 8 }])))
        .unwrap();
    assert_eq!(
        meaning.same_placement(),
        None,
        "S3_BEAT_ON_A_REPLACED_TAKE_IS_NOT_THE_PLACEMENT"
    );
    assert_eq!(
        (meaning.resolution.temporal, meaning.resolution.spatial),
        (TemporalStatus::Mapped, SpatialStatus::Unresolved)
    );
    let branch = b
        .fork_branch(
            &manual,
            kinewright_project::operation_history::Role::Ordinary,
        )
        .unwrap();
    let document = std::sync::Arc::clone(b.branch_history(&manual).unwrap().history().document());
    let removed = Core::for_test((*document).clone()).unwrap();
    apply(&removed, Operation::DeleteClip { clip });
    b.save_branch(&branch, &removed).unwrap();
    let resolution = b
        .resolve_feedback(&request(&b, &original, &branch), None)
        .unwrap();
    assert_eq!(
        (
            resolution.resolution.temporal,
            resolution.resolution.spatial
        ),
        (TemporalStatus::Removed, SpatialStatus::Removed)
    );
}

#[test]
fn compact_lineage_keeps_original_occurrences_when_a_clip_id_is_reused() {
    use kinewright_core::{Document, SolidColor, Track, TrackKind};
    use kinewright_project::bundle::BundleWriteAdmission;
    let temporary = TempDirectory::new_in(
        Path::new(env!("CARGO_TARGET_TMPDIR")),
        "compact-lineage-reused-clip",
    );
    let path = temporary.path("project.kinewright");
    let mut document = Document {
        tracks: vec![Track {
            name: None,
            id: TrackId(1),
            kind: TrackKind::Video,
            sync_lock: true,
            clips: vec![],
        }],
        ..Document::default()
    };
    let solid = |red| Operation::AddSolidClip {
        track: TrackId(1),
        timeline_start: TimeCode(0),
        duration: TimeCode(30),
        color: SolidColor { r: red, g: 0, b: 0 },
    };
    solid(0).apply(&mut document).unwrap();
    let core = Core::for_test(document).unwrap();
    let mut owner = ProjectBundle::activate(
        &path,
        BundleWriteAdmission::new_document(),
        core.history_pool(),
    )
    .unwrap();
    let inputs = owner.empty_inputs().unwrap();
    owner.save(&core, &inputs.reference).unwrap();
    let branch = owner.manual_branch_id().clone();
    let clip = kinewright_core::ClipId(1);
    let original = owner.branch_lineage(&branch).unwrap().lineage().occurrences[&clip].clone();
    apply(&core, Operation::DeleteClip { clip });
    apply(&core, solid(255));
    owner.save(&core, &inputs.reference).unwrap();
    let recreated = owner.branch_lineage(&branch).unwrap().lineage().occurrences[&clip].clone();
    assert_ne!(
        recreated, original,
        "REUSED_CLIP_GETS_A_DISTINCT_OCCURRENCE"
    );
    core.request(Command::Undo).unwrap();
    owner.save(&core, &inputs.reference).unwrap();
    let expected = owner.branch_lineage(&branch).unwrap();
    assert!(!expected.lineage().occurrences.contains_key(&clip));
    let baseline = core.boundary(0).unwrap();
    assert_eq!(baseline.lineage().occurrences[&clip], original);
    let wire = serde_json::to_vec(baseline.lineage()).unwrap();
    let restored: kinewright_project::operation_history::Lineage =
        serde_json::from_slice(&wire).unwrap();
    assert_eq!(&restored, baseline.lineage());
    drop(baseline);
    let expected_history = core.export_history().unwrap();
    drop(expected);
    drop(inputs);
    drop(owner);
    let mut loaded = LoadedBundle::read(
        &path,
        &kinewright_project::operation_history::HistoryPool::new(
            kinewright_project::operation_history::PoolLimits::default(),
        ),
    )
    .unwrap();
    let resumed = loaded.open_manual().unwrap();
    assert_eq!(
        resumed.snapshot_identity().unwrap(),
        expected_history.identity().unwrap()
    );
    let mut owner = loaded.into_writer().unwrap();
    assert!(
        !owner
            .branch_lineage(&branch)
            .unwrap()
            .lineage()
            .occurrences
            .contains_key(&clip)
    );
    resumed.request(Command::Redo).unwrap();
    let inputs = owner.empty_inputs().unwrap();
    owner.save(&resumed, &inputs.reference).unwrap();
    assert_eq!(
        owner.branch_lineage(&branch).unwrap().lineage().occurrences[&clip],
        recreated
    );
}

fn open_branch(b: &ProjectBundle, branch: &BranchId) -> Core {
    let checkpoint = b.checkpoint(branch).unwrap();
    Core::open(
        checkpoint.open(b.store(), b.history_pool()).unwrap(),
        branch.clone(),
        checkpoint.revision,
    )
    .unwrap()
}

fn three_point(story: &Commented, mode: kinewright_core::ThreePointMode, at: i64, frames: i64) {
    apply(
        &story.core,
        Operation::ThreePointEdit {
            track: TrackId(1),
            asset: story.main_clip().asset,
            source_in: Some(TimeCode(0)),
            source_out: Some(TimeCode(frames)),
            timeline_in: Some(TimeCode(at)),
            timeline_out: None,
            mode,
        },
    );
}

#[test]
fn compound_overwrite_reusing_the_last_clip_id_does_not_inherit_a_note() {
    let mut story = Commented::new("s3-overwrite-reuse");
    let audio = story
        .core
        .export_history()
        .unwrap()
        .history()
        .document
        .tracks[1]
        .clips[0]
        .id;
    apply(&story.core, Operation::DeleteClip { clip: audio });
    let old = story.main_clip();
    three_point(
        &story,
        kinewright_core::ThreePointMode::Overwrite,
        0,
        old.source_range.end.0,
    );
    assert_eq!(story.main_clip().id, old.id);
    assert_eq!(story.resolve(), (TemporalStatus::Removed, vec![]));
    core_undo(&story.core);
    assert_eq!(story.resolve(), (TemporalStatus::Exact, vec![8]));
    story.core.request(Command::Redo).unwrap();
    assert_eq!(story.resolve(), (TemporalStatus::Removed, vec![]));
}

#[test]
fn compound_insert_follows_the_second_piece_past_the_insert() {
    use kinewright_core::{ClipId, PastedClip, ThreePointMode};
    let mut story = Commented::new("s3-insert-right");
    let occurrence = |story: &Commented| {
        story
            .bundle
            .branch_lineage(&story.branch)
            .unwrap()
            .lineage()
            .occurrences[&story.clip]
            .clone()
    };
    let original = occurrence(&story);
    for paste in [false, true] {
        if paste {
            let mut clip = story.main_clip();
            clip.id = ClipId(100);
            clip.link = None;
            clip.timeline_start = TimeCode(5);
            clip.source_range.end = TimeCode(4);
            apply(
                &story.core,
                Operation::PasteClips {
                    mode: ThreePointMode::Insert,
                    clips: vec![PastedClip {
                        track: TrackId(1),
                        clip,
                    }],
                    remove: vec![],
                },
            );
        } else {
            three_point(&story, ThreePointMode::Insert, 5, 4);
        }
        assert_eq!(story.resolve(), (TemporalStatus::Mapped, vec![13]));
        let saved = story.bundle.branch_lineage(&story.branch).unwrap();
        let lineage = saved.lineage();
        let children: Vec<_> = lineage
            .split_ancestry
            .iter()
            .filter(|(_, parent, _)| parent == &original)
            .map(|(child, _, piece)| {
                assert_eq!(child, &lineage.occurrences[&piece.id]);
                assert_ne!(child, &original);
                child
            })
            .collect();
        assert_eq!(children.len(), 2);
        assert_ne!(children[0], children[1]);
        drop(saved);
        core_undo(&story.core);
        assert_eq!(story.resolve(), (TemporalStatus::Exact, vec![8]));
        assert_eq!(occurrence(&story), original);
    }
}

#[test]
fn compound_head_overwrite_keeps_the_noted_picture_on_the_tail() {
    let mut story = Commented::new("s3-overwrite-tail");
    three_point(&story, kinewright_core::ThreePointMode::Overwrite, 0, 4);
    assert_eq!(story.resolve(), (TemporalStatus::Exact, vec![8]));
    core_undo(&story.core);
    assert_eq!(story.main_clip().id, story.clip);
    assert_eq!(story.resolve(), (TemporalStatus::Exact, vec![8]));
}

#[test]
fn extending_a_split_piece_back_to_both_source_endpoints_keeps_its_new_identity() {
    let mut story = Commented::new("s3-restored-prefix");
    let original = story.main_clip();
    three_point(&story, kinewright_core::ThreePointMode::Insert, 10, 4);
    let (insert, tail) = {
        let history = story.core.export_history().unwrap();
        let [left, insert, right] = history.history().document.tracks[0].clips.as_slice() else {
            panic!("expected both pieces and the insert");
        };
        assert_eq!(left.id, original.id);
        assert_eq!(left.source_range.end, right.source_range.start);
        assert_eq!(right.timeline_start, TimeCode(15));
        (insert.id, right.id)
    };
    apply(&story.core, Operation::DeleteClip { clip: insert });
    apply(
        &story.core,
        Operation::TrimClip {
            clip: original.id,
            new_source: original.source_range.clone(),
        },
    );
    {
        let history = story.core.export_history().unwrap();
        let doc = &history.history().document;
        assert_eq!(
            doc.clip(original.id).unwrap().source_range,
            original.source_range
        );
        assert!(doc.clip(tail).is_some());
    }
    let mapped = story.mapped();
    assert_eq!(
        mapped.candidates,
        [MappedFrame {
            clip: original.id,
            frame: 8
        }]
    );
    assert_eq!(mapped.same_placement(), None);
}
