use super::history_oracle::ApplyHistoryOracle;

use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use kinewright_core::{
    AssetId, AudioBus, AudioBusId, AudioMaster, AutomationCurve, BinId, Clip, ClipContent, ClipId,
    ColorBitDepth, ColorContext, ColorDescription, ColorMatrix, ColorPipelineState, ColorPrimaries,
    ColorProvenance, ColorRange, ColorTransfer, ColorWhitePoint, Command, Document,
    EFFECT_DESCRIPTORS, Effect, EffectCompatibilityStage, EffectId, EffectUniform, Event,
    FreezeFrame, JournalCommand, Keyframe, KeyframeInterpolation, LEGACY_DISPLAY_EFFECT_NAMES,
    LinkId, LutAsset, LutAssetId, LutAssetKind, LutAssetSource, Marker, MarkerId, MediaAsset,
    MediaBin, MediaKind, MediaSourceFingerprint, OpError, Operation, POST_PRIMARY_LUT_EFFECT_NAMES,
    PanLaw, ParamValue, Query, QueryResult, Rational, RelinkCandidate, SourceSelect, StringOut,
    StringOutId, SyncGroup, SyncGroupId, SyncGroupMember, TRANSITION_DESCRIPTORS, TextMove,
    TextOffsets, TextOrder, TextUnit, ThreePointMode, TimeCode, Title, TitleAnimation,
    TitlePosition, Track, TrackId, TrackKind, Transition, effect_compatibility_stage,
    effect_descriptor, is_legacy_display_effect, transition_descriptor,
};
use proptest::prelude::*;
use schemars::schema_for;

fn asset(id: u64, fps: Rational, duration: i64) -> MediaAsset {
    MediaAsset {
        remote_locator: None,
        id: AssetId(id),
        path: PathBuf::from(format!("asset-{id}.mp4")),
        name: format!("asset-{id}"),
        duration: TimeCode(duration),
        fps,
        kind: MediaKind::Video,
        resolution: Some((1_920, 1_080)),
        source_fingerprint: MediaSourceFingerprint::default(),
        color_description: ColorDescription::default(),
        hdr_source_metadata: Vec::new(),
        assumed_from: None,
    }
}

fn source_fingerprint(byte_len: u64) -> MediaSourceFingerprint {
    MediaSourceFingerprint {
        content_sha256: Some("0123456789abcdef".repeat(4)),
        byte_len: Some(byte_len),
    }
}

fn relink_candidate(asset: &MediaAsset, path: &str) -> RelinkCandidate {
    RelinkCandidate {
        path: PathBuf::from(path),
        fingerprint: asset.source_fingerprint.clone(),
        kind: asset.kind,
        fps: asset.fps,
        duration: asset.duration,
        resolution: asset.resolution,
    }
}

fn user_color_override() -> ColorDescription {
    ColorDescription {
        primaries: ColorPrimaries::Bt709,
        transfer: ColorTransfer::Bt709,
        matrix: ColorMatrix::Bt709,
        range: ColorRange::Limited,
        white_point: ColorWhitePoint::D65,
        bit_depth: ColorBitDepth::Ten,
        confidence_basis_points: 9_000,
        provenance: ColorProvenance::UserOverride,
    }
}

fn empty_timeline(fps: Rational) -> Document {
    Document {
        investigator: None,
        imported_from: Vec::new(),
        motion_tracks: std::collections::BTreeMap::new(),
        composites: Vec::new(),
        opened: None,
        catalog: kinewright_core::MediaCatalog::default(),
        audio_mix: kinewright_core::AudioMix::default(),
        color_context: ColorContext::default(),
        lut_assets: Vec::new(),
        model_assets: Vec::new(),
        blender_scenes: Vec::new(),
        tracks: vec![Track {
            id: TrackId(1),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: Vec::new(),
        }],
        media_pool: Vec::new(),
        markers: Vec::new(),
        fps,
        resolution: (1_920, 1_080),
        duration: TimeCode::ZERO,
    }
}

