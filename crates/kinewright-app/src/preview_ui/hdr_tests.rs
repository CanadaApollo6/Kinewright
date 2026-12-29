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
    theme::painted_text(output).join(" ")
}

#[test]
fn program_identifies_the_resolved_sdr_preview_only_for_hdr() {
    let legacy = serde_json::to_value(Document::default()).unwrap();
    assert!(legacy["color_context"].get("management").is_none());
    let (_root, mut app, ctx) = viewer(serde_json::from_value(legacy).unwrap());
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
    let revision = app.focused().revision;
    app.undo();
    in1_drain_until_revision(&mut app, 0, revision);
    bind(&mut app, &ctx);
    assert_eq!(labels(&paint(&mut app, &ctx, 480.0)), labels(&sdr));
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
    // The stepped transport hasn't played a sample from B yet. The visible
    // picture stays on A until playback advances or a paused switch occurs.
    let pending = labels(&frame(Some(egui::Key::B)));
    assert!(pending.contains("100 nits") && !pending.contains("350 nits"));
    frame(Some(egui::Key::Space));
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
    let draw = |app: &mut KinewrightApp, width, height| {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, height));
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
    for (width, height) in [(512.0, 800.0), (1088.0, 800.0), (1088.0, 512.0)] {
        let out = draw(&mut app, width, height);
        let picture = image(&out, app.program_picture().unwrap().0).unwrap();
        let status = out.shapes.iter().find(|s| {
            matches!(&s.shape, egui::Shape::Text(t) if t.galley.text().contains("SDR preview"))
        }).expect("Studio preview label");
        let bounds = status.shape.visual_bounding_rect();
        assert!(status.clip_rect.contains_rect(bounds), "{status:?}");
        assert!(bounds.top() >= picture.bottom());
        assert!(labels(&out).contains("100 nits"));
    }
    app.presenter.suspend();
    let stale = labels(&draw(&mut app, 512.0, 800.0));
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
        parameters: std::collections::BTreeMap::new(),
        keyframes: std::collections::BTreeMap::new(),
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

#[test]
fn comparison_stills_keep_their_own_certified_preview_after_switch_and_suspend() {
    use crate::studio::tests::{publish, wait_frame};
    use kinewright_project::bundle::{BundleWriteAdmission, ProjectBundle};
    let (root, mut app, ctx) = viewer(Document::default());
    app.frames = app.playback.frames();
    let mut bundles = Vec::new();
    for (slot, peak) in [125, 725].into_iter().enumerate() {
        let mut doc = cuts();
        doc.resolution = (1920, 1080);
        doc.color_context.management.preview.target_peak_nits = Some(peak);
        let core = kinewright_project::operation_actor::Core::for_test(doc).unwrap();
        let mut bundle = ProjectBundle::activate(
            &root.path(&format!("preview-{slot}.kinewright")),
            BundleWriteAdmission::new_document(),
            core.history_pool(),
        )
        .unwrap();
        let inputs = bundle.empty_inputs().unwrap().reference.clone();
        bundle.save(&core, &inputs).unwrap();
        let key = publish(&mut bundle);
        let context = Arc::new(bundle.frozen_context(&key).unwrap());
        bundles.push(bundle);
        app.install_studio_context(context).unwrap();
        wait_frame(&mut app, &ctx, &key, TimeCode::ZERO);
        let current = labels(&paint(&mut app, &ctx, 480.0));
        assert!(
            current.contains(&format!("SDR preview · {peak} nits")),
            "{current}"
        );
        app.capture_studio_still(slot, &ctx);
    }
    app.presenter.suspend();
    app.capture_studio_still(0, &ctx);
    let output = ctx.run_ui(egui::RawInput::default(), |ui| app.studio_compare(ui));
    let painted = labels(&output);
    app.focused_mut().studio.tab = crate::studio::Tab::Compare;
    app.focused_mut().studio.mode = crate::studio::Mode::Studio;
    for width in [900., 540.] {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 700.));
        let rail = crate::studio::Layout::new(screen, false).rail;
        let narrow = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| app.studio_layout(ui),
        );
        let mut captions = Vec::new();
        for shape in &narrow.shapes {
            let egui::Shape::Text(text) = &shape.shape else {
                continue;
            };
            if text.galley.text().contains("SDR preview") {
                let rect = shape.shape.visual_bounding_rect();
                let clip = shape.clip_rect;
                assert!(
                    rail.contains_rect(rect) && clip.contains_rect(rect),
                    "at width {width}, caption {rect:?} must fit the rail {rail:?} and clip {clip:?}"
                );
                captions.push(text.galley.text());
            }
        }
        assert_eq!(captions.len(), 2, "{width} pt, {captions:?}");
        assert!(captions[0].contains("125 nits") && captions[1].contains("725 nits"));
    }
    in1_shutdown(&mut app);
    assert_eq!(painted.matches("SDR preview").count(), 2, "{painted}");
    assert_eq!(painted.matches("125 nits").count(), 1, "{painted}");
    assert_eq!(painted.matches("725 nits").count(), 1, "{painted}");
}

