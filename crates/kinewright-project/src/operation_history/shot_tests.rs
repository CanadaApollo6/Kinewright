//! Composite shots in the owner records: an edit inside a shot has the same
//! resources, lineage and approvals as that edit on the main timeline.
use super::tests::{document, origin, story_pool};
use super::*;
use crate::bundle_records::{ObjectRef, RecordKind};
use crate::owned_inputs::{OwnedInputEntry, OwnedInputManifest};
use kinewright_core::{
    ClipContent, ClipId, Command, CompositeId, Document, Operation, SolidColor, TimeCode, TrackId,
    undo::RoleBounds,
};

const MAIN: TrackId = TrackId(81);

fn case(name: &str) -> (Document, Operation) {
    let mut cases: serde_json::Value = serde_json::from_str(include_str!(
        "../../../kinewright-core/tests/support/history_operation_cases.json"
    ))
    .unwrap();
    (
        serde_json::from_value(cases[name]["document"].take()).unwrap(),
        serde_json::from_value(cases[name]["operation"].take()).unwrap(),
    )
}
/// Each step leaves the undo window at once, so every command reaches the
/// incremental baseline as well as the live records.
fn folding(document: Document) -> OwnerHistory {
    OwnerHistory::measured(
        &story_pool(),
        Role::Ordinary,
        Role::Ordinary.policy(),
        &origin(1),
        RoleBounds {
            step_cap: 1,
            ..Role::Ordinary.bounds()
        },
        || Ok(document),
    )
    .unwrap()
}
struct Story {
    owner: OwnerHistory,
    next: u64,
}
impl Story {
    fn new(document: Document) -> Self {
        Self {
            owner: folding(document),
            next: 2,
        }
    }
    fn run(&mut self, operation: Operation) -> u64 {
        let batch = self.next;
        self.owner
            .execute(Command::Do(operation), origin(batch), vec![], None)
            .unwrap();
        self.next += 1;
        super::roundtrip_tests::saved_open(&self.owner);
        batch
    }
    /// Push the last command out of the undo window.
    fn fold(&mut self) {
        self.run(Operation::SetTrackSyncLock {
            track: MAIN,
            locked: self.next.is_multiple_of(2),
        });
    }
    fn document(&self) -> &Document {
        self.owner.history().document()
    }
    fn content(&self, kind: fn(&ClipContent) -> bool) -> Vec<ClipId> {
        self.document()
            .every_clip()
            .filter(|clip| kind(&clip.content))
            .map(|clip| clip.id)
            .collect()
    }
}
fn title(track: TrackId) -> Operation {
    let Operation::AddTitle {
        at,
        duration,
        title,
        ..
    } = case("AddTitle").1
    else {
        unreachable!()
    };
    Operation::AddTitle {
        track,
        at,
        duration,
        title,
    }
}
fn solid() -> Operation {
    Operation::AddSolidClip {
        track: MAIN,
        timeline_start: TimeCode(0),
        duration: TimeCode(60),
        color: SolidColor { r: 1, g: 2, b: 3 },
    }
}
fn is_title(content: &ClipContent) -> bool {
    content.title().is_some()
}
/// A project whose one solid clip has moved into shot 1.
fn with_shot() -> Story {
    let mut story = Story::new(document());
    story.run(solid());
    let clips = story.content(|_| true);
    story.run(Operation::MakeComposite {
        composite: CompositeId(1),
        name: "Shot".into(),
        clips,
    });
    story
}
fn inside(operation: Operation) -> Operation {
    operation.inside(CompositeId(1))
}
fn shot_track(document: &Document) -> TrackId {
    document.composite(CompositeId(1)).unwrap().tracks[0].id
}