fn document_with_one_clip() -> Document {
    let fps = Rational::new(30, 1).unwrap();
    let mut doc = empty_timeline(fps);
    Operation::AddAsset {
        asset: asset(1, fps, 300),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    Operation::AddClip {
        track: TrackId(1),
        asset: AssetId(1),
        at: TimeCode(10),
        source: TimeCode(0)..TimeCode(30),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    doc
}

fn document_with_three_clips() -> Document {
    let fps = Rational::new(30, 1).unwrap();
    let mut doc = empty_timeline(fps);
    Operation::AddAsset {
        asset: asset(1, fps, 300),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    for (at, source) in [
        (0, TimeCode(0)..TimeCode(10)),
        (20, TimeCode(10)..TimeCode(30)),
        (50, TimeCode(30)..TimeCode(40)),
    ] {
        Operation::AddClip {
            track: TrackId(1),
            asset: AssetId(1),
            at: TimeCode(at),
            source,
        }
        .apply_with_history_oracle(&mut doc)
        .unwrap();
    }
    doc
}

fn audio_video_document() -> Document {
    let fps = Rational::new(30, 1).unwrap();
    let mut doc = empty_timeline(fps);
    Operation::AddTrack {
        track: Track {
            id: TrackId(2),
            kind: TrackKind::Audio,
            name: None,
            sync_lock: true,
            clips: Vec::new(),
        },
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    let mut av = asset(1, fps, 300);
    av.kind = MediaKind::AudioVideo;
    Operation::AddAsset { asset: av }
        .apply_with_history_oracle(&mut doc)
        .unwrap();
    doc
}

fn document_with_butt_joined_clips() -> Document {
    let fps = Rational::new(30, 1).unwrap();
    let mut doc = empty_timeline(fps);
    Operation::AddAsset {
        asset: asset(1, fps, 600),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    for (at, source) in [
        (0, TimeCode(50)..TimeCode(100)),
        (50, TimeCode(150)..TimeCode(180)),
        (80, TimeCode(220)..TimeCode(270)),
    ] {
        Operation::AddClip {
            track: TrackId(1),
            asset: AssetId(1),
            at: TimeCode(at),
            source,
        }
        .apply_with_history_oracle(&mut doc)
        .unwrap();
    }
    doc
}

#[test]
#[allow(clippy::too_many_lines)]
fn document_and_every_operation_variant_round_trip_through_json() {
    let doc = document_with_one_clip();
    let encoded = serde_json::to_string(&doc).unwrap();
    let decoded: Document = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, doc);

    let mut part_b = doc.clone();
    Operation::UpsertAudioBus {
        bus: AudioBus {
            id: AudioBusId(1),
            name: "Dialogue".to_owned(),
            tracks: vec![TrackId(1)],
            gain_tenth_db: -25,
            effects: Vec::new(),
            ducking_sidechain_tracks: Vec::new(),
            gain_curve: None,
        },
    }
    .apply_with_history_oracle(&mut part_b)
    .unwrap();
    Operation::SetAudioMaster {
        master: AudioMaster {
            gain_tenth_db: 20,
            effects: vec![Effect {
                enabled: true,
                enabled_curve: None,
                id: EffectId(1),
                name: "audio_gain".to_owned(),
                parameters: BTreeMap::from([(
                    "gain_tenth_db".to_owned(),
                    ParamValue::Integer(-30),
                )]),
                keyframes: BTreeMap::new(),
            }],
            gain_curve: None,
        },
    }
    .apply_with_history_oracle(&mut part_b)
    .unwrap();
    Operation::SetPanLaw {
        law: PanLaw::ConstantPower,
    }
    .apply_with_history_oracle(&mut part_b)
    .unwrap();
    let encoded = serde_json::to_string(&part_b).unwrap();
    assert!(encoded.contains(r#""gain_tenth_db":-25"#));
    assert!(encoded.contains(r#""pan_law":"constant_power""#));
    let decoded: Document = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, part_b);

    let operations = vec![
        Operation::AddAsset {
            asset: asset(2, Rational::new(24_000, 1_001).unwrap(), 240),
        },
        Operation::RelinkAsset {
            asset: AssetId(1),
            candidate: RelinkCandidate {
                path: PathBuf::from("moved-asset-1.mp4"),
                fingerprint: source_fingerprint(2_048),
                kind: MediaKind::Video,
                fps: Rational::new(30, 1).unwrap(),
                duration: TimeCode(120),
                resolution: Some((1_920, 1_080)),
            },
            allow_unverified_source: false,
        },
        Operation::SetAssetColorDescription {
            asset: AssetId(1),
            color_description: user_color_override(),
        },
        Operation::SetColorContext {
            color_context: ColorContext::sdr_rec709(),
        },
        Operation::UpsertBin {
            bin: MediaBin {
                id: BinId(1),
                name: "Ceremony".to_owned(),
                parent: None,
                assets: vec![AssetId(1)],
            },
        },
        Operation::RemoveBin { bin: BinId(1) },
        Operation::SetAssetBin {
            asset: AssetId(1),
            bin: Some(BinId(1)),
        },
        Operation::UpsertStringOut {
            string_out: StringOut {
                id: StringOutId(1),
                name: "Vows".to_owned(),
                selects: vec![SourceSelect {
                    asset: AssetId(1),
                    source: TimeCode(10)..TimeCode(20),
                    label: "Promise".to_owned(),
                }],
            },
        },
        Operation::RemoveStringOut {
            string_out: StringOutId(1),
        },
        Operation::UpsertSyncGroup {
            sync_group: SyncGroup {
                id: SyncGroupId(1),
                name: "Ceremony angles".to_owned(),
                members: vec![
                    SyncGroupMember {
                        asset: AssetId(1),
                        offset: TimeCode::ZERO,
                        angle_name: "Wide".to_owned(),
                    },
                    SyncGroupMember {
                        asset: AssetId(2),
                        offset: TimeCode(3),
                        angle_name: "Close".to_owned(),
                    },
                ],
            },
        },
        Operation::RemoveSyncGroup {
            sync_group: SyncGroupId(1),
        },
        Operation::UpsertAudioBus {
            bus: AudioBus {
                id: AudioBusId(1),
                name: "Dialogue".to_owned(),
                tracks: vec![TrackId(1)],
                // AU2 §5.1: the bus fader rides the same wire as the chain.
                gain_tenth_db: -30,
                effects: vec![
                    Effect {
                        enabled: true,
                        enabled_curve: None,
                        id: EffectId(1),
                        name: "audio_gain".to_owned(),
                        parameters: BTreeMap::from([(
                            "gain_tenth_db".to_owned(),
                            ParamValue::Integer(-30),
                        )]),
                        keyframes: BTreeMap::new(),
                    },
                    Effect {
                        enabled: true,
                        enabled_curve: None,
                        id: EffectId(2),
                        name: "audio_parametric_eq".to_owned(),
                        parameters: BTreeMap::from([
                            ("high_pass_hertz".to_owned(), ParamValue::Integer(80)),
                            ("band1_gain_tenth_db".to_owned(), ParamValue::Integer(-45)),
                        ]),
                        keyframes: BTreeMap::new(),
                    },
                    Effect {
                        enabled: true,
                        enabled_curve: None,
                        id: EffectId(3),
                        name: "audio_gate".to_owned(),
                        parameters: BTreeMap::from([
                            ("threshold_tenth_db".to_owned(), ParamValue::Integer(-380)),
                            ("range_tenth_db".to_owned(), ParamValue::Integer(180)),
                        ]),
                        keyframes: BTreeMap::new(),
                    },
                    Effect {
                        enabled: true,
                        enabled_curve: None,
                        id: EffectId(4),
                        name: "audio_true_peak_limiter".to_owned(),
                        parameters: BTreeMap::from([
                            ("ceiling_tenth_db".to_owned(), ParamValue::Integer(-10)),
                            ("lookahead_milliseconds".to_owned(), ParamValue::Integer(5)),
                        ]),
                        keyframes: BTreeMap::new(),
                    },
                ],
                ducking_sidechain_tracks: Vec::new(),
                gain_curve: None,
            },
        },
        Operation::RemoveAudioBus { bus: AudioBusId(1) },
        // AU2 §5.2 and §5.3: the two Part B operations.
        Operation::SetAudioMaster {
            master: AudioMaster {
                gain_tenth_db: -15,
                effects: vec![Effect {
                    enabled: true,
                    enabled_curve: None,
                    id: EffectId(1),
                    name: "audio_true_peak_limiter".to_owned(),
                    parameters: BTreeMap::from([
                        ("ceiling_tenth_db".to_owned(), ParamValue::Integer(-10)),
                        ("lookahead_milliseconds".to_owned(), ParamValue::Integer(5)),
                    ]),
                    keyframes: BTreeMap::new(),
                }],
                gain_curve: None,
            },
        },
        Operation::SetPanLaw {
            law: PanLaw::ConstantPower,
        },
        Operation::AddTrack {
            track: Track {
                id: TrackId(2),
                kind: TrackKind::Audio,
                name: None,
                sync_lock: true,
                clips: Vec::new(),
            },
        },
        Operation::RemoveTrack { track: TrackId(2) },
        Operation::SetTrackSyncLock {
            track: TrackId(1),
            locked: false,
        },
        Operation::SetTrackMix {
            track: TrackId(1),
            gain_tenth_db: -60,
            pan_percent: 25,
            mute: false,
            solo: true,
        },
        // AU4 §2.5: `null` clears, and a curve round trips.
        Operation::SetTrackAutomation {
            track: TrackId(1),
            parameter: "gain_tenth_db".to_owned(),
            curve: None,
        },
        Operation::SetTrackAutomation {
            track: TrackId(1),
            parameter: "pan_percent".to_owned(),
            curve: Some(AutomationCurve {
                motion: None,
                keyframes: vec![
                    Keyframe {
                        at: TimeCode::ZERO,
                        value: -40,
                        interpolation: KeyframeInterpolation::EaseInOut,
                        tangent_in: 0,
                        tangent_out: 0,
                    },
                    Keyframe {
                        at: TimeCode(30),
                        value: 40,
                        interpolation: KeyframeInterpolation::Linear,
                        tangent_in: 0,
                        tangent_out: 0,
                    },
                ],
            }),
        },
        Operation::AddClip {
            track: TrackId(1),
            asset: AssetId(1),
            at: TimeCode(100),
            source: TimeCode(5)..TimeCode(25),
        },
        Operation::AddTitle {
            track: TrackId(1),
            at: TimeCode(100),
            duration: TimeCode(90),
            title: Title::default(),
        },
        Operation::SplitClip {
            clip: ClipId(1),
            at: TimeCode(25),
        },
        Operation::TrimClip {
            clip: ClipId(1),
            new_source: TimeCode(1)..TimeCode(20),
        },
        Operation::MoveClip {
            clip: ClipId(1),
            to_track: TrackId(1),
            to: TimeCode(60),
        },
        Operation::ThreePointEdit {
            track: TrackId(1),
            asset: AssetId(1),
            source_in: Some(TimeCode(10)),
            source_out: Some(TimeCode(40)),
            timeline_in: Some(TimeCode(60)),
            timeline_out: None,
            mode: ThreePointMode::Insert,
        },
        Operation::PatchedThreePointEdit {
            asset: AssetId(1),
            source_in: Some(TimeCode(10)),
            source_out: Some(TimeCode(40)),
            timeline_in: Some(TimeCode(60)),
            timeline_out: None,
            mode: ThreePointMode::Overwrite,
            video_track: Some(TrackId(1)),
            audio_track: None,
        },
        Operation::SlipClip {
            clip: ClipId(1),
            new_source_in: TimeCode(10),
        },
        Operation::RollEdit {
            left_clip: ClipId(1),
            right_clip: ClipId(2),
            to: TimeCode(30),
        },
        Operation::SlideClip {
            clip: ClipId(2),
            to: TimeCode(40),
        },
        Operation::ReplaceClip {
            clip: ClipId(1),
            asset: AssetId(1),
            source: TimeCode(20)..TimeCode(50),
        },
        Operation::FitToFill {
            clip: ClipId(1),
            asset: AssetId(1),
            source: TimeCode(20)..TimeCode(80),
        },
        Operation::DeleteClip { clip: ClipId(1) },
        Operation::RippleDeleteClip { clip: ClipId(1) },
        Operation::RippleInsertGap {
            track: TrackId(1),
            at: TimeCode(90),
            duration: TimeCode(15),
        },
        Operation::LinkClips {
            clips: vec![ClipId(1), ClipId(2)],
        },
        Operation::UnlinkClips {
            clips: vec![ClipId(1)],
        },
        Operation::AddMarker {
            marker: Marker {
                id: MarkerId(1),
                position: TimeCode(12),
                label: "Review".to_owned(),
                color_token: 0,
            },
        },
        Operation::RemoveMarker {
            marker: MarkerId(1),
        },
        Operation::MoveMarker {
            marker: MarkerId(1),
            to: TimeCode(24),
        },
        Operation::AddEffect {
            clip: ClipId(1),
            effect: Effect {
                enabled: true,
                enabled_curve: None,
                id: EffectId(1),
                name: "brightness".to_owned(),
                parameters: BTreeMap::new(),
                keyframes: BTreeMap::new(),
            },
        },
        Operation::RemoveEffect {
            clip: ClipId(1),
            effect: EffectId(1),
        },
        Operation::SetEffectParam {
            clip: ClipId(1),
            effect: EffectId(1),
            name: "percent".to_owned(),
            value: ParamValue::Integer(25),
        },
        Operation::SetEffectKeyframes {
            clip: ClipId(1),
            effect: EffectId(1),
            name: "percent".to_owned(),
            curve: AutomationCurve {
                motion: None,
                keyframes: vec![Keyframe {
                    at: TimeCode::ZERO,
                    value: 25,
                    interpolation: KeyframeInterpolation::Linear,
                    tangent_in: 0,
                    tangent_out: 0,
                }],
            },
        },
        Operation::ClearEffectKeyframes {
            clip: ClipId(1),
            effect: EffectId(1),
            name: "percent".to_owned(),
        },
        Operation::SetTitleParam {
            clip: ClipId(1),
            name: "text".to_owned(),
            value: ParamValue::Text("Chapter one".to_owned()),
        },
        Operation::SetTitleRevealCurve {
            clip: ClipId(1),
            curve: None,
        },
        Operation::SetTitleAnimation {
            clip: ClipId(1),
            animation: TitleAnimation::Exit(Some(TextMove {
                unit: TextUnit::Word,
                order: TextOrder::Backwards,
                delay_hundredths: 150,
                length_frames: 12,
                offsets: TextOffsets {
                    opacity_percent: 0,
                    ..TextOffsets::REST
                },
                easing: KeyframeInterpolation::EaseOut,
            })),
        },
        Operation::SetClipAudio {
            clip: ClipId(1),
            gain_tenth_db: -60,
            fade_in_frames: TimeCode(6),
            fade_out_frames: TimeCode(9),
        },
        // AU4 §2.5: `null` clears, and a curve round trips.
        Operation::SetClipGainEnvelope {
            clip: ClipId(1),
            curve: None,
        },
        Operation::SetClipGainEnvelope {
            clip: ClipId(1),
            curve: Some(AutomationCurve {
                motion: None,
                keyframes: vec![
                    Keyframe {
                        at: TimeCode::ZERO,
                        value: 0,
                        interpolation: KeyframeInterpolation::Hold,
                        tangent_in: 0,
                        tangent_out: 0,
                    },
                    Keyframe {
                        at: TimeCode(15),
                        value: -240,
                        interpolation: KeyframeInterpolation::Linear,
                        tangent_in: 0,
                        tangent_out: 0,
                    },
                ],
            }),
        },
        Operation::AddTransition {
            clip: ClipId(1),
            transition: Transition {
                name: "crossfade".into(),
                duration: TimeCode(10),
            },
        },
        Operation::RemoveTransition { clip: ClipId(1) },
        Operation::SetMarkerParam {
            marker: MarkerId(1),
            name: "label".to_owned(),
            value: ParamValue::Text("Review this".to_owned()),
        },
        Operation::AddFreezeFrame {
            track: TrackId(1),
            at: TimeCode(100),
            duration: TimeCode(60),
            asset: AssetId(1),
            source_frame: TimeCode(24),
        },
        Operation::SetClipSpeed {
            clip: ClipId(1),
            speed_percent: 200,
        },
        Operation::InsertEffect {
            clip: ClipId(1),
            index: 0,
            effect: Effect {
                enabled: true,
                enabled_curve: None,
                id: EffectId(2),
                name: "technical_lut".to_owned(),
                parameters: BTreeMap::from([("lut_asset_id".to_owned(), ParamValue::Integer(1))]),
                keyframes: BTreeMap::new(),
            },
        },
        Operation::ConvertLegacyLook {
            clip: ClipId(1),
            effect: EffectId(1),
            lut_asset: LutAssetId(1),
            mix_basis_points: 6_500,
        },
        Operation::AddLutAsset {
            asset: contract_lut_asset(),
        },
        Operation::RemoveLutAsset {
            lut_asset: LutAssetId(1),
        },
        Operation::UpsertEffectKeyframe {
            clip: ClipId(1),
            effect: EffectId(1),
            name: "exposure_milli_stops".to_owned(),
            key: Keyframe {
                at: TimeCode(10),
                value: 100,
                interpolation: KeyframeInterpolation::Linear,
                tangent_in: 0,
                tangent_out: 0,
            },
        },
        Operation::RemoveEffectKeyframe {
            clip: ClipId(1),
            effect: EffectId(1),
            name: "exposure_milli_stops".to_owned(),
            at: TimeCode(10),
        },
        Operation::SetEffectEnabled {
            clip: ClipId(1),
            effect: EffectId(1),
            enabled: false,
        },
        Operation::SetClipEnabled {
            clip: ClipId(1),
            enabled: false,
        },
        Operation::SetClipEnabledCurve {
            clip: ClipId(1),
            curve: Some(AutomationCurve {
                motion: None,
                keyframes: vec![Keyframe {
                    at: TimeCode::ZERO,
                    value: 1,
                    interpolation: KeyframeInterpolation::Hold,
                    tangent_in: 0,
                    tangent_out: 0,
                }],
            }),
        },
        Operation::CopyClipAttributes {
            from_clip: ClipId(1),
            to_clip: ClipId(2),
            names: None,
            include_keyframes: true,
        },
    ];

    for operation in operations {
        let encoded = serde_json::to_string(&operation).unwrap();
        let decoded: Operation = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, operation);
    }
}

/// One valid CC4 §2.1 record for wire-shape assertions.
fn contract_lut_asset() -> LutAsset {
    LutAsset {
        id: LutAssetId(1),
        sha256: "9ab1".to_owned() + &"0".repeat(60),
        title: "Warm".to_owned(),
        kind: LutAssetKind::Cube3d,
        size: 17,
        byte_len: 133_650,
        domain_min_millionths: [-1_000_000, -1_000_000, -1_000_000],
        authored_space: kinewright_core::WorkingSpace::Sdr709,
        domain_max_millionths: [2_000_000, 2_000_000, 2_000_000],
        source: LutAssetSource::Builtin {
            name: "warm".to_owned(),
        },
    }
}

/// CC4 §2.1 and §9.1: `lut_assets` and the four new operations are purely
/// additive on the wire, so a pre-CC4 project and a pre-CC4 journal both stay
/// readable and a CC4 project stays readable by a reader that knows the shape.
#[test]
fn cc4_lut_assets_and_operations_are_additive_on_the_wire() {
    let mut document = document_with_one_clip();
    assert!(document.lut_assets.is_empty());
    assert!(
        !serde_json::to_string(&document)
            .unwrap()
            .contains("lut_assets")
    );

    document.lut_assets.push(contract_lut_asset());
    let encoded = serde_json::to_string(&document).unwrap();
    assert!(encoded.contains("\"lut_assets\":[{\"id\":1,"));
    assert!(encoded.contains("\"kind\":\"cube_3d\""));
    assert!(encoded.contains("\"source\":{\"builtin\":{\"name\":\"warm\"}}"));
    assert_eq!(
        serde_json::from_str::<Document>(&encoded).unwrap(),
        document,
        "the asset list round-trips exactly"
    );

    let document_schema = serde_json::to_value(schema_for!(Document)).unwrap();
    assert!(document_schema["properties"]["lut_assets"].is_object());
    let asset_schema = serde_json::to_value(schema_for!(LutAsset)).unwrap();
    for field in [
        "id",
        "sha256",
        "title",
        "kind",
        "size",
        "byte_len",
        "domain_min_millionths",
        "domain_max_millionths",
        "source",
    ] {
        assert!(
            asset_schema["properties"][field].is_object(),
            "{field} must be published in the asset schema"
        );
    }

    let operation_schema = serde_json::to_string(&schema_for!(Operation)).unwrap();
    for name in [
        "InsertEffect",
        "ConvertLegacyLook",
        "AddLutAsset",
        "RemoveLutAsset",
    ] {
        assert!(operation_schema.contains(name), "{name} must be published");
    }

    // A journal record keeps the ordinary externally tagged operation shape.
    let command = JournalCommand::Do(Operation::AddLutAsset {
        asset: contract_lut_asset(),
    });
    let encoded = serde_json::to_string(&command).unwrap();
    assert!(encoded.contains("\"AddLutAsset\""));
    assert_eq!(
        serde_json::from_str::<JournalCommand>(&encoded).unwrap(),
        command
    );
}

#[test]
fn source_colour_description_round_trips_current_values() {
    let description = ColorDescription {
        primaries: ColorPrimaries::Bt709,
        transfer: ColorTransfer::Bt1886,
        matrix: ColorMatrix::Bt709,
        range: ColorRange::Limited,
        white_point: ColorWhitePoint::D65,
        bit_depth: ColorBitDepth::Ten,
        confidence_basis_points: 9_500,
        provenance: ColorProvenance::StreamMetadata,
    };
    let mut asset = asset(7, Rational::new(30, 1).unwrap(), 120);
    asset.color_description = description.clone();

    let encoded = serde_json::to_string(&asset).unwrap();
    assert!(encoded.contains("\"primaries\":\"bt709\""));
    assert!(encoded.contains("\"bit_depth\":10"));
    assert!(encoded.contains("\"confidence_basis_points\":9500"));
    assert_eq!(serde_json::from_str::<MediaAsset>(&encoded).unwrap(), asset);
}

#[test]
fn source_fingerprint_defaults_round_trips_and_is_exposed_in_schemas() {
    let current_asset = asset(7, Rational::new(30, 1).unwrap(), 120);
    let current_asset: MediaAsset =
        serde_json::from_str(&serde_json::to_string(&current_asset).unwrap()).unwrap();
    assert!(current_asset.source_fingerprint.is_unknown());
    assert!(
        !serde_json::to_string(&current_asset)
            .unwrap()
            .contains("source_fingerprint")
    );

    let mut known = asset(7, Rational::new(30, 1).unwrap(), 120);
    known.source_fingerprint = source_fingerprint(1_024);
    let encoded = serde_json::to_string(&known).unwrap();
    assert!(encoded.contains("\"content_sha256\":\"0123456789abcdef"));
    assert_eq!(serde_json::from_str::<MediaAsset>(&encoded).unwrap(), known);

    let fingerprint_schema = serde_json::to_value(schema_for!(MediaSourceFingerprint)).unwrap();
    assert!(fingerprint_schema["properties"]["content_sha256"].is_object());
    assert!(fingerprint_schema["properties"]["byte_len"].is_object());
    let candidate_schema = serde_json::to_value(schema_for!(RelinkCandidate)).unwrap();
    assert!(candidate_schema["properties"]["fingerprint"].is_object());
    let operation_schema = serde_json::to_string(&schema_for!(Operation)).unwrap();
    assert!(operation_schema.contains("RelinkAsset"));
    assert!(operation_schema.contains("allow_unverified_source"));
}

#[test]
fn source_fingerprint_validation_requires_a_verified_pair() {
    let cases = [
        (
            MediaSourceFingerprint {
                content_sha256: Some("a".repeat(64)),
                byte_len: None,
            },
            OpError::SourceFingerprintIncomplete { asset: AssetId(1) },
        ),
        (
            MediaSourceFingerprint {
                content_sha256: None,
                byte_len: Some(10),
            },
            OpError::SourceFingerprintIncomplete { asset: AssetId(1) },
        ),
        (
            MediaSourceFingerprint {
                content_sha256: Some("A".repeat(64)),
                byte_len: Some(10),
            },
            OpError::InvalidSourceFingerprintHash { asset: AssetId(1) },
        ),
        (
            MediaSourceFingerprint {
                content_sha256: Some("a".repeat(63)),
                byte_len: Some(10),
            },
            OpError::InvalidSourceFingerprintHash { asset: AssetId(1) },
        ),
        (
            MediaSourceFingerprint {
                content_sha256: Some("g".repeat(64)),
                byte_len: Some(10),
            },
            OpError::InvalidSourceFingerprintHash { asset: AssetId(1) },
        ),
        (
            MediaSourceFingerprint {
                content_sha256: Some("a".repeat(64)),
                byte_len: Some(0),
            },
            OpError::InvalidSourceFingerprintByteLength { asset: AssetId(1) },
        ),
    ];

    for (fingerprint, expected) in cases {
        let mut document = empty_timeline(Rational::new(30, 1).unwrap());
        let mut candidate = asset(1, Rational::new(30, 1).unwrap(), 120);
        candidate.source_fingerprint = fingerprint;
        document.media_pool.push(candidate.clone());
        assert_eq!(document.validate(), Err(expected.clone()));

        let mut through_operation = empty_timeline(Rational::new(30, 1).unwrap());
        assert_eq!(
            Operation::AddAsset { asset: candidate }
                .apply_with_history_oracle(&mut through_operation),
            Err(expected)
        );
        assert!(through_operation.media_pool.is_empty());
    }
}

#[test]
fn relink_asset_requires_verified_compatible_source_and_preserves_references() {
    let fps = Rational::new(30, 1).unwrap();
    let mut original = asset(1, fps, 120);
    original.source_fingerprint = source_fingerprint(2_048);
    let mut document = empty_timeline(fps);
    Operation::AddAsset { asset: original }
        .apply_with_history_oracle(&mut document)
        .unwrap();
    Operation::AddClip {
        track: TrackId(1),
        asset: AssetId(1),
        at: TimeCode(0),
        source: TimeCode(5)..TimeCode(25),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    Operation::SetAssetColorDescription {
        asset: AssetId(1),
        color_description: user_color_override(),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    let before = document.clone();
    let current = document.asset(AssetId(1)).unwrap().clone();
    let operation = Operation::RelinkAsset {
        asset: AssetId(1),
        candidate: relink_candidate(&current, "/moved/asset-1.mp4"),
        allow_unverified_source: false,
    };

    operation.apply_with_history_oracle(&mut document).unwrap();
    let relinked = document.asset(AssetId(1)).unwrap().clone();
    assert_eq!(relinked.id, before.asset(AssetId(1)).unwrap().id);
    assert_eq!(relinked.name, before.asset(AssetId(1)).unwrap().name);
    assert_eq!(
        relinked.color_description,
        before.asset(AssetId(1)).unwrap().color_description
    );
    assert_eq!(relinked.path, PathBuf::from("/moved/asset-1.mp4"));
    assert_eq!(relinked.source_fingerprint, current.source_fingerprint);
    assert_eq!(document.tracks, before.tracks);

    let mut mismatch = relink_candidate(&relinked, "/wrong/asset-1.mp4");
    mismatch.duration = TimeCode(121);
    let unchanged = document.clone();
    assert_eq!(
        (Operation::RelinkAsset {
            asset: AssetId(1),
            candidate: mismatch,
            allow_unverified_source: false,
        })
        .apply_with_history_oracle(&mut document),
        Err(OpError::RelinkMetadataMismatch {
            asset: AssetId(1),
            field: "duration",
            expected: "120".to_owned(),
            actual: "121".to_owned(),
        })
    );
    assert_eq!(document, unchanged);

    let mut hash_mismatch = relink_candidate(&relinked, "/wrong/hash.mp4");
    hash_mismatch.fingerprint.content_sha256 = Some("f".repeat(64));
    assert_eq!(
        (Operation::RelinkAsset {
            asset: AssetId(1),
            candidate: hash_mismatch,
            allow_unverified_source: false,
        })
        .apply_with_history_oracle(&mut document),
        Err(OpError::RelinkFingerprintMismatch { asset: AssetId(1) })
    );
    assert_eq!(document, unchanged);

    let mut missing = relink_candidate(&relinked, "/wrong/missing.mp4");
    missing.fingerprint = MediaSourceFingerprint::default();
    assert_eq!(
        (Operation::RelinkAsset {
            asset: AssetId(1),
            candidate: missing,
            allow_unverified_source: true,
        })
        .apply_with_history_oracle(&mut document),
        Err(OpError::UnverifiedRelinkCandidate { asset: AssetId(1) })
    );
    assert_eq!(document, unchanged);
}

#[test]
fn relink_unknown_legacy_source_requires_explicit_confirmation() {
    let fps = Rational::new(30, 1).unwrap();
    let mut document = empty_timeline(fps);
    Operation::AddAsset {
        asset: asset(1, fps, 120),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    let current = document.asset(AssetId(1)).unwrap().clone();
    let candidate = relink_candidate(
        &MediaAsset {
            source_fingerprint: source_fingerprint(2_048),
            ..current.clone()
        },
        "/moved/legacy.mp4",
    );
    assert_eq!(
        (Operation::RelinkAsset {
            asset: AssetId(1),
            candidate: candidate.clone(),
            allow_unverified_source: false,
        })
        .apply_with_history_oracle(&mut document),
        Err(OpError::RelinkRequiresExplicitUnverifiedSource { asset: AssetId(1) })
    );
    assert_eq!(document.asset(AssetId(1)).unwrap().path, current.path);

    Operation::RelinkAsset {
        asset: AssetId(1),
        candidate,
        allow_unverified_source: true,
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    assert_eq!(
        document.asset(AssetId(1)).unwrap().path,
        PathBuf::from("/moved/legacy.mp4")
    );
    assert!(
        document
            .asset(AssetId(1))
            .unwrap()
            .source_fingerprint
            .is_verified()
    );
}

#[test]
fn relink_operation_journals_replays_and_undoes_redoes_without_filesystem_access() {
    let fps = Rational::new(30, 1).unwrap();
    let mut initial = Document::default();
    let mut original = asset(1, fps, 120);
    original.source_fingerprint = source_fingerprint(2_048);
    initial.media_pool.push(original);
    initial.validate().unwrap();

    let current = initial.asset(AssetId(1)).unwrap().clone();
    let operation = Operation::RelinkAsset {
        asset: AssetId(1),
        candidate: relink_candidate(&current, "/never/needs/to/exist.mp4"),
        allow_unverified_source: false,
    };
    let core = super::spawn_actor(initial.clone()).unwrap();
    let Event::DocumentChanged {
        doc: relinked,
        journal_command: Some(JournalCommand::Do(actual)),
        ..
    } = core.request(Command::Do(operation.clone())).unwrap()
    else {
        panic!("relink should be accepted and journaled");
    };
    assert_eq!(actual, operation);

    let encoded = serde_json::to_string(&JournalCommand::Do(operation.clone())).unwrap();
    let parsed: JournalCommand = serde_json::from_str(&encoded).unwrap();
    let replay_core = super::spawn_actor(initial.clone()).unwrap();
    let Event::DocumentChanged {
        doc: replayed,
        journal_command: Some(replayed_command),
        ..
    } = replay_core.request(parsed.into()).unwrap()
    else {
        panic!("journaled relink should replay while paths are offline");
    };
    assert_eq!(replayed, relinked);
    assert_eq!(replayed_command, JournalCommand::Do(operation.clone()));

    let Event::DocumentChanged { doc: undone, .. } = core.request(Command::Undo).unwrap() else {
        panic!("relink should undo");
    };
    assert_eq!(&*undone, &initial);
    let Event::DocumentChanged { doc: redone, .. } = core.request(Command::Redo).unwrap() else {
        panic!("relink should redo");
    };
    assert_eq!(&*redone, &*relinked);
}

fn current_document(core: &Core) -> Document {
    let Event::QueryResult(QueryResult::Document(doc)) =
        core.request(Command::Query(Query::Document)).unwrap()
    else {
        panic!("expected the current document");
    };
    (*doc).clone()
}

fn undo_once(core: &Core) -> Document {
    let Event::DocumentChanged { doc, .. } = core.request(Command::Undo).unwrap() else {
        panic!("expected an undo document");
    };
    (*doc).clone()
}

/// Drain a core's undo stack, returning how many undo steps actually moved the
/// document. That count is the history depth: a coalesced gesture contributes
/// exactly one step no matter how many frames it sent.
///
/// This consumes the core's history, so call it last.
fn drained_history_depth(core: &Core) -> usize {
    let mut depth = 0;
    let mut previous = current_document(core);
    loop {
        let undone = undo_once(core);
        if undone == previous {
            return depth;
        }
        previous = undone;
        depth += 1;
        assert!(depth < 1_000, "undo stack did not drain");
    }
}

/// A coalescing gesture must survive the journal with its history granularity
/// intact. Replaying the frames as ordinary batches would rebuild one undo
/// entry per frame, so the journaled Undo that follows the gesture would
/// unwind a single frame and the recovered document would diverge from the
/// document the user actually had.
#[test]
fn coalesced_gesture_replays_to_the_same_document_and_history_depth() {
    let initial = document_with_one_clip();
    initial.validate().unwrap();

    let key = "drag:clip:1";
    let mut script = vec![Command::Do(Operation::AddMarker {
        marker: Marker {
            id: MarkerId(1),
            position: TimeCode(5),
            label: "start".to_owned(),
            color_token: 0,
        },
    })];
    for frame in 1..=5_i64 {
        script.push(Command::DoBatchCoalesced {
            operations: vec![Operation::MoveClip {
                clip: ClipId(1),
                to_track: TrackId(1),
                to: TimeCode(10 + frame),
            }],
            coalesce_key: key.to_owned(),
        });
    }
    script.push(Command::Undo);
    script.push(Command::Redo);

    let live = super::spawn_actor(initial.clone()).unwrap();
    let mut live_documents = Vec::new();
    let mut journal = Vec::new();
    for command in script {
        let Event::DocumentChanged {
            doc,
            journal_command: Some(journaled),
            ..
        } = live.request(command).unwrap()
        else {
            panic!("every scripted command should be accepted and journaled");
        };
        live_documents.push((*doc).clone());
        let encoded = serde_json::to_string(&journaled).unwrap();
        journal.push(serde_json::from_str::<JournalCommand>(&encoded).unwrap());
    }
    let coalesced_records = journal
        .iter()
        .filter(|command| {
            matches!(
                command,
                JournalCommand::DoBatchCoalesced { coalesce_key, .. } if coalesce_key == key
            )
        })
        .count();
    assert_eq!(coalesced_records, 5);

    let replayed = super::spawn_actor(initial.clone()).unwrap();
    for (index, command) in journal.into_iter().enumerate() {
        let Event::DocumentChanged { doc, .. } = replayed.request(command.into()).unwrap() else {
            panic!("journaled command {index} should replay");
        };
        assert_eq!(
            *doc, live_documents[index],
            "replayed document diverged at journal record {index}"
        );
    }

    let live_depth = drained_history_depth(&live);
    let replayed_depth = drained_history_depth(&replayed);
    assert_eq!(live_depth, 2);
    assert_eq!(replayed_depth, live_depth);
}

#[test]
fn document_defaults_to_distinct_sdr_rec709_colour_contexts() {
    let context = ColorContext::default();
    assert_eq!(context, ColorContext::sdr_rec709());
    assert_eq!(context.pipeline_state, ColorPipelineState::ManagedSdrV1);
    assert_eq!(context.working.primaries, ColorPrimaries::Bt709);
    assert_eq!(context.working.transfer, ColorTransfer::Linear);
    assert_eq!(context.working.matrix, ColorMatrix::Rgb);
    assert_eq!(context.working.range, ColorRange::Full);
    assert_eq!(context.working.white_point, ColorWhitePoint::D65);
    assert_eq!(context.working.bit_depth, ColorBitDepth::Float16);
    assert_eq!(context.monitoring.transfer, ColorTransfer::Bt709);
    assert_eq!(context.monitoring.bit_depth, ColorBitDepth::Float16);
    assert_eq!(context.monitoring.matrix, ColorMatrix::Rgb);
    assert_eq!(context.monitoring.range, ColorRange::Full);
    assert_eq!(context.delivery.matrix, ColorMatrix::Bt709);
    assert_eq!(context.delivery.range, ColorRange::Limited);
    assert_ne!(context.working, context.delivery);
    assert_eq!(
        context.delivery.provenance,
        ColorProvenance::ApplicationDefault
    );

    let saved = serde_json::to_value(Document::default()).unwrap();
    assert_eq!(
        saved["color_context"],
        serde_json::to_value(ColorContext::default()).unwrap()
    );
}

#[test]
fn non_default_colour_context_round_trips_through_document_json() {
    let mut document = Document::default();
    document.color_context.delivery.transfer = ColorTransfer::Smpte2084;
    document.color_context.delivery.range = ColorRange::Full;

    let encoded = serde_json::to_string(&document).unwrap();
    assert!(encoded.contains("\"color_context\""));
    assert!(encoded.contains("\"transfer\":\"smpte2084\""));
    assert_eq!(
        serde_json::from_str::<Document>(&encoded).unwrap(),
        document
    );
}

#[test]
fn colour_wire_schemas_describe_the_current_closed_tags() {
    let tag_schema = serde_json::to_value(schema_for!(ColorPrimaries)).unwrap();
    assert_eq!(tag_schema["type"], serde_json::json!("string"));

    let bit_depth_schema = serde_json::to_value(schema_for!(ColorBitDepth)).unwrap();
    let one_of = bit_depth_schema["oneOf"].as_array().unwrap();
    assert_eq!(one_of.len(), 2);
    assert_eq!(one_of[0]["type"], serde_json::json!("integer"));
    assert_eq!(
        one_of[1]["enum"],
        serde_json::json!(["unknown", "float16", "float32"])
    );

    let description_schema = serde_json::to_value(schema_for!(ColorDescription)).unwrap();
    assert_eq!(
        description_schema["properties"]["confidence_basis_points"]["maximum"],
        serde_json::json!(10_000)
    );

    let operation_schema = serde_json::to_string(&schema_for!(Operation)).unwrap();
    assert!(operation_schema.contains("SetAssetColorDescription"));
    assert!(operation_schema.contains("SetColorContext"));
}

#[test]
fn asset_colour_override_is_typed_atomic_and_undoable_data() {
    let fps = Rational::new(30, 1).unwrap();
    let mut document = empty_timeline(fps);
    Operation::AddAsset {
        asset: asset(1, fps, 120),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();

    let color_description = user_color_override();
    let operation = Operation::SetAssetColorDescription {
        asset: AssetId(1),
        color_description: color_description.clone(),
    };
    operation.apply_with_history_oracle(&mut document).unwrap();
    assert_eq!(
        document.asset(AssetId(1)).unwrap().color_description,
        color_description
    );

    let encoded = serde_json::to_string(&operation).unwrap();
    assert!(encoded.contains("SetAssetColorDescription"));
    assert_eq!(
        serde_json::from_str::<Operation>(&encoded).unwrap(),
        operation
    );
}

#[test]
fn project_colour_context_reset_is_typed_journaled_undoable_and_redoable() {
    let fps = Rational::new(30, 1).unwrap();
    let mut initial = empty_timeline(fps);
    initial.color_context = ColorContext::hdr_rec2020();
    initial.color_context.monitoring.transfer = ColorTransfer::Bt1886;
    initial.validate().unwrap();
    let target = ColorContext::sdr_rec709();
    let operation = Operation::SetColorContext {
        color_context: target.clone(),
    };
    operation
        .apply_with_history_oracle(&mut initial.clone())
        .unwrap();
    let core = super::spawn_actor(initial.clone()).unwrap();

    let Event::QueryResult(QueryResult::Snapshot { revision, .. }) =
        core.request(Command::Query(Query::Snapshot)).unwrap()
    else {
        panic!("expected a snapshot");
    };
    let command = || Command::DoIfRevision {
        expected: revision,
        operation: operation.clone(),
        token: None,
    };
    let Event::DocumentChanged {
        doc: changed,
        journal_command: Some(JournalCommand::Do(actual)),
        ..
    } = core.request(command()).unwrap()
    else {
        panic!("colour context reset should be journaled");
    };
    assert_eq!(actual, operation);
    assert!(matches!(
        core.request(command()).unwrap(),
        Event::RevisionConflict { .. }
    ));
    assert_eq!(changed.color_context, target);

    let Event::DocumentChanged { doc: undone, .. } = core.request(Command::Undo).unwrap() else {
        panic!("colour context reset should be undoable");
    };
    assert_eq!(&undone.color_context, &initial.color_context);

    let Event::DocumentChanged { doc: redone, .. } = core.request(Command::Redo).unwrap() else {
        panic!("colour context reset should be redoable");
    };
    assert_eq!(&redone.color_context, &target);

    let encoded = serde_json::to_string(&operation).unwrap();
    assert_eq!(
        serde_json::from_str::<Operation>(&encoded).unwrap(),
        operation
    );
}

#[test]
fn project_colour_context_operation_rejects_invalid_confidence_atomically() {
    let fps = Rational::new(30, 1).unwrap();
    let mut document = empty_timeline(fps);
    let before = document.clone();
    let mut invalid = ColorContext::sdr_rec709();
    invalid.monitoring.confidence_basis_points = 10_001;

    let error = Operation::SetColorContext {
        color_context: invalid,
    }
    .apply_with_history_oracle(&mut document)
    .unwrap_err();

    assert_eq!(error, OpError::ColorConfidenceOutOfRange { actual: 10_001 });
    assert_eq!(document, before);
}

#[test]
fn asset_colour_override_rejects_missing_invalid_and_forged_metadata_atomically() {
    let fps = Rational::new(30, 1).unwrap();
    let mut document = empty_timeline(fps);
    Operation::AddAsset {
        asset: asset(1, fps, 120),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    let before = document.clone();

    let error = Operation::SetAssetColorDescription {
        asset: AssetId(999),
        color_description: user_color_override(),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap_err();
    assert_eq!(error, OpError::MissingAsset(AssetId(999)));
    assert_eq!(document, before);

    let mut excessive = user_color_override();
    excessive.confidence_basis_points = 10_001;
    let error = Operation::SetAssetColorDescription {
        asset: AssetId(1),
        color_description: excessive,
    }
    .apply_with_history_oracle(&mut document)
    .unwrap_err();
    assert_eq!(error, OpError::ColorConfidenceOutOfRange { actual: 10_001 });
    assert_eq!(document, before);

    let mut zero = user_color_override();
    zero.confidence_basis_points = 0;
    let error = Operation::SetAssetColorDescription {
        asset: AssetId(1),
        color_description: zero,
    }
    .apply_with_history_oracle(&mut document)
    .unwrap_err();
    assert_eq!(
        error,
        OpError::ZeroConfidenceColorOverride { asset: AssetId(1) }
    );
    assert_eq!(document, before);

    let mut forged = user_color_override();
    forged.provenance = ColorProvenance::StreamMetadata;
    let error = Operation::SetAssetColorDescription {
        asset: AssetId(1),
        color_description: forged,
    }
    .apply_with_history_oracle(&mut document)
    .unwrap_err();
    assert_eq!(
        error,
        OpError::InvalidColorOverrideProvenance {
            asset: AssetId(1),
            actual: ColorProvenance::StreamMetadata,
        }
    );
    assert_eq!(document, before);
}

#[test]
fn document_and_add_asset_validate_every_colour_confidence() {
    let fps = Rational::new(30, 1).unwrap();
    let mut invalid_asset = asset(1, fps, 120);
    invalid_asset.color_description = user_color_override();
    invalid_asset.color_description.confidence_basis_points = 10_001;

    let mut direct = empty_timeline(fps);
    direct.media_pool.push(invalid_asset.clone());
    assert_eq!(
        direct.validate(),
        Err(OpError::ColorConfidenceOutOfRange { actual: 10_001 })
    );

    let mut through_operation = empty_timeline(fps);
    let before = through_operation.clone();
    assert_eq!(
        Operation::AddAsset {
            asset: invalid_asset,
        }
        .apply_with_history_oracle(&mut through_operation),
        Err(OpError::ColorConfidenceOutOfRange { actual: 10_001 })
    );
    assert_eq!(through_operation, before);

    for stage in 0..3 {
        let mut document = Document::default();
        let description = match stage {
            0 => &mut document.color_context.working,
            1 => &mut document.color_context.monitoring,
            _ => &mut document.color_context.delivery,
        };
        description.confidence_basis_points = 10_001;
        assert_eq!(
            document.validate(),
            Err(OpError::ColorConfidenceOutOfRange { actual: 10_001 })
        );
    }
}

#[test]
#[allow(clippy::too_many_lines)]
fn title_clips_reuse_move_trim_split_ripple_link_and_undo_contracts() {
    let fps = Rational::new(30, 1).unwrap();
    let mut document = empty_timeline(fps);
    Operation::AddTrack {
        track: Track {
            id: TrackId(2),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: Vec::new(),
        },
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    Operation::AddTitle {
        track: TrackId(1),
        at: TimeCode(30),
        duration: TimeCode(90),
        title: Title {
            text: "Lower third".into(),
            position: TitlePosition::LowerThird,
            fade_in_frames: TimeCode(10),
            fade_out_frames: TimeCode(12),
            ..Title::default()
        },
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    assert_eq!(document.duration, TimeCode(120));
    assert!(matches!(
        document.clip(ClipId(1)).unwrap().content,
        ClipContent::Title(_)
    ));

    Operation::SplitClip {
        clip: ClipId(1),
        at: TimeCode(75),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    assert_eq!(
        document
            .clip_duration(document.clip(ClipId(1)).unwrap())
            .unwrap(),
        TimeCode(45)
    );
    assert_eq!(
        document
            .clip_duration(document.clip(ClipId(2)).unwrap())
            .unwrap(),
        TimeCode(45)
    );
    let ClipContent::Title(left) = &document.clip(ClipId(1)).unwrap().content else {
        panic!("left split must remain a title");
    };
    let ClipContent::Title(right) = &document.clip(ClipId(2)).unwrap().content else {
        panic!("right split must remain a title");
    };
    assert_eq!(left.fade_out_frames, TimeCode::ZERO);
    assert_eq!(right.fade_in_frames, TimeCode::ZERO);

    Operation::MoveClip {
        clip: ClipId(2),
        to_track: TrackId(2),
        to: TimeCode(90),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    Operation::TrimClip {
        clip: ClipId(2),
        new_source: TimeCode(50)..TimeCode(80),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    assert_eq!(
        document.clip(ClipId(2)).unwrap().timeline_start,
        TimeCode(95)
    );
    Operation::LinkClips {
        clips: vec![ClipId(1), ClipId(2)],
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    assert_eq!(
        document.clip(ClipId(1)).unwrap().link,
        document.clip(ClipId(2)).unwrap().link
    );
    Operation::RippleDeleteClip { clip: ClipId(1) }
        .apply_with_history_oracle(&mut document)
        .unwrap();
    assert!(document.clip(ClipId(1)).is_none());

    Operation::SetTitleParam {
        clip: ClipId(2),
        name: "text".to_owned(),
        value: ParamValue::Text("Updated".to_owned()),
    }
    .apply_with_history_oracle(&mut document.clone())
    .unwrap();
    let core = super::spawn_actor(document.clone()).unwrap();
    core.request(Command::Do(Operation::SetTitleParam {
        clip: ClipId(2),
        name: "text".to_owned(),
        value: ParamValue::Text("Updated".to_owned()),
    }))
    .unwrap();
    let undone = match core.request(Command::Undo).unwrap() {
        Event::DocumentChanged { doc, .. } => doc,
        other => panic!("unexpected event: {other:?}"),
    };
    let ClipContent::Title(title) = &undone.clip(ClipId(2)).unwrap().content else {
        panic!("clip must remain a title");
    };
    assert_eq!(title.text.as_ref(), "Lower third");
}

#[test]
fn add_freeze_frame_validates_track_asset_frame_and_duration() {
    let fps = Rational::new(30, 1).unwrap();
    let mut document = empty_timeline(fps);
    document.tracks.push(Track {
        id: TrackId(2),
        kind: TrackKind::Audio,
        name: None,
        sync_lock: true,
        clips: Vec::new(),
    });
    document.media_pool.extend([
        asset(1, fps, 120),
        MediaAsset {
            remote_locator: None,
            id: AssetId(2),
            path: PathBuf::from("audio.wav"),
            name: "audio".to_owned(),
            duration: TimeCode(120),
            fps,
            kind: MediaKind::Audio,
            resolution: None,
            source_fingerprint: MediaSourceFingerprint::default(),
            color_description: ColorDescription::default(),
            hdr_source_metadata: Vec::new(),
            assumed_from: None,
        },
    ]);
    document.validate().unwrap();

    let operation = |track, asset, duration, source_frame| Operation::AddFreezeFrame {
        track,
        at: TimeCode(10),
        duration,
        asset,
        source_frame,
    };
    for (operation, expected) in [
        (
            operation(TrackId(2), AssetId(1), TimeCode(30), TimeCode(10)),
            OpError::FreezeOnAudioTrack(TrackId(2)),
        ),
        (
            operation(TrackId(1), AssetId(99), TimeCode(30), TimeCode(10)),
            OpError::MissingAsset(AssetId(99)),
        ),
        (
            operation(TrackId(1), AssetId(2), TimeCode(30), TimeCode(10)),
            OpError::IncompatibleTrack {
                asset: AssetId(2),
                track: "video",
                track_id: TrackId(1),
            },
        ),
        (
            operation(TrackId(1), AssetId(1), TimeCode(30), TimeCode(-1)),
            OpError::FreezeSourceFrameOutOfRange {
                asset: AssetId(1),
                source_frame: TimeCode(-1),
                duration: TimeCode(120),
            },
        ),
        (
            operation(TrackId(1), AssetId(1), TimeCode(30), TimeCode(120)),
            OpError::FreezeSourceFrameOutOfRange {
                asset: AssetId(1),
                source_frame: TimeCode(120),
                duration: TimeCode(120),
            },
        ),
        (
            operation(TrackId(1), AssetId(1), TimeCode::ZERO, TimeCode(10)),
            OpError::InvalidFreezeDuration(TimeCode::ZERO),
        ),
    ] {
        let mut candidate = document.clone();
        assert_eq!(operation.apply(&mut candidate).unwrap_err(), expected);
        assert_eq!(candidate, document);
    }
    let mut candidate = document.clone();
    assert_eq!(
        Operation::AddFreezeFrame {
            track: TrackId(1),
            at: TimeCode(-1),
            duration: TimeCode(30),
            asset: AssetId(1),
            source_frame: TimeCode(10),
        }
        .apply_with_history_oracle(&mut candidate)
        .unwrap_err(),
        OpError::NegativeTimelinePosition(TimeCode(-1))
    );
    assert_eq!(candidate, document);

    Operation::AddFreezeFrame {
        track: TrackId(1),
        at: TimeCode(10),
        duration: TimeCode(30),
        asset: AssetId(1),
        source_frame: TimeCode(119),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    assert_eq!(document.duration, TimeCode(40));
}

#[test]
fn freeze_content_round_trips_with_freeze_tag_and_hand_edits_are_validated() {
    let fps = Rational::new(30, 1).unwrap();
    let mut document = empty_timeline(fps);
    document.media_pool.push(asset(1, fps, 120));
    Operation::AddFreezeFrame {
        track: TrackId(1),
        at: TimeCode(5),
        duration: TimeCode(30),
        asset: AssetId(1),
        source_frame: TimeCode(42),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();

    let encoded = serde_json::to_string(&document).unwrap();
    assert!(encoded.contains("\"content\":{\"freeze\""));
    let loaded: Document = serde_json::from_str(&encoded).unwrap();
    assert_eq!(loaded, document);

    let mut hand_edited = serde_json::to_value(&document).unwrap();
    hand_edited["tracks"][0]["clips"][0]["content"]["freeze"]["source_frame"] =
        serde_json::json!(120);
    let invalid: Document = serde_json::from_value(hand_edited).unwrap();
    assert!(matches!(
        invalid.validate(),
        Err(OpError::FreezeSourceFrameOutOfRange { .. })
    ));
}

#[test]
#[allow(clippy::too_many_lines)]
fn freeze_clips_reuse_move_trim_split_ripple_link_and_undo_contracts() {
    let fps = Rational::new(30, 1).unwrap();
    let mut document = empty_timeline(fps);
    document.media_pool.push(asset(1, fps, 300));
    document.tracks.push(Track {
        id: TrackId(2),
        kind: TrackKind::Video,
        name: None,
        sync_lock: true,
        clips: Vec::new(),
    });
    Operation::AddFreezeFrame {
        track: TrackId(1),
        at: TimeCode(30),
        duration: TimeCode(90),
        asset: AssetId(1),
        source_frame: TimeCode(77),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    Operation::SplitClip {
        clip: ClipId(1),
        at: TimeCode(75),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    for id in [ClipId(1), ClipId(2)] {
        let clip = document.clip(id).unwrap();
        assert_eq!(document.clip_duration(clip).unwrap(), TimeCode(45));
        assert!(matches!(
            clip.content,
            ClipContent::Freeze(FreezeFrame {
                source_frame: TimeCode(77)
            })
        ));
    }
    Operation::MoveClip {
        clip: ClipId(2),
        to_track: TrackId(2),
        to: TimeCode(90),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    Operation::TrimClip {
        clip: ClipId(2),
        new_source: TimeCode(50)..TimeCode(80),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    assert_eq!(
        document.clip(ClipId(2)).unwrap().timeline_start,
        TimeCode(95)
    );
    Operation::LinkClips {
        clips: vec![ClipId(1), ClipId(2)],
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    Operation::RippleInsertGap {
        track: TrackId(1),
        at: TimeCode(30),
        duration: TimeCode(10),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    assert_eq!(
        document.clip(ClipId(1)).unwrap().timeline_start,
        TimeCode(40)
    );
    assert_eq!(
        document.clip(ClipId(2)).unwrap().timeline_start,
        TimeCode(105)
    );

    let core = super::spawn_actor(document.clone()).unwrap();
    core.request(Command::Do(Operation::MoveClip {
        clip: ClipId(2),
        to_track: TrackId(2),
        to: TimeCode(120),
    }))
    .unwrap();
    let undone = match core.request(Command::Undo).unwrap() {
        Event::DocumentChanged { doc, .. } => doc,
        other => panic!("unexpected event: {other:?}"),
    };
    assert_eq!(undone.as_ref(), &document);

    assert_eq!(
        Operation::SetClipAudio {
            clip: ClipId(1),
            gain_tenth_db: 0,
            fade_in_frames: TimeCode::ZERO,
            fade_out_frames: TimeCode::ZERO,
        }
        .apply_with_history_oracle(&mut document)
        .unwrap_err(),
        OpError::FreezeClipHasNoAudio(ClipId(1))
    );
    assert_eq!(
        Operation::SetTitleParam {
            clip: ClipId(1),
            name: "text".to_owned(),
            value: ParamValue::Text("no".to_owned()),
        }
        .apply_with_history_oracle(&mut document)
        .unwrap_err(),
        OpError::NotTitleClip(ClipId(1))
    );
}

#[test]
fn title_and_marker_parameter_validation_is_atomic() {
    let fps = Rational::new(30, 1).unwrap();
    let mut document = empty_timeline(fps);
    Operation::AddTitle {
        track: TrackId(1),
        at: TimeCode::ZERO,
        duration: TimeCode(30),
        title: Title::default(),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    let before = document.clone();
    let error = Operation::SetTitleParam {
        clip: ClipId(1),
        name: "fade_in_frames".to_owned(),
        value: ParamValue::Integer(31),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap_err();
    assert!(matches!(error, OpError::TitleFadeTooLong { .. }));
    assert_eq!(document, before);

    Operation::AddMarker {
        marker: Marker {
            id: MarkerId(1),
            position: TimeCode(5),
            label: "Review".to_owned(),
            color_token: 0,
        },
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    Operation::SetMarkerParam {
        marker: MarkerId(1),
        name: "color_token".to_owned(),
        value: ParamValue::Integer(3),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    assert_eq!(document.marker(MarkerId(1)).unwrap().color_token, 3);
}

#[test]
#[allow(clippy::too_many_lines)]
fn ripple_operations_shift_all_markers_independently_of_sync_locks() {
    let mut document = document_with_three_clips();
    Operation::AddTrack {
        track: Track {
            id: TrackId(2),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: Vec::new(),
        },
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    Operation::AddClip {
        track: TrackId(2),
        asset: AssetId(1),
        at: TimeCode(25),
        source: TimeCode(70)..TimeCode(80),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    Operation::AddClip {
        track: TrackId(2),
        asset: AssetId(1),
        at: TimeCode(35),
        source: TimeCode(80)..TimeCode(90),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    Operation::AddClip {
        track: TrackId(2),
        asset: AssetId(1),
        at: TimeCode(70),
        source: TimeCode(90)..TimeCode(100),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    Operation::AddTrack {
        track: Track {
            id: TrackId(3),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: Vec::new(),
        },
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    Operation::SetTrackSyncLock {
        track: TrackId(3),
        locked: false,
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    Operation::AddClip {
        track: TrackId(3),
        asset: AssetId(1),
        at: TimeCode(70),
        source: TimeCode(100)..TimeCode(110),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    for (id, position) in [(1, 30), (2, 39), (3, 40), (4, 70)] {
        Operation::AddMarker {
            marker: Marker {
                id: MarkerId(id),
                position: TimeCode(position),
                label: format!("Marker {id}"),
                color_token: 0,
            },
        }
        .apply_with_history_oracle(&mut document)
        .unwrap();
    }

    Operation::RippleDeleteClip { clip: ClipId(2) }
        .apply_with_history_oracle(&mut document)
        .unwrap();
    assert_eq!(document.tracks[0].clips[1].id, ClipId(3));
    assert_eq!(document.tracks[0].clips[1].timeline_start, TimeCode(30));
    assert_eq!(
        document.clip(ClipId(4)).unwrap().timeline_start,
        TimeCode(25)
    );
    assert_eq!(
        document.clip(ClipId(5)).unwrap().timeline_start,
        TimeCode(35)
    );
    assert_eq!(
        document.clip(ClipId(6)).unwrap().timeline_start,
        TimeCode(50)
    );
    assert_eq!(
        document.clip(ClipId(7)).unwrap().timeline_start,
        TimeCode(70)
    );
    assert_eq!(document.marker(MarkerId(1)).unwrap().position, TimeCode(30));
    assert_eq!(document.marker(MarkerId(2)).unwrap().position, TimeCode(39));
    assert_eq!(document.marker(MarkerId(3)).unwrap().position, TimeCode(20));
    assert_eq!(document.marker(MarkerId(4)).unwrap().position, TimeCode(50));

    Operation::SetTrackSyncLock {
        track: TrackId(1),
        locked: false,
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    Operation::RippleInsertGap {
        track: TrackId(1),
        at: TimeCode(30),
        duration: TimeCode(7),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    assert_eq!(document.tracks[0].clips[1].timeline_start, TimeCode(37));
    assert_eq!(
        document.clip(ClipId(4)).unwrap().timeline_start,
        TimeCode(25)
    );
    assert_eq!(
        document.clip(ClipId(5)).unwrap().timeline_start,
        TimeCode(42)
    );
    assert_eq!(
        document.clip(ClipId(6)).unwrap().timeline_start,
        TimeCode(57)
    );
    assert_eq!(
        document.clip(ClipId(7)).unwrap().timeline_start,
        TimeCode(70)
    );
    assert_eq!(document.marker(MarkerId(1)).unwrap().position, TimeCode(37));
    assert_eq!(document.marker(MarkerId(2)).unwrap().position, TimeCode(46));
    assert_eq!(document.marker(MarkerId(3)).unwrap().position, TimeCode(20));
    assert_eq!(document.marker(MarkerId(4)).unwrap().position, TimeCode(57));

    for invalid in [
        Operation::RippleDeleteClip { clip: ClipId(99) },
        Operation::RippleInsertGap {
            track: TrackId(99),
            at: TimeCode(0),
            duration: TimeCode(1),
        },
        Operation::RippleInsertGap {
            track: TrackId(1),
            at: TimeCode(0),
            duration: TimeCode(0),
        },
        Operation::RippleInsertGap {
            track: TrackId(1),
            at: TimeCode(-1),
            duration: TimeCode(1),
        },
        Operation::SetTrackSyncLock {
            track: TrackId(99),
            locked: false,
        },
    ] {
        let before = document.clone();
        assert!(invalid.apply_with_history_oracle(&mut document).is_err());
        assert_eq!(document, before);
    }
}

#[test]
fn ripple_delete_rejects_straddling_boundary_overlap_atomically() {
    let fps = Rational::new(30, 1).unwrap();
    let mut document = empty_timeline(fps);
    Operation::AddAsset {
        asset: asset(1, fps, 300),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    Operation::AddClip {
        track: TrackId(1),
        asset: AssetId(1),
        at: TimeCode(10),
        source: TimeCode(0)..TimeCode(10),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    Operation::AddClip {
        track: TrackId(1),
        asset: AssetId(1),
        at: TimeCode(30),
        source: TimeCode(10)..TimeCode(20),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    Operation::AddTrack {
        track: Track {
            id: TrackId(2),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: Vec::new(),
        },
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    Operation::AddClip {
        track: TrackId(2),
        asset: AssetId(1),
        at: TimeCode(15),
        source: TimeCode(20)..TimeCode(30),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    Operation::AddClip {
        track: TrackId(2),
        asset: AssetId(1),
        at: TimeCode(30),
        source: TimeCode(30)..TimeCode(40),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();

    let before = document.clone();
    assert_eq!(
        Operation::RippleDeleteClip { clip: ClipId(1) }.apply_with_history_oracle(&mut document),
        Err(OpError::ClipOverlap {
            track: TrackId(2),
            clip: ClipId(3),
            with: ClipId(4),
        })
    );
    assert_eq!(document, before);
}

proptest! {
    #[test]
    fn ripple_delete_shift_math_matches_removed_project_duration(
        first_duration in 1_i64..80,
        removed_duration in 1_i64..80,
        first_gap in 0_i64..20,
        second_gap in 0_i64..20,
        source_locked in any::<bool>(),
        secondary_locked in any::<bool>(),
    ) {
        let fps = Rational::new(30, 1).unwrap();
        let mut document = empty_timeline(fps);
        Operation::AddAsset { asset: asset(1, fps, 300) }
            .apply_with_history_oracle(&mut document)
            .unwrap();
        Operation::AddTrack {
            track: Track {
                id: TrackId(2),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: Vec::new(),
            },
        }
        .apply_with_history_oracle(&mut document)
        .unwrap();
        Operation::SetTrackSyncLock {
            track: TrackId(2),
            locked: secondary_locked,
        }
        .apply_with_history_oracle(&mut document)
        .unwrap();
        Operation::SetTrackSyncLock {
            track: TrackId(1),
            locked: source_locked,
        }
        .apply_with_history_oracle(&mut document)
        .unwrap();
        let second_start = first_duration.saturating_add(first_gap);
        let third_start = second_start
            .saturating_add(removed_duration)
            .saturating_add(second_gap);
        for (at, source) in [
            (0, TimeCode(0)..TimeCode(first_duration)),
            (
                second_start,
                TimeCode(first_duration)..TimeCode(first_duration + removed_duration),
            ),
            (
                third_start,
                TimeCode(first_duration + removed_duration)
                    ..TimeCode(first_duration + removed_duration + 1),
            ),
        ] {
            Operation::AddClip {
                track: TrackId(1),
                asset: AssetId(1),
                at: TimeCode(at),
                source,
            }
            .apply_with_history_oracle(&mut document)
            .unwrap();
        }
        Operation::AddClip {
            track: TrackId(2),
            asset: AssetId(1),
            at: TimeCode(third_start),
            source: TimeCode(0)..TimeCode(1),
        }
        .apply_with_history_oracle(&mut document)
        .unwrap();
        let ripple_point = second_start + removed_duration;
        for (id, position) in [
            (1, ripple_point - 1),
            (2, ripple_point),
            (3, third_start),
        ] {
            Operation::AddMarker {
                marker: Marker {
                    id: MarkerId(id),
                    position: TimeCode(position),
                    label: String::new(),
                    color_token: 0,
                },
            }
            .apply_with_history_oracle(&mut document)
            .unwrap();
        }

        Operation::RippleDeleteClip { clip: ClipId(2) }
            .apply_with_history_oracle(&mut document)
            .unwrap();
        prop_assert_eq!(document.clip(ClipId(3)).unwrap().timeline_start, TimeCode(third_start - removed_duration));
        let expected_secondary = if secondary_locked {
            third_start - removed_duration
        } else {
            third_start
        };
        prop_assert_eq!(document.clip(ClipId(4)).unwrap().timeline_start, TimeCode(expected_secondary));
        prop_assert_eq!(document.marker(MarkerId(1)).unwrap().position, TimeCode(ripple_point - 1));
        prop_assert_eq!(document.marker(MarkerId(2)).unwrap().position, TimeCode(second_start));
        prop_assert_eq!(document.marker(MarkerId(3)).unwrap().position, TimeCode(third_start - removed_duration));
        prop_assert!(document.validate().is_ok());
    }

    #[test]
    fn title_fades_accept_exact_integer_bounds(
        duration in 1_i64..600,
        fade_in in 0_i64..600,
        fade_out in 0_i64..600,
    ) {
        let fps = Rational::new(30, 1).unwrap();
        let mut document = empty_timeline(fps);
        let operation = Operation::AddTitle {
            track: TrackId(1),
            at: TimeCode::ZERO,
            duration: TimeCode(duration),
            title: Title {
                fade_in_frames: TimeCode(fade_in),
                fade_out_frames: TimeCode(fade_out),
                ..Title::default()
            },
        };
        let before = document.clone();
        let result = operation.apply_with_history_oracle(&mut document);
        if fade_in <= duration && fade_out <= duration {
            prop_assert!(result.is_ok());
            prop_assert_eq!(document.duration, TimeCode(duration));
        } else {
            let rejected_for_fade = matches!(result, Err(OpError::TitleFadeTooLong { .. }));
            prop_assert!(rejected_for_fade);
            prop_assert_eq!(document, before);
        }
    }
}

#[test]
fn link_and_unlink_validate_selection_and_only_mutate_link_data() {
    let mut document = document_with_three_clips();
    let original_positions = document.tracks[0]
        .clips
        .iter()
        .map(|clip| clip.timeline_start)
        .collect::<Vec<_>>();
    Operation::LinkClips {
        clips: vec![ClipId(1), ClipId(3)],
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    assert_eq!(document.clip(ClipId(1)).unwrap().link, Some(LinkId(1)));
    assert_eq!(document.clip(ClipId(3)).unwrap().link, Some(LinkId(1)));
    assert_eq!(document.clip(ClipId(2)).unwrap().link, None);
    assert_eq!(
        document.tracks[0]
            .clips
            .iter()
            .map(|clip| clip.timeline_start)
            .collect::<Vec<_>>(),
        original_positions
    );

    Operation::UnlinkClips {
        clips: vec![ClipId(1)],
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    assert_eq!(document.clip(ClipId(1)).unwrap().link, None);
    assert_eq!(document.clip(ClipId(3)).unwrap().link, Some(LinkId(1)));

    for invalid in [
        Operation::LinkClips {
            clips: vec![ClipId(1)],
        },
        Operation::LinkClips {
            clips: vec![ClipId(1), ClipId(1)],
        },
        Operation::LinkClips {
            clips: vec![ClipId(1), ClipId(99)],
        },
        Operation::UnlinkClips { clips: Vec::new() },
        Operation::UnlinkClips {
            clips: vec![ClipId(99)],
        },
    ] {
        let before = document.clone();
        assert!(invalid.apply_with_history_oracle(&mut document).is_err());
        assert_eq!(document, before);
    }
}

#[test]
fn marker_operations_validate_sort_move_remove_and_atomic_rejection() {
    let mut document = document_with_one_clip();
    for marker in [
        Marker {
            id: MarkerId(2),
            position: TimeCode(20),
            label: "Second".to_owned(),
            color_token: 1,
        },
        Marker {
            id: MarkerId(1),
            position: TimeCode(5),
            label: "First".to_owned(),
            color_token: 0,
        },
    ] {
        Operation::AddMarker { marker }
            .apply_with_history_oracle(&mut document)
            .unwrap();
    }
    assert_eq!(
        document
            .markers
            .iter()
            .map(|marker| marker.id)
            .collect::<Vec<_>>(),
        vec![MarkerId(1), MarkerId(2)]
    );

    Operation::MoveMarker {
        marker: MarkerId(2),
        to: TimeCode(3),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    assert_eq!(document.markers[0].id, MarkerId(2));
    Operation::RemoveMarker {
        marker: MarkerId(1),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    assert!(document.marker(MarkerId(1)).is_none());

    for invalid in [
        Operation::AddMarker {
            marker: Marker {
                id: MarkerId(2),
                position: TimeCode(8),
                label: "Duplicate".to_owned(),
                color_token: 0,
            },
        },
        Operation::AddMarker {
            marker: Marker {
                id: MarkerId(3),
                position: TimeCode(-1),
                label: "Negative".to_owned(),
                color_token: 0,
            },
        },
        Operation::AddMarker {
            marker: Marker {
                id: MarkerId(3),
                position: TimeCode(8),
                label: "Bad color".to_owned(),
                color_token: 4,
            },
        },
        Operation::MoveMarker {
            marker: MarkerId(2),
            to: TimeCode(-1),
        },
        Operation::RemoveMarker {
            marker: MarkerId(99),
        },
    ] {
        let before = document.clone();
        assert!(invalid.apply_with_history_oracle(&mut document).is_err());
        assert_eq!(document, before);
    }
}

#[test]
fn effect_operations_validate_names_ids_parameters_and_are_atomic() {
    let mut doc = document_with_one_clip();
    let effect = Effect {
        enabled: true,
        enabled_curve: None,
        id: EffectId(7),
        name: "brightness".to_owned(),
        parameters: BTreeMap::new(),
        keyframes: BTreeMap::new(),
    };
    Operation::AddEffect {
        clip: ClipId(1),
        effect: effect.clone(),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(doc.clip(ClipId(1)).unwrap().effects, vec![effect]);

    let before_duplicate = doc.clone();
    assert_eq!(
        Operation::AddEffect {
            clip: ClipId(1),
            effect: Effect {
                enabled: true,
                enabled_curve: None,
                id: EffectId(7),
                name: "opacity".to_owned(),
                parameters: BTreeMap::new(),
                keyframes: BTreeMap::new(),
            },
        }
        .apply_with_history_oracle(&mut doc),
        Err(OpError::DuplicateEffect {
            clip: ClipId(1),
            effect: EffectId(7),
        })
    );
    assert_eq!(doc, before_duplicate);

    Operation::SetEffectParam {
        clip: ClipId(1),
        effect: EffectId(7),
        name: "percent".to_owned(),
        value: ParamValue::Integer(40),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(
        doc.clip(ClipId(1)).unwrap().effects[0]
            .parameters
            .get("percent"),
        Some(&ParamValue::Integer(40))
    );

    let before_invalid = doc.clone();
    assert_eq!(
        Operation::SetEffectParam {
            clip: ClipId(1),
            effect: EffectId(7),
            name: "percent".to_owned(),
            value: ParamValue::Integer(101),
        }
        .apply_with_history_oracle(&mut doc),
        Err(OpError::EffectParamOutOfRange {
            effect: "brightness".to_owned(),
            name: "percent".to_owned(),
            min: -100,
            max: 100,
            actual: 101,
        })
    );
    assert_eq!(doc, before_invalid);

    Operation::RemoveEffect {
        clip: ClipId(1),
        effect: EffectId(7),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert!(doc.clip(ClipId(1)).unwrap().effects.is_empty());
    assert_eq!(
        Operation::AddEffect {
            clip: ClipId(1),
            effect: Effect {
                enabled: true,
                enabled_curve: None,
                id: EffectId(8),
                name: "blur".to_owned(),
                parameters: BTreeMap::new(),
                keyframes: BTreeMap::new(),
            },
        }
        .apply_with_history_oracle(&mut doc),
        Err(OpError::UnknownEffect("blur".to_owned()))
    );
}

#[test]
fn primary_correction_descriptor_matches_cc1_contract() {
    let descriptor = effect_descriptor("primary_correction").expect("CC1 descriptor");
    let expected = [
        ("exposure_milli_stops", -5_000, 5_000, 0),
        ("temperature_percent", -100, 100, 0),
        ("tint_percent", -100, 100, 0),
        ("contrast_percent", -100, 100, 0),
        ("contrast_pivot_basis_points", 0, 10_000, 5_000),
        ("blacks_percent", -100, 100, 0),
        ("shadows_percent", -100, 100, 0),
        ("highlights_percent", -100, 100, 0),
        ("whites_percent", -100, 100, 0),
        ("saturation_percent", -100, 100, 0),
    ];

    assert_eq!(
        descriptor.parameters.len(),
        expected.len() + kinewright_core::MATTE_PARAMETER_COUNT
    );
    for (parameter, (name, min, max, neutral)) in descriptor.parameters.iter().zip(expected) {
        assert_eq!(
            (
                parameter.name,
                parameter.min,
                parameter.max,
                parameter.neutral
            ),
            (name, min, max, neutral)
        );
    }
    assert_eq!(
        descriptor
            .parameter("exposure_milli_stops")
            .unwrap()
            .uniform,
        EffectUniform::PrimaryExposure
    );
    assert_eq!(
        descriptor.parameter("temperature_percent").unwrap().uniform,
        EffectUniform::PrimaryTemperature
    );
    assert_eq!(
        descriptor.parameter("tint_percent").unwrap().uniform,
        EffectUniform::PrimaryTint
    );
    assert_eq!(
        descriptor.parameter("contrast_percent").unwrap().uniform,
        EffectUniform::PrimaryContrast
    );
    assert_eq!(
        descriptor
            .parameter("contrast_pivot_basis_points")
            .unwrap()
            .uniform,
        EffectUniform::PrimaryPivot
    );
    assert_eq!(
        descriptor.parameter("blacks_percent").unwrap().uniform,
        EffectUniform::Blacks
    );
    assert_eq!(
        descriptor.parameter("shadows_percent").unwrap().uniform,
        EffectUniform::Shadows
    );
    assert_eq!(
        descriptor.parameter("highlights_percent").unwrap().uniform,
        EffectUniform::Highlights
    );
    assert_eq!(
        descriptor.parameter("whites_percent").unwrap().uniform,
        EffectUniform::Whites
    );
    assert_eq!(
        descriptor.parameter("saturation_percent").unwrap().uniform,
        EffectUniform::PrimarySaturation
    );
}

#[test]
fn legacy_display_effects_are_explicitly_classified_for_compatibility() {
    for name in ["brightness", "contrast", "saturation"] {
        assert!(is_legacy_display_effect(name));
    }
    for name in ["primary_correction", "color_grade", "transform"] {
        assert!(!is_legacy_display_effect(name));
    }
    for name in ["look_lut", "cube_lut"] {
        let stage = effect_compatibility_stage(name).expect("LUT stage must be reported");
        assert_eq!(stage.issue_code(), "legacy_lut_stage");
        assert!(stage.inspector_warning().contains("Post-primary"));
    }
    assert!(effect_compatibility_stage("primary_correction").is_none());
}

#[test]
fn compatibility_stage_classification_matches_the_published_effect_name_lists() {
    for name in LEGACY_DISPLAY_EFFECT_NAMES {
        assert_eq!(
            effect_compatibility_stage(name),
            Some(EffectCompatibilityStage::LegacyDisplayCoded),
            "{name} is published as a legacy display-coded effect"
        );
        assert!(is_legacy_display_effect(name));
    }
    for name in POST_PRIMARY_LUT_EFFECT_NAMES {
        assert_eq!(
            effect_compatibility_stage(name),
            Some(EffectCompatibilityStage::PostPrimaryLut),
            "{name} is published as a post-primary LUT stage"
        );
    }
    assert!(
        LEGACY_DISPLAY_EFFECT_NAMES
            .iter()
            .all(|name| !POST_PRIMARY_LUT_EFFECT_NAMES.contains(name)),
        "an effect must occupy at most one compatibility stage"
    );

    for descriptor in EFFECT_DESCRIPTORS {
        let published = LEGACY_DISPLAY_EFFECT_NAMES.contains(&descriptor.name)
            || POST_PRIMARY_LUT_EFFECT_NAMES.contains(&descriptor.name);
        assert_eq!(
            effect_compatibility_stage(descriptor.name).is_some(),
            published,
            "{} must be classified exactly as the published lists say",
            descriptor.name
        );
    }
    assert!(effect_compatibility_stage("chroma_key").is_none());
}

fn document_with_neutral_primary_correction() -> Document {
    let descriptor = effect_descriptor("primary_correction").expect("CC1 descriptor");
    let mut doc = document_with_one_clip();
    Operation::AddEffect {
        clip: ClipId(1),
        effect: Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(7),
            name: "primary_correction".to_owned(),
            parameters: descriptor
                .parameters
                .iter()
                .map(|parameter| {
                    (
                        parameter.name.to_owned(),
                        ParamValue::Integer(parameter.neutral),
                    )
                })
                .collect(),
            keyframes: BTreeMap::new(),
        },
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    doc
}

#[test]
fn primary_correction_operations_validate_bounds_and_keyframes() {
    let descriptor = effect_descriptor("primary_correction").expect("CC1 descriptor");
    let mut doc = document_with_neutral_primary_correction();

    assert!(
        !descriptor.parameters.is_empty(),
        "the CC1 primary descriptor must expose controls to bound"
    );
    for parameter in descriptor.parameters {
        for value in [parameter.min, parameter.max] {
            Operation::SetEffectParam {
                clip: ClipId(1),
                effect: EffectId(7),
                name: parameter.name.to_owned(),
                value: ParamValue::Integer(value),
            }
            .apply_with_history_oracle(&mut doc)
            .unwrap();
        }

        for actual in [parameter.min - 1, parameter.max + 1] {
            let before = doc.clone();
            let error = Operation::SetEffectParam {
                clip: ClipId(1),
                effect: EffectId(7),
                name: parameter.name.to_owned(),
                value: ParamValue::Integer(actual),
            }
            .apply_with_history_oracle(&mut doc)
            .expect_err("out-of-range primary parameter must be rejected atomically");

            assert_eq!(
                error,
                OpError::EffectParamOutOfRange {
                    effect: "primary_correction".to_owned(),
                    name: parameter.name.to_owned(),
                    min: parameter.min,
                    max: parameter.max,
                    actual,
                },
                "unexpected typed error for {} = {actual}",
                parameter.name
            );
            assert_eq!(doc, before);
        }
    }

    let curve = AutomationCurve {
        motion: None,
        keyframes: vec![
            Keyframe {
                at: TimeCode::ZERO,
                value: -100,
                interpolation: KeyframeInterpolation::Linear,
                tangent_in: 0,
                tangent_out: 0,
            },
            Keyframe {
                at: TimeCode(20),
                value: 100,
                interpolation: KeyframeInterpolation::Linear,
                tangent_in: 0,
                tangent_out: 0,
            },
        ],
    };
    Operation::SetEffectKeyframes {
        clip: ClipId(1),
        effect: EffectId(7),
        name: "shadows_percent".to_owned(),
        curve: curve.clone(),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    let effect = &doc.clip(ClipId(1)).unwrap().effects[0];
    assert_eq!(effect.keyframes.get("shadows_percent"), Some(&curve));
    assert_eq!(
        effect.integer_parameter_at("shadows_percent", TimeCode(10)),
        Some(0)
    );

    let before = doc.clone();
    assert!(
        Operation::SetEffectKeyframes {
            clip: ClipId(1),
            effect: EffectId(7),
            name: "contrast_pivot_basis_points".to_owned(),
            curve: AutomationCurve {
                motion: None,
                keyframes: vec![Keyframe {
                    at: TimeCode::ZERO,
                    value: 10_001,
                    interpolation: KeyframeInterpolation::Linear,
                    tangent_in: 0,
                    tangent_out: 0,
                }],
            },
        }
        .apply_with_history_oracle(&mut doc)
        .is_err()
    );
    assert_eq!(doc, before);
}

#[test]
fn primary_correction_batch_is_undoable_and_redoable() {
    let initial = document_with_one_clip();
    let core = super::spawn_actor(initial.clone()).unwrap();
    let add = Operation::AddEffect {
        clip: ClipId(1),
        effect: Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(7),
            name: "primary_correction".to_owned(),
            parameters: BTreeMap::new(),
            keyframes: BTreeMap::new(),
        },
    };
    let Event::DocumentChanged { doc: added, .. } = core.request(Command::Do(add)).unwrap() else {
        panic!("primary correction should be added");
    };
    let edits = vec![
        Operation::SetEffectParam {
            clip: ClipId(1),
            effect: EffectId(7),
            name: "exposure_milli_stops".to_owned(),
            value: ParamValue::Integer(1_000),
        },
        Operation::SetEffectParam {
            clip: ClipId(1),
            effect: EffectId(7),
            name: "contrast_pivot_basis_points".to_owned(),
            value: ParamValue::Integer(4_500),
        },
        Operation::SetEffectParam {
            clip: ClipId(1),
            effect: EffectId(7),
            name: "whites_percent".to_owned(),
            value: ParamValue::Integer(25),
        },
    ];
    let Event::DocumentChanged { doc: changed, .. } =
        core.request(Command::DoBatch(edits)).unwrap()
    else {
        panic!("primary correction batch should be accepted");
    };

    let Event::DocumentChanged { doc: undone, .. } = core.request(Command::Undo).unwrap() else {
        panic!("primary correction batch should be undoable");
    };
    assert_eq!(&*undone, &*added);
    let Event::DocumentChanged { doc: redone, .. } = core.request(Command::Redo).unwrap() else {
        panic!("primary correction batch should be redoable");
    };
    assert_eq!(&*redone, &*changed);
    assert_ne!(&*redone, &initial);
}

#[test]
fn effect_keyframes_are_exact_validated_and_atomically_clearable() {
    let mut doc = document_with_one_clip();
    Operation::AddEffect {
        clip: ClipId(1),
        effect: Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(7),
            name: "brightness".to_owned(),
            parameters: BTreeMap::from([("percent".to_owned(), ParamValue::Integer(25))]),
            keyframes: BTreeMap::new(),
        },
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    let curve = AutomationCurve {
        motion: None,
        keyframes: vec![
            Keyframe {
                at: TimeCode::ZERO,
                value: -100,
                interpolation: KeyframeInterpolation::Linear,
                tangent_in: 0,
                tangent_out: 0,
            },
            Keyframe {
                at: TimeCode(10),
                value: 100,
                interpolation: KeyframeInterpolation::EaseInOut,
                tangent_in: 0,
                tangent_out: 0,
            },
        ],
    };
    Operation::SetEffectKeyframes {
        clip: ClipId(1),
        effect: EffectId(7),
        name: "percent".to_owned(),
        curve: curve.clone(),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    let effect = &doc.clip(ClipId(1)).unwrap().effects[0];
    assert_eq!(effect.integer_parameter_at("percent", TimeCode(5)), Some(0));
    assert_eq!(effect.keyframes.get("percent"), Some(&curve));

    let at_five = |value| Keyframe {
        at: TimeCode(5),
        value,
        interpolation: KeyframeInterpolation::Linear,
        tangent_in: 0,
        tangent_out: 0,
    };
    let mut fitted = curve.clone();
    fitted
        .fit_motion(
            kinewright_core::ProtectedFrames::default(),
            TimeCode(20),
            doc.clip_duration(doc.clip(ClipId(1)).unwrap()).unwrap(),
        )
        .unwrap();
    for invalid in [
        fitted,
        AutomationCurve {
            motion: None,
            keyframes: vec![at_five(0), at_five(50)],
        },
        AutomationCurve {
            motion: None,
            keyframes: vec![at_five(101)],
        },
        AutomationCurve {
            motion: None,
            keyframes: vec![],
        },
    ] {
        let before = doc.clone();
        assert!(
            Operation::SetEffectKeyframes {
                clip: ClipId(1),
                effect: EffectId(7),
                name: "percent".to_owned(),
                curve: invalid,
            }
            .apply_with_history_oracle(&mut doc)
            .is_err()
        );
        assert_eq!(doc, before);
    }

    Operation::ClearEffectKeyframes {
        clip: ClipId(1),
        effect: EffectId(7),
        name: "percent".to_owned(),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    let effect = &doc.clip(ClipId(1)).unwrap().effects[0];
    assert!(effect.keyframes.is_empty());
    assert_eq!(
        effect.integer_parameter_at("percent", TimeCode(5)),
        Some(25)
    );
}

#[test]
fn cube_lut_requires_a_non_empty_text_path_and_preserves_it() {
    let mut doc = document_with_one_clip();
    let before = doc.clone();
    assert_eq!(
        Operation::AddEffect {
            clip: ClipId(1),
            effect: Effect {
                enabled: true,
                enabled_curve: None,
                id: EffectId(8),
                name: "cube_lut".to_owned(),
                parameters: BTreeMap::from([(
                    "intensity_percent".to_owned(),
                    ParamValue::Integer(80),
                )]),
                keyframes: BTreeMap::new(),
            },
        }
        .apply_with_history_oracle(&mut doc),
        Err(OpError::MissingCubeLutPath)
    );
    assert_eq!(doc, before);

    Operation::AddEffect {
        clip: ClipId(1),
        effect: Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(8),
            name: "cube_lut".to_owned(),
            parameters: BTreeMap::from([
                (
                    "path".to_owned(),
                    ParamValue::Text("looks/ceremony.cube".to_owned()),
                ),
                ("intensity_percent".to_owned(), ParamValue::Integer(80)),
            ]),
            keyframes: BTreeMap::new(),
        },
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(
        doc.clip(ClipId(1)).unwrap().effects[0]
            .parameters
            .get("path"),
        Some(&ParamValue::Text("looks/ceremony.cube".to_owned()))
    );
}

/// One AU2 §2.1 audio node declaring a static `lookahead_milliseconds`.
fn lookahead_effect(id: u64, name: &str, milliseconds: i64) -> Effect {
    Effect {
        enabled: true,
        enabled_curve: None,
        id: EffectId(id),
        name: name.to_owned(),
        parameters: BTreeMap::from([(
            "lookahead_milliseconds".to_owned(),
            ParamValue::Integer(milliseconds),
        )]),
        keyframes: BTreeMap::new(),
    }
}

#[test]
#[allow(clippy::too_many_lines)]
fn audio_buses_validate_routing_effect_domains_and_project_keyframes_atomically() {
    let mut doc = document_with_one_clip();
    let gain = Effect {
        enabled: true,
        enabled_curve: None,
        id: EffectId(1),
        name: "audio_gain".to_owned(),
        parameters: BTreeMap::from([("gain_tenth_db".to_owned(), ParamValue::Integer(-30))]),
        keyframes: BTreeMap::from([(
            "gain_tenth_db".to_owned(),
            AutomationCurve {
                motion: None,
                keyframes: vec![Keyframe {
                    at: TimeCode(20),
                    value: -60,
                    interpolation: KeyframeInterpolation::Linear,
                    tangent_in: 0,
                    tangent_out: 0,
                }],
            },
        )]),
    };
    Operation::UpsertAudioBus {
        bus: AudioBus {
            id: AudioBusId(1),
            name: "Dialogue".to_owned(),
            tracks: vec![TrackId(1)],
            gain_tenth_db: 0,
            effects: vec![gain],
            ducking_sidechain_tracks: Vec::new(),
            gain_curve: None,
        },
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(doc.audio_mix.buses[0].name, "Dialogue");

    let before = doc.clone();
    let invalid_buses = [
        AudioBus {
            id: AudioBusId(2),
            name: "Duplicate route".to_owned(),
            tracks: vec![TrackId(1)],
            gain_tenth_db: 0,
            effects: Vec::new(),
            ducking_sidechain_tracks: Vec::new(),
            gain_curve: None,
        },
        AudioBus {
            id: AudioBusId(1),
            name: "Visual effect".to_owned(),
            tracks: vec![TrackId(1)],
            gain_tenth_db: 0,
            effects: vec![Effect {
                enabled: true,
                enabled_curve: None,
                id: EffectId(1),
                name: "brightness".to_owned(),
                parameters: BTreeMap::new(),
                keyframes: BTreeMap::new(),
            }],
            ducking_sidechain_tracks: Vec::new(),
            gain_curve: None,
        },
        AudioBus {
            id: AudioBusId(1),
            name: "Outside project".to_owned(),
            tracks: vec![TrackId(1)],
            gain_tenth_db: 0,
            effects: vec![Effect {
                enabled: true,
                enabled_curve: None,
                id: EffectId(1),
                name: "audio_gain".to_owned(),
                parameters: BTreeMap::new(),
                keyframes: BTreeMap::from([(
                    "gain_tenth_db".to_owned(),
                    AutomationCurve {
                        motion: None,
                        keyframes: vec![Keyframe {
                            at: doc.duration,
                            value: 0,
                            interpolation: KeyframeInterpolation::Linear,
                            tangent_in: 0,
                            tangent_out: 0,
                        }],
                    },
                )]),
            }],
            ducking_sidechain_tracks: Vec::new(),
            gain_curve: None,
        },
        // AU2 §5.4: the bus fader shares the `audio_gain` domain.
        AudioBus {
            id: AudioBusId(1),
            name: "Loud fader".to_owned(),
            tracks: vec![TrackId(1)],
            gain_tenth_db: 121,
            effects: Vec::new(),
            ducking_sidechain_tracks: Vec::new(),
            gain_curve: None,
        },
        // AU2 §2.3: 10 + 10 + 1 ms is one millisecond past the chain budget.
        AudioBus {
            id: AudioBusId(1),
            name: "Too much lookahead".to_owned(),
            tracks: vec![TrackId(1)],
            gain_tenth_db: 0,
            effects: vec![
                lookahead_effect(1, "audio_compressor", 10),
                lookahead_effect(2, "audio_compressor", 10),
                lookahead_effect(3, "audio_true_peak_limiter", 1),
            ],
            ducking_sidechain_tracks: Vec::new(),
            gain_curve: None,
        },
        // AU2 §2.2 rule 1: `bypass` is a switch, so only `Hold` is legal.
        AudioBus {
            id: AudioBusId(1),
            name: "Interpolated bypass".to_owned(),
            tracks: vec![TrackId(1)],
            gain_tenth_db: 0,
            effects: vec![Effect {
                enabled: true,
                enabled_curve: None,
                id: EffectId(1),
                name: "audio_gain".to_owned(),
                parameters: BTreeMap::new(),
                keyframes: BTreeMap::from([(
                    "bypass".to_owned(),
                    AutomationCurve {
                        motion: None,
                        keyframes: vec![Keyframe {
                            at: TimeCode(20),
                            value: 1,
                            interpolation: KeyframeInterpolation::Linear,
                            tangent_in: 0,
                            tangent_out: 0,
                        }],
                    },
                )]),
            }],
            ducking_sidechain_tracks: Vec::new(),
            gain_curve: None,
        },
        AudioBus {
            id: AudioBusId(1),
            name: "Keyed RMS window".to_owned(),
            tracks: vec![TrackId(1)],
            gain_tenth_db: 0,
            effects: vec![Effect {
                enabled: true,
                enabled_curve: None,
                id: EffectId(1),
                name: "audio_compressor".to_owned(),
                parameters: BTreeMap::new(),
                keyframes: BTreeMap::from([(
                    "rms_window_milliseconds".to_owned(),
                    AutomationCurve {
                        motion: None,
                        keyframes: vec![Keyframe {
                            at: TimeCode(20),
                            value: 40,
                            interpolation: KeyframeInterpolation::Linear,
                            tangent_in: 0,
                            tangent_out: 0,
                        }],
                    },
                )]),
            }],
            ducking_sidechain_tracks: Vec::new(),
            gain_curve: None,
        },
        AudioBus {
            id: AudioBusId(1),
            name: "Keyed lookahead".to_owned(),
            tracks: vec![TrackId(1)],
            gain_tenth_db: 0,
            effects: vec![Effect {
                enabled: true,
                enabled_curve: None,
                id: EffectId(1),
                name: "audio_true_peak_limiter".to_owned(),
                parameters: BTreeMap::new(),
                keyframes: BTreeMap::from([(
                    "lookahead_milliseconds".to_owned(),
                    AutomationCurve {
                        motion: None,
                        keyframes: vec![Keyframe {
                            at: TimeCode(20),
                            value: 3,
                            interpolation: KeyframeInterpolation::Hold,
                            tangent_in: 0,
                            tangent_out: 0,
                        }],
                    },
                )]),
            }],
            ducking_sidechain_tracks: Vec::new(),
            gain_curve: None,
        },
    ];
    for bus in invalid_buses {
        assert!(
            Operation::UpsertAudioBus { bus }
                .apply_with_history_oracle(&mut doc)
                .is_err()
        );
        assert_eq!(doc, before);
    }

    Operation::RemoveAudioBus { bus: AudioBusId(1) }
        .apply_with_history_oracle(&mut doc)
        .unwrap();
    assert!(doc.audio_mix.is_empty());
}

/// AU2 §5.4: the master chain carries the bus rules with master-flavoured
/// errors, and every rejection is atomic.
#[test]
#[allow(clippy::too_many_lines)]
fn the_audio_master_chain_rejects_ducking_duplicate_ids_and_an_over_budget_chain() {
    let mut doc = document_with_one_clip();
    Operation::SetAudioMaster {
        master: AudioMaster {
            gain_tenth_db: -20,
            effects: vec![Effect {
                enabled: true,
                enabled_curve: None,
                id: EffectId(1),
                name: "audio_true_peak_limiter".to_owned(),
                parameters: BTreeMap::from([(
                    "ceiling_tenth_db".to_owned(),
                    ParamValue::Integer(-10),
                )]),
                keyframes: BTreeMap::new(),
            }],
            gain_curve: None,
        },
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(doc.audio_mix.master.gain_tenth_db, -20);

    let before = doc.clone();
    let rejected = [
        (
            AudioMaster {
                gain_tenth_db: -601,
                effects: Vec::new(),
                gain_curve: None,
            },
            OpError::AudioMasterGainOutOfRange {
                gain_tenth_db: -601,
            },
        ),
        (
            AudioMaster {
                gain_tenth_db: 0,
                effects: vec![
                    lookahead_effect(1, "audio_compressor", 10),
                    lookahead_effect(2, "audio_compressor", 10),
                    lookahead_effect(3, "audio_true_peak_limiter", 1),
                ],
                gain_curve: None,
            },
            OpError::AudioMasterLookaheadExceeded { milliseconds: 21 },
        ),
        (
            AudioMaster {
                gain_tenth_db: 0,
                effects: vec![
                    lookahead_effect(7, "audio_compressor", 5),
                    lookahead_effect(7, "audio_true_peak_limiter", 5),
                ],
                gain_curve: None,
            },
            OpError::DuplicateAudioMasterEffect {
                effect: EffectId(7),
            },
        ),
        (
            AudioMaster {
                gain_tenth_db: 0,
                effects: vec![Effect {
                    enabled: true,
                    enabled_curve: None,
                    id: EffectId(1),
                    name: "audio_ducking".to_owned(),
                    parameters: BTreeMap::new(),
                    keyframes: BTreeMap::new(),
                }],
                gain_curve: None,
            },
            OpError::AudioMasterDuckingUnsupported,
        ),
        (
            AudioMaster {
                gain_tenth_db: 0,
                effects: vec![Effect {
                    enabled: true,
                    enabled_curve: None,
                    id: EffectId(1),
                    name: "brightness".to_owned(),
                    parameters: BTreeMap::new(),
                    keyframes: BTreeMap::new(),
                }],
                gain_curve: None,
            },
            OpError::VisualEffectOnAudioMaster {
                effect: "brightness".to_owned(),
            },
        ),
    ];
    for (master, expected) in rejected {
        assert_eq!(
            Operation::SetAudioMaster { master }.apply_with_history_oracle(&mut doc),
            Err(expected)
        );
        assert_eq!(doc, before);
    }

    // A neutral whole-set clears the chain and leaves nothing on the wire.
    Operation::SetAudioMaster {
        master: AudioMaster::default(),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert!(doc.audio_mix.is_empty());
}

/// AU2 §5.1 to §5.4: every Part B document field is additive on the wire, so a
/// pre-AU2 project loads and re-serializes byte-identically.
#[test]
fn current_neutral_audio_mix_omissions_round_trip() {
    let mut doc = document_with_one_clip();
    Operation::UpsertAudioBus {
        bus: AudioBus {
            id: AudioBusId(1),
            name: "Dialogue".to_owned(),
            tracks: vec![TrackId(1)],
            gain_tenth_db: 0,
            effects: vec![Effect {
                enabled: true,
                enabled_curve: None,
                id: EffectId(1),
                name: "audio_gain".to_owned(),
                parameters: BTreeMap::from([(
                    "gain_tenth_db".to_owned(),
                    ParamValue::Integer(-30),
                )]),
                keyframes: BTreeMap::new(),
            }],
            ducking_sidechain_tracks: Vec::new(),
            gain_curve: None,
        },
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    let current_mix = serde_json::to_string(&doc).unwrap();
    // The current writer omits neutral mix settings.
    assert!(!current_mix.contains("\"master\""));
    assert!(!current_mix.contains("\"pan_law\""));
    assert!(!current_mix.contains("\"gain_tenth_db\":0"));

    let loaded: Document = serde_json::from_str(&current_mix).unwrap();
    assert_eq!(loaded.validate(), Ok(()));
    assert_eq!(loaded.audio_mix.buses[0].gain_tenth_db, 0);
    assert!(loaded.audio_mix.master.is_neutral());
    assert_eq!(loaded.audio_mix.pan_law, PanLaw::Balance);
    assert_eq!(serde_json::to_string(&loaded).unwrap(), current_mix);
}

#[test]
fn transition_operations_validate_crossfade_duration_and_are_atomic() {
    let mut doc = document_with_one_clip();
    Operation::AddTransition {
        clip: ClipId(1),
        transition: Transition {
            name: "crossfade".into(),
            duration: TimeCode(12),
        },
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(
        doc.clip(ClipId(1)).unwrap().transition_in,
        Some(Transition {
            name: "crossfade".into(),
            duration: TimeCode(12),
        })
    );

    let before_duplicate = doc.clone();
    assert_eq!(
        Operation::AddTransition {
            clip: ClipId(1),
            transition: Transition {
                name: "crossfade".into(),
                duration: TimeCode(4),
            },
        }
        .apply_with_history_oracle(&mut doc),
        Err(OpError::DuplicateTransition(ClipId(1)))
    );
    assert_eq!(doc, before_duplicate);

    Operation::RemoveTransition { clip: ClipId(1) }
        .apply_with_history_oracle(&mut doc)
        .unwrap();
    assert_eq!(
        Operation::AddTransition {
            clip: ClipId(1),
            transition: Transition {
                name: "crossfade".into(),
                duration: TimeCode(31),
            },
        }
        .apply_with_history_oracle(&mut doc),
        Err(OpError::TransitionTooLong {
            clip: ClipId(1),
            duration: TimeCode(31),
            clip_duration: TimeCode(30),
        })
    );

    let before_invalid = doc.clone();
    assert_eq!(
        Operation::AddTransition {
            clip: ClipId(1),
            transition: Transition {
                name: "unknown".into(),
                duration: TimeCode(4),
            },
        }
        .apply_with_history_oracle(&mut doc),
        Err(OpError::UnknownTransition("unknown".to_owned()))
    );
    assert_eq!(doc, before_invalid);

    assert_eq!(
        Operation::AddTransition {
            clip: ClipId(1),
            transition: Transition {
                name: "fade_from_black".into(),
                duration: TimeCode::ZERO,
            },
        }
        .apply_with_history_oracle(&mut doc),
        Err(OpError::InvalidTransitionDuration {
            clip: ClipId(1),
            duration: TimeCode::ZERO,
        })
    );
    assert_eq!(doc, before_invalid);
}

#[test]
fn transition_descriptors_validate_all_registered_names_and_document_loads() {
    // MO2 R4: the M20 three plus 12 push/slide/wipe rows (extended, not
    // forked).
    assert_eq!(TRANSITION_DESCRIPTORS.len(), 15);
    assert!(transition_descriptor("crossfade").is_some());
    assert!(transition_descriptor("fade_from_black").is_some());
    assert!(transition_descriptor("fade_from_white").is_some());
    assert!(transition_descriptor("dip_to_black").is_none());
    for kind in ["push", "slide", "wipe"] {
        for direction in ["left", "right", "up", "down"] {
            assert!(transition_descriptor(&format!("{kind}_{direction}")).is_some());
        }
    }

    for name in TRANSITION_DESCRIPTORS
        .iter()
        .map(|descriptor| descriptor.name)
        .filter(|name| *name != "crossfade")
    {
        let mut document = document_with_one_clip();
        Operation::AddTransition {
            clip: ClipId(1),
            transition: Transition {
                name: name.into(),
                duration: TimeCode(12),
            },
        }
        .apply_with_history_oracle(&mut document)
        .unwrap();

        let encoded = serde_json::to_string(&document).unwrap();
        let loaded: Document = serde_json::from_str(&encoded).unwrap();
        loaded.validate().unwrap();
        assert_eq!(
            loaded
                .clip(ClipId(1))
                .unwrap()
                .transition_in
                .as_ref()
                .unwrap()
                .name
                .as_ref(),
            name
        );
    }
}

/// AU4 §7 item A1: the two variants' wire shape.
#[test]
fn the_two_automation_operations_require_their_curve_field_on_the_wire() {
    let omitted = serde_json::json!({ "SetClipGainEnvelope": { "clip": 1 } });
    let error = serde_json::from_value::<Operation>(omitted).unwrap_err();
    assert!(
        error.to_string().contains("missing field `curve`"),
        "an omitted curve must be an error, got {error}"
    );
    let omitted = serde_json::json!({
        "SetTrackAutomation": { "track": 1, "parameter": "gain_tenth_db" }
    });
    let error = serde_json::from_value::<Operation>(omitted).unwrap_err();
    assert!(error.to_string().contains("missing field `curve`"));

    // `"curve": null` clears.
    assert_eq!(
        serde_json::from_value::<Operation>(serde_json::json!({
            "SetClipGainEnvelope": { "clip": 1, "curve": null }
        }))
        .unwrap(),
        Operation::SetClipGainEnvelope {
            clip: ClipId(1),
            curve: None,
        }
    );
    assert_eq!(
        serde_json::from_value::<Operation>(serde_json::json!({
            "SetTrackAutomation": { "track": 1, "parameter": "pan_percent", "curve": null }
        }))
        .unwrap(),
        Operation::SetTrackAutomation {
            track: TrackId(1),
            parameter: "pan_percent".to_owned(),
            curve: None,
        }
    );

    let schema = serde_json::to_value(schemars::schema_for!(Operation)).unwrap();
    let variants = schema["oneOf"].as_array().expect("a oneOf of variants");
    let variant = |name: &str| -> &serde_json::Value {
        variants
            .iter()
            .find(|variant| variant["properties"].get(name).is_some())
            .unwrap_or_else(|| panic!("{name} is a variant"))
            .get("properties")
            .and_then(|properties| properties.get(name))
            .expect("the variant's payload")
    };
    for name in ["SetClipGainEnvelope", "SetTrackAutomation"] {
        let required = variant(name)["required"]
            .as_array()
            .unwrap_or_else(|| panic!("{name} publishes a required list"));
        assert!(
            required.iter().any(|entry| entry == "curve"),
            "{name} must publish curve as required, got {required:?}"
        );
    }
    assert_eq!(
        variant("SetTrackAutomation")["properties"]["parameter"]["enum"],
        serde_json::json!(["gain_tenth_db", "pan_percent"])
    );
    assert_eq!(
        kinewright_core::TRACK_AUTOMATION_PARAMETERS.to_vec(),
        variant("SetTrackAutomation")["properties"]["parameter"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap())
            .collect::<Vec<_>>(),
        "the constant and the published enum cannot drift"
    );
}

/// AU4 §7 item A4.
#[test]
#[allow(clippy::too_many_lines)]
fn clip_gain_envelope_validates_bounds_titles_and_freezes_atomically() {
    let curve = |points: &[(i64, i64)]| AutomationCurve {
        motion: None,
        keyframes: points
            .iter()
            .map(|(at, value)| Keyframe {
                at: TimeCode(*at),
                value: *value,
                interpolation: KeyframeInterpolation::Linear,
                tangent_in: 0,
                tangent_out: 0,
            })
            .collect(),
    };
    let mut document = document_with_one_clip();
    let clip_duration = document
        .clip_duration(document.clip(ClipId(1)).unwrap())
        .unwrap();

    // Accepted at both ends of the inclusive range.
    let accepted = curve(&[(0, -600), (10, 120)]);
    Operation::SetClipGainEnvelope {
        clip: ClipId(1),
        curve: Some(accepted.clone()),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    assert_eq!(
        document
            .clip(ClipId(1))
            .unwrap()
            .audio_gain_curve
            .as_deref(),
        Some(&accepted)
    );

    let before = document.clone();
    Operation::SetClipGainEnvelope {
        clip: ClipId(1),
        curve: Some(accepted.clone()),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    assert_eq!(document, before);
    assert_eq!(
        serde_json::to_string(&document).unwrap(),
        serde_json::to_string(&before).unwrap()
    );

    // Every rejection leaves the document equal to `before`.
    let rejections: Vec<(AutomationCurve, OpError)> = vec![
        (
            AutomationCurve {
                motion: None,
                keyframes: Vec::new(),
            },
            OpError::InvalidClipGainEnvelope {
                clip: ClipId(1),
                reason: "automation curve must contain at least one keyframe".to_owned(),
            },
        ),
        (
            curve(&[(-1, 0)]),
            OpError::InvalidClipGainEnvelope {
                clip: ClipId(1),
                reason: "automation keyframe positions must be non-negative".to_owned(),
            },
        ),
        (
            curve(&[(10, 0), (5, 0)]),
            OpError::InvalidClipGainEnvelope {
                clip: ClipId(1),
                reason: "automation keyframes must be strictly ordered by frame".to_owned(),
            },
        ),
        (
            curve(&[(0, -601)]),
            OpError::ClipGainEnvelopeOutOfRange {
                clip: ClipId(1),
                value: -601,
            },
        ),
        (
            curve(&[(0, 121)]),
            OpError::ClipGainEnvelopeOutOfRange {
                clip: ClipId(1),
                value: 121,
            },
        ),
        (
            curve(&[(0, 0), (clip_duration.0, 0)]),
            OpError::ClipGainEnvelopeKeyframeOutsideClip {
                clip: ClipId(1),
                at: clip_duration,
                duration: clip_duration,
            },
        ),
    ];
    for (rejected, expected) in rejections {
        let before = document.clone();
        assert_eq!(
            Operation::SetClipGainEnvelope {
                clip: ClipId(1),
                curve: Some(rejected),
            }
            .apply_with_history_oracle(&mut document),
            Err(expected)
        );
        assert_eq!(document, before, "a rejection must not mutate");
    }

    // `None` clears.
    Operation::SetClipGainEnvelope {
        clip: ClipId(1),
        curve: None,
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    assert!(document.clip(ClipId(1)).unwrap().audio_gain_curve.is_none());

    let mut titled = document_with_one_clip();
    Operation::AddTitle {
        track: TrackId(1),
        at: TimeCode(200),
        duration: TimeCode(30),
        title: Title::default(),
    }
    .apply_with_history_oracle(&mut titled)
    .unwrap();
    let title_clip = titled
        .tracks
        .iter()
        .flat_map(|track| &track.clips)
        .find(|clip| matches!(clip.content, ClipContent::Title(_)))
        .unwrap()
        .id;
    assert_eq!(
        Operation::SetClipGainEnvelope {
            clip: title_clip,
            curve: Some(curve(&[(0, -100)])),
        }
        .apply_with_history_oracle(&mut titled),
        Err(OpError::TitleClipHasNoAudio(title_clip))
    );
    let mut hand_edited = titled.clone();
    for clip in hand_edited
        .tracks
        .iter_mut()
        .flat_map(|track| &mut track.clips)
        .filter(|clip| clip.id == title_clip)
    {
        clip.audio_gain_curve = Some(Box::new(curve(&[(0, -100)])));
    }
    assert_eq!(
        hand_edited.validate(),
        Err(OpError::TitleClipHasNoAudio(title_clip))
    );

    let mut frozen = document_with_one_clip();
    Operation::AddFreezeFrame {
        track: TrackId(1),
        at: TimeCode(200),
        duration: TimeCode(30),
        asset: AssetId(1),
        source_frame: TimeCode(5),
    }
    .apply_with_history_oracle(&mut frozen)
    .unwrap();
    let freeze_clip = frozen
        .tracks
        .iter()
        .flat_map(|track| &track.clips)
        .find(|clip| matches!(clip.content, ClipContent::Freeze(_)))
        .unwrap()
        .id;
    assert_eq!(
        Operation::SetClipGainEnvelope {
            clip: freeze_clip,
            curve: Some(curve(&[(0, -100)])),
        }
        .apply_with_history_oracle(&mut frozen),
        Err(OpError::FreezeClipHasNoAudio(freeze_clip))
    );
}

/// AU4 §7 item A5.
#[test]
#[allow(clippy::too_many_lines)]
fn track_automation_validates_its_vocabulary_ranges_and_project_bound_atomically() {
    let curve = |points: &[(i64, i64)]| AutomationCurve {
        motion: None,
        keyframes: points
            .iter()
            .map(|(at, value)| Keyframe {
                at: TimeCode(*at),
                value: *value,
                interpolation: KeyframeInterpolation::Linear,
                tangent_in: 0,
                tangent_out: 0,
            })
            .collect(),
    };
    let mut document = document_with_one_clip();
    let duration = document.duration;

    Operation::SetTrackAutomation {
        track: TrackId(1),
        parameter: "gain_tenth_db".to_owned(),
        curve: Some(curve(&[(0, -600), (10, 120)])),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    Operation::SetTrackAutomation {
        track: TrackId(1),
        parameter: "pan_percent".to_owned(),
        curve: Some(curve(&[(0, -100), (10, 100)])),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();

    let rejections: Vec<(&str, AutomationCurve, OpError)> = vec![
        (
            "gain_tenth_db",
            AutomationCurve {
                motion: None,
                keyframes: Vec::new(),
            },
            OpError::InvalidTrackAutomation {
                track: TrackId(1),
                parameter: "gain_tenth_db".to_owned(),
                reason: "automation curve must contain at least one keyframe".to_owned(),
            },
        ),
        (
            "gain_tenth_db",
            curve(&[(0, -601)]),
            OpError::TrackAutomationOutOfRange {
                track: TrackId(1),
                parameter: "gain_tenth_db".to_owned(),
                value: -601,
            },
        ),
        (
            "pan_percent",
            curve(&[(0, 101)]),
            OpError::TrackAutomationOutOfRange {
                track: TrackId(1),
                parameter: "pan_percent".to_owned(),
                value: 101,
            },
        ),
        (
            "gain_tenth_db",
            curve(&[(0, 0), (duration.0, 0)]),
            OpError::TrackAutomationKeyframeOutsideProject {
                track: TrackId(1),
                parameter: "gain_tenth_db".to_owned(),
                at: duration,
                duration,
            },
        ),
    ];
    for (parameter, rejected, expected) in rejections {
        let before = document.clone();
        assert_eq!(
            Operation::SetTrackAutomation {
                track: TrackId(1),
                parameter: parameter.to_owned(),
                curve: Some(rejected),
            }
            .apply_with_history_oracle(&mut document),
            Err(expected)
        );
        assert_eq!(document, before, "a rejection must not mutate");
    }

    assert_eq!(
        Operation::SetTrackAutomation {
            track: TrackId(1),
            parameter: "pan".to_owned(),
            curve: Some(AutomationCurve {
                motion: None,
                keyframes: Vec::new(),
            }),
        }
        .apply_with_history_oracle(&mut document),
        Err(OpError::UnknownTrackAutomationParameter {
            parameter: "pan".to_owned(),
        })
    );
    assert_eq!(
        Operation::SetTrackAutomation {
            track: TrackId(9),
            parameter: "gain_tenth_db".to_owned(),
            curve: None,
        }
        .apply_with_history_oracle(&mut document),
        Err(OpError::MissingTrack(TrackId(9)))
    );
}

#[test]
fn clip_audio_operation_validates_bounds_fades_and_titles_atomically() {
    let mut document = document_with_one_clip();
    for gain_tenth_db in [-600, 120] {
        Operation::SetClipAudio {
            clip: ClipId(1),
            gain_tenth_db,
            fade_in_frames: TimeCode(10),
            fade_out_frames: TimeCode(20),
        }
        .apply_with_history_oracle(&mut document)
        .unwrap();
        assert_eq!(
            document.clip(ClipId(1)).unwrap().audio_gain_tenth_db,
            gain_tenth_db
        );
    }

    for gain_tenth_db in [-601, 121] {
        let before = document.clone();
        assert_eq!(
            Operation::SetClipAudio {
                clip: ClipId(1),
                gain_tenth_db,
                fade_in_frames: TimeCode::ZERO,
                fade_out_frames: TimeCode::ZERO,
            }
            .apply_with_history_oracle(&mut document),
            Err(OpError::AudioGainOutOfRange {
                clip: ClipId(1),
                gain_tenth_db,
            })
        );
        assert_eq!(document, before);
    }

    for (fade_in_frames, fade_out_frames, expected) in [
        (
            TimeCode(-1),
            TimeCode::ZERO,
            OpError::NegativeAudioFade {
                clip: ClipId(1),
                name: "fade-in",
                frames: TimeCode(-1),
            },
        ),
        (
            TimeCode::ZERO,
            TimeCode(-1),
            OpError::NegativeAudioFade {
                clip: ClipId(1),
                name: "fade-out",
                frames: TimeCode(-1),
            },
        ),
        (
            TimeCode(15),
            TimeCode(16),
            OpError::AudioFadesTooLong {
                clip: ClipId(1),
                fade_in_frames: TimeCode(15),
                fade_out_frames: TimeCode(16),
                fade_total: TimeCode(31),
                clip_duration: TimeCode(30),
            },
        ),
    ] {
        let before = document.clone();
        assert_eq!(
            Operation::SetClipAudio {
                clip: ClipId(1),
                gain_tenth_db: 0,
                fade_in_frames,
                fade_out_frames,
            }
            .apply_with_history_oracle(&mut document),
            Err(expected)
        );
        assert_eq!(document, before);
    }

    let mut titles = empty_timeline(Rational::new(30, 1).unwrap());
    Operation::AddTitle {
        track: TrackId(1),
        at: TimeCode::ZERO,
        duration: TimeCode(30),
        title: Title::default(),
    }
    .apply_with_history_oracle(&mut titles)
    .unwrap();
    assert_eq!(
        Operation::SetClipAudio {
            clip: ClipId(1),
            gain_tenth_db: 0,
            fade_in_frames: TimeCode::ZERO,
            fade_out_frames: TimeCode::ZERO,
        }
        .apply_with_history_oracle(&mut titles),
        Err(OpError::TitleClipHasNoAudio(ClipId(1)))
    );
}

#[test]
fn hand_edited_clip_audio_values_are_rejected_during_document_validation() {
    let valid = document_with_one_clip();
    for (gain, fade_in, fade_out, expected) in [
        (
            121,
            TimeCode::ZERO,
            TimeCode::ZERO,
            OpError::AudioGainOutOfRange {
                clip: ClipId(1),
                gain_tenth_db: 121,
            },
        ),
        (
            0,
            TimeCode(-1),
            TimeCode::ZERO,
            OpError::NegativeAudioFade {
                clip: ClipId(1),
                name: "fade-in",
                frames: TimeCode(-1),
            },
        ),
        (
            0,
            TimeCode(20),
            TimeCode(11),
            OpError::AudioFadesTooLong {
                clip: ClipId(1),
                fade_in_frames: TimeCode(20),
                fade_out_frames: TimeCode(11),
                fade_total: TimeCode(31),
                clip_duration: TimeCode(30),
            },
        ),
    ] {
        let mut value = serde_json::to_value(&valid).unwrap();
        let clip = &mut value["tracks"][0]["clips"][0];
        clip["audio_gain_tenth_db"] = serde_json::json!(gain);
        clip["audio_fade_in_frames"] = serde_json::json!(fade_in.0);
        clip["audio_fade_out_frames"] = serde_json::json!(fade_out.0);
        let loaded: Document = serde_json::from_value(value).unwrap();
        assert_eq!(loaded.validate(), Err(expected));
    }
}

#[test]
fn clip_audio_uses_exact_snapshot_undo() {
    let initial = document_with_one_clip();
    let core = super::spawn_actor(initial.clone()).unwrap();
    let Event::DocumentChanged { doc, .. } = core
        .request(Command::Do(Operation::SetClipAudio {
            clip: ClipId(1),
            gain_tenth_db: -60,
            fade_in_frames: TimeCode(6),
            fade_out_frames: TimeCode(9),
        }))
        .unwrap()
    else {
        panic!("clip audio operation should be accepted");
    };
    assert_eq!(doc.clip(ClipId(1)).unwrap().audio_gain_tenth_db, -60);

    let Event::DocumentChanged { doc, .. } = core.request(Command::Undo).unwrap() else {
        panic!("clip audio operation should be undoable");
    };
    assert_eq!(&*doc, &initial);
}

#[test]
fn add_and_remove_track_are_validated_and_atomic() {
    let mut doc = Document::default();
    let video = Track {
        id: TrackId(1),
        kind: TrackKind::Video,
        name: None,
        sync_lock: true,
        clips: Vec::new(),
    };
    Operation::AddTrack {
        track: video.clone(),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(doc.tracks, vec![video.clone()]);

    let before_duplicate = doc.clone();
    assert_eq!(
        Operation::AddTrack {
            track: video.clone(),
        }
        .apply_with_history_oracle(&mut doc),
        Err(OpError::DuplicateTrack(TrackId(1)))
    );
    assert_eq!(doc, before_duplicate);

    let non_empty = Track {
        id: TrackId(2),
        kind: TrackKind::Video,
        name: None,
        sync_lock: true,
        clips: vec![Clip {
            enabled: true,
            enabled_curve: None,
            id: ClipId(99),
            asset: AssetId(99),
            source_range: TimeCode(0)..TimeCode(1),
            content: ClipContent::Media,
            timeline_start: TimeCode::ZERO,
            effects: Vec::new(),
            transition_in: None,
            link: None,
            picture_only: false,
            audio_gain_tenth_db: 0,
            audio_fade_in_frames: TimeCode::ZERO,
            audio_fade_out_frames: TimeCode::ZERO,
            speed_percent: 100,
            audio_gain_curve: None,
            blend_mode: kinewright_core::BlendMode::Normal,
            track_matte: None,
            parent: None,
            time_remap: None,
        }],
    };
    assert_eq!(
        Operation::AddTrack { track: non_empty }.apply_with_history_oracle(&mut doc),
        Err(OpError::NewTrackNotEmpty(TrackId(2)))
    );

    Operation::RemoveTrack { track: TrackId(1) }
        .apply_with_history_oracle(&mut doc)
        .unwrap();
    assert!(doc.tracks.is_empty());
    assert_eq!(
        Operation::RemoveTrack {
            track: TrackId(404)
        }
        .apply_with_history_oracle(&mut doc),
        Err(OpError::MissingTrack(TrackId(404)))
    );
}

#[test]
fn remove_track_cascades_clips_and_recomputes_duration() {
    let mut doc = document_with_one_clip();
    Operation::RemoveTrack { track: TrackId(1) }
        .apply_with_history_oracle(&mut doc)
        .unwrap();
    assert!(doc.tracks.is_empty());
    assert_eq!(doc.duration, TimeCode::ZERO);
    assert_eq!(doc.media_pool.len(), 1);
}

#[test]
fn left_edge_trim_moves_the_timeline_start_as_one_atomic_edit() {
    let mut doc = document_with_one_clip();
    Operation::TrimClip {
        clip: ClipId(1),
        new_source: TimeCode(5)..TimeCode(30),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();

    assert_eq!(doc.tracks[0].clips[0].timeline_start, TimeCode(15));
    assert_eq!(
        doc.tracks[0].clips[0].source_range,
        TimeCode(5)..TimeCode(30)
    );
    assert_eq!(doc.duration, TimeCode(40));
}

#[test]
fn project_json_round_trip_preserves_exact_document_equality() {
    let doc = document_with_one_clip();
    let json = serde_json::to_string_pretty(&doc).unwrap();
    let loaded: Document = serde_json::from_str(&json).unwrap();
    loaded.validate().unwrap();
    assert_eq!(loaded, doc);
}

#[test]
fn track_sync_lock_uses_snapshot_undo_and_redo() {
    let core = super::spawn_actor(empty_timeline(Rational::new(30, 1).unwrap())).unwrap();
    let Event::DocumentChanged { doc, .. } = core
        .request(Command::Do(Operation::SetTrackSyncLock {
            track: TrackId(1),
            locked: false,
        }))
        .unwrap()
    else {
        panic!("sync-lock operation should be accepted");
    };
    assert!(!doc.tracks[0].sync_lock);

    let Event::DocumentChanged { doc, .. } = core.request(Command::Undo).unwrap() else {
        panic!("sync-lock operation should be undoable");
    };
    assert!(doc.tracks[0].sync_lock);

    let Event::DocumentChanged { doc, .. } = core.request(Command::Redo).unwrap() else {
        panic!("sync-lock operation should be redoable");
    };
    assert!(!doc.tracks[0].sync_lock);
}

#[test]
fn ripple_marker_shifts_restore_exact_positions_on_snapshot_undo() {
    let mut initial = document_with_three_clips();
    for (id, position) in [(1, 40), (2, 70)] {
        Operation::AddMarker {
            marker: Marker {
                id: MarkerId(id),
                position: TimeCode(position),
                label: format!("Marker {id}"),
                color_token: 0,
            },
        }
        .apply_with_history_oracle(&mut initial)
        .unwrap();
    }
    let core = super::spawn_actor(initial.clone()).unwrap();

    let Event::DocumentChanged { doc, .. } = core
        .request(Command::Do(Operation::RippleDeleteClip { clip: ClipId(2) }))
        .unwrap()
    else {
        panic!("ripple delete should be accepted");
    };
    assert_eq!(doc.marker(MarkerId(1)).unwrap().position, TimeCode(20));
    assert_eq!(doc.marker(MarkerId(2)).unwrap().position, TimeCode(50));
    let Event::DocumentChanged { doc, .. } = core.request(Command::Undo).unwrap() else {
        panic!("ripple delete should be undoable");
    };
    assert_eq!(&*doc, &initial);

    let Event::DocumentChanged { doc, .. } = core
        .request(Command::Do(Operation::RippleInsertGap {
            track: TrackId(1),
            at: TimeCode(40),
            duration: TimeCode(5),
        }))
        .unwrap()
    else {
        panic!("ripple insert should be accepted");
    };
    assert_eq!(doc.marker(MarkerId(1)).unwrap().position, TimeCode(45));
    assert_eq!(doc.marker(MarkerId(2)).unwrap().position, TimeCode(75));
    let Event::DocumentChanged { doc, .. } = core.request(Command::Undo).unwrap() else {
        panic!("ripple insert should be undoable");
    };
    assert_eq!(&*doc, &initial);
}

#[test]
fn public_actor_builds_undoes_redoes_saves_and_reopens_a_rough_cut() {
    let core = super::spawn_actor(Document::default()).unwrap();
    let events = core.subscribe().unwrap();
    let _initial = events
        .recv_timeout(Duration::from_secs(1))
        .unwrap()
        .unwrap();
    let fps = Rational::new(30, 1).unwrap();
    let operations = [
        Operation::AddTrack {
            track: Track {
                id: TrackId(1),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: Vec::new(),
            },
        },
        Operation::AddAsset {
            asset: asset(1, fps, 120),
        },
        Operation::AddAsset {
            asset: asset(2, fps, 120),
        },
        Operation::AddClip {
            track: TrackId(1),
            asset: AssetId(1),
            at: TimeCode(0),
            source: TimeCode(0)..TimeCode(120),
        },
        Operation::AddClip {
            track: TrackId(1),
            asset: AssetId(2),
            at: TimeCode(120),
            source: TimeCode(0)..TimeCode(120),
        },
        Operation::SplitClip {
            clip: ClipId(1),
            at: TimeCode(30),
        },
        Operation::TrimClip {
            clip: ClipId(1),
            new_source: TimeCode(5)..TimeCode(30),
        },
        Operation::MoveClip {
            clip: ClipId(2),
            to_track: TrackId(1),
            to: TimeCode(130),
        },
        Operation::DeleteClip { clip: ClipId(3) },
    ];

    let mut latest = None;
    for operation in operations {
        core.send(Command::Do(operation)).unwrap();
        let Event::DocumentChanged { doc, .. } = events
            .recv_timeout(Duration::from_secs(1))
            .unwrap()
            .unwrap()
        else {
            panic!("expected accepted edit");
        };
        latest = Some(doc);
    }
    core.send(Command::Undo).unwrap();
    let Event::DocumentChanged { doc: restored, .. } = events
        .recv_timeout(Duration::from_secs(1))
        .unwrap()
        .unwrap()
    else {
        panic!("expected undo snapshot");
    };
    assert!(restored.clip(ClipId(3)).is_some());
    core.send(Command::Redo).unwrap();
    let Event::DocumentChanged { doc: redone, .. } = events
        .recv_timeout(Duration::from_secs(1))
        .unwrap()
        .unwrap()
    else {
        panic!("expected redo snapshot");
    };
    assert_eq!(redone, latest.unwrap());
    redone.validate().unwrap();

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!("kinewright-m2-{nonce}.kinewright"));
    fs::write(&path, serde_json::to_string_pretty(&*redone).unwrap()).unwrap();
    let reopened: Document = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    let _ = fs::remove_file(path);
    reopened.validate().unwrap();
    assert_eq!(reopened, *redone);
}

#[test]
fn missing_asset_is_rejected_atomically() {
    let fps = Rational::new(30, 1).unwrap();
    let mut doc = empty_timeline(fps);
    let before = doc.clone();
    let error = Operation::AddClip {
        track: TrackId(1),
        asset: AssetId(404),
        at: TimeCode(0),
        source: TimeCode(0)..TimeCode(10),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap_err();

    assert_eq!(error, OpError::MissingAsset(AssetId(404)));
    assert_eq!(doc, before);
}

#[test]
fn overlapping_clip_is_rejected_atomically() {
    let mut doc = document_with_one_clip();
    let before = doc.clone();
    let error = Operation::AddClip {
        track: TrackId(1),
        asset: AssetId(1),
        at: TimeCode(20),
        source: TimeCode(0)..TimeCode(30),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap_err();

    assert!(matches!(error, OpError::ClipOverlap { .. }));
    assert_eq!(doc, before);
}

#[test]
fn unsorted_input_document_is_rejected() {
    let fps = Rational::new(30, 1).unwrap();
    let media = asset(1, fps, 300);
    let later = Clip {
        enabled: true,
        enabled_curve: None,
        id: ClipId(1),
        asset: AssetId(1),
        source_range: TimeCode(0)..TimeCode(10),
        content: ClipContent::Media,
        timeline_start: TimeCode(20),
        effects: Vec::new(),
        transition_in: None,
        link: None,
        picture_only: false,
        audio_gain_tenth_db: 0,
        audio_fade_in_frames: TimeCode::ZERO,
        audio_fade_out_frames: TimeCode::ZERO,
        speed_percent: 100,
        audio_gain_curve: None,
        blend_mode: kinewright_core::BlendMode::Normal,
        track_matte: None,
        parent: None,
        time_remap: None,
    };
    let earlier = Clip {
        enabled: true,
        enabled_curve: None,
        id: ClipId(2),
        timeline_start: TimeCode(0),
        ..later.clone()
    };
    let doc = Document {
        investigator: None,
        imported_from: Vec::new(),
        motion_tracks: std::collections::BTreeMap::new(),
        composites: Vec::new(),
        opened: None,
        catalog: kinewright_core::MediaCatalog::default(),
        audio_mix: kinewright_core::AudioMix::default(),
        tracks: vec![Track {
            id: TrackId(1),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![later, earlier],
        }],
        media_pool: vec![media],
        markers: Vec::new(),
        color_context: ColorContext::default(),
        lut_assets: Vec::new(),
        model_assets: Vec::new(),
        blender_scenes: Vec::new(),
        fps,
        resolution: (1_920, 1_080),
        duration: TimeCode(30),
    };

    assert!(matches!(doc.validate(), Err(OpError::ClipsUnsorted { .. })));
}

#[test]
fn out_of_bounds_trim_is_rejected_atomically() {
    let mut doc = document_with_one_clip();
    let before = doc.clone();
    let error = Operation::TrimClip {
        clip: ClipId(1),
        new_source: TimeCode(0)..TimeCode(301),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap_err();

    assert!(matches!(error, OpError::SourceOutOfBounds { .. }));
    assert_eq!(doc, before);
}

#[test]
fn slip_preserves_the_timeline_slot_and_moves_equal_source_handles() {
    let mut doc = document_with_butt_joined_clips();
    let before_duration = doc.duration;

    Operation::SlipClip {
        clip: ClipId(2),
        new_source_in: TimeCode(170),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();

    let clip = doc.clip(ClipId(2)).unwrap();
    assert_eq!(clip.timeline_start, TimeCode(50));
    assert_eq!(clip.source_range, TimeCode(170)..TimeCode(200));
    assert_eq!(doc.duration, before_duration);
}

#[test]
fn roll_moves_only_the_shared_boundary_and_preserves_outer_duration() {
    let mut doc = document_with_butt_joined_clips();

    Operation::RollEdit {
        left_clip: ClipId(1),
        right_clip: ClipId(2),
        to: TimeCode(60),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();

    let left = doc.clip(ClipId(1)).unwrap();
    let right = doc.clip(ClipId(2)).unwrap();
    assert_eq!(left.source_range, TimeCode(50)..TimeCode(110));
    assert_eq!(right.source_range, TimeCode(160)..TimeCode(180));
    assert_eq!(right.timeline_start, TimeCode(60));
    assert_eq!(doc.duration, TimeCode(130));
}

#[test]
fn slide_keeps_middle_source_and_sequence_outer_boundaries_fixed() {
    let mut doc = document_with_butt_joined_clips();
    let middle_source = doc.clip(ClipId(2)).unwrap().source_range.clone();

    Operation::SlideClip {
        clip: ClipId(2),
        to: TimeCode(60),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();

    assert_eq!(doc.clip(ClipId(1)).unwrap().source_range.end, TimeCode(110));
    let middle = doc.clip(ClipId(2)).unwrap();
    assert_eq!(middle.timeline_start, TimeCode(60));
    assert_eq!(middle.source_range, middle_source);
    let right = doc.clip(ClipId(3)).unwrap();
    assert_eq!(right.timeline_start, TimeCode(90));
    assert_eq!(right.source_range.start, TimeCode(230));
    assert_eq!(doc.duration, TimeCode(130));
}

#[test]
fn replace_and_fit_to_fill_preserve_the_clip_slot() {
    let mut replaced = document_with_butt_joined_clips();
    Operation::ReplaceClip {
        clip: ClipId(2),
        asset: AssetId(1),
        source: TimeCode(300)..TimeCode(330),
    }
    .apply_with_history_oracle(&mut replaced)
    .unwrap();
    let clip = replaced.clip(ClipId(2)).unwrap();
    assert_eq!(clip.timeline_start, TimeCode(50));
    assert_eq!(clip.source_range, TimeCode(300)..TimeCode(330));
    assert_eq!(clip.speed_percent, 100);

    let mut fitted = document_with_butt_joined_clips();
    Operation::FitToFill {
        clip: ClipId(2),
        asset: AssetId(1),
        source: TimeCode(300)..TimeCode(360),
    }
    .apply_with_history_oracle(&mut fitted)
    .unwrap();
    let clip = fitted.clip(ClipId(2)).unwrap();
    assert_eq!(clip.timeline_start, TimeCode(50));
    assert_eq!(fitted.clip_duration(clip).unwrap(), TimeCode(30));
    assert_eq!(clip.speed_percent, 200);
    assert_eq!(fitted.duration, TimeCode(130));
}

#[test]
fn three_point_insert_and_overwrite_derive_the_unmarked_boundary() {
    let original = document_with_butt_joined_clips();
    let mut inserted = original.clone();
    Operation::ThreePointEdit {
        track: TrackId(1),
        asset: AssetId(1),
        source_in: Some(TimeCode(300)),
        source_out: Some(TimeCode(330)),
        timeline_in: Some(TimeCode(50)),
        timeline_out: None,
        mode: ThreePointMode::Insert,
    }
    .apply_with_history_oracle(&mut inserted)
    .unwrap();
    assert_eq!(
        inserted.clip(ClipId(4)).unwrap().timeline_start,
        TimeCode(50)
    );
    assert_eq!(
        inserted.clip(ClipId(2)).unwrap().timeline_start,
        TimeCode(80)
    );
    assert_eq!(inserted.duration, TimeCode(160));

    let mut overwritten = original;
    Operation::ThreePointEdit {
        track: TrackId(1),
        asset: AssetId(1),
        source_in: Some(TimeCode(300)),
        source_out: None,
        timeline_in: Some(TimeCode(50)),
        timeline_out: Some(TimeCode(80)),
        mode: ThreePointMode::Overwrite,
    }
    .apply_with_history_oracle(&mut overwritten)
    .unwrap();
    assert!(overwritten.clip(ClipId(2)).is_none());
    let replacement = overwritten.clip(ClipId(4)).unwrap();
    assert_eq!(replacement.timeline_start, TimeCode(50));
    assert_eq!(replacement.source_range, TimeCode(300)..TimeCode(330));
    assert_eq!(overwritten.duration, TimeCode(130));
}

#[test]
fn three_point_insert_splits_a_target_clip_at_the_record_point() {
    let mut doc = document_with_butt_joined_clips();

    Operation::ThreePointEdit {
        track: TrackId(1),
        asset: AssetId(1),
        source_in: Some(TimeCode(300)),
        source_out: Some(TimeCode(310)),
        timeline_in: Some(TimeCode(25)),
        timeline_out: None,
        mode: ThreePointMode::Insert,
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();

    let inserted = doc
        .tracks
        .iter()
        .flat_map(|track| &track.clips)
        .find(|clip| clip.source_range == (TimeCode(300)..TimeCode(310)))
        .unwrap();
    assert_eq!(inserted.timeline_start, TimeCode(25));
    let right_half = doc
        .tracks
        .iter()
        .flat_map(|track| &track.clips)
        .find(|clip| clip.source_range.start == TimeCode(75))
        .unwrap();
    assert_eq!(right_half.timeline_start, TimeCode(35));
    assert_eq!(doc.duration, TimeCode(140));
}

#[test]
fn three_point_insert_splits_every_sync_locked_straddler_before_ripple() {
    let fps = Rational::new(30, 1).unwrap();
    let mut doc = empty_timeline(fps);
    Operation::AddTrack {
        track: Track {
            id: TrackId(2),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: Vec::new(),
        },
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    Operation::AddAsset {
        asset: asset(1, fps, 300),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    for track in [TrackId(1), TrackId(2)] {
        Operation::AddClip {
            track,
            asset: AssetId(1),
            at: TimeCode::ZERO,
            source: TimeCode::ZERO..TimeCode(100),
        }
        .apply_with_history_oracle(&mut doc)
        .unwrap();
    }

    Operation::ThreePointEdit {
        track: TrackId(1),
        asset: AssetId(1),
        source_in: Some(TimeCode(200)),
        source_out: Some(TimeCode(210)),
        timeline_in: Some(TimeCode(50)),
        timeline_out: None,
        mode: ThreePointMode::Insert,
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();

    assert_eq!(doc.tracks[0].clips.len(), 3);
    assert_eq!(doc.tracks[1].clips.len(), 2);
    assert_eq!(doc.tracks[0].clips[2].timeline_start, TimeCode(60));
    assert_eq!(doc.tracks[1].clips[1].timeline_start, TimeCode(60));
    assert_eq!(doc.duration, TimeCode(110));
}

#[test]
fn patched_three_point_matches_legacy_resolution_for_every_three_mark_combination() {
    let fps = Rational::new(30, 1).unwrap();
    let mut base = empty_timeline(fps);
    Operation::AddAsset {
        asset: asset(1, fps, 300),
    }
    .apply_with_history_oracle(&mut base)
    .unwrap();

    for (source_in, source_out, timeline_in, timeline_out) in [
        (
            Some(TimeCode(10)),
            Some(TimeCode(40)),
            Some(TimeCode(100)),
            None,
        ),
        (
            Some(TimeCode(10)),
            Some(TimeCode(40)),
            None,
            Some(TimeCode(130)),
        ),
        (
            Some(TimeCode(10)),
            None,
            Some(TimeCode(100)),
            Some(TimeCode(130)),
        ),
        (
            None,
            Some(TimeCode(40)),
            Some(TimeCode(100)),
            Some(TimeCode(130)),
        ),
    ] {
        let mut legacy = base.clone();
        Operation::ThreePointEdit {
            track: TrackId(1),
            asset: AssetId(1),
            source_in,
            source_out,
            timeline_in,
            timeline_out,
            mode: ThreePointMode::Overwrite,
        }
        .apply_with_history_oracle(&mut legacy)
        .unwrap();

        let mut patched = base.clone();
        Operation::PatchedThreePointEdit {
            asset: AssetId(1),
            source_in,
            source_out,
            timeline_in,
            timeline_out,
            mode: ThreePointMode::Overwrite,
            video_track: Some(TrackId(1)),
            audio_track: None,
        }
        .apply_with_history_oracle(&mut patched)
        .unwrap();

        let resolved = patched.clip(ClipId(1)).unwrap();
        assert_eq!(resolved.source_range, TimeCode(10)..TimeCode(40));
        assert_eq!(resolved.timeline_start, TimeCode(100));
        assert_eq!(patched, legacy);
    }
}

#[test]
fn patched_three_point_rejects_empty_missing_duplicate_and_wrong_routes_atomically() {
    let mut doc = audio_video_document();
    let operation = |video_track, audio_track| Operation::PatchedThreePointEdit {
        asset: AssetId(1),
        source_in: Some(TimeCode(0)),
        source_out: Some(TimeCode(30)),
        timeline_in: Some(TimeCode(0)),
        timeline_out: None,
        mode: ThreePointMode::Overwrite,
        video_track,
        audio_track,
    };

    let before = doc.clone();
    assert!(matches!(
        operation(None, None).apply_with_history_oracle(&mut doc),
        Err(OpError::EmptySourcePatch)
    ));
    assert_eq!(doc, before);

    let before = doc.clone();
    assert!(matches!(
        operation(Some(TrackId(99)), None).apply_with_history_oracle(&mut doc),
        Err(OpError::MissingTrack(TrackId(99)))
    ));
    assert_eq!(doc, before);

    let before = doc.clone();
    assert!(matches!(
        operation(Some(TrackId(1)), Some(TrackId(1))).apply_with_history_oracle(&mut doc),
        Err(OpError::DuplicateSourcePatchTrack(TrackId(1)))
    ));
    assert_eq!(doc, before);

    let before = doc.clone();
    assert!(matches!(
        operation(Some(TrackId(2)), None).apply_with_history_oracle(&mut doc),
        Err(OpError::InvalidSourcePatchRouteKind {
            component: "video",
            expected: TrackKind::Video,
            actual: TrackKind::Audio,
            track_id: TrackId(2),
        })
    ));
    assert_eq!(doc, before);

    let mut video_only_asset = asset(2, Rational::new(30, 1).unwrap(), 300);
    video_only_asset.kind = MediaKind::Video;
    Operation::AddAsset {
        asset: video_only_asset,
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    let before_video_asset = doc.clone();
    assert!(matches!(
        Operation::PatchedThreePointEdit {
            asset: AssetId(2),
            source_in: Some(TimeCode(0)),
            source_out: Some(TimeCode(30)),
            timeline_in: Some(TimeCode(0)),
            timeline_out: None,
            mode: ThreePointMode::Overwrite,
            video_track: None,
            audio_track: Some(TrackId(2)),
        }
        .apply_with_history_oracle(&mut doc),
        Err(OpError::IncompatibleTrack {
            asset: AssetId(2),
            track: "audio",
            track_id: TrackId(2),
        })
    ));
    assert_eq!(doc, before_video_asset);
}

#[test]
fn patched_three_point_invalid_route_rejection_preserves_serialized_document_bytes() {
    let mut doc = audio_video_document();
    for track in [TrackId(1), TrackId(2)] {
        Operation::AddClip {
            track,
            asset: AssetId(1),
            at: TimeCode(20),
            source: TimeCode(40)..TimeCode(100),
        }
        .apply_with_history_oracle(&mut doc)
        .unwrap();
    }
    let before = serde_json::to_vec(&doc).unwrap();

    assert!(matches!(
        Operation::PatchedThreePointEdit {
            asset: AssetId(1),
            source_in: Some(TimeCode(100)),
            source_out: Some(TimeCode(130)),
            timeline_in: Some(TimeCode(30)),
            timeline_out: None,
            mode: ThreePointMode::Overwrite,
            video_track: Some(TrackId(2)),
            audio_track: None,
        }
        .apply_with_history_oracle(&mut doc),
        Err(OpError::InvalidSourcePatchRouteKind {
            component: "video",
            expected: TrackKind::Video,
            actual: TrackKind::Audio,
            track_id: TrackId(2),
        })
    ));
    assert_eq!(serde_json::to_vec(&doc).unwrap(), before);
}

#[test]
fn patched_three_point_overwrite_routes_dual_av_once_and_only_clears_targets() {
    let mut doc = audio_video_document();
    Operation::AddTrack {
        track: Track {
            id: TrackId(3),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: Vec::new(),
        },
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    for track in [TrackId(1), TrackId(2), TrackId(3)] {
        Operation::AddClip {
            track,
            asset: AssetId(1),
            at: TimeCode::ZERO,
            source: TimeCode::ZERO..TimeCode(90),
        }
        .apply_with_history_oracle(&mut doc)
        .unwrap();
    }
    let untouched_track = doc
        .tracks
        .iter()
        .find(|track| track.id == TrackId(3))
        .unwrap()
        .clone();

    Operation::PatchedThreePointEdit {
        asset: AssetId(1),
        source_in: Some(TimeCode(90)),
        source_out: Some(TimeCode(120)),
        timeline_in: Some(TimeCode(30)),
        timeline_out: None,
        mode: ThreePointMode::Overwrite,
        video_track: Some(TrackId(1)),
        audio_track: Some(TrackId(2)),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();

    let video = doc
        .tracks
        .iter()
        .find(|track| track.id == TrackId(1))
        .unwrap();
    let audio = doc
        .tracks
        .iter()
        .find(|track| track.id == TrackId(2))
        .unwrap();
    let video_replacement = video
        .clips
        .iter()
        .find(|clip| clip.source_range == (TimeCode(90)..TimeCode(120)))
        .unwrap();
    let audio_replacement = audio
        .clips
        .iter()
        .find(|clip| clip.source_range == (TimeCode(90)..TimeCode(120)))
        .unwrap();
    assert_eq!(video_replacement.timeline_start, TimeCode(30));
    assert_eq!(audio_replacement.timeline_start, TimeCode(30));
    assert_eq!(video_replacement.link, audio_replacement.link);
    assert!(video_replacement.link.is_some());
    assert!(
        video
            .clips
            .iter()
            .any(|clip| clip.timeline_start == TimeCode::ZERO)
    );
    assert!(
        audio
            .clips
            .iter()
            .any(|clip| clip.timeline_start == TimeCode::ZERO)
    );
    let untouched_after = doc
        .tracks
        .iter()
        .find(|track| track.id == TrackId(3))
        .unwrap();
    assert!(untouched_after.sync_lock);
    assert_eq!(untouched_after.clips, untouched_track.clips);
    assert_eq!(doc.duration, TimeCode(90));
    assert_eq!(video.clips.len(), 3);
    assert_eq!(audio.clips.len(), 3);
}

#[test]
#[allow(clippy::too_many_lines)]
fn patched_three_point_insert_ripples_selected_and_sync_locked_tracks_once() {
    let mut doc = audio_video_document();
    Operation::AddTrack {
        track: Track {
            id: TrackId(3),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: Vec::new(),
        },
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    Operation::AddTrack {
        track: Track {
            id: TrackId(4),
            kind: TrackKind::Video,
            name: None,
            sync_lock: false,
            clips: Vec::new(),
        },
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    for track in [TrackId(1), TrackId(2), TrackId(3)] {
        Operation::AddClip {
            track,
            asset: AssetId(1),
            at: TimeCode::ZERO,
            source: TimeCode::ZERO..TimeCode(100),
        }
        .apply_with_history_oracle(&mut doc)
        .unwrap();
    }
    Operation::AddClip {
        track: TrackId(4),
        asset: AssetId(1),
        at: TimeCode(100),
        source: TimeCode::ZERO..TimeCode(100),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();

    Operation::PatchedThreePointEdit {
        asset: AssetId(1),
        source_in: Some(TimeCode(200)),
        source_out: Some(TimeCode(210)),
        timeline_in: Some(TimeCode(50)),
        timeline_out: None,
        mode: ThreePointMode::Insert,
        video_track: Some(TrackId(1)),
        audio_track: Some(TrackId(2)),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();

    for track_id in [TrackId(1), TrackId(2)] {
        let track = doc
            .tracks
            .iter()
            .find(|track| track.id == track_id)
            .unwrap();
        let inserted = track
            .clips
            .iter()
            .find(|clip| clip.source_range == (TimeCode(200)..TimeCode(210)))
            .unwrap();
        assert_eq!(inserted.timeline_start, TimeCode(50));
        assert_eq!(
            track
                .clips
                .iter()
                .find(|clip| clip.source_range.start == TimeCode(50))
                .unwrap()
                .timeline_start,
            TimeCode(60)
        );
    }
    let locked_only = doc
        .tracks
        .iter()
        .find(|track| track.id == TrackId(3))
        .unwrap();
    assert!(
        locked_only
            .clips
            .iter()
            .all(|clip| clip.source_range != (TimeCode(200)..TimeCode(210)))
    );
    assert_eq!(
        locked_only
            .clips
            .iter()
            .find(|clip| clip.source_range.start == TimeCode(50))
            .unwrap()
            .timeline_start,
        TimeCode(60)
    );
    let unlocked = doc
        .tracks
        .iter()
        .find(|track| track.id == TrackId(4))
        .unwrap();
    assert_eq!(unlocked.clips[0].timeline_start, TimeCode(100));
    let video_insert = doc
        .tracks
        .iter()
        .find(|track| track.id == TrackId(1))
        .unwrap()
        .clips
        .iter()
        .find(|clip| clip.source_range == (TimeCode(200)..TimeCode(210)))
        .unwrap();
    let audio_insert = doc
        .tracks
        .iter()
        .find(|track| track.id == TrackId(2))
        .unwrap()
        .clips
        .iter()
        .find(|clip| clip.source_range == (TimeCode(200)..TimeCode(210)))
        .unwrap();
    assert_eq!(video_insert.link, audio_insert.link);
    assert_eq!(doc.duration, TimeCode(200));
}

#[test]
fn patched_three_point_single_routes_edit_only_selected_component() {
    let mut doc = audio_video_document();
    Operation::PatchedThreePointEdit {
        asset: AssetId(1),
        source_in: Some(TimeCode(0)),
        source_out: Some(TimeCode(30)),
        timeline_in: Some(TimeCode(0)),
        timeline_out: None,
        mode: ThreePointMode::Overwrite,
        video_track: Some(TrackId(1)),
        audio_track: None,
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(doc.tracks[0].clips.len(), 1);
    assert!(doc.tracks[1].clips.is_empty());

    let mut audio_only = audio_video_document();
    Operation::PatchedThreePointEdit {
        asset: AssetId(1),
        source_in: Some(TimeCode(30)),
        source_out: Some(TimeCode(60)),
        timeline_in: Some(TimeCode(0)),
        timeline_out: None,
        mode: ThreePointMode::Overwrite,
        video_track: None,
        audio_track: Some(TrackId(2)),
    }
    .apply_with_history_oracle(&mut audio_only)
    .unwrap();
    assert!(audio_only.tracks[0].clips.is_empty());
    assert_eq!(audio_only.tracks[1].clips.len(), 1);
}

#[test]
fn patched_three_point_journals_as_one_undoable_revision_and_replays() {
    let initial = audio_video_document();
    let operation = Operation::PatchedThreePointEdit {
        asset: AssetId(1),
        source_in: Some(TimeCode(0)),
        source_out: Some(TimeCode(30)),
        timeline_in: Some(TimeCode(0)),
        timeline_out: None,
        mode: ThreePointMode::Overwrite,
        video_track: Some(TrackId(1)),
        audio_track: Some(TrackId(2)),
    };
    let core = super::spawn_actor(initial.clone()).unwrap();
    let Event::DocumentChanged {
        doc: changed,
        revision,
        journal_command: Some(JournalCommand::Do(journaled)),
        ..
    } = core.request(Command::Do(operation.clone())).unwrap()
    else {
        panic!("patched three-point edit should be accepted and journaled");
    };
    assert_eq!(revision.0, 1);
    assert_eq!(journaled, operation);
    assert_eq!(changed.tracks[0].clips.len(), 1);
    assert_eq!(changed.tracks[1].clips.len(), 1);

    let encoded = serde_json::to_string(&JournalCommand::Do(operation.clone())).unwrap();
    let parsed: JournalCommand = serde_json::from_str(&encoded).unwrap();
    let replay_core = super::spawn_actor(initial.clone()).unwrap();
    let Event::DocumentChanged { doc: replayed, .. } = replay_core.request(parsed.into()).unwrap()
    else {
        panic!("patched three-point journal should replay");
    };
    assert_eq!(replayed, changed);

    let Event::DocumentChanged {
        doc: undone,
        revision,
        ..
    } = core.request(Command::Undo).unwrap()
    else {
        panic!("patched three-point edit should undo as one entry");
    };
    assert_eq!(&*undone, &initial);
    assert_eq!(revision.0, 2);
    let Event::DocumentChanged {
        doc: redone,
        revision,
        ..
    } = core.request(Command::Redo).unwrap()
    else {
        panic!("patched three-point edit should redo as one entry");
    };
    assert_eq!(&*redone, &*changed);
    assert_eq!(revision.0, 3);
}

#[test]
fn professional_edits_reject_missing_handles_atomically() {
    let mut doc = document_with_butt_joined_clips();
    let before = doc.clone();

    assert!(matches!(
        Operation::SlipClip {
            clip: ClipId(2),
            new_source_in: TimeCode(590),
        }
        .apply_with_history_oracle(&mut doc),
        Err(OpError::SourceOutOfBounds { .. })
    ));
    assert_eq!(doc, before);

    assert!(matches!(
        Operation::ThreePointEdit {
            track: TrackId(1),
            asset: AssetId(1),
            source_in: Some(TimeCode(10)),
            source_out: Some(TimeCode(20)),
            timeline_in: Some(TimeCode(30)),
            timeline_out: Some(TimeCode(40)),
            mode: ThreePointMode::Overwrite,
        }
        .apply_with_history_oracle(&mut doc),
        Err(OpError::InvalidThreePointSelection)
    ));
    assert_eq!(doc, before);
}

#[test]
fn bins_string_outs_and_sync_groups_are_validated_undoable_catalog_data() {
    let fps = Rational::new(30, 1).unwrap();
    let mut doc = empty_timeline(fps);
    for id in [1, 2] {
        Operation::AddAsset {
            asset: asset(id, fps, 300),
        }
        .apply_with_history_oracle(&mut doc)
        .unwrap();
    }
    Operation::UpsertBin {
        bin: MediaBin {
            id: BinId(1),
            name: "Ceremony".to_owned(),
            parent: None,
            assets: Vec::new(),
        },
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    Operation::SetAssetBin {
        asset: AssetId(1),
        bin: Some(BinId(1)),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(doc.catalog.bins[0].assets, vec![AssetId(1)]);

    Operation::UpsertStringOut {
        string_out: StringOut {
            id: StringOutId(1),
            name: "Best vows".to_owned(),
            selects: vec![SourceSelect {
                asset: AssetId(1),
                source: TimeCode(30)..TimeCode(90),
                label: "Partner A".to_owned(),
            }],
        },
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    Operation::UpsertSyncGroup {
        sync_group: SyncGroup {
            id: SyncGroupId(1),
            name: "Ceremony angles".to_owned(),
            members: vec![
                SyncGroupMember {
                    asset: AssetId(1),
                    offset: TimeCode::ZERO,
                    angle_name: "Wide".to_owned(),
                },
                SyncGroupMember {
                    asset: AssetId(2),
                    offset: TimeCode(-3),
                    angle_name: "Close".to_owned(),
                },
            ],
        },
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    doc.validate().unwrap();
    let reopened: Document = serde_json::from_str(&serde_json::to_string(&doc).unwrap()).unwrap();
    assert_eq!(reopened, doc);

    for operation in [
        Operation::RemoveBin { bin: BinId(1) },
        Operation::RemoveStringOut {
            string_out: StringOutId(1),
        },
        Operation::RemoveSyncGroup {
            sync_group: SyncGroupId(1),
        },
    ] {
        operation
            .apply_with_history_oracle(&mut doc.clone())
            .unwrap();
    }
    let core = super::spawn_actor(doc.clone()).unwrap();
    assert!(matches!(
        core.request(Command::Do(Operation::RemoveStringOut {
            string_out: StringOutId(1),
        }))
        .unwrap(),
        Event::DocumentChanged { .. }
    ));
    let Event::DocumentChanged { doc: restored, .. } = core.request(Command::Undo).unwrap() else {
        panic!("catalog undo must restore the exact document");
    };
    assert_eq!(*restored, doc);
}

#[test]
fn catalog_rejects_cycles_duplicate_members_and_invalid_selects_atomically() {
    let fps = Rational::new(30, 1).unwrap();
    let mut doc = empty_timeline(fps);
    Operation::AddAsset {
        asset: asset(1, fps, 300),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    let before = doc.clone();

    assert!(matches!(
        Operation::UpsertBin {
            bin: MediaBin {
                id: BinId(1),
                name: "Loop".to_owned(),
                parent: Some(BinId(1)),
                assets: Vec::new(),
            },
        }
        .apply_with_history_oracle(&mut doc),
        Err(OpError::BinSelfParent(BinId(1)))
    ));
    assert_eq!(doc, before);

    assert!(matches!(
        Operation::UpsertStringOut {
            string_out: StringOut {
                id: StringOutId(1),
                name: "Bad".to_owned(),
                selects: vec![SourceSelect {
                    asset: AssetId(1),
                    source: TimeCode(290)..TimeCode(310),
                    label: String::new(),
                }],
            },
        }
        .apply_with_history_oracle(&mut doc),
        Err(OpError::SourceOutOfBounds { .. })
    ));
    assert_eq!(doc, before);

    assert!(matches!(
        Operation::UpsertSyncGroup {
            sync_group: SyncGroup {
                id: SyncGroupId(1),
                name: "Bad".to_owned(),
                members: vec![
                    SyncGroupMember {
                        asset: AssetId(1),
                        offset: TimeCode::ZERO,
                        angle_name: "A".to_owned(),
                    },
                    SyncGroupMember {
                        asset: AssetId(1),
                        offset: TimeCode(1),
                        angle_name: "B".to_owned(),
                    },
                ],
            },
        }
        .apply_with_history_oracle(&mut doc),
        Err(OpError::DuplicateSyncGroupAsset { .. })
    ));
    assert_eq!(doc, before);
}

#[test]
fn mixed_rate_split_preserves_the_clip_boundary_and_total_duration() {
    let source_fps = Rational::new(24_000, 1_001).unwrap();
    let project_fps = Rational::new(30, 1).unwrap();
    let mut doc = empty_timeline(project_fps);
    Operation::AddAsset {
        asset: asset(1, source_fps, 48),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    Operation::AddClip {
        track: TrackId(1),
        asset: AssetId(1),
        at: TimeCode(0),
        source: TimeCode(1)..TimeCode(48),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(doc.duration, TimeCode(59));

    Operation::SplitClip {
        clip: ClipId(1),
        at: TimeCode(29),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();

    assert_eq!(doc.tracks[0].clips.len(), 2);
    assert_eq!(doc.tracks[0].clips[0].source_range.end, TimeCode(24));
    assert_eq!(doc.tracks[0].clips[1].source_range.start, TimeCode(24));
    assert_eq!(doc.tracks[0].clips[1].timeline_start, TimeCode(29));
    assert_eq!(doc.duration, TimeCode(59));
    doc.validate().unwrap();
}

#[test]
fn mixed_rate_split_rejects_a_non_source_frame_boundary() {
    let source_fps = Rational::new(24_000, 1_001).unwrap();
    let project_fps = Rational::new(30, 1).unwrap();
    let mut doc = empty_timeline(project_fps);
    Operation::AddAsset {
        asset: asset(1, source_fps, 48),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    Operation::AddClip {
        track: TrackId(1),
        asset: AssetId(1),
        at: TimeCode(0),
        source: TimeCode(0)..TimeCode(48),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    let before = doc.clone();

    let error = Operation::SplitClip {
        clip: ClipId(1),
        at: TimeCode(2),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap_err();

    assert_eq!(
        error,
        OpError::UnrepresentableSplit {
            clip: ClipId(1),
            at: TimeCode(2),
        }
    );
    assert_eq!(doc, before);
}

#[test]
fn clip_speed_scales_duration_exactly_and_validates_bounds() {
    let mut doc = document_with_one_clip();
    let clip = doc.clip(ClipId(1)).unwrap().clone();
    assert_eq!(doc.clip_duration(&clip).unwrap(), TimeCode(30));

    Operation::SetClipSpeed {
        clip: ClipId(1),
        speed_percent: 50,
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    let clip = doc.clip(ClipId(1)).unwrap().clone();
    assert_eq!(doc.clip_duration(&clip).unwrap(), TimeCode(60));

    Operation::SetClipSpeed {
        clip: ClipId(1),
        speed_percent: 200,
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    let clip = doc.clip(ClipId(1)).unwrap().clone();
    assert_eq!(doc.clip_duration(&clip).unwrap(), TimeCode(15));

    let before = doc.clone();
    for out_of_range in [0, 9, 1001, u32::MAX] {
        assert!(matches!(
            Operation::SetClipSpeed {
                clip: ClipId(1),
                speed_percent: out_of_range,
            }
            .apply_with_history_oracle(&mut doc),
            Err(OpError::ClipSpeedOutOfRange(value)) if value == out_of_range
        ));
        assert_eq!(doc, before);
    }
}

#[test]
fn slowing_a_clip_into_a_neighbor_is_rejected_atomically() {
    let mut doc = document_with_three_clips();
    let before = doc.clone();
    assert!(matches!(
        Operation::SetClipSpeed {
            clip: ClipId(1),
            speed_percent: 25,
        }
        .apply_with_history_oracle(&mut doc),
        Err(OpError::ClipOverlap { .. })
    ));
    assert_eq!(doc, before);

    Operation::SetClipSpeed {
        clip: ClipId(1),
        speed_percent: 50,
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    let clip = doc.clip(ClipId(1)).unwrap().clone();
    assert_eq!(doc.clip_duration(&clip).unwrap(), TimeCode(20));
}

#[test]
fn non_media_clips_reject_speed_everywhere() {
    let fps = Rational::new(30, 1).unwrap();
    let mut doc = empty_timeline(fps);
    Operation::AddTitle {
        track: TrackId(1),
        at: TimeCode(0),
        duration: TimeCode(30),
        title: Title::default(),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert!(matches!(
        Operation::SetClipSpeed {
            clip: ClipId(1),
            speed_percent: 50,
        }
        .apply_with_history_oracle(&mut doc),
        Err(OpError::SpeedOnNonMediaClip(ClipId(1)))
    ));

    let mut hand_edited = doc.clone();
    hand_edited.tracks[0].clips[0].speed_percent = 50;
    assert!(matches!(
        hand_edited.validate(),
        Err(OpError::SpeedOnNonMediaClip(ClipId(1)))
    ));
}

#[test]
fn split_preserves_project_adjacency_and_total_duration_at_any_speed() {
    for speed in [10_u32, 33, 50, 100, 150, 1000] {
        let project_fps = Rational::new(30, 1).unwrap();
        let source_fps = Rational::new(24_000, 1_001).unwrap();
        let mut doc = empty_timeline(project_fps);
        Operation::AddAsset {
            asset: asset(1, source_fps, 480),
        }
        .apply_with_history_oracle(&mut doc)
        .unwrap();
        Operation::AddClip {
            track: TrackId(1),
            asset: AssetId(1),
            at: TimeCode(0),
            source: TimeCode(0)..TimeCode(480),
        }
        .apply_with_history_oracle(&mut doc)
        .unwrap();
        Operation::SetClipSpeed {
            clip: ClipId(1),
            speed_percent: speed,
        }
        .apply_with_history_oracle(&mut doc)
        .unwrap();
        let original = doc.clip(ClipId(1)).unwrap().clone();
        let total = doc.clip_duration(&original).unwrap();
        assert!(
            total > TimeCode(1),
            "speed {speed} produced a degenerate clip"
        );

        let mid = total.0 / 2;
        let mut split_at = None;
        for offset in 0..total.0 / 2 {
            for candidate in [mid - offset, mid + offset] {
                if candidate <= 0 || candidate >= total.0 {
                    continue;
                }
                let mut attempt = doc.clone();
                let split = Operation::SplitClip {
                    clip: ClipId(1),
                    at: TimeCode(candidate),
                };
                if split.apply_with_history_oracle(&mut attempt).is_ok() {
                    doc = attempt;
                    split_at = Some(candidate);
                    break;
                }
            }
            if split_at.is_some() {
                break;
            }
        }
        let split_at =
            split_at.unwrap_or_else(|| panic!("no representable split at speed {speed}"));

        let left = doc.clip(ClipId(1)).unwrap().clone();
        let right = doc.clip(ClipId(2)).unwrap().clone();
        assert_eq!(left.speed_percent, speed);
        assert_eq!(
            right.speed_percent, speed,
            "split right half must inherit speed"
        );
        let left_duration = doc.clip_duration(&left).unwrap();
        let right_duration = doc.clip_duration(&right).unwrap();
        assert_eq!(left.timeline_start, TimeCode(0));
        assert_eq!(
            left_duration,
            TimeCode(split_at),
            "left half must end at the split"
        );
        assert_eq!(right.timeline_start, TimeCode(split_at));
        assert_eq!(
            left_duration.0 + right_duration.0,
            total.0,
            "speed {speed}: split must conserve total project duration"
        );
        doc.validate().unwrap();
    }
}

#[test]
fn clip_speed_serde_defaults_skips_and_round_trips() {
    let doc = document_with_one_clip();
    let encoded = serde_json::to_string(&doc).unwrap();
    assert!(
        !encoded.contains("speed_percent"),
        "real-time speed must not serialize"
    );
    let legacy: Document = serde_json::from_str(&encoded).unwrap();
    assert_eq!(legacy.clip(ClipId(1)).unwrap().speed_percent, 100);

    let mut speeded = doc.clone();
    Operation::SetClipSpeed {
        clip: ClipId(1),
        speed_percent: 150,
    }
    .apply_with_history_oracle(&mut speeded)
    .unwrap();
    let encoded = serde_json::to_string(&speeded).unwrap();
    assert!(encoded.contains("\"speed_percent\":150"));
    let round: Document = serde_json::from_str(&encoded).unwrap();
    assert_eq!(round, speeded);
}

#[test]
fn clip_speed_change_is_one_undo_step() {
    let original = document_with_one_clip();
    let core = super::spawn_actor(original.clone()).unwrap();
    assert!(matches!(
        core.request(Command::Do(Operation::SetClipSpeed {
            clip: ClipId(1),
            speed_percent: 400,
        }))
        .unwrap(),
        Event::DocumentChanged { .. }
    ));
    let Event::DocumentChanged { doc, .. } = core.request(Command::Undo).unwrap() else {
        panic!("undo must return the restored document");
    };
    assert_eq!(*doc, original);
}

/// AU3 exit-gate clause 2: every leaf of a serialized QC report is an
/// integer, a boolean, a string, or null — never a float.
fn assert_integer_leaves(value: &serde_json::Value, path: &str) {
    match value {
        serde_json::Value::Number(number) => {
            assert!(!number.is_f64(), "{path} is a float: {number}");
        }
        serde_json::Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                assert_integer_leaves(item, &format!("{path}[{index}]"));
            }
        }
        serde_json::Value::Object(fields) => {
            for (key, item) in fields {
                assert_integer_leaves(item, &format!("{path}.{key}"));
            }
        }
        serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::String(_) => {}
    }
}

/// Current loudness and QC reports round-trip omitted optional measurements
/// and contain integer-valued measurements.
#[test]
fn au3_audio_loudness_and_audio_qc_round_trip_current_omissions() {
    let current_loudness = r#"{"integrated_lufs_hundredths":-1600,"sample_peak_dbfs_hundredths":-99,"sample_rate":48000,"channels":2,"sample_frames":4800}"#;
    let loudness: kinewright_core::AudioLoudness = serde_json::from_str(current_loudness).unwrap();
    assert_eq!(loudness.momentary_max_lufs_hundredths, None);
    assert_eq!(loudness.short_term_max_lufs_hundredths, None);
    assert_eq!(loudness.loudness_range_lu_hundredths, None);
    assert_eq!(loudness.true_peak_dbtp_hundredths, None);
    assert_eq!(serde_json::to_string(&loudness).unwrap(), current_loudness);

    let schema = serde_json::to_value(schema_for!(kinewright_core::AudioLoudness)).unwrap();
    let required = schema["required"].as_array().unwrap();
    for field in [
        "momentary_max_lufs_hundredths",
        "short_term_max_lufs_hundredths",
        "loudness_range_lu_hundredths",
        "true_peak_dbtp_hundredths",
    ] {
        assert!(schema["properties"][field].is_object(), "{field}");
        assert!(
            !required.iter().any(|name| name == field),
            "{field} must stay optional"
        );
    }

    let exception = kinewright_core::AudioQcException {
        code: "audio_silent".to_owned(),
        severity: kinewright_core::QaSeverity::Warning,
        message: "silent".to_owned(),
        field: None,
        observed: None,
        allowed: None,
    };
    assert_eq!(
        serde_json::to_string(&exception).unwrap(),
        r#"{"code":"audio_silent","severity":"warning","message":"silent"}"#
    );

    let report = kinewright_core::AudioQcReport {
        range: TimeCode(0)..TimeCode(300),
        master: loudness,
        channel_balance_lu_hundredths: Some(-12),
        clipping: kinewright_core::AudioClipping::default(),
        leading_silence_frames: TimeCode::ZERO,
        trailing_silence_frames: TimeCode(3),
        target: Some(kinewright_core::DeliveryProfile::VerticalShort.loudness_target()),
        exceptions: vec![exception],
        technical_pass: true,
        evidence_only: true,
        provenance: kinewright_core::AudioQcProvenance::default(),
    };
    let encoded = serde_json::to_value(&report).unwrap();
    assert_eq!(
        serde_json::from_value::<kinewright_core::AudioQcReport>(encoded.clone()).unwrap(),
        report
    );
    assert_eq!(encoded["evidence_only"], serde_json::json!(true));
    assert!(
        encoded["target"]
            .get("loudness_range_max_lu_hundredths")
            .is_none()
    );

    assert_integer_leaves(&encoded, "report");
}

/// Current export settings and reports round-trip writer omissions and
/// delivery-audio measurements remain integer-valued.
#[test]
fn au3_export_settings_and_delivery_audio_round_trip_current_omissions() {
    const CURRENT_SETTINGS: &str = r#"{"fps":{"numerator":30,"denominator":1},"resolution":[1920,1080],"delivery_color":{"primaries":"bt709","transfer":"bt709","matrix":"bt709","range":"limited","white_point":"d65","bit_depth":8,"confidence_basis_points":10000,"provenance":"application_default"},"video_codec":"libx264","audio_codec":"aac","video_bitrate":8000000,"audio_bitrate":384000}"#;

    let settings: kinewright_core::ExportSettings = serde_json::from_str(CURRENT_SETTINGS).unwrap();
    assert_eq!(settings.loudness_normalization, None);
    assert_eq!(serde_json::to_string(&settings).unwrap(), CURRENT_SETTINGS);

    let schema = serde_json::to_value(schema_for!(kinewright_core::ExportSettings)).unwrap();
    assert!(schema["properties"]["loudness_normalization"].is_object());
    assert!(
        !schema["required"]
            .as_array()
            .unwrap()
            .iter()
            .any(|name| name == "loudness_normalization"),
        "loudness_normalization must stay optional"
    );

    // An export that normalizes nothing reports nothing.
    assert_eq!(
        serde_json::to_string(&kinewright_core::ExportReport::default()).unwrap(),
        "{}"
    );
    let schema = serde_json::to_value(schema_for!(kinewright_core::ExportReport)).unwrap();
    assert!(schema["properties"]["audio"].is_object());
    assert!(
        schema
            .get("required")
            .and_then(|required| required.as_array())
            .is_none_or(std::vec::Vec::is_empty),
        "every field of the export report is optional: {schema}"
    );

    let target = kinewright_core::DeliveryProfile::SourceMaster.loudness_target();
    let measured = kinewright_core::AudioLoudness {
        integrated_lufs_hundredths: Some(-2_301),
        sample_peak_dbfs_hundredths: Some(-120),
        sample_rate: 48_000,
        channels: 2,
        sample_frames: 480_000,
        momentary_max_lufs_hundredths: Some(-1_900),
        short_term_max_lufs_hundredths: Some(-2_100),
        loudness_range_lu_hundredths: Some(500),
        true_peak_dbtp_hundredths: Some(-101),
    };
    let audio = kinewright_core::ExportAudioReport {
        target,
        before: measured,
        after: measured,
        applied_gain_hundredths: 0,
        limiter_passes: 0,
        peak_reduction_hundredths: 0,
        on_target: true,
        skipped_reason: None,
    };
    let encoded = serde_json::to_string(&audio).unwrap();
    assert!(!encoded.contains("skipped_reason"), "{encoded}");
    let report = kinewright_core::ExportReport {
        audio: Some(audio),
        programme_light: None,
    };
    let encoded = serde_json::to_value(&report).unwrap();
    assert_eq!(
        serde_json::from_value::<kinewright_core::ExportReport>(encoded.clone()).unwrap(),
        report
    );
    assert_integer_leaves(&encoded, "export_report");

    let verification = kinewright_core::DeliveryAudioVerification {
        output_path: std::path::PathBuf::from("out.mp4"),
        measured,
        sample_rate: 48_000,
        channels: 2,
        sample_frames: 480_000,
        target: Some(target),
        exceptions: kinewright_core::delivery_audio_exceptions(&measured, Some(target)),
        technical_pass: true,
    };
    let encoded = serde_json::to_value(&verification).unwrap();
    assert_eq!(
        serde_json::from_value::<kinewright_core::DeliveryAudioVerification>(encoded.clone())
            .unwrap(),
        verification
    );
    assert_eq!(encoded["exceptions"], serde_json::json!([]));
    assert_integer_leaves(&encoded, "delivery_audio_verification");
}

/// AU5 §2.1: the three repair descriptors are additive in the registry.
///
/// Every descriptor still has a neutral inside its own domain and no repeated
/// row name, and the twelve new `EffectUniform` variants are genuinely new: no
/// pre-AU5 row carries one.
#[test]
fn au5_repair_descriptors_are_additive_in_the_registry() {
    for descriptor in EFFECT_DESCRIPTORS {
        let mut names: Vec<&str> = descriptor
            .parameters
            .iter()
            .map(|parameter| parameter.name)
            .collect();
        let rows = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), rows, "{} repeats a row", descriptor.name);
        for parameter in descriptor.parameters {
            assert!(
                parameter.min <= parameter.max,
                "{}.{} min over max",
                descriptor.name,
                parameter.name
            );
            assert!(
                (parameter.min..=parameter.max).contains(&parameter.neutral),
                "{}.{} neutral outside its domain",
                descriptor.name,
                parameter.name
            );
        }
    }

    let repair = ["audio_denoise", "audio_hum_removal", "audio_declick"];
    let new_uniforms: std::collections::BTreeSet<String> = EFFECT_DESCRIPTORS
        .iter()
        .filter(|descriptor| repair.contains(&descriptor.name))
        .flat_map(|descriptor| descriptor.parameters)
        .filter(|parameter| parameter.uniform != EffectUniform::AudioBypass)
        .map(|parameter| format!("{:?}", parameter.uniform))
        .collect();
    assert_eq!(new_uniforms.len(), 12);
    for descriptor in EFFECT_DESCRIPTORS
        .iter()
        .filter(|descriptor| !repair.contains(&descriptor.name))
    {
        for parameter in descriptor.parameters {
            assert!(
                !new_uniforms.contains(&format!("{:?}", parameter.uniform)),
                "{}.{} reuses an AU5 uniform",
                descriptor.name,
                parameter.name
            );
        }
    }
}

/// Current repair reports and buses round-trip with integer measurements.
#[test]
fn au5_repair_reports_round_trip_current_shapes() {
    const CURRENT_BUS: &str = r#"{"id":1,"name":"Dialogue","tracks":[1],"effects":[{"id":1,"name":"audio_compressor","parameters":{"lookahead_milliseconds":5,"threshold_tenth_db":-180}}]}"#;
    let bus: AudioBus = serde_json::from_str(CURRENT_BUS).unwrap();
    assert_eq!(serde_json::to_string(&bus).unwrap(), CURRENT_BUS);

    let request = kinewright_core::MixNoiseProfileRequest {
        range: None,
        point: kinewright_core::MixSpectrumPoint::Bus(AudioBusId(1)),
    };
    let encoded = serde_json::to_value(&request).unwrap();
    assert_eq!(
        serde_json::from_value::<kinewright_core::MixNoiseProfileRequest>(encoded.clone()).unwrap(),
        request
    );
    assert!(encoded.get("range").is_none(), "an absent range is omitted");

    let profile = kinewright_core::NoiseProfileReport {
        range: TimeCode(0)..TimeCode(300),
        point: kinewright_core::MixSpectrumPoint::Bus(AudioBusId(1)),
        sample_rate: 48_000,
        sample_frames: 480_000,
        windows: 10,
        bands: [-620_i32; 31],
    };
    let encoded = serde_json::to_value(&profile).unwrap();
    assert_eq!(
        serde_json::from_value::<kinewright_core::NoiseProfileReport>(encoded.clone()).unwrap(),
        profile
    );
    assert_eq!(encoded["bands"].as_array().unwrap().len(), 31);
    assert_integer_leaves(&encoded, "noise_profile_report");

    let levels = kinewright_core::MixWindowLevelReport {
        range: TimeCode(0)..TimeCode(300),
        point: kinewright_core::MixSpectrumPoint::Master,
        sample_rate: 48_000,
        window_milliseconds: 10,
        hop_milliseconds: 10,
        windows: vec![Some(-2_400), None, Some(-1_800)],
    };
    let encoded = serde_json::to_value(&levels).unwrap();
    assert_eq!(
        serde_json::from_value::<kinewright_core::MixWindowLevelReport>(encoded.clone()).unwrap(),
        levels
    );
    assert_integer_leaves(&encoded, "mix_window_level_report");

    let repair_report = kinewright_core::AudioRepairReport {
        range: TimeCode(0)..TimeCode(300),
        point: kinewright_core::MixSpectrumPoint::Master,
        sample_rate: 48_000,
        sample_frames: 480_000,
        window_milliseconds: kinewright_core::REPAIR_WINDOW_MILLISECONDS,
        windows: 1_000,
        noise_floor_dbfs_hundredths: Some(-5_500),
        signal_dbfs_hundredths: Some(-1_500),
        snr_db_hundredths: Some(4_000),
        hum_50_excess_db_hundredths: Some(0),
        hum_60_excess_db_hundredths: Some(0),
        hum_50_harmonic_excess_db_hundredths: vec![0, 0, 0, 0],
        hum_60_harmonic_excess_db_hundredths: vec![0, 0, 0, 0],
        click_count: 0,
        click_density_per_minute: 0,
        findings: Vec::new(),
        evidence_only: true,
        provenance: kinewright_core::AudioRepairProvenance::default(),
    };
    let encoded = serde_json::to_value(&repair_report).unwrap();
    assert_eq!(
        serde_json::from_value::<kinewright_core::AudioRepairReport>(encoded.clone()).unwrap(),
        repair_report
    );
    assert_eq!(encoded["evidence_only"], serde_json::json!(true));
    assert!(
        encoded.get("findings").is_none(),
        "an empty list is omitted"
    );
    assert_integer_leaves(&encoded, "audio_repair_report");
}

// ---------------------------------------------------------------------------
// IN1 §4.4 — `MediaAsset.assumed_from`, the widened guard, and the `AddAsset`
// refusal.
// ---------------------------------------------------------------------------

/// A probed description in the shape `in1_untagged.mp4` and
/// `in1_untagged_vp9.webm` produce, at the confidence each of them reports.
fn in1_probed_description(confidence_basis_points: u16) -> ColorDescription {
    ColorDescription {
        primaries: ColorPrimaries::Unknown,
        transfer: ColorTransfer::Unknown,
        matrix: ColorMatrix::Unknown,
        range: ColorRange::Unknown,
        white_point: ColorWhitePoint::Unknown,
        bit_depth: ColorBitDepth::Eight,
        confidence_basis_points,
        provenance: ColorProvenance::Inferred,
    }
}

/// A document holding one probed asset, ready for the recovery.
fn in1_document_with_probed_asset(confidence_basis_points: u16) -> Document {
    let fps = Rational::new(25, 1).unwrap();
    let mut document = empty_timeline(fps);
    let mut probed_asset = asset(1, fps, 50);
    probed_asset.color_description = in1_probed_description(confidence_basis_points);
    Operation::AddAsset {
        asset: probed_asset,
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    document
}

fn in1_assume(document: &mut Document, confidence_basis_points: u16) -> ColorDescription {
    let probed = in1_probed_description(confidence_basis_points);
    kinewright_core::assume_rec709_operation(AssetId(1), &probed)
        .apply_with_history_oracle(document)
        .unwrap();
    probed
}

#[test]
fn in1_every_other_provenance_is_refused_by_name() {
    // One arm per provenance, no wildcard: a new provenance cannot be added
    // without deciding here whether the guard admits it (IN1 §4.4 rule 31).
    let cases: Vec<(ColorProvenance, bool)> = vec![
        (ColorProvenance::Unknown, false),
        (ColorProvenance::ContainerMetadata, false),
        (ColorProvenance::StreamMetadata, false),
        (ColorProvenance::SidecarMetadata, false),
        (ColorProvenance::UserOverride, true),
        (ColorProvenance::Inferred, false),
        (ColorProvenance::ApplicationDefault, false),
        (ColorProvenance::AgentAssumption, true),
    ];
    for (provenance, admitted) in &cases {
        // The exhaustive match is what breaks the build when a variant is
        // added; the table above is what the assertions read.
        let expected_admitted = match provenance {
            ColorProvenance::UserOverride | ColorProvenance::AgentAssumption => true,
            ColorProvenance::Unknown
            | ColorProvenance::ContainerMetadata
            | ColorProvenance::StreamMetadata
            | ColorProvenance::SidecarMetadata
            | ColorProvenance::Inferred
            | ColorProvenance::ApplicationDefault => false,
        };
        assert_eq!(*admitted, expected_admitted, "{provenance:?}");

        let mut document = in1_document_with_probed_asset(2_000);
        let before = document.clone();
        let mut description = user_color_override();
        description.provenance = provenance.clone();
        let result = Operation::SetAssetColorDescription {
            asset: AssetId(1),
            color_description: description,
        }
        .apply_with_history_oracle(&mut document);
        if *admitted {
            assert_eq!(result, Ok(()), "{provenance:?} must be admitted");
        } else {
            assert_eq!(
                result,
                Err(OpError::InvalidColorOverrideProvenance {
                    asset: AssetId(1),
                    actual: provenance.clone(),
                }),
                "{provenance:?} must be refused by name"
            );
            assert_eq!(document, before, "a refusal must change nothing");
        }
    }
    assert_eq!(cases.len(), 8);
}

#[test]
fn in1_an_agent_assumption_records_the_exact_previous_description() {
    let mut document = in1_document_with_probed_asset(2_000);
    let probed = in1_assume(&mut document, 2_000);
    let asset = document.asset(AssetId(1)).unwrap();
    assert_eq!(asset.assumed_from.as_ref(), Some(&probed));
    assert_eq!(
        asset.color_description,
        kinewright_core::recovery_description(&probed)
    );
    assert_eq!(
        asset.color_description.provenance,
        ColorProvenance::AgentAssumption
    );
}

#[test]
fn in1_a_second_agent_assumption_does_not_overwrite_assumed_from() {
    let mut document = in1_document_with_probed_asset(2_000);
    let probed = in1_assume(&mut document, 2_000);

    let mut second = kinewright_core::recovery_description(&probed);
    second.range = ColorRange::Full;
    Operation::SetAssetColorDescription {
        asset: AssetId(1),
        color_description: second.clone(),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();

    let asset = document.asset(AssetId(1)).unwrap();
    assert_eq!(asset.color_description, second);
    assert_eq!(
        asset.assumed_from.as_ref(),
        Some(&probed),
        "the first probed truth is never overwritten"
    );
}

#[test]
fn in1_the_revert_restores_the_probed_description_and_clears_assumed_from() {
    for confidence in [2_000_u16, 4_000] {
        let mut document = in1_document_with_probed_asset(confidence);
        let probed = in1_assume(&mut document, confidence);
        let assumed_from = document
            .asset(AssetId(1))
            .unwrap()
            .assumed_from
            .clone()
            .unwrap();

        Operation::SetAssetColorDescription {
            asset: AssetId(1),
            color_description: assumed_from,
        }
        .apply_with_history_oracle(&mut document)
        .unwrap();

        let asset = document.asset(AssetId(1)).unwrap();
        assert_eq!(
            asset.color_description, probed,
            "byte-identical at {confidence}"
        );
        assert_eq!(
            asset.color_description.provenance,
            ColorProvenance::Inferred
        );
        assert_eq!(asset.color_description.confidence_basis_points, confidence);
        assert_eq!(asset.assumed_from, None);
    }
}

#[test]
fn in1_a_different_stream_metadata_description_is_still_refused() {
    let mut document = in1_document_with_probed_asset(2_000);
    let probed = in1_assume(&mut document, 2_000);
    let before = document.clone();

    let mut forged = probed;
    forged.provenance = ColorProvenance::StreamMetadata;
    let error = Operation::SetAssetColorDescription {
        asset: AssetId(1),
        color_description: forged,
    }
    .apply_with_history_oracle(&mut document)
    .unwrap_err();

    assert_eq!(
        error,
        OpError::InvalidColorOverrideProvenance {
            asset: AssetId(1),
            actual: ColorProvenance::StreamMetadata,
        }
    );
    assert_eq!(document, before);
}

#[test]
fn in1_a_user_override_over_an_assumption_leaves_assumed_from_intact() {
    let mut document = in1_document_with_probed_asset(2_000);
    let probed = in1_assume(&mut document, 2_000);

    Operation::SetAssetColorDescription {
        asset: AssetId(1),
        color_description: user_color_override(),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();

    let asset = document.asset(AssetId(1)).unwrap();
    assert_eq!(asset.color_description, user_color_override());
    assert_eq!(
        asset.assumed_from.as_ref(),
        Some(&probed),
        "the revert stays reachable after a user override"
    );

    // And the revert still works from there.
    Operation::SetAssetColorDescription {
        asset: AssetId(1),
        color_description: probed.clone(),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    let asset = document.asset(AssetId(1)).unwrap();
    assert_eq!(asset.color_description, probed);
    assert_eq!(asset.assumed_from, None);
}

#[test]
fn in1_a_zero_confidence_probed_description_round_trips_through_the_revert() {
    let fps = Rational::new(25, 1).unwrap();
    let mut document = empty_timeline(fps);
    let mut probed_asset = asset(1, fps, 50);
    probed_asset.color_description = ColorDescription::unknown();
    Operation::AddAsset {
        asset: probed_asset,
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    let probed = ColorDescription::unknown();
    assert_eq!(probed.confidence_basis_points, 0);

    kinewright_core::assume_rec709_operation(AssetId(1), &probed)
        .apply_with_history_oracle(&mut document)
        .unwrap();
    assert_eq!(
        document.asset(AssetId(1)).unwrap().assumed_from.as_ref(),
        Some(&probed)
    );

    // Byte-equality is tested before the zero-confidence check, so the truth
    // can always be restored even when the truth is uncertain.
    assert_eq!(
        Operation::SetAssetColorDescription {
            asset: AssetId(1),
            color_description: probed.clone(),
        }
        .apply_with_history_oracle(&mut document),
        Ok(())
    );
    let asset = document.asset(AssetId(1)).unwrap();
    assert_eq!(asset.color_description, probed);
    assert_eq!(asset.assumed_from, None);
}

#[test]
fn in1_a_zero_confidence_agent_assumption_is_still_refused() {
    let mut document = in1_document_with_probed_asset(2_000);
    let before = document.clone();
    let mut zero = kinewright_core::recovery_description(&in1_probed_description(2_000));
    zero.confidence_basis_points = 0;
    assert_eq!(zero.provenance, ColorProvenance::AgentAssumption);

    let error = Operation::SetAssetColorDescription {
        asset: AssetId(1),
        color_description: zero,
    }
    .apply_with_history_oracle(&mut document)
    .unwrap_err();

    assert_eq!(
        error,
        OpError::ZeroConfidenceColorOverride { asset: AssetId(1) }
    );
    assert_eq!(document, before);
}

#[test]
fn in1_a_revert_into_an_agent_assumption_still_clears_assumed_from() {
    // Core review pass-2 B1 (IN1 §4.4 rule 24 erratum): a write can be both an
    // actor write and a revert, because the recorded bytes may themselves carry
    // `AgentAssumption` provenance. The old branch order let the assumption arm
    // win and `assumed_from` was never cleared, leaving an absorbing state.
    //
    // Step 1's shape — an `AgentAssumption` description with `assumed_from`
    // `None` — is no longer reachable through `AddAsset` (rule 26's erratum
    // refuses it), but a project saved after an auto-apply and hand-edited to
    // drop the `#[serde(default)]` `assumed_from` key loads in exactly this
    // shape, so the document is built in memory.
    let fps = Rational::new(25, 1).unwrap();
    let mut document = empty_timeline(fps);
    let probed = in1_probed_description(2_000);
    let mut stranded = asset(1, fps, 50);
    stranded.color_description = kinewright_core::recovery_description(&probed);
    stranded.assumed_from = None;
    document.media_pool.push(stranded);
    assert_eq!(
        document
            .asset(AssetId(1))
            .unwrap()
            .color_description
            .provenance,
        ColorProvenance::AgentAssumption
    );
    assert_eq!(document.asset(AssetId(1)).unwrap().assumed_from, None);

    // Step 2: another `AgentAssumption` description records the step-1
    // description — itself an assumption — as `assumed_from`.
    let mut second = kinewright_core::recovery_description(&probed);
    second.range = ColorRange::Full;
    Operation::SetAssetColorDescription {
        asset: AssetId(1),
        color_description: second.clone(),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    let recorded = document
        .asset(AssetId(1))
        .unwrap()
        .assumed_from
        .clone()
        .unwrap();
    assert_eq!(recorded.provenance, ColorProvenance::AgentAssumption);
    assert_eq!(
        document.asset(AssetId(1)).unwrap().color_description,
        second
    );

    // Step 3: reverting into exactly those recorded bytes clears
    // `assumed_from`, even though the bytes are an assumption.
    Operation::SetAssetColorDescription {
        asset: AssetId(1),
        color_description: recorded.clone(),
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    let asset = document.asset(AssetId(1)).unwrap();
    assert_eq!(asset.assumed_from, None, "the revert must clear it");
    assert_eq!(asset.color_description, recorded);
}

#[test]
fn in1_add_asset_refuses_a_supplied_assumed_from() {
    let fps = Rational::new(25, 1).unwrap();
    let mut document = empty_timeline(fps);
    let before = document.clone();

    let mut laundered = asset(1, fps, 50);
    laundered.assumed_from = Some(user_color_override());
    let error = Operation::AddAsset { asset: laundered }
        .apply_with_history_oracle(&mut document)
        .unwrap_err();
    assert_eq!(
        error,
        OpError::AssumedFromNotSuppliable { asset: AssetId(1) }
    );
    assert_eq!(document, before);

    let mut honest = asset(1, fps, 50);
    honest.assumed_from = None;
    Operation::AddAsset { asset: honest }
        .apply_with_history_oracle(&mut document)
        .unwrap();
    assert_eq!(document.media_pool.len(), 1);
    assert_eq!(document.asset(AssetId(1)).unwrap().assumed_from, None);
}

#[test]
fn in1_add_asset_refuses_an_agent_assumption_description() {
    // Core review pass-2 S1 (IN1 §4.4 rule 26 erratum): `color_description` is
    // in the `add_asset` input schema too, and an added asset must not arrive
    // claiming Kinewright assumed its colour. The existing variant is reused,
    // so `OpError` stays at the 154 variants §4.4 rule 26 pins.
    let fps = Rational::new(25, 1).unwrap();
    let mut document = empty_timeline(fps);
    let before = document.clone();

    let probed = in1_probed_description(2_000);
    let mut claiming = asset(1, fps, 50);
    claiming.color_description = kinewright_core::recovery_description(&probed);
    assert_eq!(
        claiming.color_description.provenance,
        ColorProvenance::AgentAssumption
    );
    assert_eq!(claiming.assumed_from, None);

    let error = Operation::AddAsset { asset: claiming }
        .apply_with_history_oracle(&mut document)
        .unwrap_err();
    assert_eq!(
        error,
        OpError::AssumedFromNotSuppliable { asset: AssetId(1) }
    );
    assert_eq!(document, before);
}

#[test]
fn in1_a_relink_leaves_assumed_from_and_the_colour_description_byte_identical() {
    let fps = Rational::new(25, 1).unwrap();
    let mut document = empty_timeline(fps);
    let mut probed_asset = asset(1, fps, 50);
    probed_asset.color_description = in1_probed_description(2_000);
    probed_asset.source_fingerprint = source_fingerprint(4_096);
    Operation::AddAsset {
        asset: probed_asset,
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();
    let probed = in1_assume(&mut document, 2_000);
    let before = document.asset(AssetId(1)).unwrap().clone();

    Operation::RelinkAsset {
        asset: AssetId(1),
        candidate: relink_candidate(&before, "/moved/in1_untagged.mp4"),
        allow_unverified_source: false,
    }
    .apply_with_history_oracle(&mut document)
    .unwrap();

    let after = document.asset(AssetId(1)).unwrap();
    assert_eq!(after.path, PathBuf::from("/moved/in1_untagged.mp4"));
    assert_eq!(after.assumed_from, before.assumed_from);
    assert_eq!(after.assumed_from.as_ref(), Some(&probed));
    assert_eq!(after.color_description, before.color_description);
}

#[test]
fn in1_validate_asset_refuses_an_out_of_range_assumed_from() {
    let fps = Rational::new(25, 1).unwrap();
    let mut invalid = asset(1, fps, 50);
    let mut out_of_range = in1_probed_description(2_000);
    out_of_range.confidence_basis_points = 10_001;
    invalid.assumed_from = Some(out_of_range);

    let mut document = empty_timeline(fps);
    document.media_pool.push(invalid);
    assert_eq!(
        document.validate(),
        Err(OpError::ColorConfidenceOutOfRange { actual: 10_001 })
    );
}

#[test]
fn in1_assumed_from_omissions_and_values_round_trip_in_current_documents() {
    let document = in1_document_with_probed_asset(2_000);
    let encoded = serde_json::to_string(&document).unwrap();
    assert!(
        !encoded.contains("assumed_from"),
        "an asset with no assumption must not grow a key"
    );
    assert_eq!(
        serde_json::from_str::<Document>(&encoded).unwrap(),
        document
    );

    let mut assumed = in1_document_with_probed_asset(2_000);
    in1_assume(&mut assumed, 2_000);
    let encoded = serde_json::to_string(&assumed).unwrap();
    assert!(encoded.contains("\"assumed_from\""));
    assert_eq!(serde_json::from_str::<Document>(&encoded).unwrap(), assumed);
}

#[test]
fn in1_a_hand_edited_assumed_from_is_rejected_on_load() {
    let mut document = in1_document_with_probed_asset(2_000);
    in1_assume(&mut document, 2_000);
    let mut saved = serde_json::to_value(&document).unwrap();
    saved["media_pool"][0]["assumed_from"]["confidence_basis_points"] = serde_json::json!(10_001);

    // `ColorDescription`'s `deserialize_confidence_basis_points` fires before
    // `validate_asset` is ever called, so the hand edit dies at load.
    let error = serde_json::from_value::<Document>(saved).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("colour confidence must be in 0..=10000 basis points"),
        "unexpected error: {error}"
    );
}

// ============================================================================
// MO1 Part A3b — R11/R12: the `ThreePointEdit` composition row plus the R11
// kernel property tests (shift identity, key-count preservation).
// ============================================================================

fn linear_curve(points: &[(i64, i64)]) -> AutomationCurve {
    AutomationCurve {
        motion: None,
        keyframes: points
            .iter()
            .map(|(at, value)| Keyframe {
                at: TimeCode(*at),
                value: *value,
                interpolation: KeyframeInterpolation::Linear,
                tangent_in: 0,
                tangent_out: 0,
            })
            .collect(),
    }
}

fn hold_curve(points: &[(i64, i64)]) -> AutomationCurve {
    AutomationCurve {
        motion: None,
        keyframes: points
            .iter()
            .map(|(at, value)| Keyframe {
                at: TimeCode(*at),
                value: *value,
                interpolation: KeyframeInterpolation::Hold,
                tangent_in: 0,
                tangent_out: 0,
            })
            .collect(),
    }
}

/// R12 `ThreePointEdit` row, covered by composition: the insert splits the
/// straddled clip at the record point, so both halves route through R11 like
/// `SplitClip` — and the post-split ripple moves them without a rebase.
#[test]
fn three_point_insert_routes_split_halves_through_keep_outside() {
    let mut doc = document_with_butt_joined_clips();
    // Clip 1: source 50..100, 50 frames at 0..50.
    let colour = linear_curve(&[(0, 0), (49, 4_720)]);
    let toggle = hold_curve(&[(0, 1), (24, 1), (25, 0), (49, 0)]);
    let ramp = linear_curve(&[(0, 0), (49, -490)]);
    Operation::AddEffect {
        clip: ClipId(1),
        effect: Effect {
            enabled: true,
            enabled_curve: Some(toggle.clone()),
            id: EffectId(1),
            name: "primary_correction".to_owned(),
            parameters: BTreeMap::from([(
                "exposure_milli_stops".to_owned(),
                ParamValue::Integer(0),
            )]),
            keyframes: BTreeMap::from([("exposure_milli_stops".to_owned(), colour.clone())]),
        },
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    doc.tracks[0].clips[0].enabled_curve = Some(Box::new(toggle.clone()));
    Operation::SetClipGainEnvelope {
        clip: ClipId(1),
        curve: Some(ramp.clone()),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();

    Operation::ThreePointEdit {
        track: TrackId(1),
        asset: AssetId(1),
        source_in: Some(TimeCode(300)),
        source_out: Some(TimeCode(310)),
        timeline_in: Some(TimeCode(25)),
        timeline_out: None,
        mode: ThreePointMode::Insert,
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();

    let half = |doc: &Document, source_start: i64| {
        doc.tracks
            .iter()
            .flat_map(|track| &track.clips)
            .find(|clip| clip.source_range.start == TimeCode(source_start))
            .unwrap()
            .clone()
    };
    // Left half: split with `delta_local` zero, never rippled — identity.
    let left = half(&doc, 50);
    assert_eq!(left.timeline_start, TimeCode(0));
    assert_eq!(left.effects[0].keyframes["exposure_milli_stops"], colour);
    assert_eq!(left.effects[0].enabled_curve.clone().unwrap(), toggle);
    assert_eq!(*left.enabled_curve.clone().unwrap(), toggle);
    // Right half: split with offset 25, then rippled 25 → 35 with no rebase.
    let right = half(&doc, 75);
    assert_eq!(right.timeline_start, TimeCode(35));
    assert_eq!(
        right.effects[0].keyframes["exposure_milli_stops"]
            .keyframes
            .iter()
            .map(|key| (key.at.0, key.value))
            .collect::<Vec<_>>(),
        vec![(-25, 0), (24, 4_720)]
    );
    for local in 0..25 {
        let before = TimeCode(local + 25);
        let at = TimeCode(local);
        assert_eq!(
            right.effects[0].keyframes["exposure_milli_stops"].value_at(at),
            colour.value_at(before),
            "colour at right-local {local}"
        );
        assert_eq!(
            right.audio_gain_curve.as_deref().unwrap().value_at(at),
            ramp.value_at(before),
            "envelope at right-local {local}"
        );
        assert_eq!(
            right.enabled_curve.as_ref().unwrap().value_at(at),
            toggle.value_at(before),
            "clip toggle at right-local {local}"
        );
    }
    doc.validate().unwrap();
}

proptest! {
    /// MO1 R11: shifting by zero is the identity — keys, values, shape.
    #[test]
    fn keep_outside_shift_by_zero_is_identity(
        pairs in prop::collection::vec((-500_i64..500, -1_000_000_i64..1_000_000), 1..8),
    ) {
        let curve = unique_curve(&pairs);
        prop_assert_eq!(
            kinewright_core::rebase_clip_curve_keep_outside(&curve, TimeCode::ZERO),
            curve
        );
    }

    /// MO1 R11: a shift preserves the key count and every payload byte,
    /// moving positions by `-delta_local` (signed, saturating).
    #[test]
    fn keep_outside_shift_preserves_count_and_payload(
        pairs in prop::collection::vec((-500_i64..500, -1_000_000_i64..1_000_000), 1..8),
        delta in -500_i64..500,
    ) {
        let curve = unique_curve(&pairs);
        let shifted =
            kinewright_core::rebase_clip_curve_keep_outside(&curve, TimeCode(delta));
        prop_assert_eq!(shifted.keyframes.len(), curve.keyframes.len());
        for (got, want) in shifted.keyframes.iter().zip(curve.keyframes.iter()) {
            prop_assert_eq!(got.at.0, want.at.0.saturating_sub(delta));
            prop_assert_eq!(got.value, want.value);
            prop_assert_eq!(got.interpolation, want.interpolation);
            prop_assert_eq!(got.tangent_in, want.tangent_in);
            prop_assert_eq!(got.tangent_out, want.tangent_out);
        }
    }
}

fn unique_curve(pairs: &[(i64, i64)]) -> AutomationCurve {
    let mut deduped = BTreeMap::new();
    for (at, value) in pairs {
        deduped.insert(*at, *value);
    }
    AutomationCurve {
        motion: None,
        keyframes: deduped
            .into_iter()
            .enumerate()
            .map(|(index, (at, value))| Keyframe {
                at: TimeCode(at),
                value,
                interpolation: if index % 2 == 0 {
                    KeyframeInterpolation::Linear
                } else {
                    KeyframeInterpolation::Hold
                },
                tangent_in: value % 7,
                tangent_out: value % 13,
            })
            .collect(),
    }
}

/// MO1 R18: `SetClipEnabledCurve` follows the AU4 nullable-required wire
/// pattern exactly — omission fails, `null` clears, the schema requires it.
#[test]
fn clip_enabled_curve_follows_the_nullable_required_wire_pattern() {
    let omitted = serde_json::json!({ "SetClipEnabledCurve": { "clip": 1 } });
    let error = serde_json::from_value::<Operation>(omitted).unwrap_err();
    assert!(
        error.to_string().contains("missing field `curve`"),
        "an omitted curve must be an error, got {error}"
    );
    assert_eq!(
        serde_json::from_value::<Operation>(serde_json::json!({
            "SetClipEnabledCurve": { "clip": 1, "curve": null }
        }))
        .unwrap(),
        Operation::SetClipEnabledCurve {
            clip: ClipId(1),
            curve: None,
        }
    );

    let schema = serde_json::to_value(schemars::schema_for!(Operation)).unwrap();
    let variants = schema["oneOf"].as_array().expect("a oneOf of variants");
    let payload = variants
        .iter()
        .find(|variant| variant["properties"].get("SetClipEnabledCurve").is_some())
        .unwrap_or_else(|| panic!("SetClipEnabledCurve is a variant"))
        .get("properties")
        .and_then(|properties| properties.get("SetClipEnabledCurve"))
        .expect("the variant's payload");
    let required = payload["required"]
        .as_array()
        .expect("a published required list");
    assert!(
        required.iter().any(|entry| entry == "curve"),
        "SetClipEnabledCurve must publish curve as required, got {required:?}"
    );
    // The null branch survives `RequiredNullableCurve` (AU4 §2.5 rule 28).
    let curve_schema = &payload["properties"]["curve"];
    assert!(
        curve_schema.to_string().contains("null"),
        "the curve schema must keep its null branch, got {curve_schema}"
    );
}

#[test]
fn current_journal_shape_is_tagged_and_strict() {
    let command = JournalCommand::DoBatchCoalesced {
        operations: vec![Operation::MoveClip {
            clip: ClipId(1),
            to_track: TrackId(1),
            to: TimeCode(12),
        }],
        coalesce_key: "drag".to_owned(),
    };
    let mut wire = serde_json::to_value(&command).unwrap();
    assert_eq!(wire["command"], "DoBatchCoalesced");
    assert_eq!(
        serde_json::from_value::<JournalCommand>(wire.clone()).unwrap(),
        command
    );
    wire["payload"]["extra"] = serde_json::json!(true);
    assert!(
        serde_json::from_value::<JournalCommand>(wire)
            .unwrap_err()
            .to_string()
            .contains("unknown field")
    );
    assert!(serde_json::from_str::<JournalCommand>(r#"{"DoBatch":[]}"#).is_err());
}

#[test]
fn effect_alias_is_an_unknown_effect_and_does_not_edit_the_document() {
    let original = document_with_one_clip();
    let mut document = original.clone();
    let operation = Operation::AddEffect {
        clip: ClipId(1),
        effect: Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(7),
            name: "color_grade".to_owned(),
            parameters: BTreeMap::new(),
            keyframes: BTreeMap::new(),
        },
    };
    assert_eq!(
        operation.apply(&mut document),
        Err(OpError::UnknownEffect("color_grade".to_owned()))
    );
    assert_eq!(document, original);
}

#[test]
#[allow(clippy::too_many_lines)]
fn model_screen_and_floor_contracts_match_schema_descriptors_and_actor() {
    use kinewright_core::{
        CompositeId, IncidentFamily, IncidentSubject, MODEL_FLOOR_EFFECT, ModelAsset, ModelAssetId,
        ModelClip, ModelFloorLook, ModelScreen, SolidColor, TimelineRevision, is_audio_effect,
    };

    let schema = serde_json::to_value(schema_for!(Operation)).unwrap();
    let variants = schema["oneOf"].as_array().expect("a oneOf of variants");
    assert_eq!(variants.len(), 97, "Operation schema publishes 97 variants");
    let set_screen = variants
        .iter()
        .find(|variant| variant["properties"].get("SetModelScreen").is_some())
        .expect("SetModelScreen is a variant")["properties"]["SetModelScreen"]
        .clone();
    let required = set_screen["required"]
        .as_array()
        .expect("SetModelScreen publishes required fields");
    assert!(required.iter().any(|field| field == "clip"));
    assert!(required.iter().any(|field| field == "screen"));
    assert!(
        set_screen["properties"]["screen"]
            .to_string()
            .contains("null"),
        "SetModelScreen.screen keeps its explicit null branch"
    );

    assert_eq!(EFFECT_DESCRIPTORS.len(), 35);
    assert!(!is_audio_effect(MODEL_FLOOR_EFFECT));
    let floor_descriptor =
        effect_descriptor(MODEL_FLOOR_EFFECT).expect("model_floor must be registered");
    let expected_rows = [
        ("height_basis_points", -30_000, 30_000, 0),
        ("tilt_tenths", -800, 800, 0),
        ("opacity_basis_points", 0, 10_000, 4_500),
        ("softness_basis_points", 0, 5_000, 600),
    ];
    assert_eq!(floor_descriptor.parameters.len(), expected_rows.len());
    for (row, (name, min, max, neutral)) in floor_descriptor.parameters.iter().zip(expected_rows) {
        assert_eq!(row.name, name);
        assert_eq!(row.min, min);
        assert_eq!(row.max, max);
        assert_eq!(row.neutral, neutral);
        assert_eq!(row.uniform, EffectUniform::Model);
    }
    let defaults = ModelFloorLook::default().parameters();
    assert_eq!(defaults.len(), expected_rows.len());
    for (name, _, _, neutral) in expected_rows {
        assert_eq!(defaults.get(name), Some(&ParamValue::Integer(neutral)));
    }

    let part = "Display#abcdabcdabcdabcdabcdabcdabcdabcd";
    let screen = ModelScreen {
        part: part.to_owned(),
        shot: CompositeId(1),
    };
    assert_eq!(
        OpError::ModelPartMissing {
            clip: ClipId(1),
            part: part.to_owned(),
        }
        .incident_family(),
        IncidentFamily::Missing
    );
    for candidate in [Some(screen.clone()), None] {
        assert_eq!(
            Operation::SetModelScreen {
                clip: ClipId(1),
                screen: candidate,
            }
            .incident_subject(),
            IncidentSubject::Clip(ClipId(1))
        );
    }

    let asset = ModelAsset {
        id: ModelAssetId(1),
        sha256: "a".repeat(64),
        title: "Phone".to_owned(),
        byte_len: 144,
        source_path: "phone.glb".to_owned(),
        triangles: 2,
        animation: None,
        ignored_extensions: Vec::new(),
        parts: Some(vec![part.to_owned()]),
        cameras: None,
    };
    let core = super::spawn_actor(empty_timeline(Rational::new(30, 1).unwrap())).unwrap();
    let Event::DocumentChanged { doc, revision, .. } = core
        .request(Command::DoBatch(vec![
            Operation::AddModelAsset { asset },
            Operation::AddComposite {
                composite: CompositeId(1),
                name: "Screen".to_owned(),
            },
            Operation::AddComposite {
                composite: CompositeId(2),
                name: "Outer".to_owned(),
            },
            Operation::AddTrack {
                track: Track {
                    id: TrackId(2),
                    kind: TrackKind::Video,
                    name: None,
                    sync_lock: true,
                    clips: Vec::new(),
                },
            }
            .inside(CompositeId(2)),
            Operation::AddModelClip {
                model_asset: ModelAssetId(1),
                track: TrackId(1),
                timeline_start: TimeCode(0),
                duration: TimeCode(40),
                effects: Vec::new(),
            },
            Operation::AddModelClip {
                model_asset: ModelAssetId(1),
                track: TrackId(2),
                timeline_start: TimeCode(0),
                duration: TimeCode(40),
                effects: Vec::new(),
            }
            .inside(CompositeId(2)),
            Operation::AddSolidClip {
                track: TrackId(1),
                timeline_start: TimeCode(50),
                duration: TimeCode(20),
                color: SolidColor { r: 8, g: 16, b: 24 },
            },
        ]))
        .unwrap()
    else {
        panic!("setup batch must succeed");
    };
    let main_model = doc.tracks[0].clips[0].id;
    let solid_clip = doc.tracks[0].clips[1].id;
    let nested_model = doc.composite(CompositeId(2)).unwrap().tracks[0].clips[0].id;

    let set_main = Operation::SetModelScreen {
        clip: main_model,
        screen: Some(screen.clone()),
    };
    assert!(matches!(
        core.request(Command::DoIfRevision {
            expected: TimelineRevision(revision.0 + 1),
            operation: set_main.clone(),
            token: None,
        })
        .unwrap(),
        Event::RevisionConflict { .. }
    ));
    let Event::DocumentChanged { doc, revision, .. } = core
        .request(Command::DoIfRevision {
            expected: revision,
            operation: set_main.clone(),
            token: None,
        })
        .unwrap()
    else {
        panic!("current revision SetModelScreen must succeed");
    };
    assert_eq!(
        doc.clip(main_model).unwrap().content,
        ClipContent::Model(ModelClip::Screen {
            asset: ModelAssetId(1),
            screen: Box::new(screen.clone()),
        })
    );

    let scoped_set = Operation::SetModelScreen {
        clip: nested_model,
        screen: Some(screen.clone()),
    }
    .inside(CompositeId(2));
    let Event::DocumentChanged { doc, revision, .. } = core
        .request(Command::DoIfRevision {
            expected: revision,
            operation: scoped_set.clone(),
            token: None,
        })
        .unwrap()
    else {
        panic!("scoped SetModelScreen inside composite must succeed");
    };
    assert_eq!(
        doc.composite(CompositeId(2)).unwrap().tracks[0].clips[0]
            .content
            .model_screen(),
        Some(&screen)
    );

    // Self-cycle and wrong part both refuse without changing revision or document.
    let before = doc;
    let cycle = Operation::SetModelScreen {
        clip: nested_model,
        screen: Some(ModelScreen {
            part: part.to_owned(),
            shot: CompositeId(2),
        }),
    }
    .inside(CompositeId(2));
    assert!(matches!(
        core.request(Command::Do(cycle)).unwrap(),
        Event::OpRejected {
            error: OpError::CompositeContainsItself(CompositeId(2)),
            ..
        }
    ));
    let missing = Operation::SetModelScreen {
        clip: main_model,
        screen: Some(ModelScreen {
            part: "Other#abcdabcdabcdabcdabcdabcdabcdabcd".to_owned(),
            shot: CompositeId(1),
        }),
    };
    assert!(matches!(
        core.request(Command::Do(missing)).unwrap(),
        Event::OpRejected {
            error: OpError::ModelPartMissing { clip, .. },
            ..
        } if clip == main_model
    ));
    let Event::QueryResult(QueryResult::Snapshot {
        revision: unchanged_rev,
        document: unchanged_doc,
    }) = core.request(Command::Query(Query::Snapshot)).unwrap()
    else {
        panic!("snapshot query");
    };
    assert_eq!(unchanged_rev, revision);
    assert_eq!(unchanged_doc, before);

    // Floor effect: add, animate, inspect, refuse copy to non-model clip.
    let floor_batch = vec![
        Operation::AddEffect {
            clip: main_model,
            effect: Effect {
                id: EffectId(2),
                name: MODEL_FLOOR_EFFECT.to_owned(),
                parameters: ModelFloorLook {
                    height_basis_points: -250,
                    tilt_tenths: 120,
                    opacity_basis_points: 6_000,
                    softness_basis_points: 900,
                }
                .parameters(),
                keyframes: BTreeMap::new(),
                enabled: true,
                enabled_curve: None,
            },
        },
        Operation::UpsertEffectKeyframe {
            clip: main_model,
            effect: EffectId(2),
            name: "opacity_basis_points".to_owned(),
            key: Keyframe {
                at: TimeCode(15),
                value: 2_500,
                interpolation: KeyframeInterpolation::Linear,
                tangent_in: 0,
                tangent_out: 0,
            },
        },
    ];
    let Event::DocumentChanged { doc, .. } =
        core.request(Command::DoBatch(floor_batch.clone())).unwrap()
    else {
        panic!("floor effect batch must succeed");
    };
    assert_eq!(
        ModelFloorLook::of(&doc.clip(main_model).unwrap().effects),
        Some(ModelFloorLook {
            height_basis_points: -250,
            tilt_tenths: 120,
            opacity_basis_points: 6_000,
            softness_basis_points: 900,
        })
    );
    assert!(matches!(
        core.request(Command::Do(Operation::CopyClipAttributes {
            from_clip: main_model,
            to_clip: solid_clip,
            names: Some(vec![MODEL_FLOOR_EFFECT.to_owned()]),
            include_keyframes: true,
        }))
        .unwrap(),
        Event::OpRejected {
            error: OpError::InvalidModel { .. },
            ..
        }
    ));

    let Event::DocumentChanged { replayed, .. } = core.request(Command::Undo).unwrap() else {
        panic!("undo floor batch");
    };
    assert_eq!(replayed.as_deref(), Some(floor_batch.as_slice()));
    let Event::DocumentChanged { replayed, .. } = core.request(Command::Undo).unwrap() else {
        panic!("undo scoped screen");
    };
    assert_eq!(replayed.as_deref(), Some(std::slice::from_ref(&scoped_set)));
    let Event::DocumentChanged { replayed, .. } = core.request(Command::Redo).unwrap() else {
        panic!("redo scoped screen");
    };
    assert_eq!(replayed.as_deref(), Some(std::slice::from_ref(&scoped_set)));
    let Event::DocumentChanged { replayed, .. } = core.request(Command::Redo).unwrap() else {
        panic!("redo floor batch");
    };
    assert_eq!(replayed.as_deref(), Some(floor_batch.as_slice()));
    assert_eq!(
        set_main.incident_subject(),
        IncidentSubject::Clip(main_model)
    );
}

fn assert_model_camera_schema_and_shutter_descriptor() {
    use kinewright_core::{
        IncidentFamily, IncidentSubject, MODEL_SHUTTER_EFFECT, MatchedCamera, ModelCamera,
        ModelShutterLook, is_audio_effect,
    };

    let schema = serde_json::to_value(schema_for!(Operation)).unwrap();
    let variants = schema["oneOf"].as_array().expect("a oneOf of variants");
    assert_eq!(variants.len(), 97, "Operation schema publishes 97 variants");
    let set_camera = variants
        .iter()
        .find(|variant| variant["properties"].get("SetModelCamera").is_some())
        .expect("SetModelCamera is a variant")["properties"]["SetModelCamera"]
        .clone();
    let required = set_camera["required"]
        .as_array()
        .expect("SetModelCamera publishes required fields");
    assert!(required.iter().any(|field| field == "clip"));
    assert!(required.iter().any(|field| field == "camera"));
    assert!(
        set_camera["properties"]["camera"]
            .to_string()
            .contains("null"),
        "SetModelCamera.camera keeps its explicit null branch"
    );
    assert!(
        serde_json::from_value::<Operation>(serde_json::json!({"SetModelCamera": {"clip": 1}}))
            .is_err()
    );

    assert_eq!(EFFECT_DESCRIPTORS.len(), 35);
    assert!(!is_audio_effect(MODEL_SHUTTER_EFFECT));
    let shutter_descriptor =
        effect_descriptor(MODEL_SHUTTER_EFFECT).expect("model_shutter must be registered");
    assert_eq!(shutter_descriptor.parameters.len(), 1);
    let row = &shutter_descriptor.parameters[0];
    assert_eq!(
        (row.name, row.min, row.max, row.neutral, row.uniform),
        ("shutter_degrees", 0, 360, 0, EffectUniform::Model)
    );
    let defaults = ModelShutterLook::default().parameters();
    assert_eq!(defaults.len(), 1);
    assert_eq!(
        defaults.get("shutter_degrees"),
        Some(&ParamValue::Integer(0))
    );

    let key = "Dolly#123456789abcdef0123456789abcdef0";
    assert_eq!(
        OpError::ModelCameraMissing {
            clip: ClipId(1),
            key: key.to_owned(),
        }
        .incident_family(),
        IncidentFamily::Missing
    );
    let matched = MatchedCamera {
        lens_um: 35_000,
        tilt_mdeg: -8_500,
        yaw_mdeg: -2_250,
        roll_mdeg: 150,
        center_x_ppm: 500_000,
        center_y_ppm: 500_000,
    };
    for candidate in [
        Some(ModelCamera::Matched(matched)),
        Some(ModelCamera::File {
            key: key.to_owned(),
        }),
        None,
    ] {
        let op = Operation::SetModelCamera {
            clip: ClipId(1),
            camera: candidate,
        };
        assert_eq!(op.incident_subject(), IncidentSubject::Clip(ClipId(1)));
        let encoded = serde_json::to_string(&JournalCommand::Do(op.clone())).unwrap();
        let parsed: JournalCommand = serde_json::from_str(&encoded).unwrap();
        assert_eq!(parsed, JournalCommand::Do(op));
    }
}

fn setup_camera_contract_actor(
    part: &str,
    camera_key: &str,
) -> (
    Core,
    kinewright_core::TimelineRevision,
    ClipId,
    ClipId,
    ClipId,
    ClipId,
) {
    use kinewright_core::{CompositeId, ModelAsset, ModelAssetId, SolidColor};

    let asset = ModelAsset {
        id: ModelAssetId(1),
        sha256: "b".repeat(64),
        title: "CameraRig".to_owned(),
        byte_len: 152,
        source_path: "rig.glb".to_owned(),
        triangles: 2,
        animation: Some("Move".to_owned()),
        ignored_extensions: Vec::new(),
        parts: Some(vec![part.to_owned()]),
        cameras: Some(vec![camera_key.to_owned()]),
    };
    let core = super::spawn_actor(empty_timeline(Rational::new(24, 1).unwrap())).unwrap();
    let Event::DocumentChanged { doc, revision, .. } = core
        .request(Command::DoBatch(vec![
            Operation::AddModelAsset { asset },
            Operation::AddComposite {
                composite: CompositeId(1),
                name: "Screen".to_owned(),
            },
            Operation::AddComposite {
                composite: CompositeId(2),
                name: "Stage".to_owned(),
            },
            Operation::AddTrack {
                track: Track {
                    id: TrackId(2),
                    kind: TrackKind::Video,
                    name: None,
                    sync_lock: true,
                    clips: Vec::new(),
                },
            }
            .inside(CompositeId(2)),
            Operation::AddModelClip {
                model_asset: ModelAssetId(1),
                track: TrackId(1),
                timeline_start: TimeCode(0),
                duration: TimeCode(40),
                effects: Vec::new(),
            },
            Operation::AddModelClip {
                model_asset: ModelAssetId(1),
                track: TrackId(1),
                timeline_start: TimeCode(50),
                duration: TimeCode(40),
                effects: Vec::new(),
            },
            Operation::AddSolidClip {
                track: TrackId(1),
                timeline_start: TimeCode(100),
                duration: TimeCode(20),
                color: SolidColor { r: 8, g: 16, b: 24 },
            },
            Operation::AddModelClip {
                model_asset: ModelAssetId(1),
                track: TrackId(2),
                timeline_start: TimeCode(0),
                duration: TimeCode(40),
                effects: Vec::new(),
            }
            .inside(CompositeId(2)),
        ]))
        .unwrap()
    else {
        panic!("camera setup batch must succeed");
    };
    let main_model = doc.tracks[0].clips[0].id;
    let second_model = doc.tracks[0].clips[1].id;
    let solid_clip = doc.tracks[0].clips[2].id;
    let nested_model = doc.composite(CompositeId(2)).unwrap().tracks[0].clips[0].id;
    (
        core,
        revision,
        main_model,
        second_model,
        solid_clip,
        nested_model,
    )
}

fn assert_camera_refusals_keep_snapshot(
    core: &Core,
    revision: kinewright_core::TimelineRevision,
    before: &Document,
    main_model: ClipId,
    solid_clip: ClipId,
    matched: &kinewright_core::ModelCamera,
) {
    use kinewright_core::{MatchedCamera, ModelCamera};

    let missing_cam = Operation::SetModelCamera {
        clip: main_model,
        camera: Some(ModelCamera::File {
            key: "Ghost#123456789abcdef0123456789abcdef0".to_owned(),
        }),
    };
    assert!(matches!(
        core.request(Command::Do(missing_cam)).unwrap(),
        Event::OpRejected {
            error: OpError::ModelCameraMissing { clip, .. },
            ..
        } if clip == main_model
    ));
    let bad_bounds = Operation::SetModelCamera {
        clip: main_model,
        camera: Some(ModelCamera::Matched(MatchedCamera {
            lens_um: 9_999,
            tilt_mdeg: 0,
            yaw_mdeg: 0,
            roll_mdeg: 0,
            center_x_ppm: 500_000,
            center_y_ppm: 500_000,
        })),
    };
    assert!(matches!(
        core.request(Command::Do(bad_bounds)).unwrap(),
        Event::OpRejected {
            error: OpError::InvalidModel { clip, .. },
            ..
        } if clip == main_model
    ));
    assert!(matches!(
        core.request(Command::Do(Operation::SetModelCamera {
            clip: solid_clip,
            camera: Some(matched.clone()),
        }))
        .unwrap(),
        Event::OpRejected {
            error: OpError::InvalidModel { clip, .. },
            ..
        } if clip == solid_clip
    ));
    let Event::QueryResult(QueryResult::Snapshot {
        revision: unchanged_rev,
        document: unchanged_doc,
    }) = core.request(Command::Query(Query::Snapshot)).unwrap()
    else {
        panic!("snapshot query");
    };
    assert_eq!(unchanged_rev, revision);
    assert_eq!(unchanged_doc.as_ref(), before);
}

fn apply_shutter_and_screen_batch(
    core: &Core,
    clips: [ClipId; 3],
    file_cam: &kinewright_core::ModelCamera,
    matched: &kinewright_core::ModelCamera,
    screen: &kinewright_core::ModelScreen,
) -> Vec<Operation> {
    use kinewright_core::{MODEL_SHUTTER_EFFECT, ModelShutterLook};

    let [main_model, second_model, solid_clip] = clips;
    let shutter_and_screen = vec![
        Operation::SetModelScreen {
            clip: main_model,
            screen: Some(screen.clone()),
        },
        Operation::InsertEffect {
            clip: main_model,
            index: 1,
            effect: Effect {
                id: EffectId(2),
                name: MODEL_SHUTTER_EFFECT.to_owned(),
                parameters: ModelShutterLook {
                    shutter_degrees: 180,
                }
                .parameters(),
                keyframes: BTreeMap::new(),
                enabled: true,
                enabled_curve: None,
            },
        },
        Operation::UpsertEffectKeyframe {
            clip: main_model,
            effect: EffectId(2),
            name: "shutter_degrees".to_owned(),
            key: Keyframe {
                at: TimeCode(12),
                value: 270,
                interpolation: KeyframeInterpolation::Linear,
                tangent_in: 0,
                tangent_out: 0,
            },
        },
        Operation::SetModelCamera {
            clip: second_model,
            camera: Some(matched.clone()),
        },
        Operation::CopyClipAttributes {
            from_clip: main_model,
            to_clip: second_model,
            names: Some(vec![MODEL_SHUTTER_EFFECT.to_owned()]),
            include_keyframes: true,
        },
    ];
    let Event::DocumentChanged { doc, .. } = core
        .request(Command::DoBatch(shutter_and_screen.clone()))
        .unwrap()
    else {
        panic!("shutter and screen batch must succeed");
    };
    let main = doc.clip(main_model).unwrap();
    assert_eq!(main.content.model_camera(), Some(file_cam));
    assert_eq!(main.content.model_screen(), Some(screen));
    assert_eq!(
        ModelShutterLook::of(&main.effects),
        Some(ModelShutterLook {
            shutter_degrees: 180
        })
    );
    let second = doc.clip(second_model).unwrap();
    assert_eq!(second.content.model_camera(), Some(matched));
    assert_eq!(
        ModelShutterLook::of(&second.effects),
        Some(ModelShutterLook {
            shutter_degrees: 180
        })
    );
    assert!(matches!(
        core.request(Command::Do(Operation::CopyClipAttributes {
            from_clip: main_model,
            to_clip: solid_clip,
            names: Some(vec![MODEL_SHUTTER_EFFECT.to_owned()]),
            include_keyframes: true,
        }))
        .unwrap(),
        Event::OpRejected {
            error: OpError::InvalidModel { .. },
            ..
        }
    ));
    shutter_and_screen
}

fn assert_camera_undo_redo_replay(
    core: &Core,
    main_model: ClipId,
    scoped_set: &Operation,
    shutter_and_screen: &[Operation],
    expected: (
        &kinewright_core::ModelCamera,
        &kinewright_core::ModelCamera,
        &kinewright_core::ModelScreen,
    ),
) {
    use kinewright_core::CompositeId;

    let (file_cam, matched, screen) = expected;
    let Event::DocumentChanged { replayed, .. } = core.request(Command::Undo).unwrap() else {
        panic!("undo shutter batch");
    };
    assert_eq!(replayed.as_deref(), Some(shutter_and_screen));
    let Event::DocumentChanged { replayed, .. } = core.request(Command::Undo).unwrap() else {
        panic!("undo scoped camera");
    };
    assert_eq!(replayed.as_deref(), Some(std::slice::from_ref(scoped_set)));
    let Event::DocumentChanged { doc, replayed, .. } = core.request(Command::Redo).unwrap() else {
        panic!("redo scoped camera");
    };
    assert_eq!(replayed.as_deref(), Some(std::slice::from_ref(scoped_set)));
    assert_eq!(
        doc.composite(CompositeId(2)).unwrap().tracks[0].clips[0]
            .content
            .model_camera(),
        Some(matched)
    );
    let Event::DocumentChanged { doc, replayed, .. } = core.request(Command::Redo).unwrap() else {
        panic!("redo shutter batch");
    };
    assert_eq!(replayed.as_deref(), Some(shutter_and_screen));
    assert_eq!(
        doc.clip(main_model).unwrap().content.model_camera(),
        Some(file_cam)
    );
    assert_eq!(
        doc.clip(main_model).unwrap().content.model_screen(),
        Some(screen)
    );
}

#[test]
fn model_camera_and_shutter_contracts_match_schema_descriptors_and_actor() {
    use kinewright_core::{
        CompositeId, MatchedCamera, ModelAssetId, ModelCamera, ModelClip, ModelScreen,
        TimelineRevision,
    };

    assert_model_camera_schema_and_shutter_descriptor();
    let part = "Display#abcdabcdabcdabcdabcdabcdabcdabcd";
    let key = "Dolly#123456789abcdef0123456789abcdef0";
    let (core, revision, main_model, second_model, solid_clip, nested_model) =
        setup_camera_contract_actor(part, key);

    let file_cam = ModelCamera::File {
        key: key.to_owned(),
    };
    let matched = ModelCamera::Matched(MatchedCamera {
        lens_um: 45_500,
        tilt_mdeg: -12_000,
        yaw_mdeg: -3_500,
        roll_mdeg: 250,
        center_x_ppm: -100_000,
        center_y_ppm: 500_000,
    });
    let screen = ModelScreen {
        part: part.to_owned(),
        shot: CompositeId(1),
    };

    let set_main = Operation::SetModelCamera {
        clip: main_model,
        camera: Some(file_cam.clone()),
    };
    assert!(matches!(
        core.request(Command::DoIfRevision {
            expected: TimelineRevision(revision.0 + 1),
            operation: set_main.clone(),
            token: None,
        })
        .unwrap(),
        Event::RevisionConflict { .. }
    ));
    let Event::DocumentChanged { doc, revision, .. } = core
        .request(Command::DoIfRevision {
            expected: revision,
            operation: set_main,
            token: None,
        })
        .unwrap()
    else {
        panic!("current revision SetModelCamera must succeed");
    };
    assert_eq!(
        doc.clip(main_model).unwrap().content,
        ClipContent::Model(ModelClip::Camera {
            asset: ModelAssetId(1),
            camera: Box::new(file_cam.clone()),
            screen: None,
        })
    );

    let scoped_set = Operation::SetModelCamera {
        clip: nested_model,
        camera: Some(matched.clone()),
    }
    .inside(CompositeId(2));
    let Event::DocumentChanged { doc, revision, .. } = core
        .request(Command::DoIfRevision {
            expected: revision,
            operation: scoped_set.clone(),
            token: None,
        })
        .unwrap()
    else {
        panic!("scoped SetModelCamera inside composite must succeed");
    };
    assert_eq!(
        doc.composite(CompositeId(2)).unwrap().tracks[0].clips[0]
            .content
            .model_camera(),
        Some(&matched)
    );

    assert_camera_refusals_keep_snapshot(&core, revision, &doc, main_model, solid_clip, &matched);
    let shutter_and_screen = apply_shutter_and_screen_batch(
        &core,
        [main_model, second_model, solid_clip],
        &file_cam,
        &matched,
        &screen,
    );
    assert_camera_undo_redo_replay(
        &core,
        main_model,
        &scoped_set,
        &shutter_and_screen,
        (&file_cam, &matched, &screen),
    );
}

#[test]
#[allow(clippy::too_many_lines)]
fn blender_scene_contracts_match_schema_and_actor() {
    use kinewright_core::{
        BlenderScene, BlenderSceneId, CompositeId, IncidentFamily, IncidentSubject,
        TimelineRevision,
    };

    let schema = serde_json::to_value(schema_for!(Operation)).unwrap();
    let variants = schema["oneOf"].as_array().expect("a oneOf of variants");
    assert_eq!(variants.len(), 97, "Operation schema publishes 97 variants");
    let set_scene = variants
        .iter()
        .find(|variant| variant["properties"].get("SetBlenderScene").is_some())
        .expect("SetBlenderScene is a variant")["properties"]["SetBlenderScene"]
        .clone();
    let required = set_scene["required"]
        .as_array()
        .expect("SetBlenderScene publishes required fields");
    assert!(required.iter().any(|field| field == "scene"));
    assert!(required.iter().any(|field| field == "previous_sha256"));
    assert!(
        set_scene["properties"]["previous_sha256"]
            .to_string()
            .contains("null"),
        "SetBlenderScene.previous_sha256 keeps its explicit null branch"
    );

    let first = BlenderScene {
        id: BlenderSceneId(7),
        sha256: "a".repeat(64),
        byte_len: 1024,
        title: "Kitchen".to_owned(),
        source_path: "/offline/kitchen.blend".to_owned(),
    };
    let updated = BlenderScene {
        sha256: "b".repeat(64),
        byte_len: 2048,
        title: "Kitchen v2".to_owned(),
        ..first.clone()
    };
    assert!(
        serde_json::from_value::<Operation>(serde_json::json!({
            "SetBlenderScene": {"scene": first}
        }))
        .is_err(),
        "SetBlenderScene requires explicit previous_sha256"
    );
    assert!(
        serde_json::from_value::<Operation>(serde_json::json!({
            "SetBlenderScene": {
                "scene": first,
                "previous_sha256": null,
                "scripts_allowed": true
            }
        }))
        .is_err(),
        "SetBlenderScene rejects unknown fields"
    );

    for (error, family) in [
        (
            OpError::InvalidBlenderScene {
                scene: first.id,
                reason: "bad",
            },
            IncidentFamily::Malformed,
        ),
        (OpError::TooManyBlenderScenes, IncidentFamily::Bounds),
        (
            OpError::DuplicateBlenderScene(first.id),
            IncidentFamily::Duplicate,
        ),
        (
            OpError::UnknownBlenderScene(first.id),
            IncidentFamily::Missing,
        ),
        (
            OpError::StaleBlenderScene(first.id),
            IncidentFamily::Structure,
        ),
        (OpError::BlenderSceneInComposite, IncidentFamily::Malformed),
    ] {
        assert_eq!(error.incident_family(), family);
    }

    let add = Operation::SetBlenderScene {
        scene: first.clone(),
        previous_sha256: None,
    };
    let replace = Operation::SetBlenderScene {
        scene: updated.clone(),
        previous_sha256: Some(first.sha256.clone()),
    };
    for op in [&add, &replace] {
        assert_eq!(op.incident_subject(), IncidentSubject::Project);
        let encoded = serde_json::to_string(&JournalCommand::Do(op.clone())).unwrap();
        let parsed: JournalCommand = serde_json::from_str(&encoded).unwrap();
        assert_eq!(parsed, JournalCommand::Do(op.clone()));
    }

    let fps = Rational::new(30, 1).unwrap();
    let core = super::spawn_actor(empty_timeline(fps)).unwrap();
    let Event::DocumentChanged { revision, .. } = core
        .request(Command::Do(Operation::AddComposite {
            composite: CompositeId(1),
            name: "Shot".to_owned(),
        }))
        .unwrap()
    else {
        panic!("add composite");
    };
    assert!(matches!(
        core.request(Command::DoIfRevision {
            expected: TimelineRevision(revision.0 + 1),
            operation: add.clone(),
            token: None,
        })
        .unwrap(),
        Event::RevisionConflict { .. }
    ));
    let Event::DocumentChanged { doc, revision, .. } = core
        .request(Command::DoIfRevision {
            expected: revision,
            operation: add.clone(),
            token: None,
        })
        .unwrap()
    else {
        panic!("current revision SetBlenderScene add must succeed");
    };
    assert_eq!(doc.blender_scenes.as_slice(), std::slice::from_ref(&first));

    let rendered = MediaAsset {
        path: PathBuf::from("renders/kitchen_0001.mov"),
        name: "Kitchen render".to_owned(),
        ..asset(1, fps, 90)
    };
    let Event::DocumentChanged { revision, .. } = core
        .request(Command::DoIfRevision {
            expected: revision,
            operation: Operation::AddAsset {
                asset: rendered.clone(),
            },
            token: None,
        })
        .unwrap()
    else {
        panic!("publish rendered media asset");
    };
    let Event::DocumentChanged { doc, revision, .. } = core
        .request(Command::DoIfRevision {
            expected: revision,
            operation: replace.clone(),
            token: None,
        })
        .unwrap()
    else {
        panic!("current revision SetBlenderScene update must succeed");
    };
    assert_eq!(
        doc.blender_scenes.as_slice(),
        std::slice::from_ref(&updated)
    );
    assert_eq!(doc.media_pool.as_slice(), std::slice::from_ref(&rendered));

    let stale = Operation::SetBlenderScene {
        scene: first.clone(),
        previous_sha256: Some(first.sha256.clone()),
    };
    assert!(matches!(
        core.request(Command::Do(stale)).unwrap(),
        Event::OpRejected {
            error: OpError::StaleBlenderScene(id),
            ..
        } if id == first.id
    ));
    assert!(matches!(
        core.request(Command::Do(add.clone().inside(CompositeId(1))))
            .unwrap(),
        Event::OpRejected {
            error: OpError::BlenderSceneInComposite,
            ..
        }
    ));
    let Event::QueryResult(QueryResult::Snapshot {
        document: after_refusals,
        revision: after_revision,
        ..
    }) = core.request(Command::Query(Query::Snapshot)).unwrap()
    else {
        panic!("snapshot query");
    };
    assert_eq!(after_revision, revision);
    assert_eq!(*after_refusals, *doc);

    let Event::DocumentChanged { doc, replayed, .. } = core.request(Command::Undo).unwrap() else {
        panic!("undo SetBlenderScene update");
    };
    assert_eq!(replayed.as_deref(), Some(std::slice::from_ref(&replace)));
    assert_eq!(doc.blender_scenes.as_slice(), std::slice::from_ref(&first));
    assert_eq!(doc.media_pool.as_slice(), std::slice::from_ref(&rendered));

    let Event::DocumentChanged { doc, replayed, .. } = core.request(Command::Redo).unwrap() else {
        panic!("redo SetBlenderScene update");
    };
    assert_eq!(replayed.as_deref(), Some(std::slice::from_ref(&replace)));
    assert_eq!(
        doc.blender_scenes.as_slice(),
        std::slice::from_ref(&updated)
    );
    assert_eq!(doc.media_pool.as_slice(), std::slice::from_ref(&rendered));
}

use kinewright_project::operation_actor::Core;
