use super::{KinewrightApp, in1_harness, in1_shutdown};
use crate::{ix1_tests::click_text, studio::Mode, theme};
use eframe::egui;
use kinewright_core::{Document, IncidentSubject, LabelIncident};
use kinewright_media::test_support::TempDirectory;

fn header(ctx: &egui::Context, app: &mut KinewrightApp, width: f32) -> egui::FullOutput {
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(width, 720.0),
        )),
        ..Default::default()
    };
    ctx.run_ui(input, |ui| app.app_top_bar(ui))
}

fn label<'a>(output: &'a egui::FullOutput, prefix: &str) -> (&'a str, egui::Rect) {
    output
        .shapes
        .iter()
        .find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.text().starts_with(prefix) => {
                let rect = text.galley.rect.translate(text.pos.to_vec2());
                assert!(
                    shape.clip_rect.contains_rect(rect),
                    "{prefix} clipped: {rect:?}"
                );
                Some((text.galley.text(), rect))
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("missing {prefix} in {:?}", theme::painted_text(output)))
}

#[test]
fn toolbar_keeps_panels_and_incidents_reachable_while_finishing_a_take() {
    let root = TempDirectory::new("toolbar-recording");
    let (mut app, _engine) = in1_harness(Document::default());
    app.note_label(
        LabelIncident::Mixer,
        IncidentSubject::Project,
        "missing audio",
    );
    app.route_incidents();
    let take = root.path(&format!("{}take.wav", "recording-".repeat(15)));
    crate::recording::fake_recording(&mut app, &take, false);
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let output = header(&ctx, &mut app, 1000.0);
    let stop = label(&output, "REC ").1;
    assert!(stop.right() < label(&output, "Threads").1.left());
    click_text(&ctx, stop.center(), egui::PointerButton::Primary, |ui| {
        app.app_top_bar(ui);
    });
    for width in [1000.0, 1280.0, 1600.0] {
        let output = header(&ctx, &mut app, width);
        let path = label(&output, "Finalizing").1;
        let threads = label(&output, "Threads").1;
        assert!(
            path.right() < threads.left(),
            "{width}: {path:?} overlaps {threads:?}"
        );
    }
    "Ready".clone_into(&mut app.status);
    let output = header(&ctx, &mut app, 1000.0);
    let status = label(&output, "Ready").1;
    assert!(label(&output, "Finalizing").1.right() < status.left());
    assert!(status.right() < label(&output, "Threads").1.left());
    for name in ["Threads", "Media", "Timeline", "1"] {
        let at = label(&output, name).1.center();
        click_text(&ctx, at, egui::PointerButton::Primary, |ui| {
            app.app_top_bar(ui);
        });
    }
    assert!(!app.show_thread_rail && app.show_media_rail && app.show_material_strip);
    assert!(app.incidents_open);
    in1_shutdown(&mut app);
}

#[test]
fn toolbar_keeps_the_project_and_its_path_when_status_changes() {
    let (mut app, _engine) = in1_harness(Document::default());
    let path = format!(
        "/media/projects/Winter {}Final.kinewright",
        "cut ".repeat(36)
    );
    app.focused_mut().project_path = Some(path.clone().into());
    "Export finished".clone_into(&mut app.status);
    app.show_thread_rail = false;
    app.focused_mut().studio.mode = Mode::Editor;
    let ctx = egui::Context::default();
    theme::install(&ctx);
    ctx.global_style_mut(|style| {
        style.interaction.tooltip_delay = 0.0;
        style.interaction.show_tooltips_only_when_still = false;
    });
    let output = header(&ctx, &mut app, 1000.0);
    let (title, rect) = label(&output, "Winter");
    assert!(title.contains('…') && title.ends_with("Final *"), "{title}");
    for name in [
        "File",
        "Edit",
        "Project",
        "View",
        "Look",
        "Studio",
        "Editor",
        "Export",
        "Record",
        "Export finished",
    ] {
        assert!(
            !label(&output, name).1.intersects(rect),
            "{name} overlaps {title}"
        );
    }
    let _ = ctx.run_ui(
        egui::RawInput {
            events: vec![egui::Event::PointerMoved(rect.center())],
            ..Default::default()
        },
        |ui| app.app_top_bar(ui),
    );
    let hover = header(&ctx, &mut app, 1000.0);
    assert!(theme::painted_text(&hover).contains(&path));
    let _ = click_text(&ctx, rect.center(), egui::PointerButton::Secondary, |ui| {
        app.app_top_bar(ui);
    });
    let menu = header(&ctx, &mut app, 1000.0);
    let copy = crate::ix1_tests::layout_text_position(&menu, |text| text == "Copy full text");
    let copied = click_text(&ctx, copy, egui::PointerButton::Primary, |ui| {
        app.app_top_bar(ui);
    });
    assert!(copied.platform_output.commands.iter().any(|command| {
        matches!(command, egui::OutputCommand::CopyText(text) if text == &path)
    }));
    app.status = format!("Saved {path}");
    let saved = header(&ctx, &mut app, 1000.0);
    let (status, position) = label(&saved, "Saved");
    assert_eq!(status, "Saved");
    assert!(label(&saved, "Record").1.right() < position.left());
    assert!(position.right() < label(&saved, "Threads").1.left());
    assert_eq!(label(&saved, "Winter").0, title);
    let studio = label(&saved, "Studio").1.center();
    click_text(&ctx, studio, egui::PointerButton::Primary, |ui| {
        app.app_top_bar(ui);
    });
    assert_eq!(app.focused().studio.mode, Mode::Studio);
    in1_shutdown(&mut app);
}
