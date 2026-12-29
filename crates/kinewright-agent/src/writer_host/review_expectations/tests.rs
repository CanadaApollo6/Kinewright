use super::*;
use kinewright_core::output_review::{
    DeliveryException, EligibilityReason, MAX_REVIEW_ELEMENT_TEXT_BYTES, MAX_REVIEW_ELEMENTS,
    MAX_REVIEW_WORD_BYTES, MAX_REVIEW_WORDS, OffOutputAnnotation, OverlayPixels, OverlayText,
    OverlayUnknown, ReviewLane, ReviewSegment, SegmentSampling, delivery_eligibility,
};
use kinewright_core::{
    AssetId, AutomationCurve, BlendMode, CaptionPreset, ClipContent, DeliveryEncodeDepth,
    DeliveryProfile, Effect, EffectId, Keyframe, KeyframeInterpolation, MediaKind,
    MediaSourceFingerprint, ParamValue, Title, Track, TrackId, TrackKind,
};
use kinewright_project::bundle_records::{ObjectRef, RecordKind};
use kinewright_project::owned_inputs::{MediaInterpretation, StreamInterpretation};
use std::collections::BTreeMap;

mod carried;
mod recording;

const SNAPSHOT: SnapshotIdentity = SnapshotIdentity {
    core: [1; 32],
    owner: [2; 32],
};

fn asset(id: u8, kind: MediaKind) -> MediaAsset {
    MediaAsset {
        id: AssetId(u64::from(id)),
        path: format!("fixture-{id}.mov").into(),
        remote_locator: None,
        name: format!("Fixture {id}"),
        duration: TimeCode(240),
        fps: Rational::default(),
        kind,
        resolution: (kind != MediaKind::Audio).then_some((640, 360)),
        source_fingerprint: MediaSourceFingerprint {
            content_sha256: Some(format!("{id:02x}").repeat(32)),
            byte_len: Some(100),
        },
        color_description: kinewright_core::ColorDescription::default(),
        hdr_source_metadata: Vec::new(),
        assumed_from: None,
    }
}

fn pin(asset: &MediaAsset) -> OwnedInputEntry {
    let stream = |index| {
        Some(StreamInterpretation {
            index,
            time_base: (1, 48_000),
            timestamp_origin: 0,
        })
    };
    let profile = MediaInterpretation {
        version: 1,
        video: if asset.kind == MediaKind::Audio {
            None
        } else {
            stream(0)
        },
        audio: if matches!(asset.kind, MediaKind::Audio | MediaKind::AudioVideo) {
            stream(1)
        } else {
            None
        },
        fps: asset.fps,
        duration: asset.duration,
        kind: asset.kind,
        resolution: asset.resolution,
        effective_color: asset.color_description.clone(),
        probed_color: asset.color_description.clone(),
        source_profile_assumption: (asset.kind != MediaKind::Audio)
            .then(|| kinewright_media::source_profile_assumption(&asset.color_description))
            .flatten(),
    }
    .canonical()
    .unwrap();
    let object = ObjectRef {
        sha256: asset.source_fingerprint.content_sha256.clone().unwrap(),
        byte_length: 100,
        record_kind: RecordKind::OwnedMedia,
    };
    let profile_id = kinewright_media::sha256_bytes(profile.as_bytes());
    OwnedInputEntry {
        entry_id: format!("media:{}:{}:100:{profile_id}", asset.id, object.sha256),
        object,
        dependencies: vec![ObjectRef {
            sha256: "00".repeat(32),
            byte_length: 100,
            record_kind: RecordKind::InputChunkTable,
        }],
        selected_stream: None,
        time_base: None,
        origin: None,
        profile: Some(profile),
    }
}

fn clip(id: u64, asset: u64, at: i64, start: i64, end: i64) -> Clip {
    Clip {
        id: ClipId(id),
        asset: AssetId(asset),
        timeline_start: TimeCode(at),
        source_range: TimeCode(start)..TimeCode(end),
        content: ClipContent::Media,
        effects: Vec::new(),
        transition_in: None,
        link: None,
        picture_only: false,
        audio_gain_tenth_db: 0,
        audio_fade_in_frames: TimeCode::ZERO,
        audio_fade_out_frames: TimeCode::ZERO,
        audio_gain_curve: None,
        speed_percent: 100,
        enabled: true,
        enabled_curve: None,
        blend_mode: BlendMode::Normal,
        track_matte: None,
        parent: None,
        time_remap: None,
    }
}

fn title(id: u64, at: i64, text: &str, caption: bool) -> Clip {
    let mut clip = clip(id, 0, at, 0, 30);
    clip.content = ClipContent::Title(if caption {
        CaptionPreset::Clean.title(text)
    } else {
        Title {
            text: text.into(),
            ..Title::default()
        }
    });
    clip
}

fn track(id: u64, clips: Vec<Clip>) -> Track {
    Track {
        id: TrackId(id),
        kind: TrackKind::Video,
        name: None,
        sync_lock: true,
        clips,
    }
}

fn doc(assets: Vec<MediaAsset>, tracks: Vec<Track>) -> Document {
    let mut doc = Document {
        media_pool: assets,
        tracks,
        ..Document::default()
    };
    doc.duration = doc
        .tracks
        .iter()
        .flat_map(|track| &track.clips)
        .map(|clip| clip_end(&doc, clip).unwrap())
        .max()
        .unwrap_or(TimeCode::ZERO);
    doc
}

fn annotations() -> ReviewAnnotations {
    ReviewAnnotations {
        snapshot: ReviewSnapshotId(SNAPSHOT.digest()),
        sourced_elements: Vec::new(),
        text_cards: Vec::new(),
        intended_pauses: Vec::new(),
    }
}

fn manifest(document: &Document) -> OwnedInputManifest {
    OwnedInputManifest {
        project_id: None,
        session_id: None,
        owner_epoch: 1,
        entries: document.media_pool.iter().map(pin).collect(),
    }
}

fn settings(document: &Document) -> ExportSettings {
    DeliveryProfile::SourceMaster.export_settings(
        document,
        DeliveryEncodeDepth::Eight,
        kinewright_core::ExportCancellation::default(),
    )
}

fn derive(
    document: &Document,
    manifest: &OwnedInputManifest,
    transcripts: &[ReviewTranscript<'_>],
    annotations: &ReviewAnnotations,
) -> Result<ReviewExpectations, ReviewExpectationError> {
    derive_review_expectations(
        &ReviewExpectationInput {
            document,
            snapshot: SNAPSHOT,
            input_manifest: manifest,
            settings: &settings(document),
            transcripts,
        },
        annotations,
    )
}

fn transcript(words: &[Word]) -> ReviewTranscript<'_> {
    ReviewTranscript {
        identity: TranscriptIdentity {
            asset: AssetId(1),
            source_sha256: [1; 32],
            source_byte_length: 100,
            audio_stream: 1,
            revision_sha256: digest(&words).unwrap(),
        },
        words,
        recording: &[],
        recognized_source: (!words.is_empty()).then_some(us(0)..us(8_000_000)),
        landmarks: &[],
    }
}

fn word(text: &str, start_micros: u64, end_micros: u64) -> Word {
    Word {
        text: text.into(),
        start_micros,
        end_micros,
    }
}

fn us(at: u64) -> ExactMicros {
    ExactMicros::integer(at)
}

#[test]
fn output_review_mapping_repeats_and_retimes_half_open_segments() {
    let mut slow = clip(3, 1, 51, 30, 60);
    slow.speed_percent = 50;
    let mut document = doc(
        vec![asset(1, MediaKind::AudioVideo)],
        vec![track(
            1,
            vec![clip(1, 1, 3, 30, 60), clip(2, 1, 27, 30, 60), slow],
        )],
    );
    document.fps = Rational::new(24_000, 1_001).unwrap();
    document.duration = TimeCode(99);
    let manifest = manifest(&document);
    let mut settings = settings(&document);
    settings.fps = Rational::new(30_000, 1_001).unwrap();
    let words = [
        word("before", 900_000, 1_000_000),
        word("kept", 1_200_000, 1_400_000),
        word("after", 2_000_000, 2_100_000),
    ];
    let record = derive_review_expectations(
        &ReviewExpectationInput {
            document: &document,
            snapshot: SNAPSHOT,
            input_manifest: &manifest,
            settings: &settings,
            transcripts: &[transcript(&words)],
        },
        &annotations(),
    )
    .unwrap();
    let kept: Vec<_> = record.kept_words.known().collect();
    assert_eq!(
        kept.iter()
            .map(|word| (
                word.word_index,
                word.segment.clip,
                word.text.as_str(),
                word.output.clone()
            ))
            .collect::<Vec<_>>(),
        [
            (1, ClipId(1), "kept", us(325_125)..us(525_125)),
            (1, ClipId(2), "kept", us(1_326_125)..us(1_526_125)),
        ]
    );
    assert_eq!(
        record.speech_windows.known().cloned().collect::<Vec<_>>(),
        [us(325_125)..us(525_125), us(1_326_125)..us(1_526_125)]
    );
    let audio: Vec<_> = record
        .segments
        .iter()
        .filter(|segment| segment.id.lane == ReviewLane::Audio)
        .collect();
    assert_eq!(audio.len(), 2);
    assert_eq!(audio[0].source, us(1_000_000)..us(2_000_000));
    assert_eq!(audio[0].output.end, us(1_125_125));
    assert_eq!(audio[1].output.start, us(1_126_125));
    assert_eq!(audio[0].project.end, audio[1].project.start);
    assert!(!audio[0].project.contains(&audio[1].project.start));
    let video = record
        .segments
        .iter()
        .find(|segment| segment.id.clip == ClipId(3))
        .unwrap();
    assert_eq!(video.id.lane, ReviewLane::Video);
    assert_eq!(video.source, us(1_000_000)..us(2_000_000));
    assert_eq!(video.project, TimeCode(51)..TimeCode(99));
    assert_eq!(
        video.output,
        ExactMicros::new(6_406_400, 3).unwrap()..ExactMicros::new(12_412_400, 3).unwrap()
    );
}

