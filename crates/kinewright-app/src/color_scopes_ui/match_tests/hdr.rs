use super::*;
use kinewright_core::{ColorContext, Operation, SolidColor, Track, TrackId, TrackKind};

fn solids() -> Document {
    let mut document = Document {
        color_context: ColorContext::hdr_rec2020(),
        resolution: (64, 32),
        ..Document::default()
    };
    let reference = &mut document.color_context.management.working_reference;
    reference.reference_white_nits = 320;
    reference.peak_nits = 2000;
    Operation::AddTrack {
        track: Track {
            id: TrackId(1),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![],
        },
    }
    .apply(&mut document)
    .unwrap();
    for (start, value) in [(0, 255), (4, 0)] {
        Operation::AddSolidClip {
            track: TrackId(1),
            timeline_start: TimeCode(start),
            duration: TimeCode(4),
            color: SolidColor {
                r: value,
                g: value,
                b: value,
            },
        }
        .apply(&mut document)
        .unwrap();
    }
    document.validate().unwrap();
    document
}

fn sample(panel: &mut Panel) -> String {
    panel.press("Sample current frame");
    panel.settle();
    let painted = crate::theme::painted_text(&panel.draw(vec![])).join(" ");
    assert!(panel.app.color_scopes.error.is_none(), "{painted}");
    painted
}

#[test]
fn hdr_white_and_signed_comparison_use_project_nits() {
    let document = solids();
    let mut panel = Panel::new(document.clone());
    panel.seek(0, 1);
    let white = sample(&mut panel);
    assert!(white.contains("320.0"), "{white}");
    assert!(white.contains("White 320 nits"), "{white}");
    assert!(white.contains("Peak 2000 nits"), "{white}");
    assert!(!white.contains("monitoring") && !white.contains("Vectorscope"));
    panel.press("Capture reference shot");
    panel.seek(4, 2);
    let black = sample(&mut panel);
    assert!(black.contains("Y -320.0 nits"), "{black}");
    assert_eq!(*panel.app.focused().document, document);
}

#[test]
fn hdr_reference_cannot_trigger_bt709_match() {
    let (mut document, _files) = two_shots(Cc7Camera::B);
    document.color_context = ColorContext::hdr_rec2020();
    let mut panel = Panel::new(document.clone());
    panel.seek(0, 1);
    sample(&mut panel);
    panel.press("Capture reference shot");
    assert!(panel.app.color_scopes.has_reference());
    panel.seek(60, 2);
    let before = panel.app.color_scopes.spawned_workers;
    panel.press("Match to reference");
    assert_eq!(panel.app.color_scopes.spawned_workers, before);
    let painted = crate::theme::painted_text(&panel.draw(vec![])).join(" ");
    assert!(painted.contains("SDR only"), "{painted}");
    assert_eq!(*panel.app.focused().document, document);
}

#[test]
fn hdr_matte_intersects_the_roi_and_refuses_empty_regions() {
    use kinewright_core::{Effect, EffectId, ParamValue};
    let (mut document, _files) = two_shots(Cc7Camera::B);
    document.color_context = ColorContext::hdr_rec2020();
    let count = document.resolution.0 * document.resolution.1;
    let target = MatteTarget::new(ClipId(1), EffectId(8));
    document.tracks[0].clips[0].effects.push(Effect {
        id: target.effect,
        name: "primary_correction".into(),
        enabled: true,
        enabled_curve: None,
        parameters: [
            ("matte_enabled".into(), ParamValue::Integer(1)),
            ("matte_window_count".into(), ParamValue::Integer(1)),
            ("exposure_milli_stops".into(), ParamValue::Integer(500)),
        ]
        .into(),
        keyframes: std::collections::BTreeMap::new(),
    });
    let mut panel = Panel::new(document);
    panel.seek(0, 1);
    panel.app.matte_overlay.report_expanded(target);
    panel.press("Matte-scoped");
    let mut roi = ScopeRoi {
        right: 5000,
        ..ScopeRoi::full_frame()
    };
    assert!(panel.app.color_scopes.set_roi(roi));
    let painted = sample(&mut panel);
    assert!(
        painted.contains(&format!("{} px sampled", count / 8)),
        "{painted}"
    );
    assert!(
        painted.contains(&format!("{} px covered", count / 4)),
        "{painted}"
    );
    panel.press("Capture reference shot");
    assert!(panel.app.color_scopes.has_reference());
    roi.right = 1000;
    assert!(panel.app.color_scopes.set_roi(roi));
    assert!(!panel.app.color_scopes.has_reference());
    panel.press("Sample current frame");
    panel.settle();
    assert!(panel.app.color_scopes.error.is_some());
    assert!(!panel.app.color_scopes.capture_reference());
}
