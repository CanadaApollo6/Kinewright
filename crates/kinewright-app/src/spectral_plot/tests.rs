use eframe::egui::{self, Event, PointerButton, Pos2, Rect, emath::Numeric, pos2, vec2};
use kinewright_media::spectral::{SpectralRepair, StereoExcerpt, spectrogram};

use super::{SpectralPlot, SpectralSelection};

struct Panel {
    ctx: egui::Context,
    plot: SpectralPlot,
    selection: Option<SpectralSelection>,
    rect: Rect,
}

impl Panel {
    fn new(plot: SpectralPlot) -> Self {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut panel = Self {
            ctx,
            plot,
            selection: None,
            rect: Rect::NOTHING,
        };
        panel.frame(vec![]);
        panel
    }

    fn frame(&mut self, events: Vec<Event>) -> bool {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800., 400.))),
            events,
            ..Default::default()
        };
        let mut changed = false;
        let _ = self.ctx.run_ui(input, |ui| {
            let response = self.plot.show(ui, 400., &mut self.selection);
            self.rect = response.rect;
            changed |= response.changed();
        });
        changed
    }

    fn at(&self, fraction: f32, hz: f64) -> Pos2 {
        let height = f32::from_f64((1. + hz / 500.).ln() / 49_f64.ln());
        pos2(
            self.rect.left() + fraction * self.rect.width(),
            self.rect.bottom() - height * self.rect.height(),
        )
    }

    fn button(&mut self, pos: Pos2, pressed: bool) -> bool {
        self.frame(vec![Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }])
    }
}

fn whistle() -> Vec<f32> {
    (0..72_000)
        .flat_map(|n| {
            let phase = std::f64::consts::TAU * f64::from(n) / 48_000.;
            let sample = 0.5 * (phase * 3004.).sin() + 0.25 * (phase * 3156.).sin();
            [f32::from_f64(sample); 2]
        })
        .collect()
}

fn source(samples: &[f32]) -> StereoExcerpt<'_> {
    StereoExcerpt {
        source_frames: 72_000,
        start: 0,
        samples,
    }
}

fn panel(samples: &[f32]) -> Panel {
    Panel::new(SpectralPlot::new(
        spectrogram(source(samples), 12_007..60_007).unwrap(),
    ))
}

#[test]
fn reverse_drag_repairs_the_whistle_and_preserves_the_adjacent_tone() {
    let samples = whistle();
    let mut ui = panel(&samples);
    ui.button(ui.at(0.75, 3070.), true);
    ui.frame(vec![Event::PointerMoved(ui.at(0.5, 2800.))]);
    assert!(ui.button(ui.at(0.25, 2930.), false));
    let selection = ui.selection.unwrap();
    assert_eq!(selection.frames, 24_007..48_007);
    assert_eq!(selection.band_hz, 2930..3070);
    let repair = SpectralRepair {
        frames: selection.frames,
        band_hz: selection.band_hz,
        attenuation_tenth_db: 300,
    };
    let output = repair.apply(source(&samples), 30_000..42_000).unwrap();
    let loss = |hz: f64| {
        let level = |pcm: &[f32]| {
            let mut projection = [0., 0.];
            for (i, pair) in pcm.as_chunks::<2>().0.iter().enumerate() {
                let phase = std::f64::consts::TAU * i.to_f64() * hz / 48_000.;
                projection[0] += f64::from(pair[0]) * phase.cos();
                projection[1] += f64::from(pair[0]) * phase.sin();
            }
            projection[0].hypot(projection[1])
        };
        20. * (level(&samples[60_000..84_000]) / level(&output)).log10()
    };
    let whistle = loss(3004.);
    let adjacent = loss(3156.);
    eprintln!("Whistle loss {whistle:.5} dB, adjacent tone loss {adjacent:.5} dB");
    assert!((whistle - 30.).abs() < 0.1);
    assert!(adjacent.abs() < 0.05);
}

fn escape() -> Event {
    Event::Key {
        key: egui::Key::Escape,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    }
}