#[test]
fn a_folded_shot_keeps_its_field_selection_across_a_reset() {
    use kinewright_core::{TemplateField, TemplateFields};

    let mut story = with_shot();
    let composite = CompositeId(1);
    let clip = story.document().composite(composite).unwrap().tracks[0].clips[0].id;
    let named = TemplateFields::Selected(vec![TemplateField {
        clip,
        name: "Accent colour".into(),
        outline: false,
    }]);
    let mut previous = TemplateFields::All;
    for fields in [named, TemplateFields::Selected(vec![]), TemplateFields::All] {
        story.run(Operation::SetTemplateFields {
            composite,
            fields: fields.clone(),
        });
        let baseline = story.owner.history().baseline();
        assert_eq!(
            baseline.composite(composite).unwrap().template_fields,
            previous
        );
        assert_eq!(
            story
                .document()
                .composite(composite)
                .unwrap()
                .template_fields,
            fields
        );
        previous = fields;
    }
}

#[test]
fn a_title_only_inside_a_shot_keeps_its_font() {
    let mut story = with_shot();
    let first_track = TrackId(500);
    story.run(inside(Operation::AddTrack {
        track: kinewright_core::Track {
            id: first_track,
            kind: kinewright_core::TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![],
        },
    }));
    assert!(!story.owner.resources().contains(&Resource::TitleFont));
    story.run(inside(title(first_track)));
    assert!(
        story
            .document()
            .tracks
            .iter()
            .flat_map(|track| &track.clips)
            .all(|clip| !is_title(&clip.content)),
        "the title is on no main track"
    );
    assert!(story.owner.resources().contains(&Resource::TitleFont));
    assert!(Resources::document(story.document()).contains(&Resource::TitleFont));
    story.fold();
    assert!(
        story
            .owner
            .resources()
            .baseline
            .contains(&Resource::TitleFont),
        "FOLDED_SHOT_TITLE_KEEPS_ITS_FONT"
    );
    // Breaking the shot apart copies the title out; the shot still has its own.
    let shown = story.content(|content| content.composite().is_some());
    story.run(Operation::BreakComposite { clips: shown });
    assert_eq!(story.content(is_title).len(), 2);
    story.run(Operation::RemoveComposite {
        composite: CompositeId(1),
    });
    story.fold();
    assert_eq!(story.content(is_title).len(), 1);
    assert!(
        story
            .owner
            .resources()
            .baseline
            .contains(&Resource::TitleFont)
    );
    // Only the last title going lets the font go.
    let last = story.content(is_title)[0];
    story.run(Operation::DeleteClip { clip: last });
    story.fold();
    assert!(!story.owner.resources().contains(&Resource::TitleFont));
}

#[test]
fn media_looks_and_models_added_through_a_shot_are_the_projects_own() {
    let outer: Vec<_> = ["AddAsset", "AddLutAsset", "AddModelAsset"]
        .map(|name| case(name).1)
        .to_vec();
    let wrapped: Vec<_> = outer.iter().cloned().map(inside).collect();
    let expected = Resources::payload(&outer, &[]);
    assert_eq!(expected.len(), 3);
    assert_eq!(
        Resources::payload(&wrapped, &[]),
        expected,
        "WRAPPED_IMPORTS_NAME_THE_SAME_BYTES"
    );
    let (_, relink) = case("RelinkAsset");
    assert_eq!(
        Resources::payload(&[inside(relink.clone())], &[]),
        Resources::payload(&[relink], &[])
    );

    let mut story = with_shot();
    for operation in wrapped {
        story.run(operation);
    }
    story.fold();
    for resource in &expected {
        assert!(
            story.owner.resources().baseline.contains(resource),
            "FOLDED_WRAPPED_IMPORT {resource:?}"
        );
    }
    let asset = story.document().lut_assets[0].id;
    story.run(inside(Operation::RemoveLutAsset { lut_asset: asset }));
    story.fold();
    assert!(
        !story
            .owner
            .resources()
            .baseline
            .iter()
            .any(|resource| matches!(resource, Resource::Lut { .. })),
        "FOLDED_WRAPPED_REMOVAL"
    );
    let model = &story.document().model_assets[0];
    assert_eq!(asset.0, model.id.0);
    assert!(
        story
            .owner
            .resources()
            .baseline
            .contains(&Resource::model(model))
    );
}

