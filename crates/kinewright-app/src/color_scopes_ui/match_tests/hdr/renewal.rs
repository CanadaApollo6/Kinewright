use std::collections::BTreeMap;

use super::*;
use kinewright_core::{Effect, EffectId, MediaSourceOrigin, ParamValue};
use kinewright_media::owned_io::{ManifestFonts, PlaybackInputs, ReadAuthority};

fn sample_studio(panel: &mut Panel) -> String {
    panel.press("Sample current frame");
    let deadline = Instant::now() + Duration::from_secs(30);
    while panel.app.color_scopes.is_pending() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
        panel.draw(vec![]);
    }
    let painted = crate::theme::painted_text(&panel.draw(vec![])).join(" ");
    assert!(panel.app.color_scopes.has_sample(), "{painted}");
    painted
}

fn solid_inputs(document: Arc<Document>) -> PlaybackInputs {
    PlaybackInputs::admit(
        document,
        BTreeMap::new(),
        Arc::default(),
        Arc::new(()),
        ManifestFonts::bind([]),
    )
    .unwrap()
}

fn admit(panel: &mut Panel) -> MediaSourceOrigin {
    let origin = MediaSourceOrigin::new_project();
    let paint_thread = thread::current().id();
    let authority = ReadAuthority::new(
        origin.legacy_media().unwrap(),
        "scopes".into(),
        Arc::new(move || {
            assert_ne!(
                thread::current().id(),
                paint_thread,
                "host check during paint"
            );
            Ok(())
        }),
    );
    let document = Arc::clone(&panel.app.focused().document);
    let inputs = thread::spawn(move || {
        solid_inputs(document)
            .with_read_authority(authority)
            .unwrap()
    })
    .join()
    .unwrap();
    panel.app.focused_mut().studio.manual_inputs = Some(Arc::new(inputs));
    origin
}

#[test]
fn revoked_studio_inputs_discard_an_undrained_proof() {
    let mut panel = Panel::new(solids());
    let origin = admit(&mut panel);
    panel.press("Sample current frame");
    let deadline = Instant::now() + Duration::from_secs(30);
    while panel.app.color_scopes.worker_is_running() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }
    assert!(panel.app.color_scopes.is_pending());
    origin.revoke_legacy_media();
    panel.draw(vec![]);
    assert!(!panel.app.color_scopes.is_pending());
    assert!(!panel.app.color_scopes.capture_reference());
    panel.press("Sample current frame");
    assert_eq!(panel.app.color_scopes.spawned_workers, 1);
}

#[test]
fn revoked_studio_inputs_hide_a_displayed_proof() {
    let mut panel = Panel::new(solids());
    let origin = admit(&mut panel);
    let white = sample_studio(&mut panel);
    assert!(white.contains("320.0"), "{white}");
    origin.revoke_legacy_media();
    let painted = crate::theme::painted_text(&panel.draw(vec![])).join(" ");
    assert!(!painted.contains("320.0"), "{painted}");
    assert!(!panel.app.color_scopes.capture_reference());
}

#[test]
fn exposure_edit_and_studio_input_turnover_keep_the_captured_light() {
    let mut document = solids();
    let clip = document.tracks[0].clips[0].id;
    let effect = EffectId(8);
    document.tracks[0].clips[0].effects.push(Effect {
        id: effect,
        name: "primary_correction".into(),
        enabled: true,
        enabled_curve: None,
        parameters: BTreeMap::new(),
        keyframes: BTreeMap::new(),
    });
    let mut panel = Panel::new(document);
    panel.settle();
    let inputs = Arc::new(solid_inputs(Arc::clone(&panel.app.focused().document)));
    let captured_inputs = Arc::downgrade(&inputs);
    panel.app.focused_mut().studio.manual_inputs = Some(inputs);
    panel.seek(0, clip.0);
    let white = sample_studio(&mut panel);
    assert!(white.contains("320.0"), "{white}");
    panel.press("Capture reference shot");
    assert!(panel.app.color_scopes.has_reference());
    panel.app.send_operation(Operation::SetEffectParam {
        clip,
        effect,
        name: "exposure_milli_stops".into(),
        value: ParamValue::Integer(-1000),
    });
    panel.settle();
    assert_eq!(panel.app.focused().revision.0, 1);
    panel.draw(vec![]);
    assert!(!panel.app.color_scopes.has_sample());
    assert!(panel.app.color_scopes.has_reference());
    assert!(captured_inputs.upgrade().is_none());
    assert!(
        panel
            .app
            .focused_mut()
            .studio
            .manual_inputs
            .take()
            .is_some()
    );
    panel.draw(vec![]);
    panel.press("Sample current frame");
    assert!(!panel.app.color_scopes.is_pending());
    let _origin = admit(&mut panel);
    let edited = sample_studio(&mut panel);
    assert!(edited.contains("Y -"), "{edited}");
}

