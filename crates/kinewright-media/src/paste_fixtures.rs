//! A pasted clip looks exactly like the one it was copied from.

use kinewright_core::{
    ClipId, CompositeId, CopiedClips, Document, LinearRgbaImage, Operation, ThreePointMode,
    TimeCode, apply_batch,
};

use crate::{
    gpu_test_support::fixture_gpu_or_skip,
    render::{DecodeStrategy, FrameRenderer, RenderScale},
    test_support::TempDirectory,
};

fn working(renderer: &mut FrameRenderer, document: &Document, at: i64) -> LinearRgbaImage {
    renderer
        .render_working(
            document,
            TimeCode(at),
            document.resolution,
            RenderScale::FullResolution,
            DecodeStrategy::Seek,
        )
        .expect("the frame renders")
}

fn everything(document: &Document) -> CopiedClips {
    let clips = (document.tracks.iter())
        .flat_map(|track| track.clips.iter().map(|clip| clip.id))
        .collect();
    CopiedClips::copy(document, &clips).expect("the clips are copied")
}

/// Seven layers over real footage, with every kind of source, blend, grade and
/// transition the renderer has, and the same layers in a shot.
#[test]
fn pasted_clips_render_as_their_originals() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let directory = TempDirectory::new("paste");
    let (flat, lut, _media) = crate::preview::tests::c5_document(&directory);
    let flat = Document::clone(&flat);
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    renderer.set_lut_library(lut);
    let mut shot = flat.clone();
    let clips: Vec<ClipId> = (flat.tracks.iter())
        .flat_map(|track| track.clips.iter().map(|clip| clip.id))
        .collect();
    Operation::MakeComposite {
        composite: CompositeId(1),
        name: "Shot".to_owned(),
        clips,
    }
    .apply(&mut shot)
    .expect("the clips make a shot");

    let end = flat.duration.0;
    for (label, original) in [("layers", &flat), ("shot", &shot)] {
        let copied = everything(original);
        // Over free space after the originals, and in front of them.
        for (mode, at, moved) in [
            (ThreePointMode::Overwrite, end, 0),
            (ThreePointMode::Insert, 0, end),
        ] {
            let mut pasted = original.clone();
            let plan = copied
                .paste(original, TimeCode(at), mode)
                .expect("the paste is planned");
            apply_batch(&mut pasted, &plan.operations).expect("the clips are pasted");
            assert_eq!(pasted.duration.0, end * 2);
            for frame in [0, 3, 4, 5, 8, 12, 23] {
                let expected = working(&mut renderer, original, frame);
                let copy = working(&mut renderer, &pasted, at + frame);
                assert!(copy == expected, "{label} {mode:?}: copy at {frame}");
                let kept = working(&mut renderer, &pasted, moved + frame);
                assert!(kept == expected, "{label} {mode:?}: original at {frame}");
            }
        }
    }
}
