use super::*;
use crate::{append, ingest, test_image::encode_png};
use kinewright_core::{
    AudioMix, AutomationCurve, Clip, CompositeId, CompositeShot, DeliveryEncodeDepth,
    DeliveryProfile, Effect, EffectId, Export, ExportCancellation, Keyframe, KeyframeInterpolation,
    MediaSourceOrigin, Operation, ParamValue, ParentLink, ParentOffset, ShapeKind, SolidColor,
    Title, Track, TrackId, apply_batch,
};
use kinewright_media::{FfmpegMediaEngine, GpuContext};
use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    time::{Duration, Instant},
};

const W: u32 = 160;
const H: u32 = 90;
const FIRST: i64 = 10;

fn target_png(size: u32) -> Vec<u8> {
    encode_png(size, size, |x, y| {
        let half = size / 2;
        match (x < half, y < half) {
            (true, true) => [230, 50, 40, 255],
            (false, true) => [40, 210, 90, 255],
            (true, false) => [40, 90, 235, 255],
            (false, false) => [240, 220, 40, 255],
        }
    })
}

fn swapped_target_png(size: u32) -> Vec<u8> {
    encode_png(size, size, |x, y| {
        let half = size / 2;
        match (x < half, y < half) {
            (true, true) => [40, 90, 235, 255],
            (false, true) => [240, 220, 40, 255],
            (true, false) => [230, 50, 40, 255],
            (false, false) => [40, 210, 90, 255],
        }
    })
}

fn effect(id: u64, name: &str, values: &[(&str, i64)]) -> Effect {
    Effect {
        id: EffectId(id),
        name: name.into(),
        parameters: values
            .iter()
            .map(|&(name, value)| (name.into(), ParamValue::Integer(value)))
            .collect(),
        keyframes: BTreeMap::new(),
        enabled: true,
        enabled_curve: None,
    }
}