#[test]
fn output_review_absence_empty_transcript_is_not_proven_silence() {
    let mut document = doc(
        vec![asset(1, MediaKind::AudioVideo)],
        vec![track(1, vec![clip(1, 1, 0, 0, 30)])],
    );
    let manifest = manifest(&document);
    let empty = derive(&document, &manifest, &[transcript(&[])], &annotations()).unwrap();
    assert!(
        matches!(empty.kept_words, ReviewInventory::NotDetermined { known } if known.is_empty())
    );
    assert!(matches!(
        empty.overlays.titles,
        ReviewInventory::NoneProven(AbsenceProof::NoDocumentElementsOnOutput)
    ));
    document.tracks[0].clips[0].speed_percent = 50;
    document.duration = TimeCode(60);
    let muted = derive(&document, &manifest, &[], &annotations()).unwrap();
    assert_eq!(
        muted.kept_words,
        ReviewInventory::NoneProven(AbsenceProof::NoAudibleSourceSegments)
    );
    assert!(muted.overlays.is_resolved());
}

#[test]
fn output_review_refuses_unrepresentable_source_clock() {
    let mut source = asset(1, MediaKind::Audio);
    source.duration = TimeCode(i64::MAX);
    let start = i64::MAX / 2;
    let mut audio = track(1, vec![clip(1, 1, 0, start, start + 30)]);
    audio.kind = TrackKind::Audio;
    let document = doc(vec![source], vec![audio]);
    assert!(matches!(
        derive(&document, &manifest(&document), &[], &annotations()),
        Err(ReviewExpectationError::Clock(AudibleClockError))
    ));
}

#[test]
fn output_review_absence_opaque_card_retains_pixels_and_blocks_when_unpinned() {
    let document = doc(
        vec![asset(2, MediaKind::Image)],
        vec![track(1, vec![clip(4, 2, 0, 0, 30)])],
    );
    let mut manifest = manifest(&document);
    let pinned = derive(&document, &manifest, &[], &annotations()).unwrap();
    let card = pinned.overlays.cards.known().next().unwrap();
    assert_eq!(card.text, OverlayText::Unknown(OverlayUnknown::OpaqueCard));
    assert_eq!(
        card.pixels,
        OverlayPixels::PinnedImage {
            sha256: [2; 32],
            byte_length: 100
        }
    );
    assert_eq!(card.visible[0].output, us(0)..us(1_000_000));
    assert_eq!(
        card.visible[0].bounds.unwrap().right,
        i32::try_from(pinned.raster.0).unwrap()
    );
    assert!(pinned.overlays.is_resolved());
    assert_eq!(
        delivery_eligibility(&pinned),
        [DeliveryException::Element {
            element: ClipId(4),
            reason: EligibilityReason::UnknownText(OverlayUnknown::OpaqueCard)
        }]
    );
    manifest.entries.clear();
    let unpinned = derive(&document, &manifest, &[], &annotations()).unwrap();
    assert_eq!(
        unpinned.overlays.cards.known().next().unwrap().pixels,
        OverlayPixels::Unknown(OverlayUnknown::ImageNotPinned)
    );
    assert!(!unpinned.overlays.is_resolved());
}

#[test]
fn output_review_pauses_require_author_intent() {
    let document = doc(
        vec![asset(1, MediaKind::AudioVideo)],
        vec![track(1, vec![clip(1, 1, 0, 0, 30)])],
    );
    let manifest = manifest(&document);
    let words = [word("one", 100_000, 200_000), word("two", 600_000, 700_000)];
    let transcript = [transcript(&words)];
    let mut annotations = annotations();
    let record = derive(&document, &manifest, &transcript, &annotations).unwrap();
    assert_eq!(
        record.intended_pauses,
        ReviewInventory::NoneProven(AbsenceProof::NoAuthorPauseDeclarations)
    );
    annotations.intended_pauses.push(TimeCode(6)..TimeCode(18));
    let record = derive(&document, &manifest, &transcript, &annotations).unwrap();
    assert_eq!(
        record.intended_pauses.known().collect::<Vec<_>>(),
        [&(us(200_000)..us(600_000))]
    );
    assert_eq!(
        record.speech_windows.known().cloned().collect::<Vec<_>>(),
        [us(100_000)..us(200_000), us(600_000)..us(700_000)]
    );
}

#[test]
fn output_review_rejects_annotation_from_another_cut() {
    let document = doc(
        Vec::new(),
        vec![track(1, vec![title(1, 0, "Opening", false)])],
    );
    let manifest = manifest(&document);
    let mut annotations = annotations();
    annotations.snapshot = ReviewSnapshotId([9; 32]);
    assert!(matches!(
        derive(&document, &manifest, &[], &annotations),
        Err(ReviewExpectationError::AnnotationSnapshot)
    ));
}

#[test]
fn output_review_rejects_annotation_for_a_missing_element() {
    let document = doc(
        Vec::new(),
        vec![track(1, vec![title(1, 0, "Opening", false)])],
    );
    let manifest = manifest(&document);
    let mut annotations = annotations();
    annotations.sourced_elements.push(ClipId(9));
    assert!(matches!(
        derive(&document, &manifest, &[], &annotations),
        Err(ReviewExpectationError::AnnotationElement(ClipId(9)))
    ));
}

#[test]
fn output_review_rejects_relabeling_a_caption_as_a_text_card() {
    let document = doc(
        Vec::new(),
        vec![track(1, vec![title(1, 0, "Opening", true)])],
    );
    let mut annotations = annotations();
    annotations.text_cards.push(ClipId(1));
    assert!(matches!(
        derive(&document, &manifest(&document), &[], &annotations),
        Err(ReviewExpectationError::AnnotationTextCard(ClipId(1)))
    ));
}

fn caption_record(caption: &str, kept: &[Word]) -> ReviewExpectations {
    let document = doc(
        vec![asset(1, MediaKind::AudioVideo)],
        vec![
            track(1, vec![clip(1, 1, 0, 0, 30)]),
            track(2, vec![title(2, 0, caption, true)]),
        ],
    );
    derive(
        &document,
        &manifest(&document),
        &[transcript(kept)],
        &annotations(),
    )
    .unwrap()
}

#[test]
fn output_review_matching_caption_with_digits_is_eligible() {
    let kept = [
        word("Version", 100_000, 300_000),
        word("3.5", 400_000, 800_000),
    ];
    let record = caption_record("Version 3.5", &kept);
    assert!(delivery_eligibility(&record).is_empty());
    assert!(record.overlays.is_resolved());
}

#[test]
fn output_review_eligibility_reports_all_caption_title_and_card_exceptions() {
    let document = doc(
        vec![asset(1, MediaKind::AudioVideo), asset(2, MediaKind::Image)],
        vec![
            track(1, vec![clip(1, 1, 0, 0, 30)]),
            track(2, vec![title(2, 0, "wrong second", true)]),
            track(3, vec![title(3, 0, "second first", true)]),
            track(4, vec![title(4, 0, "Chapter ٢", false)]),
            track(5, vec![clip(5, 2, 0, 0, 30)]),
            track(6, vec![title(6, 0, "Source excerpt", false)]),
        ],
    );
    let kept = [
        word("first", 100_000, 300_000),
        word("second", 400_000, 800_000),
    ];
    let mut annotations = annotations();
    annotations.text_cards.push(ClipId(6));
    annotations.sourced_elements.push(ClipId(6));
    let record = derive(
        &document,
        &manifest(&document),
        &[transcript(&kept)],
        &annotations,
    )
    .unwrap();
    assert_eq!(
        delivery_eligibility(&record),
        [
            DeliveryException::Element {
                element: ClipId(2),
                reason: EligibilityReason::CaptionWordsDisagree
            },
            DeliveryException::Element {
                element: ClipId(3),
                reason: EligibilityReason::CaptionWordsDisagree
            },
            DeliveryException::Element {
                element: ClipId(4),
                reason: EligibilityReason::NumericCharacter
            },
            DeliveryException::Element {
                element: ClipId(5),
                reason: EligibilityReason::UnknownText(OverlayUnknown::OpaqueCard)
            },
            DeliveryException::Element {
                element: ClipId(6),
                reason: EligibilityReason::SourcedText
            },
        ]
    );
}

#[test]
fn output_review_numeric_normalization_preserves_decimals_and_signs() {
    for (written, spoken, agrees) in [
        ("35", "3.5", false),
        ("2", "-2", false),
        ("2", "+2", false),
        ("2", "− 2", false),
        ("−2", "-2", true),
        ("(.5).", ".5", false),
        ("5", ".5", false),
    ] {
        let record = caption_record(written, &[word(spoken, 200_000, 300_000)]);
        let expected = if agrees {
            vec![]
        } else {
            vec![DeliveryException::Element {
                element: ClipId(2),
                reason: EligibilityReason::CaptionWordsDisagree,
            }]
        };
        assert_eq!(
            delivery_eligibility(&record),
            expected,
            "{written} vs {spoken}"
        );
    }
}

#[test]
fn output_review_determinism_ignores_media_pool_and_annotation_order() {
    let mut document = doc(
        vec![asset(1, MediaKind::AudioVideo), asset(2, MediaKind::Image)],
        vec![
            track(1, vec![clip(1, 1, 0, 0, 30)]),
            track(2, vec![title(2, 0, "Opening", false)]),
            track(3, vec![clip(3, 2, 0, 0, 30)]),
        ],
    );
    let manifest = manifest(&document);
    let mut annotations = annotations();
    annotations.sourced_elements = vec![ClipId(2), ClipId(3)];
    annotations.intended_pauses = vec![TimeCode(25)..TimeCode(29), TimeCode(2)..TimeCode(5)];
    let words = [word("one", 220_000, 340_000)];
    let sources = [transcript(&words)];
    let first = derive(&document, &manifest, &sources, &annotations).unwrap();
    let bytes = serde_json::to_vec(&first).unwrap();
    assert_eq!(
        serde_json::from_slice::<ReviewExpectations>(&bytes).unwrap(),
        first
    );
    assert_eq!(
        bytes,
        serde_json::to_vec(&derive(&document, &manifest, &sources, &annotations).unwrap()).unwrap()
    );
    document.media_pool.reverse();
    annotations.sourced_elements.reverse();
    annotations.intended_pauses.reverse();
    assert_eq!(
        bytes,
        serde_json::to_vec(&derive(&document, &manifest, &sources, &annotations).unwrap()).unwrap()
    );
    assert_eq!(
        first.identity.input_manifest_sha256,
        digest(&manifest).unwrap()
    );
    assert_eq!(
        first.identity.export_settings_sha256,
        digest(&settings(&document)).unwrap()
    );
}

