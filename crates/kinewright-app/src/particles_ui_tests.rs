use kinewright_core::{BlendMode, Clip, ClipContent, ParticlePreset, TimeCode, particle_effect};

use crate::{app::KinewrightApp, graphic_copy_ui::tests::Bench, shapes_ui::tests::project};

fn selected(bench: &Bench) -> &Clip {
    let session = bench.app.focused();
    let id = session
        .selection
        .main()
        .unwrap_or_else(|| panic!("nothing selected after {}", bench.app.status));
    session.view().clip(id).unwrap()
}

fn choose(bench: &mut Bench, name: &str) {
    bench.press("Add particles", KinewrightApp::media_bin);
    bench.press(name, KinewrightApp::media_bin);
    bench.settle();
}

#[test]
fn the_media_bin_places_and_selects_each_preset_in_one_undo_step() {
    for preset in ["Dust", "Sparks", "Snow", "Confetti", "Embers"] {
        let mut bench = Bench::on(project());
        bench.app.focused_mut().position = TimeCode(10);
        let before = bench.document();
        choose(&mut bench, preset);
        let clip = selected(&bench);
        let document = bench.document();
        assert_eq!(crate::studio::clip_label(&document, clip), preset);
        assert_eq!(clip.timeline_start, TimeCode(10));
        assert_eq!(document.clip_duration(clip).unwrap(), TimeCode(60));
        assert_eq!(document.tracks.len(), 2);
        assert_eq!(document.tracks[1].clips[0].id, clip.id);
        let ClipContent::Particles(kind) = clip.content else {
            panic!("expected {preset}");
        };
        assert_eq!(
            particle_effect(clip).unwrap().parameters,
            kind.look().parameters()
        );
        let additive = matches!(preset, "Sparks" | "Embers");
        assert_eq!(clip.blend_mode == BlendMode::Add, additive);
        bench.app.undo();
        bench.settle();
        assert_eq!(bench.document(), before);
    }
}

#[test]
fn the_bin_adds_particles_inside_an_open_studio_shot() {
    use kinewright_media::test_support::{TempDirectory, workspace_target_dir};
    use kinewright_project::{bundle::BundleWriteAdmission, editing_session::Ja1EditingSession};

    let temp = TempDirectory::new_in(&workspace_target_dir(), "particle-shot");
    let shot_id = kinewright_core::CompositeId(1);
    let mut document = project();
    kinewright_core::Operation::MakeComposite {
        composite: shot_id,
        name: "Plate".into(),
        clips: vec![crate::shapes_ui::tests::PLATE],
    }
    .apply(&mut document)
    .unwrap();
    let core = kinewright_project::operation_actor::Core::for_test(document).unwrap();
    let mut owner = Ja1EditingSession::activate(
        &temp.path("shot.kinewright"),
        BundleWriteAdmission::new_document(),
        &core,
        None,
    )
    .unwrap();
    owner.save_active().unwrap();
    let mut bench = Bench::on(kinewright_core::Document::default());
    crate::studio::tests::attach(&mut bench.app, owner);
    bench.app.open_shot(shot_id);
    bench.settle();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while bench.app.focused().ja1_job.is_some() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(10));
        bench.settle();
    }
    assert_eq!(bench.app.focused().open_timeline(), shot_id);
    assert_eq!(bench.app.manual_edit_refusal(), None);
    bench.app.focused_mut().position = TimeCode::ZERO;
    let before = bench.document();
    choose(&mut bench, "Snow");
    assert_eq!(bench.app.focused().open_timeline(), shot_id);
    assert_eq!(
        bench.app.focused().view().tracks.len(),
        2,
        "{}",
        bench.app.status
    );
    let clip = selected(&bench);
    assert_eq!(clip.content, ClipContent::Particles(ParticlePreset::Snow));
    let after = bench.document();
    assert_eq!(after.tracks, before.tracks);
    let shot = after.composite(shot_id).unwrap();
    assert_eq!(shot.tracks.last().unwrap().clips[0].id, clip.id);

    bench.screen.y = 1_600.0;
    key(&mut bench, "x_basis_points");
    let keyed = bench.document();
    let snow = ParticlePreset::Snow.look();
    bench.app.focused_mut().position = TimeCode(8);
    bench.show_picture([640, 360]);
    bench.frame(Vec::new(), viewer);
    let image = bench.rect("program_picture").unwrap();
    let from = bench.rect("particle_emitter").unwrap().center();
    bench.drag(from, from + image.size() * 0.1, viewer);
    bench.settle();
    let effect = particle_effect(selected(&bench)).unwrap();
    let keys = &effect.keyframes["x_basis_points"].keyframes;
    assert_eq!(keys.len(), 2);
    assert_eq!(
        (keys[0].at, keys[0].value),
        (TimeCode::ZERO, snow.x_basis_points)
    );
    assert_eq!(
        (keys[1].at, keys[1].value),
        (TimeCode(8), snow.x_basis_points + 1_000)
    );
    assert_eq!(
        effect.static_integer_parameter("y_basis_points"),
        Some(snow.y_basis_points + 1_000)
    );
    assert_eq!(bench.document().tracks, before.tracks);
    for expected in [keyed, after, before] {
        bench.app.undo();
        bench.settle();
        assert_eq!(bench.document(), expected);
    }
}