#[test]
fn edit_loop_shows_the_preview_only_once_a_picture_arrives() {
    use std::time::{Duration, Instant};
    let (_root, mut app, ctx) = viewer(cuts());
    app.toggle_edit_loop();
    let draw = |app: &mut KinewrightApp| {
        ctx.run_ui(egui::RawInput::default(), |ui| app.edit_loop_monitor(ui))
    };
    let queued = labels(&draw(&mut app));
    assert!(
        queued.contains("Preparing loop") && !queued.contains("SDR preview"),
        "{queued}"
    );
    let until = Instant::now() + Duration::from_secs(30);
    let ready = loop {
        app.update_edit_loop(&ctx);
        assert!(app.edit_loop.is_some(), "{}", app.status);
        let text = labels(&draw(&mut app));
        if !text.contains("Preparing loop") {
            break text;
        }
        assert!(Instant::now() < until, "{text}");
        std::thread::sleep(Duration::from_millis(5));
    };
    app.toggle_edit_loop();
    in1_shutdown(&mut app);
    assert!(
        ready.contains("SDR preview · 100 nits · EETF · Compress gamut"),
        "{ready}"
    );
}

#[test]
fn an_open_shot_keeps_the_project_preview_on_a_reduced_frame() {
    use crate::graphic_copy_ui::tests::{TEMPLATE, project};
    let mut document = project();
    document.media_pool = mo2_tests::transform_document(false).media_pool;
    let source = document.media_pool[0].id;
    document.color_context = ColorContext::hdr_rec2020();
    document.color_context.management.preview.target_peak_nits = Some(450);
    let (_root, mut app, ctx) = viewer(document);
    app.open_shot(TEMPLATE);
    app.take_timeline_step(&ctx);
    assert_eq!(app.focused().open_timeline(), TEMPLATE);
    app.focused_mut().cue_source_asset(source);
    bind(&mut app, &ctx);
    let output = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(324.0, 420.0),
            )),
            ..Default::default()
        },
        |ui| {
            app.preview(ui);
            app.finalize_preview(ui.ctx());
        },
    );
    let picture = image(&output, app.program_picture().unwrap().0).unwrap();
    let painted = labels(&output);
    in1_shutdown(&mut app);
    assert!(
        painted.contains("SOURCE")
            && painted.contains("Mark In")
            && painted.contains("PATCH DESTINATIONS"),
        "{painted}"
    );
    assert_eq!(painted.matches("SDR preview").count(), 1, "{painted}");
    assert!(
        painted.contains("450 nits") && painted.contains("EETF"),
        "{painted}"
    );
    for s in &output.shapes {
        if let egui::Shape::Text(t) = &s.shape
            && (t.galley.text().contains("SDR preview") || t.galley.text().contains("450 nits"))
        {
            let bounds = s.shape.visual_bounding_rect();
            assert!(
                s.clip_rect.contains_rect(bounds),
                "{bounds:?} in {:?}",
                s.clip_rect
            );
            assert!(!bounds.intersects(picture), "{bounds:?} over {picture:?}");
            assert!(bounds.left() > 162.0);
        }
    }
}

#[test]
fn hover_names_the_resolved_ceiling_and_where_to_change_it() {
    let mut doc = cuts();
    doc.color_context.management.working_reference.peak_nits = 4000;
    let (_root, mut app, ctx) = viewer(doc);
    bind(&mut app, &ctx);
    ctx.all_styles_mut(|style| {
        style.interaction.tooltip_delay = 0.0;
        style.interaction.show_tooltips_only_when_still = false;
    });
    let mut text = String::new();
    for time in 1..5 {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(480.0, 320.0),
            )),
            events: vec![egui::Event::PointerMoved(egui::pos2(240.0, 192.0))],
            time: Some(f64::from(time)),
            ..Default::default()
        };
        text = labels(&ctx.run_ui(input, |ui| {
            app.program_viewer(ui, 200.0);
            app.finalize_preview(ui.ctx());
        }));
    }
    in1_shutdown(&mut app);
    assert!(
        text.contains("EETF ceiling · 4000 nits") && text.contains("Project color → SDR preview"),
        "{text}"
    );
}

fn monitor_input(width: f32) -> egui::RawInput {
    egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(width, 600.0),
        )),
        ..Default::default()
    }
}

#[test]
fn monitor_layout_single_program_fits_the_picture_and_keeps_controls_close() {
    use crate::ix1_tests::layout_text_position;

    let (_root, mut app, ctx) = viewer(cuts());
    bind(&mut app, &ctx);
    let output = ctx.run_ui(monitor_input(536.0), |ui| app.preview(ui));
    let picture = image(&output, app.program_picture().unwrap().0).unwrap();
    let controls = layout_text_position(&output, |s| s == "QC MASK");
    in1_shutdown(&mut app);
    assert!(picture.width() >= 500.0, "{picture:?}");
    assert!(
        picture.top() < 20.0 && (0.0..40.0).contains(&(controls.y - picture.bottom())),
        "{picture:?} {controls:?}"
    );
}