#[test]
fn escape_aborts_a_drag_then_clears_a_focused_selection() {
    let mut ui = panel(&whistle());
    ui.button(ui.at(0.25, 200.), true);
    assert!(ui.button(ui.at(0.5, 900.), false));
    let original = ui.selection.clone();
    ui.button(ui.at(0.6, 5000.), true);
    ui.frame(vec![Event::PointerMoved(ui.at(0.8, 9000.))]);
    assert!(!ui.frame(vec![escape()]));
    assert!(!ui.button(ui.at(0.9, 8000.), false));
    assert_eq!(ui.selection, original);
    ui.button(ui.at(0.4, 500.), true);
    assert!(!ui.button(ui.at(0.4, 500.), false));
    assert!(ui.frame(vec![escape()]));
    assert_eq!(ui.selection, None);
}

#[test]
fn numeric_selection_moves_resizes_and_clamps_at_the_plot_edges() {
    let mut ui = panel(&whistle());
    ui.selection = Some(SpectralSelection {
        frames: 24_008..36_009,
        band_hz: 200..900,
    });
    ui.button(ui.at(0.4, 500.), true);
    assert!(ui.button(ui.at(0.65, 600.), false));
    assert_eq!(
        ui.selection,
        Some(SpectralSelection {
            frames: 36_008..48_009,
            band_hz: 300..1000
        })
    );
    ui.button(ui.at(0.75, 1000.), true);
    assert!(ui.button(ui.rect.right_top() + vec2(100., -1.), false));
    assert_eq!(
        ui.selection,
        Some(SpectralSelection {
            frames: 36_008..60_007,
            band_hz: 300..24_000
        })
    );
    ui.button(ui.at(0.25, 200.), true);
    assert!(ui.button(ui.rect.left_bottom() + vec2(-10., 40.), false));
    assert_eq!(
        ui.selection,
        Some(SpectralSelection {
            frames: 12_007..24_007,
            band_hz: 0..200
        })
    );
}

#[test]
fn replacing_the_view_during_a_drag_keeps_the_last_committed_selection() {
    let pcm = whistle();
    let mut ui = panel(&pcm);
    let original = SpectralSelection {
        frames: 24_007..36_007,
        band_hz: 200..900,
    };
    ui.selection = Some(original.clone());
    ui.button(ui.at(0.4, 500.), true);
    ui.frame(vec![Event::PointerMoved(ui.at(0.8, 3000.))]);
    ui.plot = SpectralPlot::new(spectrogram(source(&pcm), 24_100..24_108).unwrap());
    assert!(!ui.button(ui.at(0.75, 3000.), false));
    assert_eq!(ui.selection, Some(original));
    ui.button(ui.at(0.875, 3000.), true);
    assert!(ui.button(ui.at(0.125, 2000.), false));
    assert_eq!(
        ui.selection,
        Some(SpectralSelection {
            frames: 24_101..24_107,
            band_hz: 2000..3000
        })
    );
}

#[test]
fn pointer_loss_and_numeric_edits_cancel_unfinished_drags() {
    let mut ui = panel(&whistle());
    ui.button(ui.at(0.2, 500.), true);
    ui.frame(vec![Event::PointerMoved(ui.at(0.5, 900.))]);
    ui.frame(vec![Event::PointerGone]);
    assert!(!ui.button(ui.at(0.8, 1100.), false));
    assert_eq!(ui.selection, None);

    ui.button(ui.at(0.1, 500.), true);
    let edited = SpectralSelection {
        frames: 14_344..20_111,
        band_hz: 20..215,
    };
    ui.selection = Some(edited.clone());
    assert!(!ui.button(ui.at(0.9, 1400.), false));
    assert_eq!(ui.selection, Some(edited));
}

#[test]
fn release_before_another_move_uses_the_release_coordinate_on_a_long_source() {
    let pcm = whistle();
    let start = u64::MAX - 72_000;
    let graph = spectrogram(
        StereoExcerpt {
            source_frames: u64::MAX,
            start,
            samples: &pcm,
        },
        start + 24_000..u64::MAX,
    )
    .unwrap();
    let mut ui = Panel::new(SpectralPlot::new(graph));
    ui.button(ui.at(0.25, 1200.), true);
    assert!(ui.frame(vec![
        Event::PointerButton {
            pos: ui.at(0.75, 1800.),
            button: PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        },
        Event::PointerMoved(ui.at(0.8, 1000.)),
    ]));
    assert_eq!(
        ui.selection,
        Some(SpectralSelection {
            frames: start + 36_000..start + 60_000,
            band_hz: 1200..1800,
        })
    );
}

