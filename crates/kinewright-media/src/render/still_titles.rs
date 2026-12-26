//! The still frames of a title that moves are all one cached picture.
use kinewright_core::{
    BlendMode, CaptionPreset, ClipContent, KeyframeInterpolation, Lettering, TextMove, TextOffsets,
    TextOrder, TextUnit, Track, TrackId, TrackKind,
};

use super::*;
use crate::{cc1_fixtures::fallback_gpu, engine::monitor_max_width, frame::CachedFrame};

/// One line that arrives in nine frames and leaves in nine of 27. In a smaller
/// picture the text might wrap and move for longer.
#[test]
fn still_frames_of_a_moving_line_share_one_picture() {
    let line = TextMove {
        unit: TextUnit::Line,
        order: TextOrder::Forwards,
        delay_hundredths: 200,
        length_frames: 9,
        offsets: TextOffsets {
            opacity_percent: 0,
            ..TextOffsets::REST
        },
        easing: KeyframeInterpolation::Linear,
    };
    let mut title = CaptionPreset::Social.title("Hello world today");
    title.lettering = Some(Box::new(Lettering {
        entrance: Some(line),
        exit: Some(line),
        ..Lettering::default()
    }));
    let content = ClipContent::Title(title);
    let mut clip = crate::mo2_fixtures::clip(1, content, BlendMode::Normal, Vec::new());
    clip.timeline_start = TimeCode(0);
    clip.source_range = TimeCode(0)..TimeCode(27);
    let document = Document {
        resolution: (320, 180),
        duration: TimeCode(27),
        tracks: vec![Track {
            id: TrackId(1),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![clip],
        }],
        ..Document::default()
    };
    document.validate().expect("valid");
    let scale = RenderScale::Proxy {
        max_width: monitor_max_width(document.resolution),
    };
    let resolution = scale.output_resolution(document.resolution);
    let mut renderer = FrameRenderer::legacy_preview_fixture(fallback_gpu().context());
    let supplied = SuppliedFrames::new();
    let mut at = |frame| {
        let sizes = &mut FrameSizes::default();
        let demand = reader_demand(&document, TimeCode(frame), resolution, scale, 0, sizes)
            .expect("the demand");
        let video = Video::Supplied(&supplied);
        let layers =
            (renderer.decoded_layers(&document, TimeCode(frame), resolution, scale, video))
                .expect("the layers");
        (demand.generated_keys, layers[0].frame.shared_buffer_id())
    };
    let still = at(9);
    for frame in 10..=17 {
        assert_eq!(at(frame), still, "frame {frame}");
    }
    assert_ne!(at(4), still);
    assert_ne!(at(22), still);
}
