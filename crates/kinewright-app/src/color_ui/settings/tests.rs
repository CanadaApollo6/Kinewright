use super::source::{lock, set_insertion};
use super::*;
use crate::ix1_tests::{click_text, layout_text_position};
use kinewright_core::{
    ColorBitDepth, ColorMatrix, ColorPrimaries, ColorRange, ColorTransfer, ColorWhitePoint,
    Document, Event, Insertion, MediaKind,
};
use kinewright_project::operation_actor::Core;

fn footage() -> MediaAsset {
    super::super::tests::asset(
        MediaKind::Video,
        kinewright_core::ColorDescription {
            primaries: ColorPrimaries::Bt2020,
            transfer: ColorTransfer::Smpte2084,
            matrix: ColorMatrix::Rgb,
            range: ColorRange::Full,
            bit_depth: ColorBitDepth::Ten,
            white_point: ColorWhitePoint::Unknown,
            ..ColorContext::default().delivery
        },
    )
}

#[test]
fn lock_preserves_raw_probe_and_reference_across_space_changes() {
    let asset = footage();
    let mut context = ColorContext::default();
    let automatic = context.management.resolve_source(&asset).unwrap();
    assert!(automatic.profile_assumption.is_some());
    assert_eq!(automatic.input_intent.id, IntentId::EetfToTarget);
    lock(&mut context.management, &asset, ColorTransfer::AribStdB67);
    let original = context.clone();
    switch_space(&mut context, WorkingSpace::Hdr2020);
    context.management.working_reference.peak_nits = 4000;
    let source = context.management.resolve_source(&asset).unwrap();
    assert!(source.locked && source.reference_mismatch);
    assert_eq!(source.reference.peak_nits, 1000);
    assert_eq!(source.input_intent.id, IntentId::None);
    assert_eq!(source.description.transfer, ColorTransfer::AribStdB67);
    assert_eq!(asset, footage());
    switch_space(&mut context, WorkingSpace::Sdr709);
    context.management.working_reference.peak_nits = 1000;
    assert_eq!(context, original);
}

#[test]
fn every_supported_sdr_transfer_has_both_insertions_and_a_native_return() {
    let asset = footage();
    for transfer in [
        ColorTransfer::Bt709,
        ColorTransfer::Bt1886,
        ColorTransfer::Srgb,
    ] {
        let mut context = ColorContext::hdr_rec2020();
        lock(&mut context.management, &asset, transfer.clone());
        let source = context.management.resolve_source(&asset).unwrap();
        assert_eq!(source.description.transfer, transfer);
        assert_eq!(source.input_intent.id, IntentId::AppearancePreserving);
        let setting = context.management.sources.get_mut(&asset.id).unwrap();
        set_insertion(setting, Insertion::SceneMatching);
        assert_eq!(
            context
                .management
                .resolve_source(&asset)
                .unwrap()
                .input_intent
                .id,
            IntentId::SceneMatching
        );
        switch_space(&mut context, WorkingSpace::Sdr709);
        assert_eq!(
            context
                .management
                .resolve_source(&asset)
                .unwrap()
                .input_intent
                .id,
            IntentId::None
        );
    }
}

#[derive(Default)]
struct Editor {
    ctx: egui::Context,
    document: Document,
    revision: TimelineRevision,
    selected: bool,
    blocked: bool,
    commands: Vec<Command>,
    events: Vec<egui::Event>,
}

impl Editor {
    fn frame(&mut self, click: Option<egui::Pos2>) -> egui::FullOutput {
        let draw = |ui: &mut egui::Ui| {
            ui.set_width(184.0);
            let asset = self.selected.then(|| &self.document.media_pool[0]);
            if let Some(command) = settings_button(
                ui,
                1,
                self.revision,
                &self.document.color_context,
                asset,
                self.blocked,
            ) {
                self.commands.push(command);
            }
        };
        if let Some(at) = click {
            click_text(&self.ctx, at, egui::PointerButton::Primary, draw)
        } else {
            self.ctx.run_ui(
                egui::RawInput {
                    events: std::mem::take(&mut self.events),
                    ..Default::default()
                },
                draw,
            )
        }
    }

    fn click(&mut self, label: &str) {
        self.click_nth(label, 0);
    }