#[test]
fn legacy_save_renews_the_grant_but_keeps_the_reference() {
    let (document, _files) = two_shots(Cc7Camera::B);
    let dir = TempDirectory::new("scope-renewal");
    let mut panel = Panel::new(document);
    panel.seek(0, 1);
    panel.sample();
    panel.press("Capture reference shot");
    let path = dir.path("shots.kinewright");
    for _ in 0..2 {
        let grant = panel.app.focused().legacy_media().unwrap();
        panel.app.write_project(&path).unwrap();
        assert_ne!(panel.app.focused().legacy_media().unwrap(), grant);
        panel.draw(vec![]);
        assert!(!panel.app.color_scopes.has_sample());
        assert!(panel.app.color_scopes.has_reference());
        panel.sample();
        assert!(panel.app.color_scopes.delta().is_some());
    }
}

#[test]
fn replacing_a_locator_in_the_same_session_drops_the_reference() {
    let (document, _files) = two_shots(Cc7Camera::B);
    let dir = TempDirectory::new("scope-relink");
    let mut panel = Panel::new(document);
    panel.sample();
    panel.press("Capture reference shot");
    assert!(panel.app.color_scopes.has_reference());
    let mut changed = (*panel.app.focused().document).clone();
    changed.media_pool[0].path = dir.path("replacement.mkv");
    panel.app.focused_mut().adopt_document(Arc::new(changed));
    panel.draw(vec![]);
    assert!(!panel.app.color_scopes.has_reference());
    assert!(!panel.app.color_scopes.has_sample());
}

#[test]
fn selecting_a_frozen_version_cannot_show_the_manual_sample() {
    let fixtures = crate::studio::tests::fixtures();
    let version = &fixtures.contexts[0];
    let mut panel = Panel::new(version.document.clone());
    panel.app.focused_mut().studio.manual_inputs = Some(version.playback_inputs().unwrap());
    sample_studio(&mut panel);
    panel.press("Capture reference shot");
    assert!(panel.app.color_scopes.has_reference());
    panel
        .app
        .install_studio_context(Arc::clone(version))
        .unwrap();
    panel.draw(vec![]);
    assert!(!panel.app.color_scopes.has_sample());
    assert!(!panel.app.color_scopes.has_reference());
    panel.press("Sample current frame");
    assert!(!panel.app.color_scopes.is_pending());
}

#[test]
fn studio_renewal_keeps_only_the_same_certified_media() {
    let fixtures = crate::studio::tests::fixtures();
    let version = &fixtures.contexts[0];
    let mut panel = Panel::new(version.document.clone());
    panel.app.focused_mut().studio.manual_inputs = Some(version.playback_inputs().unwrap());
    sample_studio(&mut panel);
    panel.press("Capture reference shot");
    panel.app.focused_mut().studio.manual_inputs = Some(version.playback_inputs().unwrap());
    panel.draw(vec![]);
    assert!(!panel.app.color_scopes.has_sample());
    assert!(panel.app.color_scopes.has_reference());
    sample_studio(&mut panel);
    assert_eq!(
        panel
            .app
            .color_scopes
            .delta()
            .unwrap()
            .statistics
            .luma
            .mean
            .delta,
        0
    );
    panel.app.focused_mut().studio.manual_inputs =
        Some(fixtures.contexts[1].playback_inputs().unwrap());
    panel.draw(vec![]);
    assert!(!panel.app.color_scopes.has_reference());
    assert!(!panel.app.color_scopes.has_sample());
}
