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

#[test]
#[allow(clippy::too_many_lines)]
fn model_screen_inside_a_shot_keeps_lineage_approvals_and_screen_shot_fonts() {
    use kinewright_core::{ModelAsset, ModelAssetId, ModelScreen, Track, TrackKind};

    let part = "Display#abcdabcdabcdabcdabcdabcdabcdabcd";
    let screen_shot = CompositeId(1);
    let stage_shot = CompositeId(2);
    let screen_track = TrackId(501);
    let stage_track = TrackId(502);
    let model = ModelAsset {
        id: ModelAssetId(1),
        sha256: "d".repeat(64),
        title: "Phone".into(),
        byte_len: 120,
        source_path: "phone.glb".into(),
        triangles: 2,
        animation: None,
        ignored_extensions: vec![],
        parts: Some(vec![part.into()]),
        cameras: None,
    };
    let screen = ModelScreen {
        part: part.into(),
        shot: screen_shot,
    };

    let mut story = Story::new(document());
    story.run(Operation::AddModelAsset {
        asset: model.clone(),
    });
    story.run(Operation::AddComposite {
        composite: screen_shot,
        name: "Screen feed".into(),
    });
    story.run(
        Operation::AddTrack {
            track: Track {
                id: screen_track,
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![],
            },
        }
        .inside(screen_shot),
    );
    story.run(title(screen_track).inside(screen_shot));
    let screen_title = story.content(is_title)[0];
    story.run(Operation::AddComposite {
        composite: stage_shot,
        name: "Stage".into(),
    });
    story.run(
        Operation::AddTrack {
            track: Track {
                id: stage_track,
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![],
            },
        }
        .inside(stage_shot),
    );
    story.run(
        Operation::AddModelClip {
            model_asset: model.id,
            track: stage_track,
            timeline_start: TimeCode(0),
            duration: TimeCode(40),
            effects: vec![],
        }
        .inside(stage_shot),
    );
    let model_clip = story.document().composite(stage_shot).unwrap().tracks[0].clips[0].id;
    story.run(
        Operation::SetModelScreen {
            clip: model_clip,
            screen: Some(screen.clone()),
        }
        .inside(stage_shot),
    );
    story.fold();
    // Title lives solely inside the screen shot, never on a main track or ordinary composite clip.
    assert!(
        story
            .document()
            .every_clip()
            .all(|clip| clip.content.composite().is_none())
    );
    assert!(
        story
            .owner
            .resources()
            .baseline
            .contains(&Resource::TitleFont),
        "SCREEN_SHOT_TITLE_KEEPS_ITS_FONT"
    );
    assert!(
        story
            .owner
            .resources()
            .baseline
            .contains(&Resource::model(&model)),
        "SCOPED_SCREEN_MODEL_KEEPS_ITS_HASH"
    );

    let split_batch = story.run(
        Operation::SplitClip {
            clip: model_clip,
            at: TimeCode(20),
        }
        .inside(stage_shot),
    );
    story.fold();
    let after_split = story.owner.boundary(1).unwrap();
    after_split
        .lineage()
        .verify(after_split.document())
        .unwrap();
    let halves: Vec<_> = after_split.document().composite(stage_shot).unwrap().tracks[0]
        .clips
        .iter()
        .map(|half| {
            assert_eq!(half.content.model_screen(), Some(&screen));
            (half.id, after_split.lineage().occurrences[&half.id].clone())
        })
        .collect();
    assert_eq!(halves.len(), 2);
    for (_, occ) in &halves {
        assert_eq!(occ.creation_batch_id, origin(split_batch).batch);
    }
    drop(after_split);

    // Clearing a screen removes no clip or track, so an approval naming the clip must fail.
    let mut check_clear = folding(story.document().clone());
    assert_eq!(
        check_clear.execute(
            Command::Do(
                Operation::SetModelScreen {
                    clip: halves[0].0,
                    screen: None,
                }
                .inside(stage_shot),
            ),
            origin(99),
            vec![],
            Some(approved(vec![RemovedTarget::Clip(halves[0].0)])),
        ),
        Err(Error::InvalidLedger)
    );

    // Deleting both screened halves and removing the now-unused screen shot removes its title too.
    let removal = vec![
        Operation::DeleteClip { clip: halves[0].0 }.inside(stage_shot),
        Operation::DeleteClip { clip: halves[1].0 }.inside(stage_shot),
        Operation::RemoveComposite {
            composite: screen_shot,
        },
    ];
    let targets = vec![
        RemovedTarget::Clip(halves[0].0),
        RemovedTarget::Clip(halves[1].0),
        RemovedTarget::Clip(screen_title),
        RemovedTarget::Track(screen_track),
    ];
    let batch = story.next;
    story
        .owner
        .execute(
            Command::DoBatch(removal),
            origin(batch),
            vec![],
            Some(approved(targets)),
        )
        .unwrap();
    story.next += 1;
    super::roundtrip_tests::saved_open(&story.owner);
    story.fold();
    assert!(
        !story.owner.resources().contains(&Resource::TitleFont),
        "REMOVING_SCREEN_SHOT_RELEASES_ITS_FONT"
    );
}

