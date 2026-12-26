use super::*;
use crate::app::in1_tests::{in1_drain_until_revision, in1_harness_with_engine, in1_shutdown};
use kinewright_core::{ColorContext, Document, FrameTexture, PreviewFrame};
use kinewright_media::{FfmpegMediaEngine, test_support::TempDirectory};

fn viewer(document: Document) -> (TempDirectory, KinewrightApp, egui::Context) {
    let root = TempDirectory::new("hdr-viewer");
    let engine = Arc::new(
        FfmpegMediaEngine::new_with_paced_test_audio(
            FfmpegMediaEngine::test_gpu_context().unwrap(),
            root.path("engine"),
        )
        .unwrap(),
    );
    let (app, _) = in1_harness_with_engine(document, engine);
    let ctx = egui::Context::default();
    theme::install(&ctx);
    egui_extras::install_image_loaders(&ctx);
    (root, app, ctx)
}

fn bind(app: &mut KinewrightApp, ctx: &egui::Context) {
    app.presenter.collect(PreviewFrame {
        at: app.playback.position(),
        stamp: app.playback.stamp(),
        texture: FrameTexture {
            width: 160,
            height: 90,
            rgba: Arc::new([40, 81, 133, 255].repeat(160 * 90)),
        },
    });
    app.finalize_preview(ctx);
    assert!(app.presenter.bound().is_some_and(|cell| !cell.stale));
}

fn paint(app: &mut KinewrightApp, ctx: &egui::Context, width: f32) -> egui::FullOutput {
    ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(width, 320.0),
            )),
            ..Default::default()
        },
        |ui| {
            app.program_viewer(ui, 200.0);
            app.finalize_preview(ui.ctx());
        },
    )
}

