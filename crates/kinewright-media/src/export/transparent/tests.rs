//! What the files hold, compared with the renderer's own picture of the same
//! clip over a background, and what is left behind when an export stops.
use std::{collections::BTreeSet, fs, process::Command, sync::Arc};

use kinewright_core::{
    AutomationCurve, BlendMode, Clip, ClipContent, ClipId, Document, Export as _, Keyframe,
    KeyframeInterpolation, MatteChannel, TitlePosition, TrackId, TrackMatte, isolate_clip,
};

use super::*;
use crate::{
    LutLibrary,
    color_pipeline::decode_srgb,
    gpu_test_support::fixture_gpu_or_skip,
    mo2_fixtures::{
        BLUE, GREY, ORANGE, adjustment, clip, document, effect, opacity, solid, title_clip,
        with_transition, working as linear,
    },
    mo3_fixtures::{grouped, shot_clip, working},
    test_support::{TempDirectory, ffprobe_executable},
};

/// In linear light: two storage steps of the half-float working frame at the
/// value compared, and never less than one step of a nearly solid alpha, which
/// lets that much of a bright background through.
fn tolerance(value: f32) -> f32 {
    (value.abs() / 512.0).max(1.0 / 1024.0)
}
const BACKGROUNDS: [[u8; 3]; 2] = [[0; 3], [0xF0, 0x10, 0x30]];

type Exported = Result<TransparentExportReport, MediaError>;
type Drawn = Result<Option<LinearRgbaImage>, MediaError>;

fn export(document: &Document, clip: u64, folder: &Path, library: LutLibrary) -> Exported {
    let isolated = isolate_clip(document, ClipId(clip)).expect("the clip is exported alone");
    export_transparent(
        &isolated,
        folder,
        &ExportCancellation::default(),
        &crossbeam_channel::unbounded().0,
        fixture_gpu_or_skip().expect("a GPU"),
        LegacyRenderContext::fixture(Arc::new(library)),
    )
}

fn read(path: &Path) -> image::ImageBuffer<image::Rgba<u16>, Vec<u16>> {
    let image = image::open(path).expect("the file decodes");
    assert_eq!(image.color(), image::ColorType::Rgba16);
    image.into_rgba16()
}

/// A file over a flat colour, in linear light, as another program would do it.
fn over(path: &Path, background: [f32; 3]) -> Vec<[f32; 3]> {
    let unit = |code: u16| f32::from(code) / f32::from(u16::MAX);
    read(path)
        .pixels()
        .map(|image::Rgba([r, g, b, a])| {
            let (color, alpha) = ([*r, *g, *b].map(|code| decode_srgb(unit(code))), unit(*a));
            std::array::from_fn(|c| color[c] * alpha + background[c] * (1.0 - alpha))
        })
        .collect()
}

fn ellipse(id: u64, rgb: [u8; 3], blend_mode: BlendMode) -> Clip {
    let mask = [
        ("shape_token", 2),
        ("width_percent", 60),
        ("height_percent", 80),
        ("feather_percent", 20),
    ];
    solid(id, rgb, blend_mode, vec![effect(1, "mask", &mask)])
}

fn shaped(mut clip: Clip, track: u64, channel: MatteChannel, invert: bool) -> Clip {
    clip.track_matte = Some(TrackMatte {
        track: TrackId(track),
        channel,
        invert,
    });
    clip
}

fn clip_mut(document: &mut Document, id: u64) -> &mut Clip {
    (document.tracks.iter_mut())
        .flat_map(|track| &mut track.clips)
        .find(|clip| clip.id == ClipId(id))
        .expect("the clip is on the timeline")
}