#[test]
fn monitor_layout_close_source_restores_program_and_allows_a_fresh_cue() {
    use crate::ix1_tests::{click_text, layout_text_position};

    let document = mo2_tests::transform_document(false);
    let source = document.media_pool[0].id;
    let (_root, mut app, ctx) = viewer(document);
    app.focused_mut().position = TimeCode(7);
    app.focused_mut().selected_clip = Some(mo2_tests::CLIP);
    app.focused_mut().cue_source_asset(source);
    bind(&mut app, &ctx);
    let texture = app.program_picture().unwrap().0;
    let draw = |app: &mut KinewrightApp| ctx.run_ui(monitor_input(440.0), |ui| app.preview(ui));
    let click = |app: &mut KinewrightApp, label: &str| {
        let at = layout_text_position(&draw(app), |s| s == label);
        click_text(&ctx, at, egui::PointerButton::Primary, |ui| app.preview(ui));
    };
    let dual = draw(&mut app);
    let small = image(&dual, texture).unwrap();
    assert!(labels(&dual).contains("PATCH DESTINATIONS"));
    click(&mut app, "+1");
    click(&mut app, "Mark In");
    let _ = crate::mixer_ui::take_strip_rects();
    let _ = ctx.run_ui(monitor_input(1100.0), |ui| app.timeline(ui));
    let (_, canvas) = crate::mixer_ui::take_strip_rects()
        .into_iter()
        .find(|(name, _)| name == "timeline_canvas")
        .unwrap();
    let ruler = canvas.left_top()
        + egui::vec2(
            14.0 * app.focused().pixels_per_frame,
            size::RULER_HEIGHT / 2.0,
        );
    click_text(&ctx, ruler, egui::PointerButton::Primary, |ui| {
        app.timeline(ui);
    });
    assert_eq!(app.focused().position, TimeCode(14));
    assert_eq!(app.focused().source_in, TimeCode(1));
    assert!(labels(&draw(&mut app)).contains("Close Source"));
    click(&mut app, "Close Source");
    let single = draw(&mut app);
    assert!(image(&single, texture).unwrap().width() > 2.0 * small.width());
    assert!(!labels(&single).contains("PATCH DESTINATIONS"));
    let session = app.focused();
    assert_eq!(session.selected_clip, Some(mo2_tests::CLIP));
    assert_eq!(session.position, TimeCode(14));
    assert_eq!(session.selected_asset, None);
    assert_eq!(session.source_position, TimeCode::ZERO);
    assert_eq!(session.source_in, TimeCode::ZERO);
    assert_eq!(session.source_out, TimeCode::ZERO);
    assert_eq!(session.source_video_target, None);
    app.focused_mut().cue_source_asset(source);
    assert_eq!(image(&draw(&mut app), texture), Some(small));
    assert_eq!(app.focused().source_video_target, Some(TrackId(1)));
    assert_eq!(app.focused().source_out, TimeCode(120));
    click(&mut app, "Mark Out");
    assert_eq!(app.focused().source_out, TimeCode(1));
    let compact = ctx.run_ui(monitor_input(178.0), |ui| app.preview(ui));
    let program = image(&compact, texture).unwrap();
    let close = layout_text_position(&compact, |s| s == "Close Source");
    let overwrite = layout_text_position(&compact, |s| s == "Overwrite");
    assert!(program.width() > 140.0 && close.y > program.bottom());
    assert!(overwrite.x < program.right() && overwrite.y > close.y);
    in1_shutdown(&mut app);
}

#[test]
fn monitor_layout_close_source_is_a_keyboard_button_and_retires_pending_edits() {
    use egui::accesskit::{Action, Role};

    let document = mo2_tests::transform_document(false);
    let source = document.media_pool[0].id;
    let (_root, mut app, ctx) = viewer(document);
    app.focused_mut().cue_source_asset(source);
    app.dispatch_source_edit(
        source,
        0,
        120,
        Some(TrackId(1)),
        None,
        ThreePointMode::Insert,
    );
    assert!(app.source_edit_revalidation_pending());
    ctx.enable_accesskit();
    let press = |app: &mut KinewrightApp, key| {
        let mut input = monitor_input(300.0);
        input.events = [true, false]
            .map(|pressed| egui::Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            })
            .to_vec();
        ctx.run_ui(input, |ui| {
            app.keyboard_shortcuts(ui.ctx());
            app.preview(ui);
        })
    };
    let focused = (0..12).any(|_| {
        let frame = press(&mut app, egui::Key::Tab);
        let tree = frame.platform_output.accesskit_update.unwrap();
        tree.nodes.iter().any(|(id, node)| {
            *id == tree.focus
                && node.role() == Role::Button
                && node.label() == Some("Close Source")
                && node.supports_action(Action::Click)
                && node.supports_action(Action::Focus)
        })
    });
    assert!(focused, "Tab reaches the named Close Source button");
    press(&mut app, egui::Key::Enter);
    assert_eq!(app.focused().selected_asset, None);
    app.focused_mut().cue_source_asset(source);
    assert!(!app.source_edit_revalidation_pending());
    in1_shutdown(&mut app);
}