#[test]
fn clips_keep_their_identity_through_shots() {
    let mut story = Story::new(document());
    story.run(solid());
    let clip = story.content(|_| true)[0];
    let original = story.owner.seeds().occurrences.get(&clip).cloned();
    story.run(Operation::MakeComposite {
        composite: CompositeId(1),
        name: "Shot".into(),
        clips: vec![clip],
    });
    story.fold();
    let made = story.owner.boundary(1).unwrap();
    let moved = made.lineage().occurrences[&clip].clone();
    assert!(original.is_none_or(|before| before == moved));
    assert_eq!(
        moved.creation_batch_id,
        origin(2).batch,
        "MAKING_A_SHOT_KEEPS_THE_CLIPS_OCCURRENCE"
    );
    made.lineage().verify(made.document()).unwrap();
    drop(made);

    let split = story.run(inside(Operation::SplitClip {
        clip,
        at: TimeCode(20),
    }));
    story.fold();
    let after = story.owner.boundary(1).unwrap();
    after.lineage().verify(after.document()).unwrap();
    let halves: Vec<_> = after
        .document()
        .composite(CompositeId(1))
        .unwrap()
        .tracks
        .iter()
        .flat_map(|track| &track.clips)
        .map(|half| after.lineage().occurrences[&half.id].clone())
        .collect();
    assert_eq!(halves.len(), 2);
    for half in &halves {
        assert_eq!(half.creation_batch_id, origin(split).batch);
        assert!(
            after
                .lineage()
                .split_ancestry
                .iter()
                .any(|(child, parent, _)| child == half && *parent == moved),
            "A_SPLIT_INSIDE_A_SHOT_RECORDS_ITS_PARENT"
        );
    }
    drop(after);

    let shown = story.content(|content| content.composite().is_some());
    story.run(Operation::DeleteClip { clip: shown[0] });
    story.run(Operation::RemoveComposite {
        composite: CompositeId(1),
    });
    story.fold();
    assert!(
        story.owner.seeds().occurrences.is_empty() && story.owner.seeds().split_ancestry.is_empty(),
        "A_REMOVED_SHOT_TAKES_ITS_CLIPS_IDENTITIES"
    );
}

fn approved(targets: Vec<RemovedTarget>) -> Approval {
    Approval {
        targets,
        ..super::tests::approval()
    }
}

#[test]
fn approvals_cover_what_goes_inside_and_with_a_shot() {
    let story = with_shot();
    let document = story.document().clone();
    let inner = document.composite(CompositeId(1)).unwrap().tracks[0].clips[0].id;
    let track = shot_track(&document);
    let shown = document.tracks[0].clips[0].id;
    let attempt = |operations: Vec<Operation>, targets| {
        let mut owner = folding(document.clone());
        owner
            .execute(
                Command::DoBatch(operations),
                origin(2),
                vec![],
                Some(approved(targets)),
            )
            .map(|_| super::roundtrip_tests::saved_open(&owner))
    };
    let both = vec![RemovedTarget::Clip(inner), RemovedTarget::Track(track)];
    attempt(vec![inside(Operation::RemoveTrack { track })], both.clone())
        .expect("WRAPPED_TRACK_REMOVAL_IS_THE_APPROVED_REMOVAL");
    attempt(
        vec![
            Operation::DeleteClip { clip: shown },
            Operation::RemoveComposite {
                composite: CompositeId(1),
            },
        ],
        vec![
            RemovedTarget::Clip(shown),
            RemovedTarget::Clip(inner),
            RemovedTarget::Track(track),
        ],
    )
    .expect("REMOVING_A_SHOT_REMOVES_ITS_TRACKS");
    // The main track stays, whatever else the batch removes.
    assert_eq!(
        attempt(
            vec![
                Operation::DeleteClip { clip: shown },
                Operation::RemoveComposite {
                    composite: CompositeId(1),
                },
            ],
            vec![RemovedTarget::Clip(inner), RemovedTarget::Track(MAIN)],
        ),
        Err(Error::InvalidLedger),
        "REMOVING_A_SHOT_IS_NOT_REMOVING_ANY_TRACK"
    );
    assert_eq!(
        attempt(
            vec![inside(Operation::SetTrackSyncLock {
                track,
                locked: false
            })],
            both
        ),
        Err(Error::InvalidLedger),
        "AN_APPROVAL_NAMES_ONLY_WHAT_THE_EDIT_REMOVES"
    );
}