#[test]
fn partial_columns_keep_their_width_and_a_fresh_analysis_replaces_the_texture() {
    let pcm = whistle();
    let view = 384..640;
    let ctx = egui::Context::default();
    let render = |plot: &mut SpectralPlot| {
        let mut input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(96., 48.))),
            ..Default::default()
        };
        input
            .viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .native_pixels_per_point = Some(2.);
        ctx.run_ui(input, |ui| {
            plot.show(ui, 48., &mut None);
        })
    };
    let mut plot = SpectralPlot::new(spectrogram(source(&pcm), view.clone()).unwrap());
    let output = render(&mut plot);
    let mesh = output
        .shapes
        .iter()
        .find_map(|shape| match &shape.shape {
            egui::Shape::Mesh(mesh) => Some(mesh),
            _ => None,
        })
        .unwrap();
    let uv = Rect::from_points(&mesh.vertices.iter().map(|v| v.uv).collect::<Vec<_>>());
    assert_eq!(uv, Rect::from_min_max(pos2(0.375, 0.), pos2(0.625, 1.)));
    let first = mesh.texture_id;
    assert!(
        render(&mut plot)
            .textures_delta
            .set
            .iter()
            .all(|(id, _)| *id != first)
    );

    let silence = vec![0.; pcm.len()];
    plot = SpectralPlot::new(spectrogram(source(&silence), view).unwrap());
    let next = render(&mut plot);
    assert!(next.textures_delta.free.contains(&first));
    let (_, delta) = next
        .textures_delta
        .set
        .iter()
        .find(|(id, _)| *id != egui::TextureId::default())
        .unwrap();
    let egui::ImageData::Color(image) = &delta.image;
    assert!(image.height() > 48);
    assert!(
        image
            .pixels
            .iter()
            .all(|c| *c == crate::theme::color::LETTERBOX)
    );
}

#[test]
fn resizing_from_an_offset_grab_never_pulls_in_the_neighbouring_tone() {
    let mut ui = panel(&whistle());
    ui.selection = Some(SpectralSelection {
        frames: 24_007..48_007,
        band_hz: 2930..3070,
    });
    let grab = ui.at(0.75, 3156.);
    assert!((grab.y - ui.at(0.75, 3070.).y).abs() < 5.);
    ui.button(grab, true);
    assert!(ui.button(ui.at(0.875, 3156.), false));
    assert_eq!(
        ui.selection,
        Some(SpectralSelection {
            frames: 24_007..54_007,
            band_hz: 2930..3070
        })
    );
    let grab = ui.at(0.875, 3070.) + vec2(-3., 0.);
    ui.button(grab, true);
    assert!(ui.button(pos2(grab.x, ui.at(0.875, 3110.).y), false));
    assert_eq!(
        ui.selection.unwrap(),
        SpectralSelection {
            frames: 24_007..54_007,
            band_hz: 2930..3110
        }
    );
}

#[test]
fn a_partly_visible_selection_can_move_back_into_the_view() {
    for (frames, from, to, expected) in [
        (10_000..36_007, 0.25, 0.5, 22_000..48_007),
        (36_007..68_007, 0.75, 0.5, 24_007..56_007),
    ] {
        let mut ui = panel(&whistle());
        ui.selection = Some(SpectralSelection {
            frames,
            band_hz: 700..1300,
        });
        ui.button(ui.at(from, 1000.), true);
        assert!(ui.button(ui.at(to, 1000.), false));
        assert_eq!(
            ui.selection.unwrap(),
            SpectralSelection {
                frames: expected,
                band_hz: 700..1300
            }
        );
    }
}