    fn click_nth(&mut self, label: &str, ordinal: usize) {
        self.frame(None);
        let output = self.frame(None);
        let index = std::cell::Cell::new(0);
        let at = layout_text_position(&output, |s| {
            s == label && index.replace(index.get() + 1) == ordinal
        });
        self.frame(Some(at));
    }

    fn write(&mut self, value: &str, replacement: &str) {
        self.write_nth(value, 0, replacement);
    }

    fn write_nth(&mut self, value: &str, ordinal: usize, replacement: &str) {
        self.click_nth(value, ordinal);
        self.events = vec![
            egui::Event::Key {
                key: egui::Key::A,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::COMMAND,
            },
            egui::Event::Paste(replacement.to_owned()),
        ];
        self.frame(None);
    }

    fn apply(&mut self) {
        self.click("Apply");
        assert_eq!(self.commands.len(), 1);
        let Command::DoIfRevision {
            expected,
            operation: Operation::SetColorContext { color_context },
            ..
        } = self.commands.pop().unwrap()
        else {
            panic!("expected one gated color edit")
        };
        assert_eq!(expected, self.revision);
        color_context.validate_management().unwrap();
        self.document.color_context = color_context;
        self.revision.0 += 1;
    }

    fn text(&mut self) -> String {
        self.frame(None);
        crate::theme::painted_text(&self.frame(None)).join(" ")
    }
}

#[test]
fn opening_sdr_is_read_only_and_a_space_change_is_one_revision_checked_undo() {
    let mut editor = Editor::default();
    let bytes = serde_json::to_vec(&editor.document).unwrap();
    editor.click("Project color · SDR");
    editor.click("Cancel");
    assert!(editor.commands.is_empty());
    assert_eq!(serde_json::to_vec(&editor.document).unwrap(), bytes);
    editor.click("Project color · SDR");
    editor.click("HDR Rec.2020");
    let hdr = editor.text();
    assert!(hdr.contains("88.2 nits"), "{hdr}");
    assert!(hdr.contains("YouTube HLG"), "{hdr}");
    editor.click("Apply");
    assert_eq!(editor.commands.len(), 1);
    let command = editor.commands.pop().unwrap();
    let core = Core::for_test(editor.document).unwrap();
    let changed = |command| match core.request(command).unwrap() {
        Event::DocumentChanged { doc, .. } => doc,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        changed(command.clone()).color_context,
        ColorContext::hdr_rec2020()
    );
    assert!(matches!(
        core.request(command).unwrap(),
        Event::RevisionConflict { .. }
    ));
    assert_eq!(serde_json::to_vec(&*changed(Command::Undo)).unwrap(), bytes);
    assert_eq!(
        changed(Command::Redo).color_context,
        ColorContext::hdr_rec2020()
    );
}

#[test]
fn stale_or_read_only_popups_cannot_commit_an_old_context() {
    let mut editor = Editor::default();
    editor.click("Project color · SDR");
    editor.click("HDR Rec.2020");
    assert!(editor.text().contains("SDR preview"));
    editor.revision.0 += 1;
    assert!(!editor.text().contains("Apply"));
    editor.click("Project color · SDR");
    assert!(!editor.text().contains("SDR preview"));
    editor.click("HDR Rec.2020");
    editor.blocked = true;
    editor.click("Apply");
    assert!(editor.commands.is_empty());
}

#[test]
fn invalid_white_stays_visible_until_repaired_and_preview_cannot_change_delivery() {
    let mut editor = Editor::default();
    editor.document.color_context = ColorContext::hdr_rec2020();
    let lane = DeliveryLane::YoutubeHlg;
    let output = OutputTarget {
        target_peak_nits: Some(2000),
        ..OutputTarget::new(lane)
    };
    editor
        .document
        .color_context
        .management
        .outputs
        .insert(lane, output);
    editor.click("Project color · HDR");
    editor.write("203", "401");
    assert!(editor.text().contains("401"));
    assert!(editor.text().contains("100..=400"));
    editor.click("Apply");
    assert!(editor.commands.is_empty());
    editor.write("401", "250");
    editor.click("Hard clip");
    editor.apply();
    let management = editor.document.color_context.management;
    assert_eq!(management.working_reference.reference_white_nits, 250);
    assert_eq!(management.preview.tone_intent.id, IntentId::HardClipInspect);
    assert_eq!(management.preview.gamut_intent.id, IntentId::GamutCompress);
    assert_eq!(management.outputs, [(lane, output)].into());
}

