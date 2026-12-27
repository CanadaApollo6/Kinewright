use super::{
    Engine, INSPECT_REQUEST, RenderRecord, RenderSettings, SceneInfo, Version, parse_completion,
};
use serde_json::{Value, json};
use std::collections::BTreeSet;

const OFFICIAL_5_2_6_VERSION_LOG: &str = "\
output /tmp/isolated-sample
hwloc/linux: failed to find sysfs cpu topology directory, aborting linux discovery.
Blender 5.2.6 LTS (hash 7ff2de0bb2c1 built 2026-12-15 01:35:40)
Blender 5.2.6 LTS
\tbuild date: 2026-12-15
\tbuild time: 01:35:40
\tbuild commit date: 2026-12-14
\tbuild commit time: 20:54
\tbuild hash: 7ff2de0bb2c1
\tbuild branch: blender-v5.2-release
\tbuild platform: Linux
\tbuild type: Release
\tbuild c flags:  -Wall -O2
\tbuild c++ flags:  -Wall -O2
\tbuild link flags:\x20
\tbuild system: CMake
Error: Not freed memory blocks: 1, total unfreed memory 0.000023 MB
";

fn sample_scene_json() -> Value {
    json!({
        "scene": "Scene",
        "cameras": ["Camera", "Wide"],
        "camera": "Camera",
        "start": -50,
        "end": 250,
        "fps_num": 24_000,
        "fps_den": 1_001,
        "width": 1920,
        "height": 1080,
        "view": "AgX",
        "engine": "cycles",
        "samples": 64,
        "scripts": false,
        "blocked": false,
        "unpacked": []
    })
}

fn sample_scene() -> SceneInfo {
    SceneInfo {
        scene: "Scene".to_owned(),
        cameras: vec!["Camera".to_owned(), "Wide".to_owned()],
        camera: Some("Camera".to_owned()),
        start: -50,
        end: 250,
        fps_num: 24_000,
        fps_den: 1_001,
        width: 1920,
        height: 1080,
        view: "AgX".to_owned(),
        engine: "cycles".to_owned(),
        samples: 64,
        scripts: false,
        blocked: false,
        unpacked: Vec::new(),
    }
}

fn sample_settings() -> RenderSettings {
    RenderSettings {
        camera: "Camera".to_owned(),
        start: -25,
        end: -16,
        width: 1920,
        height: 1080,
        engine: Engine::CyclesCpu,
        samples: 16,
    }
}

fn sample_record() -> RenderRecord {
    RenderRecord {
        scene_sha256: "a".repeat(64),
        version: Version {
            version: "5.2.6".to_owned(),
            build: "7ff2de0bb2c1".to_owned(),
        },
        settings: sample_settings(),
        fps_num: 24_000,
        fps_den: 1_001,
        view: "AgX".to_owned(),
        driver_sha256: "b".repeat(64),
        scripts: false,
        script_sha256: None,
    }
}

fn assert_canonical_sha256(value: &str) {
    assert_eq!(value.len(), 64, "expected 64-char sha256, got {value:?}");
    assert!(
        value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "expected lowercase hex sha256, got {value:?}"
    );
}