#[test]
fn a_saved_project_keeps_the_font_a_shot_needs() {
    let font = OwnedInputEntry {
        entry_id: "font:Inter".into(),
        object: ObjectRef {
            sha256: kinewright_media::sha256_bytes(kinewright_core::title_font_bytes()),
            byte_length: kinewright_core::title_font_bytes().len() as u64,
            record_kind: RecordKind::OwnedFont,
        },
        dependencies: vec![],
        selected_stream: None,
        time_base: None,
        origin: None,
        profile: None,
    };
    let manifest = |entries| OwnedInputManifest {
        project_id: None,
        session_id: None,
        owner_epoch: 1,
        entries,
    };
    let mut story = with_shot();
    let mut kept = manifest(vec![font.clone()]);
    crate::bundle_commit::retain_document_inputs(story.document(), &mut kept);
    assert!(kept.entries.is_empty(), "no title anywhere needs the font");

    let clip = story.content(|content| matches!(content, ClipContent::Solid(_)))[0];
    story.run(inside(Operation::DeleteClip { clip }));
    let track = shot_track(story.document());
    let add = inside(title(track));
    assert!(
        crate::operation_inputs::ManualInputs::imports(std::slice::from_ref(&add)),
        "A_TITLE_INSIDE_A_SHOT_NEEDS_ITS_INPUTS"
    );
    assert!(
        crate::operation_inputs::ManualInputs::fixture()
            .check(std::slice::from_ref(&add))
            .is_err(),
        "WRAPPING_AN_IMPORT_DOES_NOT_ADMIT_IT"
    );
    story.run(add);
    let mut kept = manifest(vec![font]);
    crate::bundle_commit::retain_document_inputs(story.document(), &mut kept);
    assert_eq!(kept.entries.len(), 1, "SAVE_KEEPS_THE_SHOTS_FONT");
    crate::bundle_commit::validate_document_inputs(story.document(), &kept).unwrap();
    assert!(
        crate::bundle_commit::validate_document_inputs(story.document(), &manifest(vec![]))
            .is_err(),
        "OPENING_NOTICES_THE_SHOTS_FONT_IS_MISSING"
    );
    assert_eq!(
        crate::project::required_format_version(story.document(), None),
        2
    );
}

#[test]
fn project_colour_choices_survive_shot_commands_and_folding() {
    let mut story = with_shot();
    let Operation::AddAsset { mut asset } = case("AddAsset").1 else {
        unreachable!()
    };
    asset
        .hdr_source_metadata
        .push(kinewright_core::HdrMetadataRecord {
            scope: kinewright_core::HdrMetadataScope::Frame(2),
            kind: kinewright_core::HdrMetadataKind::ContentLight,
            fields: [("max_content".into(), "1000".into())].into(),
        });
    let mut context = kinewright_core::ColorContext::hdr_rec2020();
    context
        .management
        .sources
        .insert(asset.id, kinewright_core::SourceInterpretation::Auto);
    story.run(inside(Operation::AddAsset {
        asset: asset.clone(),
    }));
    story.run(inside(Operation::SetColorContext {
        color_context: context.clone(),
    }));
    story.fold();
    assert_eq!(story.document().color_context, context);
    assert_eq!(story.document().asset(asset.id), Some(&asset));
}