fn labels(output: &egui::FullOutput) -> String {
    output
        .shapes
        .iter()
        .filter_map(|s| match &s.shape {
            egui::Shape::Text(t) => Some(t.galley.text()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn program_identifies_the_resolved_sdr_preview_only_for_hdr() {
    let (_root, mut app, ctx) = viewer(Document::default());
    bind(&mut app, &ctx);
    let sdr = paint(&mut app, &ctx, 480.0);
    assert!(!labels(&sdr).contains("SDR preview"));
    let revision = app.focused().revision;
    app.send_operation(Operation::SetColorContext {
        color_context: ColorContext::hdr_rec2020(),
    });
    in1_drain_until_revision(&mut app, 0, revision);
    assert_eq!(
        app.program_document().color_context,
        ColorContext::hdr_rec2020()
    );
    bind(&mut app, &ctx);
    let hdr = labels(&paint(&mut app, &ctx, 480.0));
    in1_shutdown(&mut app);
    assert!(
        hdr.contains("SDR preview · 100 nits · EETF · Compress gamut"),
        "{hdr}"
    );
}

fn cuts() -> Document {
    use crate::graphic_copy_ui::tests::{clip, track};
    use kinewright_core::{ClipContent, ClipId, Rational, SolidColor};
    let solid = |r| ClipContent::Solid(SolidColor { r, g: 60, b: 120 });
    Document {
        color_context: ColorContext::hdr_rec2020(),
        resolution: (160, 90),
        duration: TimeCode(12),
        fps: Rational::new(6, 1).unwrap(),
        tracks: vec![track(
            1,
            vec![
                clip(ClipId(1), solid(100), 0, 6),
                clip(ClipId(2), solid(200), 6, 6),
            ],
        )],
        ..Document::default()
    }
}

fn image(output: &egui::FullOutput, texture: egui::TextureId) -> Option<egui::Rect> {
    output.shapes.iter().find_map(|s| match &s.shape {
        egui::Shape::Mesh(m) if m.texture_id == texture => Some(m.calc_bounds()),
        _ => None,
    })
}

#[test]
fn a_late_seek_replaces_the_transform_and_a_current_frame_restores_it() {
    let (_root, mut app, ctx) = viewer(cuts());
    let empty = paint(&mut app, &ctx, 480.0);
    assert!(!labels(&empty).contains("SDR preview"));
    bind(&mut app, &ctx);
    let out = ctx.run_ui(egui::RawInput::default(), |ui| {
        app.program_viewer(ui, 200.0);
        app.playback.seek(TimeCode(2));
        app.finalize_preview(ui.ctx());
    });
    assert!(image(&out, app.program_picture().unwrap().0).is_some());
    let stale = labels(&out);
    assert!(
        stale.contains("STALE") && !stale.contains("SDR preview"),
        "{stale}"
    );
    bind(&mut app, &ctx);
    app.playing = true;
    let current = labels(&paint(&mut app, &ctx, 480.0));
    in1_shutdown(&mut app);
    assert!(
        current.contains("SDR preview") && !current.contains("STALE"),
        "{current}"
    );
}

#[test]
fn comparison_identifies_the_side_on_screen() {
    use kinewright_core::{Command, IntentId, VersionedIntent};
    use std::time::{Duration, Instant};
    let (_root, mut app, ctx) = viewer(cuts());
    let branch = app.focused().threads[0].branch.clone();
    let mut color_context = ColorContext::hdr_rec2020();
    let preview = &mut color_context.management.preview;
    preview.target_peak_nits = Some(350);
    preview.gamut_intent = VersionedIntent::new(IntentId::HardClipInspect);
    branch
        .core()
        .request(Command::Do(Operation::SetColorContext { color_context }))
        .unwrap();
    app.compare_branch(&ctx, 0, &branch.compare().unwrap());
    let mut frame = |key: Option<egui::Key>| {
        let events = key
            .into_iter()
            .map(|key| egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            })
            .collect();
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(360.0, 700.0),
                )),
                events,
                ..Default::default()
            },
            |ui| {
                assert!(app.show_comparison(ui));
            },
        )
    };
    let until = Instant::now() + Duration::from_secs(30);
    let a = loop {
        let output = frame(None);
        let text = labels(&output);
        if !text.contains("Preparing both cuts") {
            break text;
        }
        assert!(Instant::now() < until, "{text}");
        std::thread::sleep(Duration::from_millis(5));
    };
    let b = labels(&frame(Some(egui::Key::B)));
    app.close_comparison();
    in1_shutdown(&mut app);
    assert!(
        a.contains("SDR preview · 100 nits · EETF · Compress gamut"),
        "{a}"
    );
    assert!(
        b.contains("SDR preview · 350 nits · EETF · Clip gamut") && !b.contains("100 nits"),
        "{b}"
    );
}

#[test]
fn tone_and_gamut_overrides_follow_history_without_moving_the_picture() {
    use kinewright_core::{IntentId, VersionedIntent};
    let (_root, mut app, ctx) = viewer(cuts());
    bind(&mut app, &ctx);
    let texture = app.program_picture().unwrap().0;
    let original = paint(&mut app, &ctx, 480.0);
    let bounds = image(&original, texture).unwrap();
    let clip = VersionedIntent::new(IntentId::HardClipInspect);
    let mut color_context = ColorContext::hdr_rec2020();
    color_context.management.working_reference.peak_nits = 4000;
    color_context.management.preview.tone_intent = clip;
    color_context.management.preview.target_peak_nits = Some(250);
    let revision = app.focused().revision;
    app.send_operation(Operation::SetColorContext {
        color_context: color_context.clone(),
    });
    in1_drain_until_revision(&mut app, 0, revision);
    bind(&mut app, &ctx);
    let first = paint(&mut app, &ctx, 480.0);
    let title = labels(&first);
    assert!(
        title.contains("SDR preview · 250 nits · Hard clip · Compress gamut"),
        "{title}"
    );
    assert_eq!(image(&first, texture), Some(bounds));
    color_context.management.preview.gamut_intent = clip;
    color_context.management.preview.target_peak_nits = Some(10000);
    let revision = app.focused().revision;
    app.send_operation(Operation::SetColorContext { color_context });
    in1_drain_until_revision(&mut app, 0, revision);
    bind(&mut app, &ctx);
    let compact = paint(&mut app, &ctx, 156.0);
    let title = labels(&compact);
    assert!(
        title.contains("SDR preview")
            && title.contains("10000 nits")
            && title.contains("Clip gamut"),
        "{title}"
    );
    let revision = app.focused().revision;
    app.undo();
    in1_drain_until_revision(&mut app, 0, revision);
    bind(&mut app, &ctx);
    let restored = paint(&mut app, &ctx, 480.0);
    in1_shutdown(&mut app);
    assert_eq!(labels(&restored), labels(&first));
    assert_eq!(image(&restored, texture), Some(bounds));
}

