//! What checking graphics inside shots adds to the review of a cut.
use std::time::Instant;

use super::*;
use crate::GpuContext;

const RASTER: (u32, u32) = (1920, 1080);
const MINUTE: i64 = 60 * 24;

/// A picture for a whole minute with something different on every frame.
fn footage(path: &Path) -> (MediaAsset, CertifiedSource) {
    let mut moving = solid_clip(2, MINUTE, BAR);
    let mut travel = effect(1, "transform", &[("scale_percent", 40)]);
    travel.keyframes.insert(
        "x_percent".into(),
        AutomationCurve {
            motion: None,
            keyframes: [(0, -30), (MINUTE - 1, 30)]
                .map(|(at, value)| Keyframe {
                    at: TimeCode(at),
                    value,
                    interpolation: KeyframeInterpolation::Linear,
                    tangent_in: 0,
                    tangent_out: 0,
                })
                .to_vec(),
        },
    );
    moving.effects.push(travel);
    let document = document_with_raster(
        RASTER,
        tracks(1, vec![solid_clip(1, MINUTE, PLATE), moving]),
        Vec::new(),
        MINUTE,
    );
    let _ = encode_doc(&document, BTreeMap::new(), path);
    let (asset, source) = certify_video_asset(path, AssetId(7));
    (asset, source)
}

/// A minute of footage with a four second lower third at four places.
fn minute(asset: &MediaAsset, graphics: usize) -> Document {
    const LENGTH: i64 = 4 * 24;
    let mut shown = solid_clip(1, MINUTE, PLATE);
    shown.content = ClipContent::Media;
    shown.asset = asset.id;
    let uses = (0..).zip([5, 20, 35, 50]).take(graphics);
    let uses = uses.map(|(use_of_it, second)| showing(10 + use_of_it, 1, second * 24, LENGTH));
    let mut document = document_with_raster(
        RASTER,
        tracks(1, std::iter::once(shown).chain(uses).collect()),
        vec![asset.clone()],
        MINUTE,
    );
    if graphics > 0 {
        let mut bar = solid_clip(21, LENGTH, BAR);
        bar.effects.push(effect(1, "crop", &[("top_percent", 45)]));
        let mut name = name_title(22, "Jane Doe");
        name.source_range.end = TimeCode(LENGTH);
        let mut lower_third = shot(1, "Lower third", LENGTH, vec![bar, name]);
        lower_third.resolution = RASTER;
        document.composites = vec![lower_third];
    }
    document.validate().expect("a valid minute");
    document
}

/// Measured by hand. `REVIEW_SHOTS_HARDWARE=1` uses the machine's own GPU for
/// the comparison; the export is always made with the software one.
#[test]
#[ignore = "manual measurement of the added review time"]
fn a_minute_with_four_graphics_in_shots() {
    let gpu = if std::env::var("REVIEW_SHOTS_HARDWARE").is_ok() {
        GpuContext::headless(false).expect("a hardware adapter")
    } else {
        fallback_gpu().context()
    };
    let dir = TempDirectory::new("review-shots-cost");
    let plain = dir.path("footage.mp4");
    let (asset, source) = footage(&plain);
    for graphics in [0, 4] {
        let document = minute(&asset, graphics);
        let sources = || BTreeMap::from([(asset.id, source.clone())]);
        let started = Instant::now();
        // Without graphics the footage stands in for its own export.
        let (file, timing) = if graphics == 0 {
            let open = || File::open(&plain).unwrap();
            let timing = inspect_review_output(open(), &ExportCancellation::default());
            (open(), timing.unwrap())
        } else {
            encode_doc(&document, sources(), &dir.path("cut.mp4"))
        };
        let export = started.elapsed();
        let started = Instant::now();
        let expectations = expected(&document, &BTreeMap::new());
        let derived = started.elapsed();
        let inputs = admit_inputs(&document, sources());
        let started = Instant::now();
        let report = verify_review_overlays(
            file,
            &timing,
            &expectations,
            &inputs,
            gpu.clone(),
            &OverlayVerificationConfig::default(),
            &ExportCancellation::default(),
        )
        .expect("the check runs");
        println!(
            "REVIEW_SHOTS_COST graphics={graphics} software_export={export:?} \
             expectations={derived:?} check={:?} frames={} row={:?}",
            started.elapsed(),
            report.checked_frames,
            report.row_result
        );
        assert_eq!(report.row_result, ReviewRowResult::Pass, "{report:#?}");
    }
}