/// Export `clip` of a project whose clip 1 is the background, and compare each
/// file over each background with the renderer's own frame of the project.
fn compare(label: &str, project: &Document, clip: u64, frames: &[i64], library: &Arc<LutLibrary>) {
    let mut renderer = FrameRenderer::legacy_fixture(fixture_gpu_or_skip().expect("a GPU"));
    renderer.set_lut_library(library.clone());
    let directory = TempDirectory::new("transparent-compare");
    let folder = directory.path("card");
    let report = export(project, clip, &folder, (**library).clone()).expect("the export runs");
    let start = isolate_clip(project, ClipId(clip)).unwrap().range.start.0;
    for rgb in BACKGROUNDS {
        let mut project = project.clone();
        let [r, g, b] = rgb;
        let color = kinewright_core::SolidColor { r, g, b };
        clip_mut(&mut project, 1).content = ClipContent::Solid(color);
        for at in frames {
            let file = folder.join(format!("card_{:05}.png", at - start + 1));
            let expected = working(&mut renderer, &project, *at);
            let expected = expected.pixels.as_chunks::<4>().0;
            let actual = over(&file, linear(rgb));
            assert_eq!(actual.len(), expected.len());
            let (mut worst, mut share) = (0.0_f32, 0.0_f32);
            for (a, e) in (actual.iter().zip(expected)).flat_map(|(a, e)| a.iter().zip(e)) {
                worst = worst.max((a - e).abs());
                share = share.max((a - e).abs() / tolerance(*e));
            }
            println!("TRANSPARENT {label};over={rgb:?};at={at};worst={worst:e};share={share}");
            assert!(
                share <= 1.0,
                "{label} over {rgb:?} at {at}: {worst}, {report:?}"
            );
        }
    }
}

#[test]
fn files_over_a_background_match_the_renderers_own_picture() {
    if fixture_gpu_or_skip().is_none() {
        return;
    }
    let plate = || solid(1, GREY, BlendMode::Normal, vec![]);
    let tilted = effect(3, "transform", &[("scale_percent", 70), ("x_percent", 12)]);
    let single = [
        ("title", title_clip(2, TitlePosition::Center, vec![])),
        ("feather", ellipse(2, ORANGE, BlendMode::Normal)),
        (
            "half",
            solid(2, ORANGE, BlendMode::Normal, vec![opacity(1, 50)]),
        ),
        (
            "crossfade",
            with_transition(
                title_clip(2, TitlePosition::LowerThird, vec![]),
                "crossfade",
                7,
            ),
        ),
        (
            "wipe",
            with_transition(ellipse(2, BLUE, BlendMode::Normal), "wipe_left", 7),
        ),
        (
            "moved",
            title_clip(2, TitlePosition::Center, vec![tilted, opacity(4, 60)]),
        ),
    ];
    let none = Arc::new(LutLibrary::default());
    for (label, layer) in single {
        let project = document(vec![plate(), layer]);
        compare(label, &project, 2, &[0, 3, 8], &none);
    }

    // A shot with a soft edge, a half-transparent solid and blends inside it.
    let layers = document(vec![
        plate(),
        ellipse(2, ORANGE, BlendMode::Normal),
        solid(3, BLUE, BlendMode::Normal, vec![opacity(1, 50)]),
        ellipse(4, GREY, BlendMode::Multiply),
        title_clip(5, TitlePosition::Center, vec![]),
        solid(6, ORANGE, BlendMode::Screen, vec![opacity(1, 30)]),
        adjustment(
            7,
            BlendMode::Normal,
            vec![effect(
                1,
                "primary_correction",
                &[("saturation_percent", 40)],
            )],
        ),
    ]);
    let mut shot = grouped(&layers, 1, &[2, 3, 4, 5, 6, 7]);
    let id = shot_clip(&mut shot, 1).id.0;
    compare("shot", &shot, id, &[0, 8], &none);

    for channel in MatteChannel::ALL {
        for invert in [false, true] {
            let matted = document(vec![
                plate(),
                shaped(
                    solid(2, ORANGE, BlendMode::Normal, vec![opacity(1, 70)]),
                    3,
                    channel,
                    invert,
                ),
                ellipse(3, BLUE, BlendMode::Normal),
            ]);
            compare("matte", &matted, 2, &[4], &none);
            let mut whole = grouped(&matted, 1, &[2, 3]);
            let id = shot_clip(&mut whole, 1).id.0;
            compare("matte in a shot", &whole, id, &[4], &none);
        }
    }
}

/// Footage, a still, LUTs, a push and three blend modes in one shot.
#[test]
fn footage_in_a_shot_matches_the_renderers_own_picture() {
    if fixture_gpu_or_skip().is_none() {
        return;
    }
    let directory = TempDirectory::new("transparent-footage");
    let (project, library, _media) = crate::preview::tests::c5_document(&directory);
    let mut project = (*project).clone();
    let clip = clip_mut(&mut project, 1);
    clip.effects.clear();
    let mut project = grouped(&project, 1, &[2, 3, 4, 5, 6]);
    clip_mut(&mut project, 7).enabled = false;
    // A picture that fills the frame would hide what is wrong with its alpha.
    let shot = shot_clip(&mut project, 1);
    shot.effects = vec![opacity(90, 60)];
    let (id, start) = (shot.id.0, shot.timeline_start.0);
    compare("footage", &project, id, &[start, start + 5, 20], &library);
}