fn setup_camera_shot_story() -> (
    Story,
    kinewright_core::ModelAsset,
    kinewright_core::ModelScreen,
    kinewright_core::ModelCamera,
    ClipId,
    ClipId,
) {
    use kinewright_core::{
        Effect, EffectId, MODEL_SHUTTER_EFFECT, ModelAsset, ModelAssetId, ModelCamera, ModelScreen,
        ModelShutterLook, Track, TrackKind,
    };

    let part = "Display#abcdabcdabcdabcdabcdabcdabcdabcd";
    let key = "Dolly#123456789abcdef0123456789abcdef0";
    let screen_shot = CompositeId(1);
    let stage_shot = CompositeId(2);
    let screen_track = TrackId(501);
    let stage_track = TrackId(502);
    let model = ModelAsset {
        id: ModelAssetId(1),
        sha256: "e".repeat(64),
        title: "Rig".into(),
        byte_len: 152,
        source_path: "rig.glb".into(),
        triangles: 2,
        animation: Some("Move".into()),
        ignored_extensions: vec![],
        parts: Some(vec![part.into()]),
        cameras: Some(vec![key.into()]),
    };
    let screen = ModelScreen {
        part: part.into(),
        shot: screen_shot,
    };
    let camera = ModelCamera::File { key: key.into() };

    let mut story = Story::new(document());
    story.run(Operation::AddModelAsset {
        asset: model.clone(),
    });
    story.run(Operation::AddComposite {
        composite: screen_shot,
        name: "Screen feed".into(),
    });
    story.run(
        Operation::AddTrack {
            track: Track {
                id: screen_track,
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![],
            },
        }
        .inside(screen_shot),
    );
    story.run(title(screen_track).inside(screen_shot));
    let screen_title = story.content(is_title)[0];
    story.run(Operation::AddComposite {
        composite: stage_shot,
        name: "Stage".into(),
    });
    story.run(
        Operation::AddTrack {
            track: Track {
                id: stage_track,
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![],
            },
        }
        .inside(stage_shot),
    );
    story.run(
        Operation::AddModelClip {
            model_asset: model.id,
            track: stage_track,
            timeline_start: TimeCode(0),
            duration: TimeCode(40),
            effects: vec![Effect {
                id: EffectId(2),
                name: MODEL_SHUTTER_EFFECT.into(),
                parameters: ModelShutterLook {
                    shutter_degrees: 180,
                }
                .parameters(),
                keyframes: std::collections::BTreeMap::new(),
                enabled: true,
                enabled_curve: None,
            }],
        }
        .inside(stage_shot),
    );
    let model_clip = story.document().composite(stage_shot).unwrap().tracks[0].clips[0].id;
    (story, model, screen, camera, screen_title, model_clip)
}