fn sparks() -> Bench {
    let mut bench = Bench::on(project());
    bench.app.focused_mut().position = TimeCode(10);
    choose(&mut bench, "Sparks");
    bench.app.focused_mut().position = TimeCode(20);
    bench.screen.y = 1_600.0;
    bench
}

fn key(bench: &mut Bench, name: &str) {
    let inspector = KinewrightApp::inspector;
    bench.frame(Vec::new(), inspector);
    let field = bench.rect(name).unwrap_or_else(|| panic!("missing {name}"));
    let add = bench
        .rects("motion_add_key")
        .into_iter()
        .find(|rect| rect.center().y > field.bottom())
        .expect("key button below the field")
        .center();
    bench.drag(add, add, inspector);
    bench.settle();
}

#[test]
fn the_inspector_keys_emitter_values_at_the_clip_frame() {
    let mut bench = sparks();
    bench.frame(Vec::new(), KinewrightApp::inspector);
    for label in [
        "Sparks",
        "Emitter X",
        "Emitter Y",
        "Amount",
        "Size",
        "Speed",
        "Direction",
        "Spread",
        "Gravity",
        "Lifetime",
        "Seed",
        "Colour",
        "Line width",
        "Shutter",
    ] {
        assert!(bench.shows(label), "{label}");
    }
    assert!(!crate::inspector_ui::is_effect_insertable("particles"));
    for name in [
        "x_basis_points",
        "y_basis_points",
        "amount",
        "size_basis_points",
    ] {
        let before = bench.document();
        key(&mut bench, name);
        let effect = particle_effect(selected(&bench)).unwrap();
        let keys = &effect.keyframes[name].keyframes;
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].at, TimeCode(10));
        assert_eq!(Some(keys[0].value), effect.static_integer_parameter(name));
        assert_eq!(
            keys[0].interpolation,
            kinewright_core::KeyframeInterpolation::Linear
        );
        bench.app.undo();
        bench.settle();
        assert_eq!(bench.document(), before);
    }
    let before = bench.document();
    bench.press("red", KinewrightApp::inspector);
    bench.settle();
    let effect = particle_effect(selected(&bench)).unwrap();
    for channel in ["red", "green", "blue"] {
        let keys = &effect.keyframes[channel].keyframes;
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].at, TimeCode(10));
        assert_eq!(
            Some(keys[0].value),
            effect.static_integer_parameter(channel)
        );
    }
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.document(), before);
}

fn viewer(app: &mut KinewrightApp, ui: &mut eframe::egui::Ui) {
    app.end_shape_gestures(ui.ctx());
    app.program_viewer(ui, 420.0);
}

#[test]
fn dragging_the_emitter_follows_the_picture_and_undo_restores_both_axes() {
    use crate::graphic_copy_ui::tests::button;
    use eframe::egui;
    use kinewright_core::ParticleLook;
    let mut bench = sparks();
    let before = bench.document();
    let look = ParticlePreset::Sparks.look();
    bench.show_picture([640, 360]);
    bench.frame(Vec::new(), viewer);
    let image = bench.rect("program_picture").unwrap();
    assert!(image.width() < bench.screen.x - 100.0);
    let from = bench.rect("particle_emitter").unwrap().center();
    let delta = egui::vec2(image.width() / 10.0, -image.height() / 5.0);
    let to = from + delta;
    bench.frame(vec![egui::Event::PointerMoved(from)], viewer);
    bench.frame(vec![button(from, true)], viewer);
    for step in [0.25, 0.5, 0.75] {
        bench.frame(vec![egui::Event::PointerMoved(from + delta * step)], viewer);
        bench.settle();
    }
    bench.frame(
        vec![button(to, false), egui::Event::PointerMoved(from)],
        viewer,
    );
    bench.settle();
    let moved = ParticleLook::at(selected(&bench), TimeCode(10));
    assert_eq!(moved.x_basis_points, look.x_basis_points + 1_000);
    assert_eq!(moved.y_basis_points, look.y_basis_points - 2_000);
    bench.frame(Vec::new(), viewer);
    assert!(
        bench
            .rect("particle_emitter")
            .unwrap()
            .center()
            .distance(to)
            < 0.2
    );
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.document(), before);
}