fn speech_document() -> Document {
    doc(
        vec![asset(1, MediaKind::AudioVideo)],
        vec![track(1, vec![clip(1, 1, 0, 0, 30)])],
    )
}

#[test]
fn output_review_bounds_reject_word_count_by_name() {
    let document = speech_document();
    let words: Vec<_> = (0..=MAX_REVIEW_WORDS)
        .map(|index| {
            let at = u64::try_from(index).unwrap();
            word("a", at, at + 1)
        })
        .collect();
    assert_bound(
        &derive(
            &document,
            &manifest(&document),
            &[transcript(&words)],
            &annotations(),
        ),
        "source_words",
        MAX_REVIEW_WORDS,
    );
}

#[test]
fn output_review_bounds_reject_word_text_by_name() {
    let document = speech_document();
    let words = [word(
        &"a".repeat(MAX_REVIEW_WORD_BYTES + 1),
        10_000,
        100_000,
    )];
    assert_bound(
        &derive(
            &document,
            &manifest(&document),
            &[transcript(&words)],
            &annotations(),
        ),
        "word_text_bytes",
        MAX_REVIEW_WORD_BYTES,
    );
}

#[test]
fn output_review_bounds_reject_element_count_by_name() {
    let elements = (0..=MAX_REVIEW_ELEMENTS)
        .map(|index| {
            title(
                u64::try_from(index + 1).unwrap(),
                i64::try_from(index * 30).unwrap(),
                "A",
                false,
            )
        })
        .collect();
    let too_many = doc(Vec::new(), vec![track(1, elements)]);
    assert_bound(
        &derive(&too_many, &manifest(&too_many), &[], &annotations()),
        "elements",
        MAX_REVIEW_ELEMENTS,
    );
}

#[test]
fn output_review_bounds_reject_element_text_by_name() {
    let too_long = doc(
        Vec::new(),
        vec![track(
            1,
            vec![title(
                1,
                0,
                &"a".repeat(MAX_REVIEW_ELEMENT_TEXT_BYTES + 1),
                false,
            )],
        )],
    );
    assert_bound(
        &derive(&too_long, &manifest(&too_long), &[], &annotations()),
        "element_text_bytes",
        MAX_REVIEW_ELEMENT_TEXT_BYTES,
    );
}

fn assert_bound(
    outcome: &Result<ReviewExpectations, ReviewExpectationError>,
    field: &str,
    maximum: usize,
) {
    assert!(
        matches!(outcome, Err(ReviewExpectationError::Bound { field: actual, maximum: limit }) if *actual == field && *limit == maximum),
        "expected {field} limit"
    );
}

#[test]
fn output_review_bounds_follow_animated_title_at_export_raster() {
    let mut title = title(1, 0, "Caption", true);
    title.effects.push(Effect {
        id: EffectId(1),
        name: "transform".into(),
        enabled: true,
        enabled_curve: None,
        parameters: BTreeMap::from([("x_percent".to_owned(), ParamValue::Integer(0))]),
        keyframes: BTreeMap::from([(
            "x_percent".to_owned(),
            AutomationCurve {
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
                        value: 10,
                        interpolation: KeyframeInterpolation::Hold,
                        tangent_in: 0,
                        tangent_out: 0,
                    },
                ],
            },
        )]),
    });
    let document = doc(Vec::new(), vec![track(1, vec![title])]);
    let manifest = manifest(&document);
    let mut settings = settings(&document);
    settings.resolution = (720, 1280);
    let record = derive_review_expectations(
        &ReviewExpectationInput {
            document: &document,
            snapshot: SNAPSHOT,
            input_manifest: &manifest,
            settings: &settings,
            transcripts: &[],
        },
        &annotations(),
    )
    .unwrap();
    let caption = record.overlays.captions.known().next().unwrap();
    let bounds = &caption.visible;
    assert_eq!(bounds.len(), 2);
    assert_eq!(bounds[0].output, us(0)..us(500_000));
    assert_eq!(bounds[1].output, us(500_000)..us(1_000_000));
    let base = kinewright_core::title_layout(&CaptionPreset::Clean.title("Caption"), (720, 1280))
        .unwrap()
        .visual_bounds;
    assert_eq!(bounds[0].bounds, Ok(base));
    assert!((71..=72).contains(&(bounds[1].bounds.unwrap().left - base.left)));
    assert!(record.overlays.is_resolved());
}

/// The review looks for moving letters where they are drawn at each frame, and
/// does not look for them on a frame that draws none.
#[test]
fn output_review_bounds_follow_letters_on_their_way() {
    let mut clip = title(1, 0, "Ada", false);
    let ClipContent::Title(text) = &mut clip.content else {
        unreachable!()
    };
    text.background_scrim = false;
    text.lettering = Some(Box::new(kinewright_core::Lettering {
        entrance: Some(kinewright_core::TextMove {
            unit: kinewright_core::TextUnit::Letter,
            order: kinewright_core::TextOrder::Forwards,
            delay_hundredths: 200,
            length_frames: 8,
            offsets: kinewright_core::TextOffsets {
                y_hundredths: 200,
                opacity_percent: 0,
                ..kinewright_core::TextOffsets::REST
            },
            easing: KeyframeInterpolation::Linear,
        }),
        ..kinewright_core::Lettering::default()
    }));
    let text = text.clone();
    let document = doc(Vec::new(), vec![track(1, vec![clip])]);
    let raster = settings(&document).resolution;
    let record = derive(&document, &manifest(&document), &[], &annotations()).unwrap();
    let found = record.overlays.titles.known().next().unwrap();
    let mut empty = 0;
    for frame in 0..30 {
        let output = times(TimeCode(frame)..TimeCode(frame + 1), document.fps).unwrap();
        let place = (found.visible.iter())
            .find(|run| run.output.start <= output.start && output.end <= run.output.end)
            .map(|run| run.bounds.unwrap());
        let still = text.evaluated_at(TimeCode(frame), TimeCode(30));
        let drawn = kinewright_core::title_drawing(&still, raster).unwrap();
        assert_eq!(place, drawn.bounds, "frame {frame}");
        empty += i32::from(place.is_none());
    }
    assert_eq!(empty, 1, "every letter is clear on the first frame only");
    assert!(record.overlays.is_resolved());
}

#[test]
fn output_review_landmarks_keep_independent_measurement_and_clock_uncertainty() {
    let document = doc(
        vec![asset(1, MediaKind::AudioVideo)],
        vec![track(1, vec![clip(1, 1, 0, 30, 60)])],
    );
    let manifest = manifest(&document);
    let words = [word("one", 1_200_000, 1_300_000)];
    let mut transcript = transcript(&words);
    let no_measurement = derive(
        &document,
        &manifest,
        std::slice::from_ref(&transcript),
        &annotations(),
    )
    .unwrap();
    assert!(
        matches!(no_measurement.av_landmarks, ReviewInventory::NotDetermined { known } if known.is_empty())
    );
    let source = [SourceAvLandmark {
        id: 3,
        audio_at: us(1_400_000),
        video_at: us(1_405_000),
        uncertainty: us(5_000),
    }];
    transcript.landmarks = &source;
    let record = derive(&document, &manifest, &[transcript], &annotations()).unwrap();
    let anchor = record.av_landmarks.known().next().unwrap();
    assert_eq!(
        (anchor.source_landmark, anchor.audio_at, anchor.video_at),
        (3, us(400_000), us(405_000))
    );
    assert_eq!(anchor.uncertainty, ExactMicros::new(1_260_250, 12).unwrap());
}

#[test]
fn output_review_transcript_stream_must_match_the_manifest() {
    let document = doc(
        vec![asset(1, MediaKind::AudioVideo)],
        vec![track(1, vec![clip(1, 1, 0, 0, 30)])],
    );
    let words = [word("one", 200_000, 300_000)];
    let mut transcript = transcript(&words);
    transcript.identity.audio_stream = 7;
    assert!(matches!(
        derive(
            &document,
            &manifest(&document),
            &[transcript],
            &annotations()
        ),
        Err(ReviewExpectationError::TranscriptBinding(AssetId(1)))
    ));
}

fn caption_exception(reason: EligibilityReason) -> [DeliveryException; 1] {
    [DeliveryException::Element {
        element: ClipId(2),
        reason,
    }]
}

#[test]
fn output_review_fix1_titles_refuse_all_unicode_number_categories() {
    for text in [
        "E = mc²",
        "½ price",
        "Room Ⅻ",
        "Step ③",
        "Edition ٢",
        "Room 2\u{202e}",
    ] {
        let document = doc(Vec::new(), vec![track(2, vec![title(2, 0, text, false)])]);
        let record = derive(&document, &manifest(&document), &[], &annotations()).unwrap();
        assert_eq!(
            delivery_eligibility(&record),
            caption_exception(EligibilityReason::NumericCharacter),
            "{text:?}"
        );
    }
}

#[test]
fn output_review_fix1_numeric_forms_preserve_every_value_character() {
    for (written, kept) in [
        ("－2", "2"),
        ("−½", "½"),
        ("1/2", "1 2"),
        ("1⁄2", "1 2"),
        ("50%", "50"),
        ("50‰", "50"),
        ("1e−3", "1e3"),
        ("1–2", "1 2"),
        ("1−2", "1-2"),
        ("1,234", "1234"),
        ("1\u{202f}234", "1 234"),
        ("(2)", "2"),
        ("3!", "3"),
    ] {
        let record = caption_record(written, &[word(kept, 200_000, 300_000)]);
        assert_eq!(
            delivery_eligibility(&record),
            caption_exception(EligibilityReason::CaptionWordsDisagree),
            "{written:?} vs {kept:?}"
        );
        let matching = caption_record(written, &[word(written, 200_000, 300_000)]);
        assert!(
            delivery_eligibility(&matching).is_empty(),
            "same form {written:?}"
        );
    }
}