/// The clip that shapes another is exported as its own picture, and the frames
/// where the shaped clip is off never show the one that shapes it.
#[test]
fn a_matte_and_the_clip_it_shapes_are_each_exported_as_themselves() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let mut project = document(vec![
        solid(1, GREY, BlendMode::Multiply, vec![]),
        shaped(
            solid(2, ORANGE, BlendMode::Normal, vec![]),
            3,
            MatteChannel::Alpha,
            false,
        ),
        solid(3, BLUE, BlendMode::Normal, vec![opacity(1, 50)]),
    ]);
    let key = |at, value| Keyframe {
        at: TimeCode(at),
        value,
        interpolation: KeyframeInterpolation::Hold,
        tangent_in: 0,
        tangent_out: 0,
    };
    clip_mut(&mut project, 2).enabled_curve = Some(Box::new(AutomationCurve {
        keyframes: vec![key(0, 0), key(4, 1)],
        motion: None,
    }));
    drop(gpu);
    let directory = TempDirectory::new("transparent-matte");
    let first = |name: &str, frame: u32| {
        let image = read(&directory.path(name).join(format!("{name}_{frame:05}.png")));
        image.get_pixel(3, 3).0
    };
    let run = |clip, name: &str| {
        export(&project, clip, &directory.path(name), LutLibrary::default()).expect("it exports")
    };
    let half = u16::MAX / 2;
    let close = |pixel: [u16; 4], rgb: [u8; 3], alpha: u16| {
        let near = |a: u16, b: u16| a.abs_diff(b) <= 64;
        assert!(near(pixel[3], alpha), "{pixel:?}");
        for (code, expected) in pixel.iter().zip(rgb) {
            assert!(near(*code, u16::from(expected) * 257), "{pixel:?} {rgb:?}");
        }
    };
    assert_eq!(run(2, "shaped").empty_frames, 4);
    assert_eq!(first("shaped", 4), [0; 4]);
    close(first("shaped", 5), ORANGE, half);
    assert_eq!(run(3, "source").empty_frames, 0);
    close(first("source", 1), BLUE, half);
    // Multiplied with nothing below it, the clip is itself.
    run(1, "blended");
    close(first("blended", 9), GREY, u16::MAX);
}

/// A folder read by another decoder: how many files, their size and format,
/// and the colour tags.
#[test]
fn another_decoder_reads_the_count_size_and_colour_tags() {
    if fixture_gpu_or_skip().is_none() {
        return;
    }
    let project = document(vec![title_clip(1, TitlePosition::Center, vec![])]);
    let directory = TempDirectory::new("transparent-files");
    let folder = directory.path("Lower third");
    fs::create_dir(&folder).unwrap();
    let report = export(&project, 1, &folder, LutLibrary::default()).expect("the export runs");
    let mut names: Vec<_> = (fs::read_dir(&folder).unwrap())
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names.len(), 9);
    assert_eq!(names[0], "Lower third_00001.png");
    assert_eq!(names[8], "Lower third_00009.png");
    assert_eq!(
        (report.first_file, report.last_file),
        (names[0].clone(), names[8].clone())
    );
    assert_eq!((report.frames, report.width, report.height), (9, 160, 88));
    let bytes: u64 = (names.iter())
        .map(|name| fs::metadata(folder.join(name)).unwrap().len())
        .sum();
    assert_eq!(
        (report.bytes, report.empty_frames, report.clipped_frames),
        (bytes, 0, 0)
    );
    assert_eq!(fs::read_dir(directory.root()).unwrap().count(), 1);

    let output = Command::new(ffprobe_executable())
        .args(["-v", "error", "-count_frames", "-show_entries"])
        .arg("stream=width,height,pix_fmt,color_transfer,color_primaries,nb_read_frames")
        .args(["-of", "default=noprint_wrappers=1", "-i"])
        .arg(folder.join("Lower third_%05d.png"))
        .output()
        .expect("ffprobe runs");
    let text = String::from_utf8(output.stdout).unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    println!("{text}{error}");
    for line in [
        "width=160",
        "height=88",
        "pix_fmt=rgba64be",
        "color_transfer=iec61966-2-1",
        "color_primaries=bt709",
        "nb_read_frames=9",
    ] {
        assert!(text.contains(line), "{line} in {text}{error}");
    }
}