fn reframed() -> Bench {
    use crate::shapes_ui::tests::{PLATE, effect};
    use kinewright_core::{
        AutomationCurve, EffectId, Keyframe, KeyframeInterpolation, Operation, ParamValue,
    };

    let mut bench = sparks();
    let clip = selected(&bench).id;
    let emitter = particle_effect(selected(&bench)).unwrap().id;
    let set = |name: &str, value| Operation::SetEffectParam {
        clip,
        effect: emitter,
        name: name.into(),
        value: ParamValue::Integer(value),
    };
    let mut parent = effect(
        EffectId(1),
        "transform",
        &[("scale_x_percent", 200), ("scale_y_percent", 75)],
    );
    parent.keyframes.insert(
        "x_basis_points".into(),
        AutomationCurve {
            keyframes: [(0, 0), (20, 1_000), (25, 0)]
                .map(|(at, value)| Keyframe {
                    at: TimeCode(at),
                    value,
                    interpolation: KeyframeInterpolation::Linear,
                    tangent_in: 0,
                    tangent_out: 0,
                })
                .into(),
            motion: None,
        },
    );
    bench.app.send_operations(vec![
        set("x_basis_points", 4_000),
        set("y_basis_points", 5_000),
        Operation::AddEffect {
            clip,
            effect: effect(
                EffectId(2),
                "reframe",
                &[
                    ("target_aspect_basis_points", 10_000),
                    ("focus_x_basis_points", 4_000),
                ],
            ),
        },
        Operation::AddEffect {
            clip,
            effect: effect(
                EffectId(3),
                "transform",
                &[
                    ("scale_x_percent", 125),
                    ("scale_y_percent", 50),
                    ("rotation_centidegrees", 9_000),
                    ("x_basis_points", 500),
                ],
            ),
        },
        Operation::AddEffect {
            clip: PLATE,
            effect: parent,
        },
        Operation::SetClipParent {
            clip,
            parent: Some(PLATE),
            keep_at: None,
            offset: None,
        },
    ]);
    bench.settle();
    bench.app.focused_mut().position = TimeCode(10);
    key(&mut bench, "x_basis_points");
    bench.app.focused_mut().position = TimeCode(20);
    bench
}

#[test]
fn a_reframed_emitter_uses_the_transform_and_parent_at_pointer_down() {
    use crate::graphic_copy_ui::tests::button;
    use eframe::egui;

    let mut bench = reframed();
    let before = bench.document();
    bench.show_picture([640, 360]);
    bench.frame(Vec::new(), viewer);
    let image = bench.rect("program_picture").unwrap();
    // The square crop centres on the emitter. The parent doubles the 5% shift and adds 10%.
    let from = image.center() + egui::vec2(image.width() * 0.2, 0.0);
    assert!(
        bench
            .rect("particle_emitter")
            .unwrap()
            .center()
            .distance(from)
            < 0.2
    );
    bench.frame(vec![egui::Event::PointerMoved(from)], viewer);
    bench.app.playing = true;
    bench.frame(vec![button(from, true)], viewer);
    assert!(!bench.app.playing);
    bench.app.focused_mut().position = TimeCode(25);
    // After the quarter turn, X travels down by 9% × 16/9 × 1.25 × 0.75 of
    // the width. Y travels left by 10% × 0.5 × 2 of the height.
    let to = from + egui::vec2(-image.height() * 0.1, image.width() * 0.15);
    bench.frame(vec![egui::Event::PointerMoved(to)], viewer);
    bench.frame(vec![button(to, false)], viewer);
    bench.settle();
    let held = particle_effect(selected(&bench)).unwrap();
    let keys: Vec<_> = held.keyframes["x_basis_points"]
        .keyframes
        .iter()
        .map(|key| (key.at.0, key.value))
        .collect();
    assert_eq!(keys, [(0, 4_000), (10, 4_900)]);
    assert_eq!(held.static_integer_parameter("y_basis_points"), Some(6_000));
    assert!(!held.keyframes.contains_key("y_basis_points"));
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.document(), before);
}