fn assert_camera_shot_clear_and_remove_approvals(
    story: &mut Story,
    halves: [ClipId; 2],
    screen_title: ClipId,
) {
    let screen_shot = CompositeId(1);
    let stage_shot = CompositeId(2);
    let screen_track = TrackId(501);
    // Clearing a camera removes no clip or track, so an approval naming the clip must fail.
    let mut check_clear = folding(story.document().clone());
    assert_eq!(
        check_clear.execute(
            Command::Do(
                Operation::SetModelCamera {
                    clip: halves[0],
                    camera: None,
                }
                .inside(stage_shot),
            ),
            origin(99),
            vec![],
            Some(approved(vec![RemovedTarget::Clip(halves[0])])),
        ),
        Err(Error::InvalidLedger)
    );

    let removal = vec![
        Operation::DeleteClip { clip: halves[0] }.inside(stage_shot),
        Operation::DeleteClip { clip: halves[1] }.inside(stage_shot),
        Operation::RemoveComposite {
            composite: screen_shot,
        },
    ];
    let targets = vec![
        RemovedTarget::Clip(halves[0]),
        RemovedTarget::Clip(halves[1]),
        RemovedTarget::Clip(screen_title),
        RemovedTarget::Track(screen_track),
    ];
    let batch = story.next;
    story
        .owner
        .execute(
            Command::DoBatch(removal),
            origin(batch),
            vec![],
            Some(approved(targets)),
        )
        .unwrap();
    story.next += 1;
    super::roundtrip_tests::saved_open(&story.owner);
    story.fold();
    assert!(!story.owner.resources().contains(&Resource::TitleFont));
}

#[test]
fn model_camera_and_shutter_inside_a_shot_keep_lineage_approvals_and_replay() {
    use kinewright_core::{EffectId, Keyframe, KeyframeInterpolation, ModelShutterLook};

    let stage_shot = CompositeId(2);
    let (mut story, model, screen, camera, screen_title, model_clip) = setup_camera_shot_story();
    story.run(
        Operation::UpsertEffectKeyframe {
            clip: model_clip,
            effect: EffectId(2),
            name: "shutter_degrees".into(),
            key: Keyframe {
                at: TimeCode(20),
                value: 300,
                interpolation: KeyframeInterpolation::Linear,
                tangent_in: 0,
                tangent_out: 0,
            },
        }
        .inside(stage_shot),
    );
    story.run(
        Operation::SetModelScreen {
            clip: model_clip,
            screen: Some(screen.clone()),
        }
        .inside(stage_shot),
    );
    story.run(
        Operation::SetModelCamera {
            clip: model_clip,
            camera: Some(camera.clone()),
        }
        .inside(stage_shot),
    );
    story.fold();
    assert!(
        story
            .owner
            .resources()
            .baseline
            .contains(&Resource::TitleFont)
    );
    assert!(
        story
            .owner
            .resources()
            .baseline
            .contains(&Resource::model(&model))
    );

    let split_batch = story.run(
        Operation::SplitClip {
            clip: model_clip,
            at: TimeCode(20),
        }
        .inside(stage_shot),
    );
    story.fold();
    let after_split = story.owner.boundary(1).unwrap();
    after_split
        .lineage()
        .verify(after_split.document())
        .unwrap();
    let halves: Vec<_> = after_split.document().composite(stage_shot).unwrap().tracks[0]
        .clips
        .iter()
        .map(|half| {
            assert_eq!(half.content.model_camera(), Some(&camera));
            assert_eq!(half.content.model_screen(), Some(&screen));
            assert_eq!(
                ModelShutterLook::of(&half.effects),
                Some(ModelShutterLook {
                    shutter_degrees: 180
                })
            );
            (half.id, after_split.lineage().occurrences[&half.id].clone())
        })
        .collect();
    assert_eq!(halves.len(), 2);
    for (_, occ) in &halves {
        assert_eq!(occ.creation_batch_id, origin(split_batch).batch);
    }
    let pair = [halves[0].0, halves[1].0];
    drop(after_split);
    assert_camera_shot_clear_and_remove_approvals(&mut story, pair, screen_title);
}