/// One file brought back as a still looks as the clip did.
#[test]
fn a_file_brought_back_as_a_still_looks_the_same() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let project = document(vec![
        solid(1, BLUE, BlendMode::Normal, vec![]),
        ellipse(2, ORANGE, BlendMode::Normal),
    ]);
    let directory = TempDirectory::new("transparent-still");
    let folder = directory.path("card");
    export(&project, 2, &folder, LutLibrary::default()).expect("the export runs");
    let path = folder.join("card_00001.png");
    let still = crate::decode::probe_path(&path, kinewright_core::AssetId(1)).expect("it probes");
    let freeze = ClipContent::Freeze(kinewright_core::FreezeFrame {
        source_frame: TimeCode::ZERO,
    });
    let mut again = clip(2, freeze, BlendMode::Normal, vec![]);
    again.asset = still.id;
    let mut round = project.clone();
    round.media_pool = vec![still];
    *clip_mut(&mut round, 2) = again;
    round.validate().expect("the still plays");
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    let expected = working(&mut renderer, &project, 4);
    let worst = crate::mo3_fixtures::difference(&working(&mut renderer, &round, 4), &expected);
    println!("TRANSPARENT still;worst={worst:e}");
    assert!(worst <= 6.0e-3, "{worst}");
}

/// The engine's own entry: a missing file elsewhere in the project does not
/// matter, and one the clip needs fails and leaves nothing.
#[test]
fn only_the_media_of_the_clip_itself_is_needed() {
    if fixture_gpu_or_skip().is_none() {
        return;
    }
    let directory = TempDirectory::new("transparent-engine");
    let (project, _, _media) = crate::preview::tests::c5_document(&directory);
    let mut project = (*project).clone();
    for asset in &mut project.media_pool {
        asset.path = directory.path("gone.mp4");
    }
    let mut film = clip_mut(&mut project, 1).clone();
    film.effects.clear();
    *clip_mut(&mut project, 1) = film;
    project.lut_assets.clear();
    let engine = crate::FfmpegMediaEngine::legacy_fixture().expect("the engine starts");
    let run = |clip, name: &str| {
        let isolated = isolate_clip(&project, ClipId(clip)).expect("one clip");
        let progress = crossbeam_channel::unbounded().0;
        let cancel = ExportCancellation::default();
        engine.export_transparent(&isolated, &directory.path(name), cancel, progress)
    };
    let before = entries(directory.root());
    run(1, "film").expect_err("its footage is gone");
    assert_eq!(entries(directory.root()), before);
    assert_eq!(run(6, "title").expect("a title needs no media").frames, 22);
}

fn entries(folder: &Path) -> BTreeSet<PathBuf> {
    (fs::read_dir(folder).unwrap())
        .map(|entry| entry.unwrap().path())
        .collect()
}

const ROOMY: &(dyn Fn(&Path) -> Result<u64, MediaError> + Sync) = &|_| Ok(u64::MAX);

/// Nine frames of 160x88 without a renderer.
fn plain() -> IsolatedClip {
    let project = document(vec![solid(1, GREY, BlendMode::Normal, vec![])]);
    isolate_clip(&project, ClipId(1)).unwrap()
}

#[allow(clippy::unnecessary_wraps, reason = "the shape a renderer has")]
fn flat(pixel: [f32; 4]) -> Drawn {
    let (width, height) = plain().document.resolution;
    Ok(Some(LinearRgbaImage {
        width,
        height,
        pixels: pixel.repeat((width * height) as usize),
    }))
}