#[test]
fn selecting_a_lock_then_auto_preserves_the_probe_and_restores_the_assumption() {
    let mut editor = Editor {
        selected: true,
        ..Editor::default()
    };
    editor.document.media_pool.push(footage());
    editor.document.color_context = ColorContext::hdr_rec2020();
    editor.click("Interpret footage");
    assert!(editor.text().contains("D65 assumed"));
    editor.click("HLG");
    editor.write("1000", "2000");
    assert!(editor.text().contains("differs from project"));
    editor.apply();
    let source = editor
        .document
        .color_context
        .management
        .resolve_source(&footage())
        .unwrap();
    assert!(source.locked && source.reference_mismatch);
    assert_eq!(source.description.transfer, ColorTransfer::AribStdB67);
    editor.click("Interpret footage");
    editor.click("Rec.709");
    editor.click("Match scene");
    editor.apply();
    let source = editor
        .document
        .color_context
        .management
        .resolve_source(&footage())
        .unwrap();
    assert_eq!(source.input_intent.id, IntentId::SceneMatching);
    editor.click("Interpret footage");
    editor.click("Auto");
    assert!(editor.text().contains("D65 assumed"));
    editor.apply();
    assert_eq!(editor.document.color_context, ColorContext::hdr_rec2020());
    assert_eq!(editor.document.media_pool, [footage()]);
}

#[test]
fn invalid_pq_lock_never_substitutes_an_invented_depth() {
    let mut editor = Editor {
        selected: true,
        ..Editor::default()
    };
    let mut asset = footage();
    asset.color_description.bit_depth = ColorBitDepth::Eight;
    asset.color_description.primaries = ColorPrimaries::Bt709;
    asset.color_description.transfer = ColorTransfer::Bt709;
    editor.document.media_pool.push(asset.clone());
    editor.click("Interpret footage");
    editor.click("PQ");
    assert!(editor.text().contains("bit_depth"));
    editor.click("Apply");
    assert!(editor.commands.is_empty());
    assert_eq!(editor.document.media_pool, [asset]);
}

#[test]
fn target_peaks_and_ceiling_are_independent_and_revert_to_inheritance() {
    let mut editor = Editor::default();
    editor.document.color_context = ColorContext::hdr_rec2020();
    editor.click("Project color · HDR");
    editor.click_nth("Auto", 0);
    editor.write("100", "80");
    editor.click_nth("Auto", 2);
    editor.write("100", "120");
    editor.click_nth("Auto", 4);
    editor.write_nth("1000", 1, "2000");
    editor.click_nth("Auto", 5);
    editor.write_nth("1000", 1, "4000");
    editor.apply();
    let management = &editor.document.color_context.management;
    assert_eq!(management.preview.target_peak_nits, Some(80));
    assert_eq!(
        management.outputs[&DeliveryLane::SdrFromHdr].target_peak_nits,
        Some(120)
    );
    let hlg = management.outputs[&DeliveryLane::YoutubeHlg];
    assert_eq!(hlg.target_peak_nits, Some(2000));
    assert_eq!(
        hlg.tone_intent.params,
        IntentParams::Eetf {
            source_ceiling_nits: Some(4000)
        }
    );
    editor.click("Project color · HDR");
    for ordinal in [0, 2, 4, 5] {
        editor.click_nth("Auto", ordinal);
    }
    editor.apply();
    assert_eq!(editor.document.color_context, ColorContext::hdr_rec2020());
}

#[test]
fn valid_hdr_context_is_never_offered_as_a_legacy_reset() {
    let context = ColorContext::hdr_rec2020();
    assert!(!super::super::managed_sdr_reset_needed(&context));
    assert!(super::super::color_pipeline_summary(&context)[3].contains("HDR Rec.2020"));
}