#[test]
fn version_parse_accepts_official_5_2_6_log_and_supported_releases() {
    let parsed = Version::parse(OFFICIAL_5_2_6_VERSION_LOG).expect("official 5.2.6 log");
    assert_eq!(
        parsed,
        Version {
            version: "5.2.6".to_owned(),
            build: "7ff2de0bb2c1".to_owned(),
        }
    );

    let min_supported =
        Version::parse("Blender 5.2.3 LTS\n\tbuild hash: ABCDEF012345\n").expect("minimum 5.2.3");
    assert_eq!(min_supported.version, "5.2.3");
    assert_eq!(min_supported.build, "abcdef012345");

    let arch_5_3_0 =
        Version::parse("Blender 5.3.0\n\tbuild hash: 1234567890ab\nBlender quit\n").expect("5.3.0");
    assert_eq!(arch_5_3_0.version, "5.3.0");
    assert_eq!(arch_5_3_0.build, "1234567890ab");

    let arch_5_3_1 = Version::parse(
        "Blender 5.3.1 (hash 0123456789abcdef built 2026-12-20 10:00:00)\n\
         Blender 5.3.1\n\
         \tbuild hash: 0123456789abcdef\n",
    )
    .expect("5.3.1");
    assert_eq!(arch_5_3_1.version, "5.3.1");
    assert_eq!(arch_5_3_1.build, "0123456789abcdef");

    let round_trip: Version =
        serde_json::from_slice(&serde_json::to_vec(&parsed).expect("serialize version"))
            .expect("deserialize version");
    assert_eq!(round_trip, parsed);
    assert!(
        serde_json::from_str::<Version>(r#"{"version":"5.2.6","build":"7ff2de0bb2c1","extra":1}"#)
            .is_err()
    );
}

#[test]
fn version_parse_handles_distro_unknown_build_hash_without_aliasing() {
    let distro_a = "Blender 5.3.1\n\tbuild date: 2026-12-20\n\tbuild hash: unknown\n";
    let distro_b = "Blender 5.3.1\n\tbuild date: 2026-12-21\n\tbuild hash: unknown\n";
    let distro_other_ver = "Blender 5.2.6 LTS\n\tbuild date: 2026-12-20\n\tbuild hash: Unknown\n";

    let parsed_a1 = Version::parse(distro_a).expect("distro build A");
    let parsed_a2 = Version::parse(distro_a).expect("distro build A deterministic");
    let parsed_b = Version::parse(distro_b).expect("distro build B");
    let parsed_other = Version::parse(distro_other_ver).expect("distro 5.2.6");

    assert_eq!(parsed_a1, parsed_a2);
    assert_eq!(parsed_a1.version, "5.3.1");
    assert_ne!(parsed_a1.build, "unknown");
    assert!(
        !parsed_a1.build.chars().all(|ch| ch.is_ascii_hexdigit()),
        "fallback build identity must be separated from upstream hex hashes: {}",
        parsed_a1.build
    );
    assert_ne!(parsed_a1.build, parsed_b.build);
    assert_ne!(parsed_a1.build, parsed_other.build);
    assert_eq!(parsed_other.version, "5.2.6");
}

#[test]
fn version_parse_rejects_unsupported_prerelease_ambiguous_and_malformed() {
    let rejected = [
        "",
        "hwloc/linux: no blender banner here\n\tbuild hash: 7ff2de0bb2c1\n",
        "Blender 5.2.6 LTS\n",
        "Blender 5.2.2 LTS\n\tbuild hash: 7ff2de0bb2c1\n",
        "Blender 5.2.0 LTS\n\tbuild hash: 7ff2de0bb2c1\n",
        "Blender 4.5.15 LTS\n\tbuild hash: 7ff2de0bb2c1\n",
        "Blender 5.4.0\n\tbuild hash: 7ff2de0bb2c1\n",
        "Blender 6.0.0\n\tbuild hash: 7ff2de0bb2c1\n",
        "Blender 5.2.3 Alpha\n\tbuild hash: 7ff2de0bb2c1\n",
        "Blender 5.2.6 Beta\n\tbuild hash: 7ff2de0bb2c1\n",
        "Blender 5.2.6 Release Candidate\n\tbuild hash: 7ff2de0bb2c1\n",
        "Blender 5.2.6 LTS Release Candidate\n\tbuild hash: 7ff2de0bb2c1\n",
        "Blender 5.3.0 Alpha (hash 7ff2de0bb2c1 built 2026-12-15 01:35:40)\n\tbuild hash: 7ff2de0bb2c1\n",
        "Blender 5.2.6-rc1\n\tbuild hash: 7ff2de0bb2c1\n",
        "Blender 5.2.6a\n\tbuild hash: 7ff2de0bb2c1\n",
        "Blender 5.2.6.dev0\n\tbuild hash: 7ff2de0bb2c1\n",
        "Blender 5.2.6 (beta)\n\tbuild hash: 7ff2de0bb2c1\n",
        "Blender 5.02.6\n\tbuild hash: 7ff2de0bb2c1\n",
        "Blender 5.2\n\tbuild hash: 7ff2de0bb2c1\n",
        "Blender 5.2.6.1\n\tbuild hash: 7ff2de0bb2c1\n",
        "Blender 5.2.6 LTS\nBlender 5.3.1\n\tbuild hash: 7ff2de0bb2c1\n",
        "Blender 5.2.6 LTS\nBlender 5.2.6 Alpha\n\tbuild hash: 7ff2de0bb2c1\n",
        "Blender 5.2.6 LTS (hash 7ff2de0bb2c1 built 2026-12-15 01:35:40)\n\tbuild hash: deadbeef1234\n",
        "Blender 5.2.6 LTS (hash unknown built 2026-12-15 01:35:40)\n\tbuild hash: 7ff2de0bb2c1\n",
        "Blender 5.2.6 LTS\n\tbuild hash: 7ff2de0bb2c1\n\tbuild hash: 7ff2de0bb2c1\n",
        "Blender 5.2.6 LTS\n\tbuild hash: \n",
        "Blender 5.2.6 LTS\n\tbuild hash: 0\n",
        "Blender 5.2.6 LTS\n\tbuild hash: dead\n",
        "Blender 5.2.6 LTS\n\tbuild hash: not-hex-value\n",
        "Blender 5.2.6 LTS\n\tbuild hash: unknown-sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n",
        "Blender 5.2.6 LTS\0\n\tbuild hash: 7ff2de0bb2c1\n",
    ];
    for case in rejected {
        assert!(
            Version::parse(case).is_err(),
            "expected version parse error for: {case:?}"
        );
    }

    let oversized = format!(
        "Blender 5.2.6 LTS\n\tbuild hash: 7ff2de0bb2c1\n{}",
        "x".repeat(65_537)
    );
    assert!(Version::parse(&oversized).is_err());
}

#[test]
fn scene_info_parse_accepts_valid_and_sensible_non_renderable_scenes() {
    let raw = serde_json::to_vec(&sample_scene_json()).expect("encode sample scene");
    let parsed = SceneInfo::parse(&raw).expect("valid scene");
    assert_eq!(parsed, sample_scene());
    let round_trip = SceneInfo::parse(&serde_json::to_vec(&parsed).expect("re-encode scene"))
        .expect("round-trip scene");
    assert_eq!(round_trip, parsed);

    let non_renderable = json!({
        "scene": "Huge Scene",
        "cameras": [],
        "camera": null,
        "start": -1_048_574,
        "end": 1_048_574,
        "fps_num": 300,
        "fps_den": 1,
        "width": 16_384,
        "height": 9_216,
        "view": "Raw",
        "engine": "unsupported",
        "samples": 8_192,
        "scripts": true,
        "blocked": true,
        "unpacked": ["wood.png", "image: bump.exr"]
    });
    let parsed_non_renderable =
        SceneInfo::parse(&serde_json::to_vec(&non_renderable).expect("encode non-renderable"))
            .expect("non-renderable inspect should parse for UI reporting");
    assert!(parsed_non_renderable.cameras.is_empty());
    assert_eq!(parsed_non_renderable.camera, None);
    assert_eq!(parsed_non_renderable.width, 16_384);
    assert_eq!(parsed_non_renderable.engine, "unsupported");
    assert!(parsed_non_renderable.scripts);
    assert!(parsed_non_renderable.blocked);
    assert_eq!(parsed_non_renderable.unpacked.len(), 2);

    // Exact 256 unique sorted case-sensitive cameras and 32 unpacked entries.
    let mut cameras: Vec<String> = (0..255).map(|idx| format!("Cam_{idx:03}")).collect();
    cameras.push("cam_000".to_owned());
    let unpacked: Vec<String> = (0..32).map(|idx| format!("tex_{idx:02}.png")).collect();
    let max_lists = json!({
        "scene": "MaxLists",
        "cameras": cameras,
        "camera": "cam_000",
        "start": 0,
        "end": 0,
        "fps_num": 24,
        "fps_den": 1,
        "width": 1,
        "height": 1,
        "view": "Standard",
        "engine": "eevee",
        "samples": 1,
        "scripts": false,
        "blocked": false,
        "unpacked": unpacked
    });
    let parsed_max = SceneInfo::parse(&serde_json::to_vec(&max_lists).expect("encode max lists"))
        .expect("256 cameras and 32 unpacked accepted");
    assert_eq!(parsed_max.cameras.len(), 256);
    assert_eq!(parsed_max.unpacked.len(), 32);

    // Exact 65,536 byte inbound limit accepted; 65,537 rejected.
    let mut exact = raw;
    exact.resize(65_536, b' ');
    assert!(SceneInfo::parse(&exact).is_ok());
    exact.push(b' ');
    assert!(SceneInfo::parse(&exact).is_err());
}

#[test]
fn scene_info_parse_rejects_malformed_json_and_camera_violations() {
    let mut extra = sample_scene_json();
    extra["extra"] = json!(true);
    assert!(SceneInfo::parse(&serde_json::to_vec(&extra).expect("encode")).is_err());

    let mut missing_camera = sample_scene_json();
    missing_camera
        .as_object_mut()
        .expect("object")
        .remove("camera");
    assert!(SceneInfo::parse(&serde_json::to_vec(&missing_camera).expect("encode")).is_err());

    let dup = br#"{"scene":"S","scene":"S","cameras":[],"camera":null,"start":1,"end":1,"fps_num":24,"fps_den":1,"width":10,"height":10,"view":"AgX","engine":"cycles","samples":1,"scripts":false,"blocked":false,"unpacked":[]}"#;
    assert!(SceneInfo::parse(dup).is_err());

    let mut trailing = serde_json::to_vec(&sample_scene_json()).expect("encode");
    trailing.extend_from_slice(b" garbage");
    assert!(SceneInfo::parse(&trailing).is_err());
    assert!(SceneInfo::parse(&[0xff, 0xfe]).is_err());

    let mut unsorted = sample_scene_json();
    unsorted["cameras"] = json!(["Wide", "Camera"]);
    assert!(SceneInfo::parse(&serde_json::to_vec(&unsorted).expect("encode")).is_err());

    let mut duplicate_cam = sample_scene_json();
    duplicate_cam["cameras"] = json!(["Camera", "Camera"]);
    assert!(SceneInfo::parse(&serde_json::to_vec(&duplicate_cam).expect("encode")).is_err());

    let mut too_many_cams = sample_scene_json();
    too_many_cams["cameras"] = json!((0..257).map(|i| format!("Cam_{i:03}")).collect::<Vec<_>>());
    too_many_cams["camera"] = json!(null);
    assert!(SceneInfo::parse(&serde_json::to_vec(&too_many_cams).expect("encode")).is_err());

    let mut unlisted_active = sample_scene_json();
    unlisted_active["camera"] = json!("Missing");
    assert!(SceneInfo::parse(&serde_json::to_vec(&unlisted_active).expect("encode")).is_err());

    let mut active_with_empty = sample_scene_json();
    active_with_empty["cameras"] = json!([]);
    active_with_empty["camera"] = json!("Camera");
    assert!(SceneInfo::parse(&serde_json::to_vec(&active_with_empty).expect("encode")).is_err());
}

#[test]
fn scene_info_parse_rejects_controls_paths_and_invalid_bounds() {
    for (field, value) in [
        ("scene", json!("Scene\nInject")),
        ("scene", json!("s".repeat(257))),
        ("view", json!("AgX\x1b[31m")),
        ("view", json!("   ")),
        ("engine", json!("cycles_cpu")),
        ("width", json!(0)),
        ("height", json!(0)),
        ("samples", json!(0)),
    ] {
        let mut mutated = sample_scene_json();
        mutated[field] = value;
        assert!(
            SceneInfo::parse(&serde_json::to_vec(&mutated).expect("encode")).is_err(),
            "expected inspect parse error for field {field}"
        );
    }

    let mut bad_cam_ctrl = sample_scene_json();
    bad_cam_ctrl["cameras"] = json!(["Cam\t1"]);
    bad_cam_ctrl["camera"] = json!(null);
    assert!(SceneInfo::parse(&serde_json::to_vec(&bad_cam_ctrl).expect("encode")).is_err());

    let mut too_many_unpacked = sample_scene_json();
    too_many_unpacked["unpacked"] = json!(
        (0..33)
            .map(|i| format!("tex_{i:02}.png"))
            .collect::<Vec<_>>()
    );
    assert!(SceneInfo::parse(&serde_json::to_vec(&too_many_unpacked).expect("encode")).is_err());

    for bad_path in [
        "/etc/passwd",
        "../secret.png",
        "textures/wood.png",
        "//wood.png",
        r"C:\wood.png",
        ".",
        "..",
        "bad\nname.png",
        "",
    ] {
        let mut unpacked_bad = sample_scene_json();
        unpacked_bad["unpacked"] = json!([bad_path]);
        assert!(
            SceneInfo::parse(&serde_json::to_vec(&unpacked_bad).expect("encode")).is_err(),
            "expected unpacked rejection for {bad_path:?}"
        );
    }

    for (start, end) in [
        (-1_048_575, 0),
        (0, 1_048_575),
        (10, 9),
        (i32::MIN, i32::MAX),
    ] {
        let mut bad_range = sample_scene_json();
        bad_range["start"] = json!(start);
        bad_range["end"] = json!(end);
        assert!(SceneInfo::parse(&serde_json::to_vec(&bad_range).expect("encode")).is_err());
    }

    for (num, den) in [(0, 1), (24, 0), (48, 2), (24_000, 1_000)] {
        let mut bad_fps = sample_scene_json();
        bad_fps["fps_num"] = json!(num);
        bad_fps["fps_den"] = json!(den);
        assert!(
            SceneInfo::parse(&serde_json::to_vec(&bad_fps).expect("encode")).is_err(),
            "expected FPS rejection for {num}/{den}"
        );
    }
}

#[test]
fn engine_serde_and_inspect_request_match_driver_contract() {
    let engine = Engine::CyclesGpu;
    let copied = engine;
    assert_eq!(engine, copied);

    for (variant, expected) in [
        (Engine::Eevee, "\"eevee\""),
        (Engine::CyclesCpu, "\"cycles_cpu\""),
        (Engine::CyclesGpu, "\"cycles_gpu\""),
    ] {
        let encoded = serde_json::to_string(&variant).expect("encode engine");
        assert_eq!(encoded, expected);
        let decoded: Engine = serde_json::from_str(&encoded).expect("decode engine");
        assert_eq!(decoded, variant);
    }
    assert!(serde_json::from_str::<Engine>("\"cycles\"").is_err());

    assert_eq!(INSPECT_REQUEST, br#"{"action":"inspect","scripts":false}"#);
    let parsed: Value = serde_json::from_slice(INSPECT_REQUEST).expect("valid inspect json");
    assert_eq!(parsed, json!({"action": "inspect", "scripts": false}));
}

#[test]
fn render_settings_count_handles_signed_ranges_and_i32_extremes() {
    let with_range = |start, end| RenderSettings {
        start,
        end,
        ..sample_settings()
    };

    assert_eq!(with_range(1, 1).count(), 1);
    assert_eq!(with_range(1, 10).count(), 10);
    assert_eq!(with_range(-10, -1).count(), 10);
    assert_eq!(with_range(-5, 5).count(), 11);
    assert_eq!(with_range(10, 5).count(), 0);
    assert_eq!(with_range(i32::MIN, i32::MAX).count(), 0);
    assert_eq!(with_range(i32::MAX, i32::MIN).count(), 0);
    assert_eq!(with_range(i32::MIN, i32::MIN).count(), 1);
    assert_eq!(with_range(i32::MAX, i32::MAX).count(), 1);
    assert_eq!(with_range(i32::MIN, i32::MAX - 1).count(), u32::MAX);
}

#[test]
fn render_settings_validate_enforces_setting_bounds_and_serde() {
    let scene = sample_scene();
    let settings = sample_settings();
    assert!(settings.validate(&scene).is_ok());

    let mut wide_scene = sample_scene();
    wide_scene.start = -1_048_574;
    wide_scene.end = 1_048_574;
    wide_scene.width = 16_384;
    wide_scene.height = 9_216;
    wide_scene.engine = "eevee".to_owned();

    let max_valid = RenderSettings {
        camera: "Wide".to_owned(),
        start: 1,
        end: 100_000,
        width: 8_192,
        height: 4_096,
        engine: Engine::CyclesGpu,
        samples: 4_096,
    };
    assert!(max_valid.validate(&wide_scene).is_ok());

    let min_valid = RenderSettings {
        camera: "Camera".to_owned(),
        start: -1_048_574,
        end: -1_048_574,
        width: 1,
        height: 1,
        engine: Engine::Eevee,
        samples: 1,
    };
    assert!(min_valid.validate(&wide_scene).is_ok());

    let invalid_settings = [
        RenderSettings {
            width: 0,
            ..settings.clone()
        },
        RenderSettings {
            width: 8_193,
            height: 1,
            ..settings.clone()
        },
        RenderSettings {
            width: 1,
            height: 8_193,
            ..settings.clone()
        },
        RenderSettings {
            width: 8_192,
            height: 4_097,
            ..settings.clone()
        },
        RenderSettings {
            samples: 0,
            ..settings.clone()
        },
        RenderSettings {
            samples: 4_097,
            ..settings.clone()
        },
        RenderSettings {
            start: 5,
            end: 4,
            ..settings.clone()
        },
        RenderSettings {
            start: -51,
            ..settings.clone()
        },
        RenderSettings {
            end: 251,
            ..settings.clone()
        },
        RenderSettings {
            camera: "Unknown".to_owned(),
            ..settings.clone()
        },
    ];
    for candidate in invalid_settings {
        assert!(candidate.validate(&scene).is_err());
    }

    let mut over_max_frames = max_valid;
    over_max_frames.end = 100_001;
    assert!(over_max_frames.validate(&wide_scene).is_err());

    let encoded = serde_json::to_vec(&settings).expect("encode render settings");
    let decoded: RenderSettings = serde_json::from_slice(&encoded).expect("decode render settings");
    assert_eq!(decoded, settings);
    assert!(
        serde_json::from_str::<RenderSettings>(
            r#"{"camera":"Camera","start":1,"end":1,"width":16,"height":16,"engine":"eevee","samples":1,"extra":1}"#
        )
        .is_err()
    );
}

#[test]
fn render_settings_validate_enforces_scene_prerequisites_and_fps() {
    let settings = sample_settings();

    let mut no_cams = sample_scene();
    no_cams.cameras.clear();
    no_cams.camera = None;
    assert!(settings.validate(&no_cams).is_err());

    let mut has_unpacked = sample_scene();
    has_unpacked.unpacked = vec!["wood.png".to_owned()];
    assert!(settings.validate(&has_unpacked).is_err());

    let mut unsupported_engine = sample_scene();
    unsupported_engine.engine = "unsupported".to_owned();
    assert!(settings.validate(&unsupported_engine).is_err());

    for bad_view in ["unsupported", "Raw", "Filmic Log", "False Color", ""] {
        let mut unsupported_view = sample_scene();
        unsupported_view.view = bad_view.to_owned();
        assert!(
            settings.validate(&unsupported_view).is_err(),
            "expected view rejection for {bad_view:?}"
        );
    }

    for (num, den) in [
        (0, 1),
        (24, 0),
        (48, 2),
        (999, 1_000),
        (240_001, 1_000),
        (1_000_001, 10_000),
        (1_000_000, 100_001),
    ] {
        let mut bad_fps = sample_scene();
        bad_fps.fps_num = num;
        bad_fps.fps_den = den;
        assert!(
            settings.validate(&bad_fps).is_err(),
            "expected FPS rejection for {num}/{den}"
        );
    }

    for (num, den) in [(1, 1), (240, 1), (1_000_000, 99_999), (999_999, 100_000)] {
        let mut ok_fps = sample_scene();
        ok_fps.fps_num = num;
        ok_fps.fps_den = den;
        assert!(
            settings.validate(&ok_fps).is_ok(),
            "expected FPS acceptance for {num}/{den}"
        );
    }
}

#[test]
fn render_settings_request_encodes_resumed_negative_start_and_ignores_scene_script_flags() {
    let mut scene = sample_scene();
    scene.scripts = true;
    scene.blocked = true;
    let settings = sample_settings();

    let initial = settings.request(&scene, false, 0).expect("initial request");
    let initial_json: Value = serde_json::from_slice(&initial).expect("parse initial json");
    assert_eq!(
        initial_json,
        json!({
            "action": "render",
            "scripts": false,
            "camera": "Camera",
            "start": -25,
            "end": -16,
            "width": 1920,
            "height": 1080,
            "engine": "cycles_cpu",
            "samples": 16
        })
    );

    let resumed = settings.request(&scene, false, 4).expect("resumed request");
    let resumed_json: Value = serde_json::from_slice(&resumed).expect("parse resumed json");
    assert_eq!(resumed_json["start"], json!(-21));
    assert_eq!(resumed_json["end"], json!(-16));
    assert_eq!(resumed_json["scripts"], json!(false));

    let last = settings.request(&scene, true, 9).expect("last frame");
    let last_json: Value = serde_json::from_slice(&last).expect("parse last json");
    assert_eq!(last_json["start"], json!(-16));
    assert_eq!(last_json["end"], json!(-16));
    assert_eq!(last_json["scripts"], json!(true));

    assert!(settings.request(&scene, false, 10).is_err());
    assert!(settings.request(&scene, false, 11).is_err());

    let cross_zero = RenderSettings {
        start: -3,
        end: 2,
        ..settings
    };
    let at_zero: Value =
        serde_json::from_slice(&cross_zero.request(&scene, false, 3).expect("resume at 0"))
            .expect("json");
    assert_eq!(at_zero["start"], json!(0));
    assert_eq!(at_zero["end"], json!(2));

    let past_zero: Value =
        serde_json::from_slice(&cross_zero.request(&scene, false, 4).expect("resume at 1"))
            .expect("json");
    assert_eq!(past_zero["start"], json!(1));
    assert_eq!(past_zero["end"], json!(2));
}

#[test]
fn parse_completion_enforces_size_strict_json_and_exact_frames() {
    assert_eq!(
        parse_completion(br#"{"frames":10,"blocked":false}"#, 10),
        Ok(false)
    );
    assert_eq!(
        parse_completion(br#"{"frames":1,"blocked":true}"#, 1),
        Ok(true)
    );

    let mut padded = br#"{"frames":10,"blocked":false}"#.to_vec();
    padded.resize(65_536, b' ');
    assert_eq!(parse_completion(&padded, 10), Ok(false));
    padded.push(b' ');
    assert!(parse_completion(&padded, 10).is_err());

    assert!(parse_completion(br#"{"frames":9,"blocked":false}"#, 10).is_err());
    assert!(parse_completion(br#"{"frames":11,"blocked":false}"#, 10).is_err());
    assert!(parse_completion(br#"{"frames":0,"blocked":false}"#, 0).is_err());
    assert!(parse_completion(br#"{"frames":100001,"blocked":false}"#, 100_001).is_err());

    for bad in [
        br#"{"frames":10,"blocked":false,"extra":1}"#.as_slice(),
        br#"{"frames":10}"#.as_slice(),
        br#"{"blocked":false}"#.as_slice(),
        br#"{"frames":10,"frames":10,"blocked":false}"#.as_slice(),
        br#"{"frames":"10","blocked":false}"#.as_slice(),
        br#"{"frames":10.0,"blocked":false}"#.as_slice(),
        br#"{"frames":10,"blocked":0}"#.as_slice(),
        br#"{"frames":10,"blocked":false} trailing"#.as_slice(),
        &[0xff, 0xfe],
    ] {
        assert!(
            parse_completion(bad, 10).is_err(),
            "expected completion error for {:?}",
            String::from_utf8_lossy(bad)
        );
    }
}

fn record_with(mutator: impl FnOnce(&mut RenderRecord)) -> RenderRecord {
    let mut record = sample_record();
    mutator(&mut record);
    record
}

#[test]
fn render_record_key_is_deterministic_and_invalidates_on_every_independent_setting() {
    let base = sample_record();
    let base_key = base.key().expect("baseline key");
    assert_canonical_sha256(&base_key);
    assert_eq!(
        base_key,
        "b74ee753cb2ed7bf47b37937596302f5b5b477a2c1fae7aebc8c271495ad164c"
    );

    let encoded = serde_json::to_vec(&base).expect("serialize record");
    let decoded: RenderRecord = serde_json::from_slice(&encoded).expect("deserialize record");
    assert_eq!(decoded, base);
    assert_eq!(decoded.key().expect("round-trip key"), base_key);

    let mut with_extra: Value = serde_json::from_slice(&encoded).expect("record json");
    with_extra["extra"] = json!(1);
    assert!(serde_json::from_value::<RenderRecord>(with_extra).is_err());

    let distro_version =
        Version::parse("Blender 5.3.1\n\tbuild date: 2026-12-20\n\tbuild hash: unknown\n")
            .expect("distro version");

    let variants: Vec<(&str, RenderRecord)> = vec![
        ("baseline", base),
        (
            "scene_sha256",
            record_with(|r| r.scene_sha256 = "c".repeat(64)),
        ),
        (
            "version.version",
            record_with(|r| r.version.version = "5.3.1".to_owned()),
        ),
        (
            "version.build",
            record_with(|r| r.version.build = "abcdef012345".to_owned()),
        ),
        (
            "version.distro_unknown",
            record_with(|r| r.version = distro_version),
        ),
        (
            "settings.camera",
            record_with(|r| r.settings.camera = "Wide".to_owned()),
        ),
        ("settings.start", record_with(|r| r.settings.start = -24)),
        ("settings.end", record_with(|r| r.settings.end = -15)),
        ("settings.width", record_with(|r| r.settings.width = 1280)),
        ("settings.height", record_with(|r| r.settings.height = 720)),
        (
            "settings.engine=eevee",
            record_with(|r| r.settings.engine = Engine::Eevee),
        ),
        (
            "settings.engine=cycles_gpu",
            record_with(|r| r.settings.engine = Engine::CyclesGpu),
        ),
        ("settings.samples", record_with(|r| r.settings.samples = 32)),
        ("fps_num", record_with(|r| r.fps_num = 30_000)),
        ("fps_den", record_with(|r| r.fps_den = 1_003)),
        ("view", record_with(|r| r.view = "Standard".to_owned())),
        (
            "driver_sha256",
            record_with(|r| r.driver_sha256 = "d".repeat(64)),
        ),
        ("scripts=true", record_with(|r| r.scripts = true)),
        (
            "script_sha256=e",
            record_with(|r| {
                r.scripts = true;
                r.script_sha256 = Some("e".repeat(64));
            }),
        ),
        (
            "script_sha256=f",
            record_with(|r| {
                r.scripts = true;
                r.script_sha256 = Some("f".repeat(64));
            }),
        ),
    ];

    let mut seen = BTreeSet::new();
    for (label, record) in variants {
        let key = record
            .key()
            .unwrap_or_else(|err| panic!("expected valid key for {label}: {err}"));
        assert_canonical_sha256(&key);
        assert!(
            seen.insert(key),
            "cache key collision detected for independent mutation {label}"
        );
    }
}

#[test]
fn render_record_key_rejects_invalid_hashes_scripts_bounds_and_versions() {
    assert!(
        record_with(|r| {
            r.scripts = false;
            r.script_sha256 = Some("e".repeat(64));
        })
        .key()
        .is_err()
    );

    for bad_hash in [
        "A".repeat(64),
        "a".repeat(63),
        "a".repeat(65),
        format!("{}g", "a".repeat(63)),
        String::new(),
    ] {
        assert!(
            record_with(|r| r.scene_sha256.clone_from(&bad_hash))
                .key()
                .is_err()
        );
        assert!(
            record_with(|r| r.driver_sha256.clone_from(&bad_hash))
                .key()
                .is_err()
        );
        assert!(
            record_with(|r| {
                r.scripts = true;
                r.script_sha256 = Some(bad_hash);
            })
            .key()
            .is_err()
        );
    }

    for (ver, build) in [
        ("5.2.2", "7ff2de0bb2c1"),
        ("5.4.0", "7ff2de0bb2c1"),
        ("5.2.6 Alpha", "7ff2de0bb2c1"),
        ("5.2.6", ""),
        ("5.2.6", "unknown"),
        ("5.2.6", "7FF2DE0BB2C1"),
        ("5.2.6", "dead"),
        ("5.2.6", "unknown-sha256:short"),
    ] {
        assert!(
            record_with(|r| {
                r.version = Version {
                    version: ver.to_owned(),
                    build: build.to_owned(),
                };
            })
            .key()
            .is_err()
        );
    }

    for (num, den) in [
        (48, 2),
        (0, 1),
        (24, 0),
        (1, 2),
        (241, 1),
        (1_000_001, 10_000),
    ] {
        assert!(
            record_with(|r| {
                r.fps_num = num;
                r.fps_den = den;
            })
            .key()
            .is_err()
        );
    }

    for bad_record in [
        record_with(|r| r.settings.width = 8_193),
        record_with(|r| {
            r.settings.width = 8_192;
            r.settings.height = 4_097;
        }),
        record_with(|r| r.settings.samples = 4_097),
        record_with(|r| {
            r.settings.start = 1;
            r.settings.end = 100_001;
        }),
        record_with(|r| {
            r.settings.start = 10;
            r.settings.end = 5;
        }),
        record_with(|r| r.settings.camera = "Cam\0".to_owned()),
        record_with(|r| r.view = String::new()),
        record_with(|r| r.view = "Raw".to_owned()),
        record_with(|r| r.view = "unsupported".to_owned()),
        record_with(|r| r.view = "AgX\n".to_owned()),
    ] {
        assert!(bad_record.key().is_err());
    }
}

#[test]
fn positional_array_cannot_stand_in_for_a_completion_object() {
    assert!(parse_completion(b"[10,false]", 10).is_err());
}