#[test]
fn a_stopped_export_leaves_nothing_behind() {
    let directory = TempDirectory::new("transparent-stop");
    let folder = directory.path("card");
    let cancel = ExportCancellation::default();
    let (progress, seen) = crossbeam_channel::unbounded();
    let run = |cancel: &ExportCancellation, free, stop: &dyn Fn(i64) -> Drawn| {
        export_frames(&plain(), &folder, cancel, &progress, free, |at| stop(at.0))
    };
    let picture = || flat([0.2, 0.2, 0.2, 0.5]);
    let empty = |label: &str| assert_eq!(entries(directory.root()).len(), 0, "{label}");

    // Cancelled halfway, with files already written beside the final name.
    let result = run(&cancel, ROOMY, &|at| {
        assert!(!folder.exists());
        if at == 5 {
            cancel.cancel();
        }
        picture()
    });
    assert!(matches!(result, Err(MediaError::Cancelled)), "{result:?}");
    empty("cancelled");
    // Cancelled on the last frame, when every file may be there.
    let cancel = ExportCancellation::default();
    let result = run(&cancel, ROOMY, &|at| {
        if at == 8 {
            cancel.cancel();
        }
        picture()
    });
    assert!(matches!(result, Err(MediaError::Cancelled)), "{result:?}");
    empty("cancelled at the end");

    let go = ExportCancellation::default();
    let failing = |at| {
        if at == 5 {
            Err(MediaError::Backend("no frame".to_owned()))
        } else {
            picture()
        }
    };
    let error = run(&go, ROOMY, &failing).unwrap_err().to_string();
    assert!(error.contains("no frame"), "{error}");
    empty("failed");

    // The disk fills up after three files.
    let left = std::sync::atomic::AtomicI64::new(4);
    let filling = |_: &Path| {
        let full = left.fetch_sub(1, Ordering::SeqCst) <= 0;
        Ok(if full { SPACE_RESERVE } else { u64::MAX })
    };
    let error = run(&go, &filling, &|_| picture()).unwrap_err().to_string();
    assert!(error.contains("disk is almost full"), "{error}");
    empty("full");

    let sent: Vec<_> = seen.try_iter().collect();
    assert!(
        sent.iter()
            .all(|step| step.completed_frames < step.total_frames)
    );
    run(&go, ROOMY, &|_| picture()).expect("it runs");
    let last = seen.try_iter().last().unwrap();
    assert_eq!((last.completed_frames, last.total_frames), (9, 9));
    assert_eq!(entries(&folder).len(), 9);
}

#[test]
fn a_folder_with_files_in_it_is_never_written_to() {
    let directory = TempDirectory::new("transparent-folder");
    let folder = directory.path("card");
    let run = |during: &dyn Fn()| {
        let progress = crossbeam_channel::unbounded().0;
        let cancel = ExportCancellation::default();
        export_frames(&plain(), &folder, &cancel, &progress, ROOMY, |at| {
            if at == TimeCode(4) {
                during();
            }
            flat([0.0, 0.0, 0.0, 1.0])
        })
    };
    let put = || {
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("notes.txt"), "mine").unwrap();
    };
    let untouched = || {
        assert_eq!(entries(directory.root()), BTreeSet::from([folder.clone()]));
        assert_eq!(entries(&folder), BTreeSet::from([folder.join("notes.txt")]));
        assert_eq!(fs::read(folder.join("notes.txt")).unwrap(), b"mine");
    };
    // A file that appears while the export runs, then one that was there.
    let error = run(&put).unwrap_err().to_string();
    assert!(error.contains("already has files in it"), "{error}");
    untouched();
    let error = run(&|| panic!("nothing is drawn")).unwrap_err().to_string();
    assert!(error.contains("already has files in it"), "{error}");
    untouched();
    // The files of an earlier export count too.
    fs::remove_file(folder.join("notes.txt")).unwrap();
    run(&|| ()).expect("an empty folder is filled");
    let first = fs::metadata(folder.join("card_00001.png"))
        .unwrap()
        .modified()
        .unwrap();
    run(&|| ()).expect_err("the folder is full");
    let again = fs::metadata(folder.join("card_00001.png"))
        .unwrap()
        .modified()
        .unwrap();
    assert_eq!(first, again);

    let refused = |folder: &Path| check_transparent_export_folder(folder).unwrap_err();
    assert!(refused(&folder.join("card_00001.png")).contains("is not a folder"));
    assert!(refused(&directory.path("a/b")).contains("does not exist"));
    std::os::unix::fs::symlink(&folder, directory.path("link")).unwrap();
    assert!(refused(&directory.path("link")).contains("is not a folder"));
}