#[test]
fn output_review_fix1_controls_and_marks_refuse_numeric_comparison() {
    for written in ["-\u{200b}2", "1\u{20dd}2", "1\u{202e}2"] {
        let record = caption_record(written, &[word(written, 200_000, 300_000)]);
        assert_eq!(
            delivery_eligibility(&record),
            caption_exception(EligibilityReason::NumericTextUncomparable),
            "{written:?}"
        );
    }
}

#[test]
fn output_review_fix2_numeric_caption_preserves_unit_and_prose_case() {
    let kept = [word("5", 100_000, 200_000), word("mW", 300_000, 400_000)];
    assert_eq!(
        delivery_eligibility(&caption_record("5 MW", &kept)),
        caption_exception(EligibilityReason::CaptionWordsDisagree)
    );
    let kept = [word("5", 100_000, 200_000), word("MW", 300_000, 400_000)];
    assert!(delivery_eligibility(&caption_record("5 MW", &kept)).is_empty());
    let kept = [word("costs", 100_000, 200_000), word("5", 300_000, 400_000)];
    assert_eq!(
        delivery_eligibility(&caption_record("Costs 5", &kept)),
        caption_exception(EligibilityReason::CaptionWordsDisagree)
    );
}

fn test_effect(name: &str, parameter: &str, value: i64) -> Effect {
    Effect {
        id: EffectId(1),
        name: name.into(),
        enabled: true,
        enabled_curve: None,
        parameters: BTreeMap::from([(parameter.into(), ParamValue::Integer(value))]),
        keyframes: BTreeMap::new(),
    }
}

fn adjustment(id: u64, at: i64, duration: i64, effect: Effect) -> Clip {
    let mut clip = clip(id, 0, at, 0, duration);
    clip.content = ClipContent::Adjustment;
    clip.effects.push(effect);
    clip
}

#[test]
fn output_review_fix1_upper_adjustment_splits_bounds_and_color_preserves_them() {
    let lower = title(1, 0, "Lower title", false);
    let mut document = doc(
        Vec::new(),
        vec![
            track(1, vec![lower]),
            track(
                2,
                vec![adjustment(
                    2,
                    10,
                    10,
                    test_effect("transform", "x_percent", 25),
                )],
            ),
        ],
    );
    let geometry = derive(&document, &manifest(&document), &[], &annotations()).unwrap();
    let geometry_runs = &geometry.overlays.titles.known().next().unwrap().visible;
    assert_eq!(geometry_runs.len(), 3);
    let rate = document.fps;
    assert_eq!(
        geometry_runs[1].output,
        times(TimeCode(10)..TimeCode(20), rate).unwrap()
    );
    assert_eq!(
        geometry_runs[1].bounds,
        Err(OverlayUnknown::UpperLayerGeometry)
    );
    assert!(!geometry.overlays.is_resolved());
    document.tracks[1].clips[0].effects[0] = test_effect("brightness", "percent", 10);
    let graded = derive(&document, &manifest(&document), &[], &annotations()).unwrap();
    let graded_runs = &graded.overlays.titles.known().next().unwrap().visible;
    assert_eq!(graded_runs.len(), 1);
    assert_eq!(graded_runs[0].output, us(0)..us(1_000_000));
    assert_eq!(graded_runs[0].bounds, geometry_runs[0].bounds);
    assert!(graded.overlays.is_resolved());
}

/// A blur above a title changes how it looks, though it stays where it is.
#[test]
fn a_blurring_adjustment_above_a_title_leaves_its_bounds_unknown() {
    let runs = |effects: Vec<Effect>| {
        let mut above = adjustment(2, 10, 10, effects[0].clone());
        above.effects = effects;
        for (id, effect) in (1..).zip(&mut above.effects) {
            effect.id = EffectId(id);
        }
        let document = doc(
            Vec::new(),
            vec![
                track(1, vec![title(1, 0, "Lower title", false)]),
                track(2, vec![above]),
            ],
        );
        let derived = derive(&document, &manifest(&document), &[], &annotations()).unwrap();
        let resolved = derived.overlays.is_resolved();
        let title = derived.overlays.titles.known().next().unwrap();
        (title.visible.clone(), resolved)
    };
    let blur = || test_effect("gaussian_blur", "radius_basis_points", 800);
    for effect in [blur(), test_effect("glow", "strength_percent", 100)] {
        let (visible, resolved) = runs(vec![effect]);
        assert_eq!(visible.len(), 3);
        assert!(visible[0].bounds.is_ok());
        assert_eq!(visible[1].bounds, Err(OverlayUnknown::UpperLayerGeometry));
        assert_eq!(visible[2].bounds, visible[0].bounds);
        assert!(!resolved);
    }
    // One that is off, clear or only a shadow under a whole picture does not.
    let mut off = blur();
    off.enabled = false;
    for effects in [
        vec![off],
        vec![test_effect("gaussian_blur", "radius_basis_points", 0)],
        vec![blur(), test_effect("opacity", "percent", 0)],
        vec![test_effect("drop_shadow", "opacity_percent", 100)],
    ] {
        let (visible, resolved) = runs(effects);
        assert!(visible.iter().all(|run| run.bounds.is_ok()) && resolved);
    }
}

#[test]
fn output_review_fix2_adjustment_slide_marks_only_its_spatial_frames() {
    let mut adjustment = adjustment(2, 5, 25, test_effect("brightness", "percent", 10));
    adjustment.transition_in = Some(kinewright_core::Transition {
        name: "slide_left".into(),
        duration: TimeCode(21),
    });
    let document = doc(
        Vec::new(),
        vec![
            track(1, vec![title(1, 0, "Lower title", false)]),
            track(2, vec![adjustment]),
        ],
    );
    let slide = derive(&document, &manifest(&document), &[], &annotations()).unwrap();
    let runs = &slide.overlays.titles.known().next().unwrap().visible;
    assert_eq!(runs.len(), 3);
    let span = |start, end| times(TimeCode(start)..TimeCode(end), document.fps).unwrap();
    assert_eq!(runs[0].output, span(0, 5));
    assert_eq!(runs[1].output, span(5, 25));
    assert_eq!(runs[1].bounds, Err(OverlayUnknown::UpperLayerGeometry));
    assert_eq!(runs[2].output, span(25, 30));
    assert!(runs[0].bounds.is_ok());
    assert_eq!(runs[2].bounds, runs[0].bounds);
    assert!(!slide.overlays.is_resolved());
}

#[test]
fn output_review_fix2_adjustment_crossfade_preserves_bounds() {
    let mut document = doc(
        Vec::new(),
        vec![
            track(1, vec![title(1, 0, "Lower title", false)]),
            track(
                2,
                vec![adjustment(
                    2,
                    5,
                    25,
                    test_effect("brightness", "percent", 10),
                )],
            ),
        ],
    );
    let baseline = derive(&document, &manifest(&document), &[], &annotations()).unwrap();
    document.tracks[1].clips[0].transition_in = Some(kinewright_core::Transition {
        name: "crossfade".into(),
        duration: TimeCode(21),
    });
    let crossfade = derive(&document, &manifest(&document), &[], &annotations()).unwrap();
    assert_eq!(crossfade.overlays.titles, baseline.overlays.titles);
    assert!(crossfade.overlays.is_resolved());
}

#[test]
fn output_review_fix1_word_elsewhere_does_not_cover_the_kept_gap() {
    let asset = asset(1, MediaKind::AudioVideo);
    let mut document = doc(vec![asset], vec![track(1, vec![clip(1, 1, 0, 30, 60)])]);
    let words = [word("spoken", 100_000, 200_000)];
    let mut transcript = transcript(&words);
    transcript.recognized_source = Some(us(0)..us(1_000_000));
    let transcript = [transcript];
    let original = derive(&document, &manifest(&document), &transcript, &annotations()).unwrap();
    assert!(!original.kept_words.is_determined());
    document.tracks[0].clips.push(clip(2, 1, 30, 0, 30));
    document.duration = TimeCode(60);
    let extended = derive(&document, &manifest(&document), &transcript, &annotations()).unwrap();
    assert!(!extended.kept_words.is_determined());
    assert!(!extended.speech_windows.is_determined());
    assert_eq!(extended.kept_words.known().count(), 1);
    assert_eq!(
        extended.uncovered_speech_segments,
        original.uncovered_speech_segments
    );
    assert_eq!(extended.uncovered_speech_segments[0].clip, ClipId(1));
}

#[test]
fn output_review_fix1_covered_wordless_range_cannot_match_a_caption() {
    let asset = asset(1, MediaKind::AudioVideo);
    let document = doc(
        vec![asset],
        vec![
            track(1, vec![clip(1, 1, 0, 30, 60)]),
            track(2, vec![title(2, 0, "Someone spoke", true)]),
        ],
    );
    let mut silent = transcript(&[]);
    silent.recognized_source = Some(us(1_000_000)..us(2_000_000));
    let record = derive(&document, &manifest(&document), &[silent], &annotations()).unwrap();
    assert_eq!(
        record.kept_words,
        ReviewInventory::NoneProven(AbsenceProof::NoRecognizedSpeechInKeptRanges)
    );
    assert!(record.uncovered_speech_segments.is_empty());
    assert_eq!(
        delivery_eligibility(&record),
        caption_exception(EligibilityReason::CaptionWordsDisagree)
    );
}

#[test]
fn output_review_fix1_constant_keys_are_charged_for_every_evaluation() {
    let mut clip = title(1, 0, "Long title", false);
    clip.source_range.end = TimeCode(108_000);
    let mut effect = test_effect("transform", "x_percent", 0);
    effect.keyframes.insert(
        "x_percent".into(),
        AutomationCurve {
            motion: None,
            keyframes: (0..10_000).map(|at| hold(at, 0)).collect(),
        },
    );
    clip.effects.push(effect);
    let document = doc(Vec::new(), vec![track(1, vec![clip])]);
    assert_bound(
        &derive(&document, &manifest(&document), &[], &annotations()),
        "derivation_work",
        MAX_REVIEW_DERIVATION_WORK,
    );
}