#[test]
fn studio_keeps_status_between_picture_and_controls_and_withholds_stale_settings() {
    let (_root, mut app, ctx) = viewer(cuts());
    app.focused_mut().studio.mode = crate::studio::Mode::Studio;
    bind(&mut app, &ctx);
    let draw = |app: &mut KinewrightApp, width| {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 800.0));
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                app.studio_layout(ui);
                app.finalize_preview(ui.ctx());
            },
        )
    };
    for width in [512.0, 1088.0] {
        let out = draw(&mut app, width);
        let picture = image(&out, app.program_picture().unwrap().0).unwrap();
        let status=out.shapes.iter().find(|s|matches!(&s.shape,egui::Shape::Text(t) if t.galley.text().contains("SDR preview"))).expect("Studio preview label");
        let bounds = status.shape.visual_bounding_rect();
        assert!(status.clip_rect.contains_rect(bounds), "{status:?}");
        assert!(bounds.top() >= picture.bottom());
        assert!(labels(&out).contains("100 nits"));
    }
    app.presenter.suspend();
    let stale = labels(&draw(&mut app, 512.0));
    in1_shutdown(&mut app);
    assert!(!stale.contains("SDR preview"), "{stale}");
}

#[test]
fn matte_and_qc_textures_replace_the_picture_and_its_transform_together() {
    use kinewright_core::ClipId;
    let mut document = cuts();
    let effect = EffectId(1);
    document.tracks[0].clips[0].effects.push(Effect {
        id: effect,
        name: "color_wheels".into(),
        enabled: true,
        enabled_curve: None,
        parameters: Default::default(),
        keyframes: Default::default(),
    });
    let (_root, mut app, ctx) = viewer(document);
    bind(&mut app, &ctx);
    let picture = app.program_picture().unwrap().0;
    app.focused_mut().selected_clip = Some(ClipId(1));
    app.matte_overlay
        .report_expanded(MatteTarget::new(ClipId(1), effect));
    app.matte_overlay.set_matte_view(true);
    let key = app.matte_overlay_context().unwrap().key;
    let mask = ctx.load_texture(
        "mask",
        egui::ColorImage::filled([16, 9], egui::Color32::GRAY),
        egui::TextureOptions::NEAREST,
    );
    app.matte_overlay.set_texture(key, mask.clone());
    let matte = paint(&mut app, &ctx, 480.0);
    assert!(image(&matte, mask.id()).is_some() && image(&matte, picture).is_none());
    assert!(!labels(&matte).contains("SDR preview"));
    app.matte_overlay.set_matte_view(false);
    app.qc_mask.set_view(QcMaskView::Clipping);
    app.qc_mask.set_texture(app.qc_mask_key(), mask.clone());
    let qc = paint(&mut app, &ctx, 480.0);
    assert!(image(&qc, mask.id()).is_some() && image(&qc, picture).is_none());
    assert!(!labels(&qc).contains("SDR preview"));
    app.playing = true;
    let current = paint(&mut app, &ctx, 480.0);
    in1_shutdown(&mut app);
    assert!(image(&current, picture).is_some() && labels(&current).contains("SDR preview"));
}