fn type_value(bench: &mut Bench, name: &str, input: &str) {
    use eframe::egui;
    let inspector = KinewrightApp::inspector;
    bench.write_in(name, input, inspector);
    bench.frame(
        vec![egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }],
        inspector,
    );
    bench.settle();
}

#[test]
fn adding_and_auto_keying_a_seed_holds_each_pattern() {
    use kinewright_core::{KeyframeInterpolation, ParticleLook};

    let mut bench = sparks();
    key(&mut bench, "seed");
    bench.app.focused_mut().position = TimeCode(24);
    type_value(&mut bench, "seed", "57");
    bench.app.focused_mut().position = TimeCode(28);
    key(&mut bench, "seed");
    let clip = selected(&bench);
    let keys = &particle_effect(clip).unwrap().keyframes["seed"].keyframes;
    let pattern: Vec<_> = keys.iter().map(|key| (key.at.0, key.value)).collect();
    let initial = ParticlePreset::Sparks.look().seed;
    assert_eq!(pattern, [(10, initial), (14, 57), (18, 57)]);
    assert!(
        keys.iter()
            .all(|key| key.interpolation == KeyframeInterpolation::Hold)
    );
    assert_eq!(ParticleLook::at(clip, TimeCode(13)).seed, initial);
    assert_eq!(ParticleLook::at(clip, TimeCode(14)).seed, 57);
    bench.frame(Vec::new(), KinewrightApp::inspector);
    assert!(bench.rect("keyframe_row_easing").is_none());
}

#[test]
fn typing_an_angle_size_and_count_stores_the_displayed_units() {
    let mut bench = sparks();
    for (name, input, expected) in [
        ("direction_tenths", "-37.5", -375),
        ("size_basis_points", "1.25", 125),
        ("speed_basis_points", "12.5", 1_250),
        ("gravity_basis_points", "-20", -2_000),
        ("lifetime_ms", "1250", 1_250),
        ("seed", "2147483647", 2_147_483_647),
        ("shutter_degrees", "72", 72),
        ("amount", "9999", 4_096),
    ] {
        type_value(&mut bench, name, input);
        let effect = particle_effect(selected(&bench)).unwrap();
        assert_eq!(
            effect.static_integer_parameter(name),
            Some(expected),
            "{name}"
        );
    }
}

#[test]
fn the_emitter_only_responds_on_the_active_selected_clip() {
    let mut bench = sparks();
    bench.show_picture([640, 360]);
    bench.frame(Vec::new(), viewer);
    let spot = bench.rect("particle_emitter").unwrap().center();
    let before = bench.document();
    let image = bench.rect("program_picture").unwrap();
    bench.drag(image.left_center(), spot, viewer);
    bench.settle();
    assert_eq!(bench.document(), before);
    for at in [9, 70] {
        bench.app.focused_mut().position = TimeCode(at);
        bench.frame(Vec::new(), viewer);
        assert!(bench.rect("particle_emitter").is_none());
    }
    let session = bench.app.focused_mut();
    session.position = TimeCode(20);
    session.select_clip(crate::shapes_ui::tests::PLATE);
    bench.frame(Vec::new(), viewer);
    assert!(bench.rect("particle_emitter").is_none());
}

#[test]
fn typed_particle_key_rows_keep_the_units_of_the_control_above_them() {
    for (name, input, expected) in [
        ("direction_tenths", "90", 900),
        ("spread_tenths", "14.5", 145),
        ("size_basis_points", "1.25", 125),
        ("speed_basis_points", "12.5", 1_250),
        ("gravity_basis_points", "-20", -2_000),
        ("x_basis_points", "55", 5_500),
        ("seed", "73", 73),
    ] {
        let mut bench = sparks();
        key(&mut bench, name);
        type_value(&mut bench, "keyframe_row_value", input);
        let keys = &particle_effect(selected(&bench)).unwrap().keyframes[name].keyframes;
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].at, TimeCode(10));
        assert_eq!(keys[0].value, expected, "{name}");
    }
}
