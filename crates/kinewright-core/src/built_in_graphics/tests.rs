use super::*;
use crate::{ClipContent, Document, title_layout};

const LONG: &str = "Featherstonehaugh-Adeyemi";
/// 16:9, 9:16, 1:1, 4:5, 5:4, 4:3, 3:4 and 2.39:1, with the narrowest frame that
/// counts as landscape or portrait, at large, small and odd sizes.
const SIZES: [(u32, u32); 17] = [
    (1_920, 1_080),
    (1_080, 1_920),
    (1_080, 1_080),
    (3_840, 2_160),
    (640, 360),
    (1_080, 1_350),
    (720, 576),
    (1_440, 1_080),
    (320, 240),
    (1_080, 1_440),
    (2_580, 1_080),
    (1_200, 1_000),
    (1_000, 1_200),
    (1_367, 769),
    (216, 216),
    (384, 216),
    (216, 384),
];

fn build(graphic: BuiltInGraphic, size: (u32, u32), fields: &[GraphicField]) -> BuiltGraphic {
    graphic
        .build(size, Rational::default(), fields)
        .unwrap_or_else(|reason| panic!("{graphic:?} at {size:?}: {reason}"))
}

/// Every text field set to `text`.
fn all_set_to(graphic: BuiltInGraphic, text: &str) -> Vec<GraphicField> {
    let mut fields = graphic.fields();
    for field in &mut fields {
        if let GraphicValue::Text(value) = &mut field.value {
            text.clone_into(value);
        }
    }
    fields
}

fn document(shot: &CompositeShot) -> Document {
    Document {
        fps: shot.fps,
        resolution: shot.resolution,
        duration: shot.duration,
        tracks: shot.tracks.clone(),
        ..Document::default()
    }
}

/// Where each layer rests, worked out from what it stores: the box around its
/// text, or the whole solid.
fn resting(shot: &CompositeShot, solids: bool) -> Vec<(String, [f64; 4])> {
    let (width, height) = (f64::from(shot.resolution.0), f64::from(shot.resolution.1));
    let mut boxes = Vec::new();
    for track in &shot.tracks {
        let clip = &track.clips[0];
        let drawn = match &clip.content {
            ClipContent::Title(title) if !solids => {
                let bounds = title_layout(title, shot.resolution).unwrap().text_bounds;
                [bounds.left, bounds.top, bounds.right, bounds.bottom].map(f64::from)
            }
            ClipContent::Solid(_) if solids => [0.0, 0.0, width, height],
            _ => continue,
        };
        let middle = TimeCode(shot.duration.0 / 2 - clip.timeline_start.0);
        let read = |name: &str, neutral: f64, whole: f64| {
            let transform = clip.effects.iter().find(|e| e.name == "transform");
            let value = transform.and_then(|transform| {
                transform.keyframes.get(name).map_or_else(
                    || match transform.parameters.get(name) {
                        Some(crate::ParamValue::Integer(value)) => Some(*value),
                        _ => None,
                    },
                    |curve| curve.value_at(middle),
                )
            });
            #[allow(clippy::cast_precision_loss)]
            value.map_or(neutral, |value| value as f64 / whole)
        };
        let scale = read("scale_fine_hundredths", 1.0, 10_000.0);
        let place = |value: f64, axis: &str, extent: f64| {
            let anchor = read(&format!("anchor_{axis}_basis_points"), 0.5, 10_000.0) * extent;
            let scale = scale * read(&format!("scale_{axis}_percent"), 1.0, 100.0);
            let offset = read(&format!("{axis}_basis_points"), 0.0, 10_000.0) * extent;
            anchor + (value - anchor) * scale + offset
        };
        let [left, top, right, bottom] = drawn;
        boxes.push((
            track.name.clone().unwrap(),
            [
                place(left, "x", width),
                place(top, "y", height),
                place(right, "x", width),
                place(bottom, "y", height),
            ],
        ));
    }
    boxes
}

fn resting_text(shot: &CompositeShot) -> Vec<(String, [f64; 4])> {
    resting(shot, false)
}