#[test]
fn light_the_files_cannot_hold_is_counted() {
    let directory = TempDirectory::new("transparent-range");
    let cancel = ExportCancellation::default();
    let progress = crossbeam_channel::unbounded().0;
    let folder = directory.path("card");
    let report = export_frames(&plain(), &folder, &cancel, &progress, ROOMY, |at| {
        flat(match at.0 {
            // Half as see-through as it is bright, and the same with no red.
            0 | 1 => [0.9, 0.1, 0.1, 0.5],
            2 => [-0.1, 0.1, 0.1, 0.5],
            // Opaque pixels clip as they do in any export.
            3 => [4.0, 0.0, 0.0, 1.0],
            // Rounding in the renderer is not a loss.
            4 => [0.500_2, 0.5, 0.5, 0.5],
            5 => [0.0; 4],
            6 => return Ok(None),
            _ => [0.25, 0.25, 0.25, 0.5],
        })
    })
    .expect("it runs");
    assert_eq!((report.clipped_frames, report.empty_frames), (3, 2));
    let pixel = |file: &str| read(&folder.join(file)).get_pixel(0, 0).0;
    assert_eq!(pixel("card_00001.png")[0], u16::MAX);
    assert_eq!(pixel("card_00006.png"), [0; 4]);
    // 0.25 over 0.5 is half the light, which sRGB writes as 0.7354.
    assert_eq!(pixel("card_00009.png"), [48_192, 48_192, 48_192, 32_768]);
}

#[test]
fn a_picture_wider_than_a_device_can_draw_is_refused() {
    let directory = TempDirectory::new("transparent-large");
    let mut clip = plain();
    Arc::make_mut(&mut clip.document).resolution = (8194, 16);
    let (cancel, progress) = (
        ExportCancellation::default(),
        crossbeam_channel::unbounded().0,
    );
    let folder = directory.path("card");
    let result = export_frames(&clip, &folder, &cancel, &progress, ROOMY, |_| {
        panic!("nothing is drawn")
    });
    let error = result.unwrap_err().to_string();
    assert!(error.contains("8194x16 is too large"), "{error}");
    assert!(entries(directory.root()).is_empty());
}

/// The check before the folder appears finds a file cut short, one of another
/// size and one that holds another picture.
#[test]
fn a_damaged_file_is_found() {
    let directory = TempDirectory::new("transparent-damage");
    let path = directory.path("frame.png");
    let size = plain().document.resolution;
    let encode = |pixel| file::encode(flat(pixel).unwrap().as_ref(), size).unwrap();
    let good = encode([0.2, 0.1, 0.0, 0.5]);
    fs::write(&path, &good.bytes).unwrap();
    assert_eq!(file::check(&path, size).unwrap(), good.bytes.len() as u64);
    assert_eq!(file::decoded_samples(&path).unwrap(), good.samples);
    assert_ne!(good.samples, encode([0.2, 0.1, 0.0, 0.6]).samples);
    assert!(file::check(&path, (size.1, size.0)).is_err());
    fs::write(&path, &good.bytes[..good.bytes.len() - 1]).unwrap();
    assert!(file::check(&path, size).is_err());
    let mut untagged = good.bytes;
    untagged.drain(33..46);
    fs::write(&path, untagged).unwrap();
    assert!(file::check(&path, size).is_err());
}

/// How long a 1920x1080 title and a soft full-frame gradient take to encode.
#[test]
#[ignore = "timing: cargo test --release -p kinewright-media --lib transparent_encoding_speed -- --ignored --nocapture"]
fn transparent_encoding_speed() {
    let (width, height) = (1920, 1080);
    let picture = |alpha: &dyn Fn(u32, u32) -> f32| LinearRgbaImage {
        width,
        height,
        pixels: (0..height)
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .flat_map(|(x, y)| {
                let a = alpha(x, y);
                [0.8 * a, 0.4 * a, 0.1 * a, a]
            })
            .collect(),
    };
    let sparse = picture(&|x, y| f32::from(u8::from(x / 40 % 7 == 0 && (400..600).contains(&y))));
    #[allow(clippy::cast_precision_loss, reason = "small coordinates")]
    let soft = picture(&|x, y| ((x * 7 + y * 13) % 3000) as f32 / 3000.0);
    for (label, frame) in [("title", &sparse), ("soft", &soft)] {
        let start = std::time::Instant::now();
        let bytes = file::encode(Some(frame), (width, height))
            .unwrap()
            .bytes
            .len();
        println!(
            "TRANSPARENT_SPEED {label};bytes={bytes};took={:?}",
            start.elapsed()
        );
    }
}
