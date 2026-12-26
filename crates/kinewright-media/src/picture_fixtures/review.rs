//! Where version review looks for a card with one of these effects.

use kinewright_core::{
    AssetId, BlendMode, ClipContent, Effect, MediaAsset, MediaKind, Rational, TimeCode,
    TitlePixelBounds,
};

use super::{
    BELOW, blur, compositor, effect,
    layers::{Layer, drawn, flat},
    shadow,
};
use crate::{
    OverlayGeometry,
    mo2_fixtures::{clip, document},
    review_geometry::review_overlay_geometry,
};

fn card(resolution: (u32, u32)) -> MediaAsset {
    MediaAsset {
        remote_locator: None,
        id: AssetId(7),
        path: "card.png".into(),
        name: "Card".to_owned(),
        duration: TimeCode(300),
        fps: Rational::new(30, 1).expect("a rate"),
        kind: MediaKind::Image,
        resolution: Some(resolution),
        source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
        color_description: kinewright_core::ColorDescription::default(),
        hdr_source_metadata: Vec::new(),
        assumed_from: None,
    }
}

/// The frame stretches a card of another shape, and its blur with it.
#[test]
fn a_stretched_card_stays_inside_its_bounds() {
    let Some(compositor) = compositor() else {
        return;
    };
    let size = (384_u32, 108_u32);
    let small = |turned| {
        effect(
            1,
            "transform",
            &[("scale_percent", 25), ("rotation_centidegrees", turned)],
        )
    };
    let faded = || blur(&[("radius_basis_points", 2_500), ("edge_token", 1)]);
    let tall = effect(
        1,
        "transform",
        &[("scale_percent", 25), ("scale_x_percent", 40)],
    );
    let cases: [(&str, (u32, u32), Vec<Effect>); 5] = [
        ("portrait", (90, 160), vec![small(0), faded()]),
        ("portrait, turned", (90, 160), vec![small(9_000), faded()]),
        ("narrowed", (90, 160), vec![tall, faded()]),
        ("wide", (800, 100), vec![small(0), faded()]),
        (
            "portrait and shadow",
            (90, 160),
            vec![small(0), faded(), shadow(&[])],
        ),
    ];
    for (label, source, stack) in cases {
        let mut own = clip(2, ClipContent::Media, BlendMode::Normal, stack.clone());
        own.asset = AssetId(7);
        let ground = clip(1, ClipContent::Adjustment, BlendMode::Normal, vec![]);
        let mut project = document(vec![ground]);
        project.media_pool = vec![card(source)];
        let whole = TitlePixelBounds {
            left: 0,
            top: 0,
            right: 384,
            bottom: 108,
        };
        let geometry = review_overlay_geometry(
            &kinewright_core::Parents::of(project.timeline(), [&own]),
            &own,
            TimeCode(4),
            whole,
            size,
        );
        let OverlayGeometry::Visible(bounds) = geometry.expect("a geometry") else {
            panic!("{label}: the card is in view");
        };
        let ground = || Layer::picture(&flat(size, BELOW), vec![]);
        let card = Layer::picture(&flat(source, [0.9; 3]), stack);
        let bare = drawn(&compositor, size, &[ground()]);
        let image = drawn(&compositor, size, &[ground(), card]);
        for (at, (new, old)) in (image.pixels.iter().zip(&bare.pixels)).enumerate() {
            let at = i32::try_from(at / 4).expect("a small frame");
            let (x, y) = (at % 384, at / 384);
            let inside = (bounds.left..bounds.right).contains(&x)
                && (bounds.top..bounds.bottom).contains(&y);
            assert!(
                inside || (new - old).abs() <= 1.0e-3,
                "{label}: {x},{y} is outside {bounds:?}"
            );
        }
    }
}