fn linear_curve(points: &[(i64, i64)]) -> AutomationCurve {
    AutomationCurve {
        motion: None,
        keyframes: points
            .iter()
            .map(|&(at, value)| Keyframe {
                at: TimeCode(at),
                value,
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
            .map(|&(at, value)| Keyframe {
                at: TimeCode(at),
                value,
                interpolation: KeyframeInterpolation::Hold,
                tangent_in: 0,
                tangent_out: 0,
            })
            .collect(),
    }
}

struct Studio {
    media: Arc<SessionMedia>,
    folder: tempfile::TempDir,
    _cache: tempfile::TempDir,
}

impl Studio {
    fn open() -> Self {
        let gpu = GpuContext::headless(true).unwrap();
        assert_eq!(gpu.device.adapter_info().device_type, wgpu::DeviceType::Cpu);
        let cache = tempfile::tempdir().unwrap();
        let engine =
            FfmpegMediaEngine::new_with_gpu_and_data_dir(gpu, cache.path().into()).unwrap();
        let grant = MediaSourceOrigin::new_project().legacy_media().unwrap();
        Self {
            media: Arc::new(engine).legacy_media(grant, Arc::new(ingest::project())),
            folder: tempfile::tempdir().unwrap(),
            _cache: cache,
        }
    }

    fn moving_composite(
        &self,
        frames: i64,
        x_curve: AutomationCurve,
        y_curve: AutomationCurve,
        lead: i64,
        extra_target: Option<Clip>,
    ) -> (Document, ClipId) {
        let png_path = self.folder.path().join("target.png");
        if !png_path.exists() {
            fs::write(&png_path, target_png(32)).unwrap();
        }
        let mut document = ingest::project();
        document.resolution = (W, H);
        let ops = ingest::plan(&document, &[png_path], self.media.as_ref(), &()).unwrap();
        apply_batch(&mut document, &ops).unwrap();
        let asset_id = document.media_pool[0].id;
        let mut transform = effect(
            10,
            "transform",
            &[
                ("scale_x_percent", 20),
                ("scale_y_percent", 36),
                ("scale_fine_hundredths", 10_000),
            ],
        );
        transform.keyframes.insert("x_percent".into(), x_curve);
        transform.keyframes.insert("y_percent".into(), y_curve);
        let mut target = Clip::showing(
            ClipId(100),
            ClipContent::Freeze(kinewright_core::FreezeFrame {
                source_frame: TimeCode::ZERO,
            }),
            TimeCode::ZERO..TimeCode(frames),
            TimeCode::ZERO,
        );
        target.asset = asset_id;
        target.effects.push(transform);
        let bg = Clip::showing(
            ClipId(99),
            ClipContent::Solid(SolidColor {
                r: 18,
                g: 22,
                b: 28,
            }),
            TimeCode::ZERO..TimeCode(frames),
            TimeCode::ZERO,
        );
        let mut tracks = vec![
            Track {
                id: TrackId(10),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![bg],
            },
            Track {
                id: TrackId(11),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![target],
            },
        ];
        if let Some(extra) = extra_target {
            tracks.push(Track {
                id: TrackId(12),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![extra],
            });
        }
        let shot = CompositeShot {
            id: CompositeId(1),
            name: "Moving".into(),
            tracks,
            markers: Vec::new(),
            audio_mix: AudioMix::default(),
            fps: document.fps,
            resolution: (W, H),
            duration: TimeCode(frames),
            template_fields: Default::default(),
        };
        document.composites.push(shot);
        let clip_id = ClipId(200);
        document.tracks[0].clips.push(Clip::showing(
            clip_id,
            ClipContent::Composite(CompositeId(1)),
            TimeCode::ZERO..TimeCode(frames),
            TimeCode(lead),
        ));
        document.duration = TimeCode(lead + frames);
        document.validate().unwrap();
        (document, clip_id)
    }

    fn export_media_clip(
        &self,
        source_doc: &Document,
        lead: i64,
        name: &str,
    ) -> (Document, ClipId) {
        let path = self.folder.path().join(name);
        let settings = DeliveryProfile::SourceMaster.export_settings(
            source_doc,
            DeliveryEncodeDepth::Eight,
            ExportCancellation::default(),
        );
        let (tx, _rx) = crossbeam_channel::unbounded();
        self.media
            .export_document(Arc::new(source_doc.clone()), &path, settings, tx)
            .unwrap();
        self.import_media_clip(&path, lead)
    }

    fn import_media_clip(&self, path: &Path, lead: i64) -> (Document, ClipId) {
        let mut document = ingest::project();
        document.resolution = (W, H);
        if lead > 0 {
            let op = Operation::AddSolidClip {
                track: TrackId(1),
                timeline_start: TimeCode::ZERO,
                duration: TimeCode(lead),
                color: SolidColor { r: 0, g: 0, b: 0 },
            };
            apply_batch(&mut document, &[op]).unwrap();
        }
        let ops = ingest::plan(&document, &[path.to_path_buf()], self.media.as_ref(), &()).unwrap();
        apply_batch(&mut document, &ops).unwrap();
        let (ops, clip) = append::plan(&document, document.media_pool[0].id).unwrap();
        apply_batch(&mut document, &ops).unwrap();
        document.validate().unwrap();
        (document, clip)
    }

    fn run(&self, document: &Document, clip: ClipId, at: i64, values: [i64; 7]) -> Tracked {
        let job = MaskTrack::begin(
            self.media.clone(),
            Arc::new(document.clone()),
            clip,
            TimeCode(at),
            values,
            TrackMode::Position,
            false,
        )?;
        let start = Instant::now();
        let mut last_progress = 0;
        while !job.finished() {
            let p = job.progress();
            assert!(
                p <= 100 && p >= last_progress,
                "progress regressed: {last_progress} -> {p}"
            );
            last_progress = p;
            assert!(start.elapsed() < Duration::from_secs(60));
            thread::sleep(Duration::from_millis(1));
        }
        assert!(job.progress() <= 100);
        let done_progress = job.progress();
        let result = job.finish()?.expect("un-cancelled track must return Some");
        assert_eq!(done_progress, 100);
        Ok(result)
    }
}

fn clip_mut(document: &mut Document, id: ClipId) -> &mut Clip {
    document
        .tracks
        .iter_mut()
        .flat_map(|track| &mut track.clips)
        .find(|clip| clip.id == id)
        .unwrap()
}

fn synthetic_patch(width: u32, height: u32, cx: f64, cy: f64) -> RgbaImage {
    let mut pixels = vec![0_u8; (width * height * 4) as usize];
    for y in 0..height {
        for x in 0..width {
            let dx = f64::from(x) - cx;
            let dy = f64::from(y) - cy;
            let (r, g, b) = if dx.abs() <= 12.0 && dy.abs() <= 12.0 {
                match (dx < 0.0, dy < 0.0) {
                    (true, true) => (220, 40, 35),
                    (false, true) => (40, 210, 70),
                    (true, false) => (40, 80, 230),
                    (false, false) => (240, 220, 40),
                }
            } else {
                (20, 24, 28)
            };
            let i = ((y * width + x) * 4) as usize;
            pixels[i..i + 4].copy_from_slice(&[r, g, b, 255]);
        }
    }
    RgbaImage {
        width,
        height,
        pixels,
    }
}

#[test]
fn tracks_real_forward_translation_on_media_clip_from_playhead_to_clip_end() {
    let studio = Studio::open();
    let frames = 14;
    let x_curve = linear_curve(&[(0, -20), (frames - 1, 20)]);
    let y_curve = linear_curve(&[(0, -10), (frames - 1, 10)]);
    let (source, _) = studio.moving_composite(frames, x_curve, y_curve, 0, None);
    let (document, clip) = studio.export_media_clip(&source, FIRST, "moving.mp4");
    let start_frame = FIRST + 2;
    let end_frame = FIRST + frames;
    let expected_xy = |local: i64| -> [i64; 2] {
        let t = local as f64 / (frames - 1) as f64;
        let x = 50.0 + (-20.0 + 40.0 * t);
        let y = 50.0 + (-10.0 + 20.0 * t);
        [x.round() as i64, y.round() as i64]
    };
    let seed = expected_xy(2);
    let values = [1, seed[0], seed[1], 24, 40, 0, 0];
    let result = studio.run(&document, clip, start_frame, values).unwrap();
    assert_eq!(result.len(), (end_frame - start_frame) as usize);
    assert_eq!(
        result[0],
        (TimeCode(start_frame), kinewright_core::MASK_MOTION_IDENTITY)
    );
    assert!(result.iter().any(|(_, motion)| motion[0] % 10_000 != 0));
    for (index, (at, xy)) in result.iter().enumerate() {
        let local = 2 + index as i64;
        assert_eq!(*at, TimeCode(FIRST + local));
        assert_eq!(xy[2..], kinewright_core::MASK_MOTION_IDENTITY[2..]);
        let xy = [0, 1].map(|i| seed[i] + (xy[i] as f64 / 10_000.).round() as i64);
        let want = expected_xy(local);
        assert!(
            xy[0].abs_diff(want[0]) <= 2 && xy[1].abs_diff(want[1]) <= 2,
            "frame {local}: got {xy:?}, expected {want:?}"
        );
    }
    assert!(result.last().unwrap().1[0] > result[0].1[0] + 100_000);
    assert!(result.last().unwrap().1[1] > result[0].1[1] + 50_000);

    let ellipse_feathered = [2, seed[0], seed[1], 26, 44, 50, 1];
    let ellipse = studio
        .run(&document, clip, start_frame, ellipse_feathered)
        .unwrap();
    assert_eq!(ellipse.len(), result.len());
    assert!(ellipse.last().unwrap().1[0] > ellipse[0].1[0] + 100_000);
    assert!(ellipse.last().unwrap().1[1] > ellipse[0].1[1] + 50_000);
}

#[test]
fn isolates_selected_clip_before_transforms_masks_opacity_and_parent() {
    let studio = Studio::open();
    let frames = 10;
    let x_curve = linear_curve(&[(0, -15), (frames - 1, 15)]);
    let y_curve = linear_curve(&[(0, 8), (frames - 1, -8)]);
    let (clean, clean_clip) = studio.moving_composite(frames, x_curve, y_curve, FIRST, None);
    let values = [1, 35, 58, 24, 40, 0, 0];
    let expected = studio.run(&clean, clean_clip, FIRST, values).unwrap();

    let mut obscured = clean.clone();
    let cover_id = ClipId(500);
    let cover = Clip::showing(
        cover_id,
        ClipContent::Solid(SolidColor {
            r: 200,
            g: 200,
            b: 200,
        }),
        TimeCode::ZERO..TimeCode(frames),
        TimeCode(FIRST),
    );
    obscured.tracks[1].clips.push(cover);
    let target = clip_mut(&mut obscured, clean_clip);
    target.enabled = false;
    target.parent = Some(Box::new(ParentLink {
        clip: Some(cover_id),
        offset: ParentOffset {
            turn: [500_000_000, 0, 0, 500_000_000],
            shift: [250_000_000, -250_000_000],
        },
    }));
    target.effects.extend([
        effect(
            1,
            "transform",
            &[
                ("scale_percent", 50),
                ("x_percent", 35),
                ("y_percent", -25),
                ("rotation_centidegrees", 2500),
            ],
        ),
        effect(2, "opacity", &[("percent", 0)]),
        effect(
            3,
            "mask",
            &[
                ("shape_token", 1),
                ("width_percent", 1),
                ("height_percent", 1),
            ],
        ),
        effect(
            4,
            "chroma_key",
            &[("key_red", 230), ("key_green", 50), ("key_blue", 40)],
        ),
    ]);
    obscured.validate().unwrap();

    let actual = studio.run(&obscured, clean_clip, FIRST, values).unwrap();
    assert_eq!(actual, expected);
}

#[test]
fn rejects_occlusion_jump_exit_and_color_swap_loss() {
    let studio = Studio::open();
    let frames = 8;

    let mut occluded = Clip::showing(
        ClipId(101),
        ClipContent::Solid(SolidColor {
            r: 18,
            g: 22,
            b: 28,
        }),
        TimeCode::ZERO..TimeCode(frames),
        TimeCode::ZERO,
    );
    occluded.enabled_curve = Some(Box::new(hold_curve(&[(0, 0), (4, 1)])));
    let (doc, clip) = studio.moving_composite(
        frames,
        linear_curve(&[(0, 0), (frames - 1, 10)]),
        linear_curve(&[(0, 0), (frames - 1, 0)]),
        FIRST,
        Some(occluded),
    );
    assert_eq!(
        studio.run(&doc, clip, FIRST, [1, 50, 50, 24, 40, 0, 0]),
        Err("Lost track of the mask region".into())
    );

    let (jump_doc, jump_clip) = studio.moving_composite(
        frames,
        hold_curve(&[(0, -25), (4, 25)]),
        hold_curve(&[(0, 0)]),
        FIRST,
        None,
    );
    assert_eq!(
        studio.run(&jump_doc, jump_clip, FIRST, [1, 25, 50, 24, 40, 0, 0]),
        Err("Lost track of the mask region".into())
    );

    let (exit_doc, exit_clip) = studio.moving_composite(
        frames,
        linear_curve(&[(0, 35), (frames - 1, 65)]),
        linear_curve(&[(0, 0), (frames - 1, 0)]),
        FIRST,
        None,
    );
    assert_eq!(
        studio.run(&exit_doc, exit_clip, FIRST, [1, 85, 50, 24, 40, 0, 0]),
        Err("Lost track of the mask region".into())
    );

    let swapped_path = studio.folder.path().join("swapped.png");
    fs::write(&swapped_path, swapped_target_png(32)).unwrap();
    let (mut swap_doc, swap_clip) = studio.moving_composite(
        frames,
        hold_curve(&[(0, 0)]),
        hold_curve(&[(0, 0)]),
        FIRST,
        None,
    );
    let ops = ingest::plan(&swap_doc, &[swapped_path], studio.media.as_ref(), &()).unwrap();
    apply_batch(&mut swap_doc, &ops).unwrap();
    let swapped_asset = swap_doc.media_pool.last().unwrap().id;
    let mut swapped = Clip::showing(
        ClipId(102),
        ClipContent::Freeze(kinewright_core::FreezeFrame {
            source_frame: TimeCode::ZERO,
        }),
        TimeCode::ZERO..TimeCode(frames),
        TimeCode::ZERO,
    );
    swapped.asset = swapped_asset;
    swapped.enabled_curve = Some(Box::new(hold_curve(&[(0, 0), (3, 1)])));
    swapped.effects.push(effect(
        12,
        "transform",
        &[
            ("scale_x_percent", 20),
            ("scale_y_percent", 36),
            ("scale_fine_hundredths", 10_000),
        ],
    ));
    swap_doc.composites[0].tracks.push(Track {
        id: TrackId(12),
        kind: TrackKind::Video,
        name: None,
        sync_lock: true,
        clips: vec![swapped],
    });
    swap_doc.validate().unwrap();
    assert_eq!(
        studio.run(&swap_doc, swap_clip, FIRST, [1, 50, 50, 24, 40, 0, 0]),
        Err("Lost track of the mask region".into())
    );
}

#[test]
fn rejects_flat_regions_and_unsupported_inputs() {
    let studio = Studio::open();
    let frames = 6;
    let (mut doc, clip) = studio.moving_composite(
        frames,
        hold_curve(&[(0, 0)]),
        hold_curve(&[(0, 0)]),
        FIRST,
        None,
    );
    assert_eq!(
        studio.run(&doc, clip, FIRST, [1, 15, 15, 16, 20, 0, 0]),
        Err("Mask region has too little detail to track".into())
    );

    let end = FIRST + frames;
    for bad_values in [
        [0, 50, 50, 20, 20, 0, 0],
        [3, 50, 50, 20, 20, 0, 0],
        [-1, 50, 50, 20, 20, 0, 0],
        [1, -1, 50, 20, 20, 0, 0],
        [1, 101, 50, 20, 20, 0, 0],
        [1, 50, -1, 20, 20, 0, 0],
        [1, 50, 101, 20, 20, 0, 0],
        [1, 50, 50, 0, 20, 0, 0],
        [1, 50, 50, 76, 20, 0, 0],
        [1, 50, 50, 20, 0, 0, 0],
        [1, 50, 50, 20, 76, 0, 0],
        [1, 50, 50, 20, 20, -1, 0],
        [1, 50, 50, 20, 20, 101, 0],
        [1, 50, 50, 20, 20, 0, -1],
        [1, 50, 50, 20, 20, 0, 2],
    ] {
        assert!(
            MaskTrack::begin(
                studio.media.clone(),
                Arc::new(doc.clone()),
                clip,
                TimeCode(FIRST),
                bad_values,
                TrackMode::Position,
                false,
            )
            .is_err(),
            "expected refusal for {bad_values:?}"
        );
    }

    let valid = [1, 50, 50, 24, 40, 0, 0];
    let shot = doc.clip(clip).unwrap();
    assert!(check_clip(&doc, shot, TimeCode(FIRST), true).is_err());
    assert_eq!(
        check_clip(&doc, shot, TimeCode(end - 1), true),
        Ok(TimeCode(FIRST))
    );
    for bad_at in [i64::MIN, FIRST - 1, end - 1, end, i64::MAX] {
        assert!(
            MaskTrack::begin(
                studio.media.clone(),
                Arc::new(doc.clone()),
                clip,
                TimeCode(bad_at),
                valid,
                TrackMode::Position,
                false,
            )
            .is_err(),
            "expected refusal for frame {bad_at}"
        );
    }

    assert!(
        MaskTrack::begin(
            studio.media.clone(),
            Arc::new(doc.clone()),
            ClipId(9999),
            TimeCode(FIRST),
            valid,
            TrackMode::Position,
            false,
        )
        .is_err()
    );

    let mut empty_res = doc.clone();
    empty_res.resolution = (0, 0);
    assert!(
        MaskTrack::begin(
            studio.media.clone(),
            Arc::new(empty_res),
            clip,
            TimeCode(FIRST),
            valid,
            TrackMode::Position,
            false,
        )
        .is_err()
    );

    let extras = [
        (ClipId(601), ClipContent::Adjustment, vec![]),
        (
            ClipId(602),
            ClipContent::Solid(SolidColor {
                r: 80,
                g: 80,
                b: 80,
            }),
            vec![],
        ),
        (
            ClipId(603),
            ClipContent::Freeze(kinewright_core::FreezeFrame {
                source_frame: TimeCode::ZERO,
            }),
            vec![],
        ),
        (ClipId(604), ClipContent::Title(Title::default()), vec![]),
        (
            ClipId(605),
            ClipContent::Shape(ShapeKind::Ellipse),
            vec![effect(60, "shape", &[])],
        ),
    ];
    for (id, content, effects) in extras {
        let mut extra = Clip::showing(
            id,
            content,
            TimeCode::ZERO..TimeCode(frames),
            TimeCode(FIRST),
        );
        extra.effects = effects;
        doc.tracks[1].clips.push(extra);
        assert!(
            MaskTrack::begin(
                studio.media.clone(),
                Arc::new(doc.clone()),
                id,
                TimeCode(FIRST),
                valid,
                TrackMode::Position,
                false,
            )
            .is_err(),
            "expected refusal for clip {id:?}"
        );
    }
}

#[test]
fn cancels_responsively_before_during_and_after_tracking() {
    let studio = Studio::open();
    let frames = 600;
    let (doc, clip) = studio.moving_composite(
        frames,
        linear_curve(&[(0, -20), (frames - 1, 20)]),
        linear_curve(&[(0, 0), (frames - 1, 0)]),
        FIRST,
        None,
    );
    let values = [1, 30, 50, 24, 40, 0, 0];

    let job = MaskTrack::begin(
        studio.media.clone(),
        Arc::new(doc.clone()),
        clip,
        TimeCode(FIRST),
        values,
        TrackMode::Position,
        false,
    )
    .unwrap();
    let start = Instant::now();
    job.cancel();
    assert_eq!(job.finish(), Ok(None));
    assert!(start.elapsed() < Duration::from_secs(5));

    let job = MaskTrack::begin(
        studio.media.clone(),
        Arc::new(doc.clone()),
        clip,
        TimeCode(FIRST),
        values,
        TrackMode::Position,
        false,
    )
    .unwrap();
    let wait_start = Instant::now();
    while job.progress() == 0 && !job.finished() {
        assert!(wait_start.elapsed() < Duration::from_secs(30));
        thread::sleep(Duration::from_millis(1));
    }
    let cancel_start = Instant::now();
    job.cancel();
    assert_eq!(job.finish(), Ok(None));
    assert!(cancel_start.elapsed() < Duration::from_secs(5));

    let (short_doc, short_clip) =
        studio.moving_composite(4, hold_curve(&[(0, 0)]), hold_curve(&[(0, 0)]), FIRST, None);
    let job = MaskTrack::begin(
        studio.media.clone(),
        Arc::new(short_doc),
        short_clip,
        TimeCode(FIRST),
        [1, 50, 50, 24, 40, 0, 0],
        TrackMode::Position,
        false,
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !job.finished() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(1));
    }
    job.cancel();
    assert_eq!(job.finish(), Ok(None));
}

#[test]
fn subpixel_tracker_accumulates_motion_without_rounding_stall_or_drift() {
    let mask = MaskShape {
        outline: Outline::Box,
        center_percent: [30, 30],
        size_percent: [24, 34],
        feather: 0.0,
    };
    let size = [160, 90];
    let start = percent_to_center(mask.center_percent, size);
    let first = synthetic_patch(size[0], size[1], start[0], start[1]);
    let mut tracker = Tracker::new(&first, start, &probes(size, &mask)).unwrap();
    let cancel = AgentCancel::default();
    for step in 1..=15 {
        let expected = [
            start[0] + 1.3 * f64::from(step),
            start[1] + 0.7 * f64::from(step),
        ];
        let frame = synthetic_patch(size[0], size[1], expected[0], expected[1]);
        let got = tracker.step(&frame, &cancel).unwrap();
        assert!(
            (got[0] - expected[0]).abs() < 1.0 && (got[1] - expected[1]).abs() < 1.0,
            "step {step}: got {got:?}, expected {expected:?}"
        );
    }
}

#[test]
fn tracking_uses_only_the_drawn_lobe_of_an_offset_path() {
    let outline = Outline::Path(vec![[0.5, -1.0], [1.5, -1.0], [1.5, 1.0], [0.5, 1.0]]);
    let mask = MaskShape {
        outline,
        center_percent: [50, 50],
        size_percent: [50, 50],
        feather: 0.0,
    };
    let grid = probes([160, 90], &mask);
    assert!(grid.iter().all(|p| p.dx >= 20.0 && p.dx <= 60.0));
    assert!(grid.iter().any(|p| p.dx > 45.0));
    let centered = synthetic_patch(160, 90, 80.0, 45.0);
    assert!(extract_template(&centered, [79.5, 44.5], &grid).is_err());
    let offset = MaskShape {
        outline: Outline::Path(vec![[3.2, 3.2], [3.8, 3.2], [3.8, 3.8], [3.2, 3.8]]),
        size_percent: [20, 20],
        ..mask
    };
    let lobe = probes([160, 90], &offset);
    assert!(lobe.len() >= MIN_TEMPLATE_SAMPLES);
    assert!(
        lobe.iter()
            .all(|p| (51.2..=60.8).contains(&p.dx) && (28.8..=34.2).contains(&p.dy))
    );
}

#[test]
fn a_crossing_object_cannot_replace_the_tracking_reference() {
    fn frame(left: i32) -> RgbaImage {
        let mut pixels = Vec::new();
        for y in 0..90 {
            for x in 0..160 {
                let rgb = if (30..60).contains(&y) && (left..left + 32).contains(&x) {
                    if ((x - left) / 3 + y / 4) % 2 == 0 {
                        [248, 223, 16]
                    } else {
                        [8, 39, 231]
                    }
                } else if (66..94).contains(&x) && (31..59).contains(&y) {
                    if (x / 5 + y / 4) % 2 == 0 {
                        [215, 62, 75]
                    } else {
                        [42, 183, 128]
                    }
                } else {
                    [29, 20, 20]
                };
                pixels.extend(rgb);
                pixels.push(255);
            }
        }
        RgbaImage {
            width: 160,
            height: 90,
            pixels,
        }
    }
    let mask = MaskShape {
        outline: Outline::Box,
        center_percent: [50, 50],
        size_percent: [18, 31],
        feather: 0.0,
    };
    let mut tracker = Tracker::new(
        &frame(32),
        percent_to_center(mask.center_percent, [W, H]),
        &probes([W, H], &mask),
    )
    .unwrap();
    let cancel = AgentCancel::default();
    let result = (33..=96).try_for_each(|left| tracker.step(&frame(left), &cancel).map(|_| ()));
    assert_eq!(result, Err("Lost track of the mask region".into()));
}

#[test]
fn restarting_on_a_turned_plane_composes_in_picture_space() {
    let shape = MaskShape {
        outline: Outline::Box,
        center_percent: [50, 50],
        size_percent: [40, 40],
        feather: 0.0,
    };
    let seed = [20_000, -30_000, 0, -31_250, 125_000, 0, 12_500, -6_250];
    let anchor = Anchor::new([200, 100], &shape, seed).unwrap();
    assert_eq!(anchor.center, [103.5, 46.5]);
    let delta = [1.25, -0.5, 0.0, -1.2, 1.2, 0.0, 0.001, 0.002];
    assert_eq!(
        anchor.compose(delta).unwrap(),
        [26_250, -35_000, -75_000, 0, 0, -75_000, 37_500, -12_500]
    );
    let mut pole = delta;
    pole[7] = 0.03;
    assert!(anchor.compose(pole).is_err());
}

#[test]
fn position_restarts_on_visible_detail_even_when_the_center_is_outside() {
    let mask = MaskShape {
        outline: Outline::Box,
        center_percent: [0, 50],
        size_percent: [25, 40],
        feather: 0.0,
    };
    let mut motion = kinewright_core::MASK_MOTION_IDENTITY;
    motion[0] = -25_000;
    let start = Anchor::new([W, H], &mask, motion).unwrap();
    let image = |x| synthetic_patch(W, H, x, start.center[1]);
    let mut tracker = Tracker::new(&image(-4.5), start.center, &start.probes(&mask)).unwrap();
    for x in [-4.5, -2.5, 0.5, 2.5] {
        let found = tracker.step(&image(x), &AgentCancel::default()).unwrap();
        assert!((found[0] - x).abs() < 0.5, "{x} {found:?}");
    }
}