fn hold(at: i64, value: i64) -> Keyframe {
    Keyframe {
        at: TimeCode(at),
        value,
        interpolation: KeyframeInterpolation::Hold,
        tangent_in: 0,
        tangent_out: 0,
    }
}

fn fading_title(frames: i64) -> Clip {
    let mut clip = title(2, 0, "Title at work limit", false);
    clip.source_range.end = TimeCode(frames);
    let ClipContent::Title(title) = &mut clip.content else {
        unreachable!()
    };
    title.fade_in_frames = TimeCode(2);
    clip
}

#[test]
fn output_review_fix1_enable_scans_and_overlay_evaluation_share_one_limit() {
    let mut asset = asset(1, MediaKind::Video);
    asset.duration = TimeCode(400_000);
    let mut video = clip(1, 1, 0, 0, 300_000);
    video.enabled_curve = Some(Box::new(AutomationCurve {
        motion: None,
        keyframes: vec![hold(0, 1)],
    }));
    let document = doc(
        vec![asset],
        vec![
            track(1, vec![video]),
            track(2, vec![fading_title(1_000_000)]),
        ],
    );
    assert_bound(
        &derive(&document, &manifest(&document), &[], &annotations()),
        "derivation_work",
        MAX_REVIEW_DERIVATION_WORK,
    );
}

#[test]
fn output_review_fix1_derivation_admits_the_full_work_budget() {
    let frames = i64::try_from(MAX_REVIEW_DERIVATION_WORK - 1).unwrap();
    let document = doc(Vec::new(), vec![track(1, vec![fading_title(frames)])]);
    let manifest = manifest(&document);
    let started = std::time::Instant::now();
    let output = derive(&document, &manifest, &[], &annotations()).unwrap();
    eprintln!(
        "derivation at {} work units ({frames} output frames): {:?}",
        MAX_REVIEW_DERIVATION_WORK,
        started.elapsed()
    );
    let run = &output.overlays.titles.known().next().unwrap().visible[0];
    assert_eq!(
        run.output,
        times(TimeCode(1)..TimeCode(frames), document.fps).unwrap()
    );
    assert!(run.bounds.is_ok());
}

fn later_landmarks() -> Vec<SourceAvLandmark> {
    (0..u32::try_from(kinewright_core::output_review::MAX_REVIEW_LANDMARKS).unwrap())
        .map(|id| SourceAvLandmark {
            id,
            audio_at: us(1_100_000),
            video_at: us(1_100_000),
            uncertainty: us(0),
        })
        .collect()
}

fn repeated_first_second(count: i64) -> Track {
    track(
        1,
        (0..count)
            .map(|i| clip(100 + u64::try_from(i).unwrap(), 1, i * 30, 0, 30))
            .collect(),
    )
}

#[test]
fn output_review_fix2_out_of_range_landmark_scans_exceed_the_work_limit() {
    let document = doc(
        vec![asset(1, MediaKind::AudioVideo)],
        vec![repeated_first_second(
            i64::try_from(MAX_REVIEW_CLIPS).unwrap(),
        )],
    );
    let landmarks = later_landmarks();
    let mut evidence = transcript(&[]);
    evidence.landmarks = &landmarks;
    assert_bound(
        &derive(&document, &manifest(&document), &[evidence], &annotations()),
        "derivation_work",
        MAX_REVIEW_DERIVATION_WORK,
    );
}

#[test]
fn output_review_fix2_full_work_budget_includes_timing_and_overlays() {
    const REPEATS: i64 = 160;
    // Registration and timing for this fixture charge 1,377,350 units.
    // The fading title uses one unit per output frame.
    const FRAMES: i64 = 622_650;
    let mut document = doc(
        vec![asset(1, MediaKind::AudioVideo)],
        vec![
            repeated_first_second(REPEATS),
            track(2, vec![fading_title(FRAMES)]),
        ],
    );
    let manifest = manifest(&document);
    let landmarks = later_landmarks();
    let mut evidence = transcript(&[]);
    evidence.landmarks = &landmarks;
    evidence.recognized_source = Some(us(0)..us(1_000_000));
    let evidence = [evidence];
    let started = std::time::Instant::now();
    let result = derive(&document, &manifest, &evidence, &annotations()).unwrap();
    eprintln!(
        "mixed derivation at {MAX_REVIEW_DERIVATION_WORK} work units ({FRAMES} overlay frames, {REPEATS} repeats x {} source landmarks): {:?}",
        landmarks.len(),
        started.elapsed()
    );
    assert_eq!(result.segments.len(), usize::try_from(REPEATS * 2).unwrap());
    assert!(matches!(
        result.av_landmarks,
        ReviewInventory::NotDetermined { known } if known.is_empty()
    ));
    let run = &result.overlays.titles.known().next().unwrap().visible[0];
    assert_eq!(
        run.output,
        times(TimeCode(1)..TimeCode(FRAMES), document.fps).unwrap()
    );
    assert!(run.bounds.is_ok());

    document.duration = TimeCode(FRAMES + 1);
    document.tracks[1].clips[0].source_range.end = document.duration;
    assert_bound(
        &derive(&document, &manifest, &evidence, &annotations()),
        "derivation_work",
        MAX_REVIEW_DERIVATION_WORK,
    );
}

#[test]
fn output_review_fix1_disabled_element_retains_annotations() {
    use kinewright_core::output_review::OffOutputAnnotation;
    let mut disabled = title(1, 0, "Disabled", false);
    disabled.enabled = false;
    let document = doc(Vec::new(), vec![track(1, vec![disabled])]);
    let mut annotations = annotations();
    annotations.sourced_elements.push(ClipId(1));
    annotations.text_cards.push(ClipId(1));
    let record = derive(&document, &manifest(&document), &[], &annotations).unwrap();
    assert_eq!(
        record.overlays.cards,
        ReviewInventory::NoneProven(AbsenceProof::NoDocumentElementsOnOutput)
    );
    assert_eq!(
        record.overlays.annotated_off_output,
        [OffOutputAnnotation {
            element: ClipId(1),
            sourced: true,
            text_card: true
        },]
    );
    assert!(record.overlays.is_resolved());
}

#[test]
fn output_review_fix1_offscreen_title_blocks_overlay_verification() {
    use kinewright_core::output_review::OffOutputAnnotation;
    let mut hidden = title(2, 0, "Offscreen", false);
    hidden
        .effects
        .push(test_effect("transform", "x_percent", 100));
    let document = doc(Vec::new(), vec![track(1, vec![hidden])]);
    let mut annotations = annotations();
    annotations.sourced_elements.push(ClipId(2));
    let record = derive(&document, &manifest(&document), &[], &annotations).unwrap();
    let title = record.overlays.titles.known().next().unwrap();
    assert_eq!(title.visible[0].bounds, Err(OverlayUnknown::NotVisible));
    assert!(!record.overlays.is_resolved());
    assert_eq!(
        record.overlays.annotated_off_output,
        [OffOutputAnnotation {
            element: ClipId(2),
            sourced: true,
            text_card: false
        },]
    );
}

#[test]
fn output_review_fix1_unsampled_element_retains_annotations() {
    use kinewright_core::output_review::OffOutputAnnotation;
    let mut between_samples = title(1, 1, "Between frames", false);
    between_samples.source_range.end = TimeCode(1);
    let document = doc(Vec::new(), vec![track(1, vec![between_samples])]);
    let manifest = manifest(&document);
    let mut settings = settings(&document);
    settings.fps = Rational::new(1, 1).unwrap();
    let mut annotations = annotations();
    annotations.text_cards.push(ClipId(1));
    let record = derive_review_expectations(
        &ReviewExpectationInput {
            document: &document,
            snapshot: SNAPSHOT,
            input_manifest: &manifest,
            settings: &settings,
            transcripts: &[],
        },
        &annotations,
    )
    .unwrap();
    assert_eq!(
        record.overlays.cards,
        ReviewInventory::NoneProven(AbsenceProof::NoDocumentElementsOnOutput)
    );
    assert_eq!(
        record.overlays.annotated_off_output,
        [OffOutputAnnotation {
            element: ClipId(1),
            sourced: false,
            text_card: true
        },]
    );
}

#[test]
fn output_review_fix1_video_hold_keeps_one_source_frame_at_mixed_rates() {
    use kinewright_core::output_review::SegmentSampling;
    let mut asset = asset(1, MediaKind::AudioVideo);
    asset.fps = Rational::new(24, 1).unwrap();
    let mut hold = clip(1, 1, 3, 0, 30);
    hold.content = ClipContent::Freeze(kinewright_core::FreezeFrame {
        source_frame: TimeCode(12),
    });
    let document = doc(vec![asset], vec![track(1, vec![hold])]);
    let manifest = manifest(&document);
    let mut settings = settings(&document);
    settings.fps = Rational::new(24, 1).unwrap();
    let record = derive_review_expectations(
        &ReviewExpectationInput {
            document: &document,
            snapshot: SNAPSHOT,
            input_manifest: &manifest,
            settings: &settings,
            transcripts: &[],
        },
        &annotations(),
    )
    .unwrap();
    assert_eq!(record.segments.len(), 1);
    let video = &record.segments[0];
    assert_eq!(
        video.sampling,
        SegmentSampling::VideoHold {
            frame: TimeCode(12),
            source_fps: settings.fps
        }
    );
    assert_eq!(video.project, TimeCode(3)..TimeCode(33));
    assert_eq!(
        video.source,
        times(TimeCode(12)..TimeCode(13), settings.fps).unwrap()
    );
    assert_eq!(
        video.output,
        times(TimeCode(3)..TimeCode(27), settings.fps).unwrap()
    );
}

fn stored_transcript(stream: u32, end_micros: u64) -> kinewright_media::StoredSourceTranscript {
    kinewright_media::StoredSourceTranscript {
        audio_stream: stream,
        recogniser_key: "fixture".into(),
        recording: None,
        words: vec![
            word("hello", 100_000, 400_000),
            word("there", 500_000, end_micros),
        ],
    }
}