#[test]
fn raw_metadata_status_and_lock_survive_history_without_a_probe_edit() {
    use kinewright_core::{HdrMetadataKind, HdrMetadataRecord, HdrMetadataScope};
    let mut asset = footage();
    asset.hdr_source_metadata.push(HdrMetadataRecord {
        scope: HdrMetadataScope::Frame(2),
        kind: HdrMetadataKind::ContentLight,
        fields: [("max_content".into(), "broken".into())].into(),
    });
    let mut editor = Editor {
        selected: true,
        ..Editor::default()
    };
    editor.document.media_pool.push(asset.clone());
    editor.click("Interpret footage");
    assert!(editor.text().contains("Content light · malformed"));
    editor.click("HLG");
    editor.click("Apply");
    let core = Core::for_test(editor.document).unwrap();
    let check = |command, locked| {
        let Event::DocumentChanged { doc, .. } = core.request(command).unwrap() else {
            panic!("expected a color edit")
        };
        assert_eq!(doc.media_pool[0], asset);
        assert_eq!(
            doc.color_context
                .management
                .resolve_source(&asset)
                .unwrap()
                .locked,
            locked
        );
    };
    check(editor.commands.pop().unwrap(), true);
    check(Command::Undo, false);
    check(Command::Redo, true);
}

#[test]
fn switching_to_sdr_releases_the_hidden_preview_ceiling() {
    let mut editor = Editor::default();
    editor.document.color_context = ColorContext::hdr_rec2020();
    editor
        .document
        .color_context
        .management
        .preview
        .tone_intent
        .params = IntentParams::Eetf {
        source_ceiling_nits: Some(1000),
    };
    editor.document.color_context.validate_management().unwrap();
    editor.click("Project color · HDR");
    editor.click("SDR Rec.709");
    editor.apply();
    editor.click("Project color · SDR");
    editor.write("1000", "2000");
    editor.apply();
    let management = &editor.document.color_context.management;
    assert_eq!(management.working_reference.peak_nits, 2000);
    assert_eq!(management.preview, OutputTarget::default());
}

#[test]
fn switching_to_sdr_discards_an_invalid_preview_draft_but_restores_saved_hdr_targets() {
    let mut editor = Editor::default();
    editor.document.color_context = ColorContext::hdr_rec2020();
    editor
        .document
        .color_context
        .management
        .preview
        .target_peak_nits = Some(141);
    editor.click("Project color · HDR");
    editor.write("141", "49");
    editor.click("Apply");
    assert!(editor.commands.is_empty());
    editor.click("SDR Rec.709");
    editor.click("HDR Rec.2020");
    assert!(editor.text().contains("141"));
    editor.write("141", "49");
    editor.click("SDR Rec.709");
    editor.apply();
    assert_eq!(editor.document.color_context, ColorContext::sdr_rec709());
}

#[test]
fn changing_an_sdr_transfer_keeps_the_selected_insertion() {
    let mut editor = Editor {
        selected: true,
        ..Editor::default()
    };
    editor.document.media_pool.push(footage());
    editor.document.color_context = ColorContext::hdr_rec2020();
    editor.click("Interpret footage");
    editor.click("Rec.709");
    editor.click("Match scene");
    editor.apply();
    editor.click("Interpret footage");
    editor.click("BT.1886");
    editor.apply();
    let source = editor
        .document
        .color_context
        .management
        .resolve_source(&footage())
        .unwrap();
    assert_eq!(source.description.transfer, ColorTransfer::Bt1886);
    assert_eq!(source.input_intent.id, IntentId::SceneMatching);
}

#[test]
fn an_existing_sdr_project_can_clear_a_saved_preview_ceiling() {
    let mut editor = Editor::default();
    editor
        .document
        .color_context
        .management
        .preview
        .tone_intent
        .params = IntentParams::Eetf {
        source_ceiling_nits: Some(1000),
    };
    editor.document.color_context.validate_management().unwrap();
    editor.click("Project color · SDR");
    editor.write("1000", "2000");
    editor.click("Apply");
    assert!(editor.commands.is_empty());
    editor.click("Reset HDR preview");
    editor.apply();
    let management = &editor.document.color_context.management;
    assert_eq!(management.working_reference.peak_nits, 2000);
    assert_eq!(management.preview, OutputTarget::default());
}