#[test]
fn resizing_a_partly_visible_selection_keeps_one_sample_on_screen() {
    for (frames, to, expected) in [
        (10_000..36_007, 0., 10_000..12_008),
        (36_007..68_007, 1., 60_006..68_007),
    ] {
        let mut ui = panel(&whistle());
        ui.selection = Some(SpectralSelection {
            frames,
            band_hz: 700..1300,
        });
        ui.button(ui.at(0.5, 1000.), true);
        assert!(ui.button(ui.at(to, 1000.), false));
        assert_eq!(ui.selection.unwrap().frames, expected);
    }
}

#[test]
fn losing_the_pointer_cancels_only_if_it_precedes_release() {
    for gone_first in [true, false] {
        let mut ui = panel(&whistle());
        ui.button(ui.at(0.25, 2500.), true);
        let release = Event::PointerButton {
            pos: ui.at(0.75, 3500.),
            button: PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        };
        let events = if gone_first {
            vec![Event::PointerGone, release]
        } else {
            vec![release, Event::PointerGone]
        };
        assert_eq!(ui.frame(events), !gone_first);
        assert_eq!(ui.selection.is_some(), !gone_first);
    }
}

#[test]
fn compressed_texture_places_a_short_tone_at_its_actual_time_and_pitch() {
    let mut pcm = vec![0f32; 144_000];
    for n in 21_600..26_400 {
        let sample = f32::from_f64((std::f64::consts::TAU * n.to_f64() * 1125. / 48_000.).sin());
        pcm[n * 2..n * 2 + 2].fill(sample * 0.75);
    }
    let graph = spectrogram(source(&pcm), 12_007..60_007).unwrap();
    let columns = graph.columns.len();
    let ctx = egui::Context::default();
    let mut plot = SpectralPlot::new(graph);
    let output = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(82., 320.))),
            ..Default::default()
        },
        |ui| {
            plot.show(ui, 320., &mut None);
        },
    );
    let (_, delta) = output
        .textures_delta
        .set
        .iter()
        .find(|(id, _)| *id != egui::TextureId::default())
        .unwrap();
    let egui::ImageData::Color(image) = &delta.image;
    assert!(image.width() < columns);
    let x = image.width() / 4;
    let y =
        usize::from_f64((1. - (1_f64 + 1125. / 500.).ln() / 49_f64.ln()) * image.height().to_f64());
    let peak = (0..image.height())
        .max_by_key(|&i| image[(x, i)].r())
        .unwrap();
    assert!(peak.abs_diff(y) <= 2, "tone at row {peak}, expected {y}");
    assert!(image[(x, peak)].r() > 220);
    for col in [0, image.width() / 2, image.width() - 1] {
        assert!((0..image.height()).all(|i| image[(col, i)] == crate::theme::color::LETTERBOX));
    }
}

#[test]
fn an_offset_grab_can_extend_a_corner_to_each_limit() {
    let mut ui = panel(&whistle());
    let original = SpectralSelection {
        frames: 24_007..48_007,
        band_hz: 2930..3070,
    };
    for upper in [true, false] {
        ui.selection = Some(original.clone());
        let (grab, release, expected) = if upper {
            (
                ui.at(0.75, 3156.) + vec2(3., 0.),
                ui.rect.right_top() + vec2(12., -12.),
                SpectralSelection {
                    frames: 24_007..60_007,
                    band_hz: 2930..24_000,
                },
            )
        } else {
            (
                ui.at(0.25, 2850.) + vec2(-3., 0.),
                ui.rect.left_bottom() + vec2(-12., 12.),
                SpectralSelection {
                    frames: 12_007..48_007,
                    band_hz: 0..3070,
                },
            )
        };
        ui.button(grab, true);
        assert!(ui.button(release, false));
        assert_eq!(ui.selection.as_ref(), Some(&expected));
    }
}

#[test]
fn pointer_loss_before_a_fresh_press_does_not_cancel_the_new_drag() {
    let mut ui = panel(&whistle());
    let start = ui.at(0.25, 2500.);
    ui.frame(vec![
        Event::PointerGone,
        Event::PointerMoved(start),
        Event::PointerButton {
            pos: start,
            button: PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        },
    ]);
    assert!(ui.button(ui.at(0.75, 3500.), false));
    assert_eq!(
        ui.selection,
        Some(SpectralSelection {
            frames: 24_007..48_007,
            band_hz: 2500..3500
        })
    );
}