fn loaded_speech(
    document: &Document,
    read: impl Fn(
        &str,
        Rational,
        TimeCode,
    ) -> Result<Option<kinewright_media::StoredSourceTranscript>, MediaError>,
) -> ReviewExpectations {
    let manifest = manifest(document);
    let sources = load_source_transcripts(document, &manifest, read).unwrap();
    derive(document, &manifest, &sources.review(), &annotations()).unwrap()
}

/// The store's transcript binds only to its source content, the selected
/// audio stream and the source clock. Anything else is left out, so the
/// speech stays undetermined instead of the review being refused.
#[test]
fn output_review_stored_transcripts_bind_to_source_stream_and_clock() {
    let document = speech_document();
    let content = document.media_pool[0]
        .source_fingerprint
        .content_sha256
        .clone()
        .unwrap();
    let kept = loaded_speech(&document, |sha, _, _| {
        Ok((sha == content).then(|| stored_transcript(1, 800_000)))
    });
    assert!(kept.kept_words.is_determined(), "TRANSCRIPT_KEPT_BINDS");
    assert_eq!(kept.kept_words.known().count(), 2);
    assert_eq!(kept.transcripts.len(), 1);
    assert_eq!(kept.transcripts[0].audio_stream, 1);

    let missing = loaded_speech(&document, |_, _, _| Ok(None));
    assert!(
        !missing.kept_words.is_determined(),
        "TRANSCRIPT_MISSING_NOT_CHECKED"
    );
    assert!(!missing.uncovered_speech_segments.is_empty());

    let other_stream = loaded_speech(&document, |_, _, _| Ok(Some(stored_transcript(2, 800_000))));
    assert!(
        !other_stream.kept_words.is_determined(),
        "TRANSCRIPT_STREAM_REFUSED"
    );
    assert!(other_stream.transcripts.is_empty());

    let past_end = loaded_speech(&document, |_, _, _| {
        Ok(Some(stored_transcript(1, 3_600_000_000)))
    });
    assert!(
        !past_end.kept_words.is_determined(),
        "TRANSCRIPT_TIMING_REFUSED"
    );
    assert!(past_end.transcripts.is_empty());

    let failed = loaded_speech(&document, |_, _, _| Err(MediaError::Cancelled));
    assert!(
        !failed.kept_words.is_determined(),
        "TRANSCRIPT_STORE_FAILURE_NOT_CHECKED"
    );
}

/// No audible source: nothing to transcribe, and silence is proven.
#[test]
fn output_review_stored_transcripts_absent_audio_proves_no_speech() {
    let document = doc(
        vec![asset(1, MediaKind::Video)],
        vec![track(1, vec![clip(1, 1, 0, 0, 30)])],
    );
    let expectations = loaded_speech(&document, |_, _, _| Ok(None));
    assert!(
        expectations.kept_words.is_determined(),
        "NO_AUDIO_DETERMINED"
    );
    assert_eq!(expectations.kept_words.known().count(), 0);
}

/// A silent picture for two seconds, then a shot of a talking head under a
/// title. The shot is shown twice, the second time from its frame 10 to ten
/// frames past its end. Returns the clips showing it.
fn shot_document() -> (Document, [ClipId; 2]) {
    let mut document = doc(
        vec![asset(1, MediaKind::AudioVideo), asset(2, MediaKind::Video)],
        vec![
            track(1, vec![clip(1, 2, 0, 0, 60), clip(2, 1, 60, 30, 90)]),
            track(2, vec![title(3, 60, "Take 2", false)]),
        ],
    );
    kinewright_core::apply_batch(
        &mut document,
        &[kinewright_core::Operation::MakeComposite {
            composite: kinewright_core::CompositeId(1),
            name: "head".into(),
            clips: vec![ClipId(2), ClipId(3)],
        }],
    )
    .unwrap();
    let mut shown = [ClipId(0), ClipId(50)];
    let clips = document
        .tracks
        .iter_mut()
        .map(|track| &mut track.clips)
        .find(|clips| clips.iter().any(|clip| clip.content.composite().is_some()))
        .unwrap();
    let mut again = clips
        .iter()
        .find(|clip| clip.content.composite().is_some())
        .unwrap()
        .clone();
    shown[0] = again.id;
    again.id = shown[1];
    again.timeline_start = TimeCode(120);
    again.source_range = TimeCode(10)..TimeCode(70);
    clips.push(again);
    document.duration = TimeCode(180);
    (document, shown)
}

#[test]
fn mo3_repair_crossing_into_a_shot_needs_review_even_when_direct_media_maps() {
    use crate::writer_host::review_stills::parent_shot_overlaps;

    let (document, _) = shot_document();
    let micros = |frame| {
        ExactMicros::frames(TimeCode(frame), document.fps)
            .unwrap()
            .floor()
    };
    assert!(!parent_shot_overlaps(&document, micros(55), micros(60)));
    assert!(parent_shot_overlaps(&document, micros(55), micros(61)));
    assert!(!parent_shot_overlaps(&document, micros(180), micros(185)));
}

/// The shot of `shot_document`, shown by model screens instead of ordinary clips.
fn screen_document() -> (Document, [ClipId; 2]) {
    use kinewright_core::{CompositeId, Operation};
    let (mut document, shown) = shot_document();
    let asset = crate::shots::tests::model_with_a_screen();
    document.model_assets.push(asset.clone());
    let clips = shown.map(|id| {
        let track = (document.tracks.iter())
            .find(|track| track.clips.iter().any(|clip| clip.id == id))
            .unwrap()
            .id;
        let clip = document.clip(id).unwrap().clone();
        let model = document.next_clip_id().unwrap();
        kinewright_core::apply_batch(
            &mut document,
            &[
                Operation::DeleteClip { clip: id },
                Operation::AddModelClip {
                    model_asset: asset.id,
                    track,
                    timeline_start: clip.timeline_start,
                    duration: TimeCode(60),
                    effects: vec![],
                },
                Operation::SetModelScreen {
                    clip: model,
                    screen: Some(crate::shots::tests::screen(CompositeId(1))),
                },
            ],
        )
        .unwrap();
        model
    });
    (document, clips)
}

#[test]
fn a_repair_crossing_a_model_screen_needs_review() {
    use crate::writer_host::review_stills::parent_shot_overlaps;
    let (document, _) = screen_document();
    let micros = |frame| {
        ExactMicros::frames(TimeCode(frame), document.fps)
            .unwrap()
            .floor()
    };
    assert!(!parent_shot_overlaps(&document, micros(55), micros(60)));
    assert!(parent_shot_overlaps(&document, micros(55), micros(61)));
}

/// A model screen plays no sound, so nothing is looked up or expected there.
#[test]
fn a_recording_only_on_a_model_screen_has_no_speech_to_check() {
    let (document, _) = screen_document();
    let reads = std::cell::Cell::new(0);
    let record = loaded_speech(&document, |_, _, _| {
        reads.set(reads.get() + 1);
        Ok(Some(stored_transcript(1, 800_000)))
    });
    assert_eq!(reads.get(), 0);
    assert!(record.transcripts.is_empty());
    assert!(record.kept_words.is_determined());
    assert!(nested(&record, ReviewLane::Audio).is_empty());
}

/// A title on a turned surface is on the output, with no rectangle to compare.
#[test]
fn a_title_on_a_model_screen_is_expected_and_unresolved() {
    let (mut document, shown) = screen_document();
    let mut declared = annotations();
    declared.sourced_elements = vec![ClipId(3)];
    let record = derive(&document, &manifest(&document), &[], &declared).unwrap();
    let titles: Vec<_> = (record.overlays.titles.known())
        .map(|title| {
            let bounds: Vec<_> = title.visible.iter().map(|run| run.bounds).collect();
            (title.element, title.through.clone(), title.sourced, bounds)
        })
        .collect();
    let unplaced = vec![Err(OverlayUnknown::GeometryUnavailable)];
    assert_eq!(
        titles,
        shown.map(|model| (ClipId(3), vec![model], true, unplaced.clone()))
    );
    assert!(!record.overlays.is_resolved());
    assert!(record.overlays.annotated_off_output.is_empty());
    let pictures = nested(&record, ReviewLane::Video);
    assert_eq!(
        pictures.iter().map(|it| it.id.clip).collect::<Vec<_>>(),
        shown
    );

    for clip in document.tracks.iter_mut().flat_map(|it| &mut it.clips) {
        clip.enabled = !shown.contains(&clip.id);
    }
    let record = derive(&document, &manifest(&document), &[], &declared).unwrap();
    assert_eq!(record.overlays.titles.known().count(), 0);
    assert_eq!(record.overlays.annotated_off_output.len(), 1);
}

fn nested(record: &ReviewExpectations, lane: ReviewLane) -> Vec<&ReviewSegment> {
    (record.segments.iter())
        .filter(|segment| segment.id.nested != 0 && segment.id.lane == lane)
        .collect()
}

/// Each place a shot is shown has its own segments and words, on the output
/// clock, ending where the shot's contents do.
#[test]
fn mo3_a_shot_is_mapped_at_every_place_it_is_shown() {
    let (document, shown) = shot_document();
    let fps = document.fps;
    let manifest = manifest(&document);
    let words = [
        word("first", 1_100_000, 1_200_000),
        word("both", 2_000_000, 2_200_000),
    ];
    let record = derive(&document, &manifest, &[transcript(&words)], &annotations()).unwrap();
    let frames = |start, end| times(TimeCode(start)..TimeCode(end), fps).unwrap();
    for lane in [ReviewLane::Audio, ReviewLane::Video] {
        let found = nested(&record, lane);
        assert_eq!(
            found
                .iter()
                .map(|segment| (
                    segment.id.clip,
                    segment.inside.clone(),
                    segment.asset,
                    segment.project.clone(),
                    segment.output.clone(),
                ))
                .collect::<Vec<_>>(),
            [
                (
                    shown[0],
                    vec![ClipId(2)],
                    AssetId(1),
                    TimeCode(60)..TimeCode(120),
                    frames(60, 120),
                ),
                (
                    shown[1],
                    vec![ClipId(2)],
                    AssetId(1),
                    TimeCode(120)..TimeCode(170),
                    frames(120, 170),
                ),
            ],
            "{lane:?}"
        );
        assert_ne!(found[0].id, found[1].id);
        assert!(
            (document.tracks.iter())
                .filter(|track| track.id == found[0].track)
                .any(|track| track.clips.iter().any(|clip| clip.id == shown[0]))
        );
    }
    let picture = nested(&record, ReviewLane::Video);
    assert_eq!(picture[0].source, frames(30, 90));
    assert_eq!(picture[1].source, frames(40, 90));
    assert_eq!(
        picture[0].sampling,
        SegmentSampling::InsideShot { source_fps: fps }
    );
    let sound = nested(&record, ReviewLane::Audio);
    assert_eq!(
        record
            .kept_words
            .known()
            .map(|word| (word.text.as_str(), word.segment, word.output.clone()))
            .collect::<Vec<_>>(),
        [
            ("first", sound[0].id, us(2_100_000)..us(2_200_000)),
            ("both", sound[0].id, us(3_000_000)..us(3_200_000)),
            (
                "both",
                sound[1].id,
                ExactMicros::new(14_000_000, 3).unwrap()..ExactMicros::new(14_600_000, 3).unwrap()
            ),
        ]
    );
    assert!(record.kept_words.is_determined());
    assert!(!record.av_landmarks.is_determined());
}