#[test]
fn text_rests_inside_its_panel_in_every_shape() {
    for graphic in [
        BuiltInGraphic::LowerThird,
        BuiltInGraphic::Callout,
        BuiltInGraphic::BigStatistic,
    ] {
        for size in SIZES {
            for text in [
                "A",
                LONG,
                "A much longer line than anyone would plan for",
                "1\n2\n3\n4",
                "1\n2\n3\n4\n5\n6",
            ] {
                let shot = build(graphic, size, &all_set_to(graphic, text)).shot;
                let solids = resting(&shot, true);
                let &(_, mut panel) = solids.iter().find(|(name, _)| name == "Panel").unwrap();
                if graphic == BuiltInGraphic::BigStatistic {
                    // The bar along the top of the panel stays clear as well.
                    let (_, bar) = solids.iter().find(|(name, _)| name == "Accent").unwrap();
                    panel[1] = bar[3];
                }
                for (name, text_box) in resting_text(&shot) {
                    assert!(
                        text_box[0] > panel[0]
                            && text_box[1] > panel[1]
                            && text_box[2] < panel[2]
                            && text_box[3] < panel[3],
                        "{graphic:?} {size:?} {name} {text:?}: {text_box:?} in {panel:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn every_graphic_is_a_legal_timeline_with_named_fields() {
    for graphic in BuiltInGraphic::ALL {
        for size in SIZES {
            let built = build(graphic, size, &graphic.fields());
            document(&built.shot).validate().unwrap();
            assert_eq!(
                built.tight_text,
                Vec::<String>::new(),
                "{graphic:?} {size:?}"
            );
            let TemplateFields::Selected(fields) = &built.shot.template_fields else {
                panic!("the fields are named");
            };
            built
                .shot
                .template_fields
                .validate(built.shot.id, &built.shot.tracks)
                .unwrap();
            let names: Vec<_> = fields.iter().map(|field| field.name.clone()).collect();
            let expected: Vec<_> = graphic.fields().into_iter().map(|f| f.name).collect();
            assert_eq!(names, expected);
        }
    }
}

#[test]
fn text_stays_in_the_safe_area_and_apart_in_every_shape() {
    let mut faults = Vec::new();
    for graphic in BuiltInGraphic::ALL {
        for size in SIZES {
            for text in [
                "A",
                LONG,
                "Two words",
                "A much longer line than anyone would plan for",
                "One\ntwo\nthree\nfour",
                "One\ntwo\nthree\nfour\nfive\nsix",
            ] {
                let built = build(graphic, size, &all_set_to(graphic, text));
                let (width, height) = (f64::from(size.0), f64::from(size.1));
                let portrait = height >= width * 1.2;
                let (left, right) = (width * 0.08, width * if portrait { 0.86 } else { 0.92 });
                let (top, bottom) = if portrait {
                    (height * 0.12, height * 0.8)
                } else {
                    (height * 0.08, height * 0.92)
                };
                let boxes = resting_text(&built.shot);
                let backgrounds = |rect: &[f64; 4]| rect[2] - rect[0] >= width - 1.0;
                let mut drawn = resting(&built.shot, true);
                drawn.retain(|(_, rect)| !backgrounds(rect));
                drawn.extend(boxes.iter().cloned());
                for (name, [l, t, r, b]) in &drawn {
                    if *l < left - 2.0 || *r > right + 2.0 || *t < top - 2.0 || *b > bottom + 2.0 {
                        faults.push(format!(
                            "{graphic:?} {size:?} {text:?}: {name} is at {l} {t} {r} {b}"
                        ));
                    }
                }
                for (index, (name, a)) in boxes.iter().enumerate() {
                    for (other, b) in &boxes[index + 1..] {
                        let across = a[2].min(b[2]) - a[0].max(b[0]);
                        let down = a[3].min(b[3]) - a[1].max(b[1]);
                        if across > 2.0 && down > 2.0 {
                            faults.push(format!(
                                "{graphic:?} {size:?} {text:?}: {name} and {other} overlap by {across}x{down}"
                            ));
                        }
                    }
                }
            }
        }
    }
    assert!(faults.is_empty(), "{}", faults.join("\n"));
}

#[test]
fn the_same_request_gives_the_same_shot() {
    for graphic in BuiltInGraphic::ALL {
        let fields = all_set_to(graphic, LONG);
        let json = |size| serde_json::to_string(&build(graphic, size, &fields).shot).unwrap();
        assert_eq!(json((1_080, 1_920)), json((1_080, 1_920)));
        assert_ne!(json((1_080, 1_920)), json((1_920, 1_080)));
    }
}

#[test]
fn text_too_long_for_its_place_is_named_and_kept_whole() {
    let mut fields = BuiltInGraphic::LowerThird.fields();
    let long = "W".repeat(90);
    fields[0].value = GraphicValue::Text(long.clone());
    let built = build(BuiltInGraphic::LowerThird, (1_920, 1_080), &fields);
    assert_eq!(built.tight_text, ["Name"]);
    let title = built.shot.tracks[2].clips[0].content.title().unwrap();
    assert_eq!(title.text.as_ref(), long);
}

#[test]
fn blank_text_leaves_its_layer_out_and_closes_the_gap() {
    let size = (1_920, 1_080);
    let graphic = BuiltInGraphic::PlayerComparison;
    let mut fields = graphic.fields();
    let whole = build(graphic, size, &fields);
    for field in &mut fields {
        if field.name.starts_with("Row 3") {
            field.value = GraphicValue::Text(" ".to_owned());
        }
    }
    let shorter = build(graphic, size, &fields);
    let names = |built: &BuiltGraphic| -> Vec<String> {
        built
            .shot
            .tracks
            .iter()
            .filter_map(|t| t.name.clone())
            .collect()
    };
    assert_eq!(names(&whole).len(), names(&shorter).len() + 4);
    assert!(!names(&shorter).contains(&"Row 3 label".to_owned()));
    let extent = |built: &BuiltGraphic| {
        let boxes = resting_text(&built.shot);
        boxes.iter().map(|b| b.1[3]).fold(0.0, f64::max)
            - boxes.iter().map(|b| b.1[1]).fold(f64::MAX, f64::min)
    };
    assert!(extent(&shorter) + 80.0 < extent(&whole));
}

#[test]
fn long_words_break_after_a_hyphen_before_they_shrink() {
    let mut fields = BuiltInGraphic::PlayerComparison.fields();
    fields[1].value = GraphicValue::Text(LONG.to_owned());
    let built = build(BuiltInGraphic::PlayerComparison, (1_080, 1_920), &fields);
    let name = built
        .shot
        .tracks
        .iter()
        .find(|track| track.name.as_deref() == Some("Left name"))
        .unwrap();
    assert_eq!(
        name.clips[0].content.title().unwrap().text.as_ref(),
        "Featherstonehaugh-\nAdeyemi"
    );
    assert_eq!(built.tight_text, Vec::<String>::new());
}

#[test]
fn a_frame_too_small_for_text_and_foreign_fields_are_refused() {
    let graphic = BuiltInGraphic::Callout;
    assert!(
        graphic
            .build((215, 1_080), Rational::default(), &graphic.fields())
            .is_err()
    );
    let foreign = BuiltInGraphic::EndCard.fields();
    assert!(
        graphic
            .build((1_920, 1_080), Rational::default(), &foreign)
            .is_err()
    );
}

/// The viewer shows a large frame at 1280 pixels, where the same words can be too
/// many although the export has room for them.
#[test]
fn words_that_the_viewer_or_the_document_cannot_take_are_refused() {
    let refused = |graphic: BuiltInGraphic, size, field: usize, text: String| {
        let mut fields = graphic.fields();
        fields[field].value = GraphicValue::Text(text);
        let Err(reason) = graphic.build(size, Rational::default(), &fields) else {
            panic!("{graphic:?} at {size:?} took too much text");
        };
        assert!(reason.contains(&fields[field].name), "{reason}");
    };
    let wide = "W".repeat(180);
    refused(BuiltInGraphic::LowerThird, (1_920, 1_080), 0, wide);
    // The other detail takes the same size, which is under the smallest scale. The
    // one with the words is named, on either side.
    let lines = |count: usize| vec!["a"; count].join("\n");
    for size in [(1_920, 1_080), (1_080, 1_920), (2_160, 3_840)] {
        for detail in [2, 4] {
            refused(BuiltInGraphic::PlayerComparison, size, detail, lines(227));
        }
    }
    // This fits the export, and a viewer three pixels taller than the real one.
    refused(BuiltInGraphic::TitleCard, (720, 1_640), 1, lines(134));
}

/// `the_viewer_draws_the_sizes_graphics_are_checked_at` holds the viewer to the
/// same sizes.
#[test]
fn graphics_are_checked_at_the_size_the_viewer_draws() {
    for (size, shown) in [
        ((3_840, 2_160), (1_280, 720)),
        ((1_080, 1_920), (720, 1_280)),
        ((1_080, 2_340), (590, 1_278)),
        ((769, 1_367), (720, 1_279)),
        ((720, 1_640), (561, 1_277)),
        ((640, 360), (640, 360)),
        ((u32::MAX, u32::MAX), (1_280, 1_280)),
    ] {
        assert_eq!(stage::preview_size(size), shown, "{size:?}");
    }
}

#[test]
fn line_breaks_typed_into_a_callout_keep_it_in_place_and_warn_when_small() {
    let graphic = BuiltInGraphic::Callout;
    for size in [(1_080, 1_080), (1_080, 1_920)] {
        for (lines, tight) in [([4, 6], false), ([4, 20], true)] {
            let mut fields = graphic.fields();
            for (field, count) in lines.into_iter().enumerate() {
                fields[field].value = GraphicValue::Text(vec!["a"; count].join("\n"));
            }
            let built = build(graphic, size, &fields);
            let solids = resting(&built.shot, true);
            let (_, panel) = solids.iter().find(|(name, _)| name == "Panel").unwrap();
            let top = f64::from(size.1) * if size.0 == size.1 { 0.08 } else { 0.12 };
            assert!(panel[1] >= top - 2.0, "{size:?} {lines:?}: {panel:?}");
            assert_eq!(
                built.tight_text.contains(&"Detail".to_owned()),
                tight,
                "{size:?} {lines:?}"
            );
        }
    }
}

#[test]
fn a_frame_rate_too_low_for_the_moves_is_refused() {
    let mut refused = 0;
    for graphic in BuiltInGraphic::ALL {
        for (rate, per) in [
            (1, 10),
            (1, 2),
            (1, 1),
            (3, 2),
            (2, 1),
            (3, 1),
            (5, 1),
            (12, 1),
        ] {
            let fps = Rational::new(rate, per).unwrap();
            let built = match graphic.build((1_920, 1_080), fps, &graphic.fields()) {
                Ok(built) => built,
                Err(reason) => {
                    assert!(reason.contains("frame rate"), "{reason}");
                    assert!(rate < 5, "{graphic:?} at {rate}/{per}: {reason}");
                    refused += 1;
                    continue;
                }
            };
            document(&built.shot).validate().unwrap();
            for effect in built.shot.tracks.iter().flat_map(|t| &t.clips[0].effects) {
                for (name, curve) in &effect.keyframes {
                    assert!(
                        curve.motion.is_some() && curve.keyframes.is_sorted_by(|a, b| a.at < b.at),
                        "{graphic:?} at {rate}/{per}: {name} {curve:?}"
                    );
                }
            }
        }
    }
    assert!(refused > 0);
}

#[test]
fn moves_take_the_same_time_at_every_frame_rate() {
    for (rate, frames) in [(24, 120), (30, 150), (60, 300)] {
        let fps = Rational::new(rate, 1).unwrap();
        let graphic = BuiltInGraphic::LowerThird;
        let shot = graphic
            .build((1_920, 1_080), fps, &graphic.fields())
            .unwrap()
            .shot;
        assert_eq!(shot.duration, TimeCode(frames));
        let post = &shot.tracks[1].clips[0].effects[0].keyframes["scale_y_percent"];
        let arrives = post.keyframes[1].at.0;
        assert_eq!(arrives, (i64::from(rate) * 52 + 50) / 100);
    }
}