/// A title in a shot is judged for delivery like any other, and is expected
/// on the output at each place the shot is shown.
#[test]
fn mo3_text_inside_a_shot_is_expected_where_the_shot_puts_it() {
    let (mut document, shown) = shot_document();
    let manifest = manifest(&document);
    let record = derive(&document, &manifest, &[], &annotations()).unwrap();
    let frames = |start, end| times(TimeCode(start)..TimeCode(end), document.fps).unwrap();
    let titles: Vec<_> = record.overlays.titles.known().collect();
    assert_eq!(titles.len(), 2);
    let tracks = &document.composites[0].tracks;
    let text = (tracks.iter().flat_map(|track| &track.clips))
        .find_map(|clip| match &clip.content {
            ClipContent::Title(title) => Some(title),
            _ => None,
        })
        .unwrap();
    let bounds = kinewright_core::title_layout(text, settings(&document).resolution)
        .unwrap()
        .visual_bounds;
    let places = [frames(60, 90), frames(120, 140)].into_iter().zip(shown);
    for (title, (output, through)) in titles.iter().zip(places) {
        assert_eq!(title.element, ClipId(3));
        assert_eq!(title.through, [through]);
        assert_eq!(title.text, OverlayText::Expected("Take 2".into()));
        assert_eq!(title.cue, output);
        assert_eq!(title.visible.len(), 1);
        assert_eq!(title.visible[0].output, output);
        assert_eq!(title.visible[0].bounds, Ok(bounds));
    }
    assert!(record.overlays.is_resolved());
    assert!(
        delivery_eligibility(&record).contains(&DeliveryException::Element {
            element: ClipId(3),
            reason: EligibilityReason::NumericCharacter,
        })
    );
    // An author's declaration about it is kept rather than refused.
    let mut declared = annotations();
    declared.sourced_elements = vec![ClipId(3)];
    let record = derive(&document, &manifest, &[], &declared).unwrap();
    assert!(record.overlays.titles.known().all(|title| title.sourced));
    assert!(record.overlays.annotated_off_output.is_empty());

    // Under a blend mode its place is known but its pixels are not: only the
    // use that has it is unresolved.
    (document
        .tracks
        .iter_mut()
        .flat_map(|track| &mut track.clips))
    .find(|clip| clip.id == shown[1])
    .unwrap()
    .blend_mode = kinewright_core::BlendMode::Screen;
    let record = derive(&document, &manifest, &[], &annotations()).unwrap();
    let bounds: Vec<_> = (record.overlays.titles.known())
        .map(|title| title.visible[0].bounds)
        .collect();
    assert!(bounds[0].is_ok());
    assert_eq!(bounds[1], Err(OverlayUnknown::BlendMode));
    assert!(!record.overlays.is_resolved());
}

/// A title is laid out for the raster its shot is drawn at, which may have
/// room for a line the export has not, or the other way round.
#[test]
fn mo3_text_inside_a_shot_is_laid_out_at_the_size_of_the_shot() {
    type Case<'a> = (&'a str, (u32, u32), &'a [(u32, u32)], (u32, u32), bool);
    let long = &"Twelve signs".repeat(10);
    let short = &"Twelve signs".repeat(5);
    let (large, small) = ((1920, 1080), (320, 180));
    let fits = |text: &str, size| {
        let title = Title {
            text: text.into(),
            ..Title::default()
        };
        kinewright_core::title_layout(&title, size).is_some()
    };
    let tiny = (160, 90);
    assert!(fits(long, large) && !fits(long, small) && fits(short, large) && !fits(short, tiny));

    // The text, the project's size, those of the shots from the outside in,
    // the export's size, and whether the line fits where it is drawn.
    let cases: [Case<'_>; 7] = [
        (long, small, &[large], small, true),
        (short, large, &[tiny], large, false),
        (long, small, &[(640, 360), large], small, true),
        (short, large, &[large, tiny], large, false),
        (short, tiny, &[tiny, large], tiny, true),
        // A smaller export draws the shots smaller too.
        (long, large, &[large], small, false),
        (short, large, &[(960, 540), large], (960, 540), true),
    ];
    for (text, project, shots, export, fit) in cases {
        let mut document = doc(Vec::new(), vec![track(1, vec![title(3, 0, text, false)])]);
        for (index, size) in (1..).zip(shots.iter().rev()) {
            let inside = document.tracks[0].clips[0].id;
            let make = kinewright_core::Operation::MakeComposite {
                composite: kinewright_core::CompositeId(index),
                name: format!("Shot {index}"),
                clips: vec![inside],
            };
            kinewright_core::apply_batch(&mut document, &[make]).unwrap();
            document.composites.last_mut().unwrap().resolution = *size;
        }
        document.resolution = project;
        document.validate().unwrap();
        let mut settings = settings(&document);
        settings.resolution = export;
        let manifest = manifest(&document);
        let input = ReviewExpectationInput {
            document: &document,
            snapshot: SNAPSHOT,
            input_manifest: &manifest,
            settings: &settings,
            transcripts: &[],
        };
        let record = derive_review_expectations(&input, &annotations()).unwrap();
        let titles: Vec<_> = record.overlays.titles.known().collect();
        let case = format!(
            "{} characters, {project:?} {shots:?} {export:?}",
            text.len()
        );
        assert_eq!(titles.len(), 1, "{case}");
        assert_eq!(titles[0].through.len(), shots.len(), "{case}");
        let unavailable = OverlayUnknown::TextLayoutUnavailable;
        let expected = if fit {
            (
                OverlayText::Expected(text.into()),
                OverlayPixels::RenderedText,
            )
        } else {
            (
                OverlayText::Unknown(unavailable),
                OverlayPixels::Unknown(unavailable),
            )
        };
        assert_eq!(
            (titles[0].text.clone(), titles[0].pixels),
            expected,
            "{case}"
        );
        let placed = &titles[0].visible[0].bounds;
        assert_eq!(placed.is_ok(), fit, "{case}: {placed:?}");
        assert_eq!(record.overlays.is_resolved(), fit, "{case}");
    }
}

/// Each use of a shot has its own matte coverage. The recording inside
/// the shot is expected only where it is drawn.
#[test]
fn mo5_only_the_use_with_a_gap_in_its_matte_stays_unresolved() {
    let (document, shown) = shot_document();
    let shaped = |document: &mut Document, clip: ClipId, track: u64| {
        let shots = document
            .composites
            .iter_mut()
            .flat_map(|shot| &mut shot.tracks);
        (document.tracks.iter_mut().chain(shots))
            .flat_map(|track| &mut track.clips)
            .find(|it| it.id == clip)
            .unwrap()
            .track_matte = Some(kinewright_core::TrackMatte {
            track: TrackId(track),
            channel: kinewright_core::MatteChannel::Alpha,
            invert: false,
        });
    };
    let bounds = |document: &Document| {
        let manifest = manifest(document);
        let record = derive(document, &manifest, &[], &annotations()).unwrap();
        assert_eq!(
            record.overlays.is_resolved(),
            record
                .overlays
                .titles
                .known()
                .all(|title| title.visible.iter().all(|run| run.bounds.is_ok()))
        );
        let overlays = (record.overlays.titles.known())
            .filter(|title| title.element == ClipId(3))
            .map(|title| {
                let first = title.visible.first().unwrap();
                assert_eq!(first.output.start, title.cue.start);
                assert_eq!(title.visible.last().unwrap().output.end, title.cue.end);
                let bounds = title
                    .visible
                    .iter()
                    .map(|run| run.bounds.err())
                    .collect::<Vec<_>>();
                (title.through.clone(), bounds)
            })
            .collect::<Vec<_>>();
        (overlays, nested(&record, ReviewLane::Video).len())
    };
    let matte = Some(OverlayUnknown::TrackMatte);
    let both = |first, second| vec![(vec![shown[0]], first), (vec![shown[1]], second)];
    assert_eq!(bounds(&document), (both(vec![None], vec![None]), 2));

    // On the title, from a picture there for only part of its time.
    let mut on_title = document.clone();
    let shape = track(90, vec![title(91, 5, "O", false)]);
    on_title.composites[0].tracks.push(shape.clone());
    shaped(&mut on_title, ClipId(3), 90);
    on_title.validate().unwrap();
    let (seen, recordings) = bounds(&on_title);
    // The second use starts at local frame 10, past the five-frame gap.
    assert_eq!(seen, both(vec![matte, None], vec![None]));
    assert_eq!(recordings, 2);

    // On one clip that shows the shot, from a track with nothing on it then.
    let mut on_shot = document.clone();
    on_shot.tracks.push(shape);
    shaped(&mut on_shot, shown[1], 90);
    on_shot.validate().unwrap();
    let (seen, recordings) = bounds(&on_shot);
    assert_eq!(seen, both(vec![None], vec![matte]));
    assert_eq!(recordings, 1, "the hidden recording is not on the output");
}

/// Nothing hidden or silent inside a shot is expected on the output.
#[test]
fn mo3_hidden_and_silent_parts_of_a_shot_are_not_expected() {
    let (mut document, shown) = shot_document();
    let manifest = manifest(&document);
    let mut declared = annotations();
    declared.sourced_elements = vec![ClipId(3)];

    let shot = &mut document.composites[0];
    let head = (shot.tracks.iter())
        .find(|track| track.clips.iter().any(|clip| clip.id == ClipId(2)))
        .unwrap()
        .id;
    shot.audio_mix.tracks = vec![kinewright_core::TrackMix {
        track: head,
        gain_tenth_db: 0,
        pan_percent: 0,
        gain_curve: None,
        pan_curve: None,
        mute: true,
        solo: false,
    }];
    for clip in shot.tracks.iter_mut().flat_map(|track| &mut track.clips) {
        clip.enabled = clip.id != ClipId(3);
    }
    let record = derive(&document, &manifest, &[], &declared).unwrap();
    assert!(nested(&record, ReviewLane::Audio).is_empty());
    assert_eq!(nested(&record, ReviewLane::Video).len(), 2);
    assert_eq!(record.overlays.titles.known().count(), 0);
    assert_eq!(
        record.overlays.annotated_off_output,
        [OffOutputAnnotation {
            element: ClipId(3),
            sourced: true,
            text_card: false,
        }]
    );

    // Switching off one clip that shows the shot leaves the other.
    for clip in document
        .tracks
        .iter_mut()
        .flat_map(|track| &mut track.clips)
    {
        clip.enabled = clip.id != shown[0];
    }
    let record = derive(&document, &manifest, &[], &declared).unwrap();
    let left = nested(&record, ReviewLane::Video);
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].id.clip, shown[1]);
}

/// The speech of a recording used only inside a shot is still looked up.
#[test]
fn mo3_a_recording_used_only_in_a_shot_has_its_transcript_loaded() {
    let (document, _) = shot_document();
    let kept = loaded_speech(&document, |_, _, _| Ok(Some(stored_transcript(1, 800_000))));
    assert_eq!(kept.transcripts.len(), 1);
    assert!(kept.kept_words.is_determined());
    let missing = loaded_speech(&document, |_, _, _| Ok(None));
    assert_eq!(missing.uncovered_speech_segments.len(), 2);
    assert!(!missing.kept_words.is_determined());
}

#[test]
fn sample_edits_review_evidence_keeps_neighboring_sources_separate() {
    let mut audio = track(1, vec![]);
    audio.kind = TrackKind::Audio;
    let mut document = doc(vec![asset(1, MediaKind::Audio)], vec![audio]);
    for (at, start) in [(3203, 199), (3204, 16)] {
        kinewright_core::Operation::AddSampleAudio {
            track: TrackId(1),
            asset: AssetId(1),
            at,
            source: start..start + 1,
            decoded_frames: 48000,
        }
        .apply(&mut document)
        .unwrap();
    }
    let record = derive(&document, &manifest(&document), &[], &annotations()).unwrap();
    let segments = &record.segments;
    assert_eq!(segments.len(), 2);
    let exact = |n: u64| ExactMicros::new(u128::from(n) * 1_000_000, 48_000).unwrap();
    assert_eq!(segments[0].output, exact(3203)..exact(3204));
    assert_eq!(segments[1].output, exact(3204)..exact(3205));
    assert_eq!(segments[0].source, exact(199)..exact(200));
    assert_eq!(segments[1].source, exact(16)..exact(17));
    let spans = crate::dialogue_tools::spans(&document).unwrap();
    assert_eq!(spans.len(), 2);
    assert!(spans.iter().all(|s| !s.proven));
}

#[test]
fn sample_edits_review_binds_converted_speech() {
    check_converted_speech(kinewright_core::MAIN_TIMELINE);
}

#[test]
fn sample_edits_review_binds_converted_speech_inside_a_shot() {
    check_converted_speech(kinewright_core::CompositeId(1));
}

fn check_converted_speech(timeline: kinewright_core::CompositeId) {
    use kinewright_core::{AudioEdit, MAIN_TIMELINE, Operation};

    let exact = |n: u64| ExactMicros::new(u128::from(n) * 1_000_000, 48_000).unwrap();

    let mut audio = track(1, vec![clip(1, 1, 5, 3, 18)]);
    audio.kind = TrackKind::Audio;
    let (_file, media) = recording::recording("0", 30);
    let mut document = doc(vec![media], vec![audio]);

    let (target, start) = if timeline == MAIN_TIMELINE {
        (TrackId(1), 8_000)
    } else {
        Operation::MakeComposite {
            composite: timeline,
            name: "Speech".into(),
            clips: vec![ClipId(1)],
        }
        .apply(&mut document)
        .unwrap();
        (document.composites[0].tracks[0].id, 0)
    };
    for edit in [
        AudioEdit::Convert {
            decoded_frames: 38_400,
        },
        AudioEdit::Trim {
            source: 4_801..19_199,
        },
        AudioEdit::Move {
            track: target,
            at: start + 2,
        },
        AudioEdit::Split { at: start + 4_001 },
    ] {
        Operation::EditSampleAudio {
            clip: ClipId(1),
            edit,
        }
        .inside(timeline)
        .apply(&mut document)
        .unwrap();
    }
    let kept = recording::measured(&document, 0, &stored_transcript(1, 800_000).words);
    assert_eq!(kept.transcripts.len(), 1);
    assert!(kept.kept_words.is_determined());
    assert!(kept.uncovered_speech_segments.is_empty());
    assert_eq!(
        kept.kept_words
            .known()
            .map(|word| (word.text.as_str(), word.output.clone(), word.clipped))
            .collect::<Vec<_>>(),
        [
            ("hello", exact(8_002)..exact(12_001), true),
            ("hello", exact(12_001)..exact(22_400), true),
        ]
    );
    let manifest = recording::admitted(&document, 0);
    let wrong = load_source_transcripts(&document, &manifest, |_, _, _| {
        Ok(Some(stored_transcript(2, 800_000)))
    })
    .unwrap();
    let refused = derive(&document, &manifest, &wrong.review(), &annotations()).unwrap();
    assert!(refused.transcripts.is_empty());
    assert!(!refused.kept_words.is_determined());
    assert_eq!(refused.uncovered_speech_segments.len(), 2);
}

#[test]
fn a_frame_split_keeps_review_and_dialogue_on_the_same_recording_sample() {
    let mut sound = asset(1, MediaKind::Audio);
    sound.fps = Rational::new(30, 1).unwrap();
    // The 106 source frames end 400 samples before the last project frame ends.
    let mut audio = track(1, vec![clip(1, 1, 0, 0, 106)]);
    audio.kind = TrackKind::Audio;
    let mut document = doc(vec![sound], vec![audio]);
    document.fps = Rational::new(24, 1).unwrap();
    document.duration = TimeCode(85);
    kinewright_core::Operation::SplitClip {
        clip: ClipId(1),
        at: TimeCode(37),
    }
    .apply(&mut document)
    .unwrap();
    let record = derive(&document, &manifest(&document), &[], &annotations()).unwrap();
    let spans = crate::dialogue_tools::spans(&document).unwrap();
    let sample = |n: u64| ExactMicros::new(u128::from(n) * 1_000_000, 48_000).unwrap();
    let seam = sample(74_000);
    let [left, right] = record.segments.as_slice() else {
        panic!("one review interval per half");
    };
    assert_eq!((left.output.end, right.output.start), (seam, seam));
    assert_eq!((left.source.end, right.source.start), (seam, seam));
    assert_eq!(spans.len(), 2);
    assert!(spans.iter().all(|s| s.proven));
    assert_eq!((spans[0].source.end, spans[1].source.start), (seam, seam));
    assert_eq!(spans[0].source.padding, ExactMicros::ZERO);
    assert_eq!(spans[1].source.padding, sample(400));
    assert_eq!(right.output.end, sample(169_600));
    assert_eq!(spans[1].source.end, right.source.end);
}

#[test]
fn fractional_splits_preserve_the_review_samples_and_exact_dialogue_times() {
    let mut sound = asset(1, MediaKind::Audio);
    sound.fps = Rational::new(30_000, 1001).unwrap();
    let mut audio = track(1, vec![clip(1, 1, 5, 11, 51)]);
    audio.kind = TrackKind::Audio;
    let mut document = doc(vec![sound], vec![audio]);
    document.fps = Rational::new(24_000, 1001).unwrap();
    document.duration = TimeCode(37);
    let whole = crate::dialogue_tools::spans(&document).unwrap().remove(0);
    let uncut = derive(&document, &manifest(&document), &[], &annotations()).unwrap();
    for (clip, at) in [(1, 9), (2, 10)] {
        kinewright_core::Operation::SplitClip {
            clip: ClipId(clip),
            at: TimeCode(at),
        }
        .apply(&mut document)
        .unwrap();
    }
    document.validate().unwrap();
    let record = derive(&document, &manifest(&document), &[], &annotations()).unwrap();
    let spans = crate::dialogue_tools::spans(&document).unwrap();
    assert_eq!(spans.len(), 3);
    assert_eq!(record.segments.len(), 3);
    assert!(spans.iter().all(|s| s.proven));
    assert_eq!(spans[0].source.start, whole.source.start);
    assert_eq!(spans[2].source.end, whole.source.end);
    assert_eq!(spans[2].source.padding, whole.source.padding);
    assert_eq!(
        record.segments[0].source.start,
        uncut.segments[0].source.start
    );
    assert_eq!(record.segments[2].source.end, uncut.segments[0].source.end);
    for (i, n) in [25_625, 27_627].into_iter().enumerate() {
        let seam = ExactMicros::new(n * 1_000_000, 48_000).unwrap();
        assert_eq!(
            (
                record.segments[i].source.end,
                record.segments[i + 1].source.start
            ),
            (seam, seam)
        );
        // Frame 11 of the recording starts three fifths of a sample into the mix grid.
        let exact = ExactMicros::new((5 * n + 3) * 1_000_000, 5 * 48_000).unwrap();
        assert_eq!(
            (spans[i].source.end, spans[i + 1].source.start),
            (exact, exact)
        );
    }
}
