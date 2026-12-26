use eframe::egui::{self, Color32, ColorImage, Rect, TextureHandle, emath::Numeric, pos2};
use kinewright_media::spectral::{BIN_HZ, BINS, HOP, Spectrogram};

use super::frequency;
use crate::theme::color;

pub(super) struct Density {
    texture: TextureHandle,
    uv: Rect,
}

impl Density {
    pub(super) fn paint(cache: &mut Option<Self>, ui: &egui::Ui, rect: Rect, graph: &Spectrogram) {
        let limit = ui.input(|i| i.max_texture_side);
        let pixels = |points: f32| {
            let n = usize::from_f64(f64::from(points * ui.pixels_per_point()));
            (n / 32 * 32).max(32).min(limit.max(1))
        };
        let width = pixels(rect.width()).min(graph.columns.len());
        let height = pixels(rect.height()).min(1024);
        if cache
            .as_ref()
            .is_none_or(|c| c.texture.size() != [width, height])
        {
            let (image, uv) = raster(graph, width, height);
            let filtering = if graph.columns.len() < 64 {
                egui::TextureOptions::NEAREST
            } else {
                egui::TextureOptions::LINEAR
            };
            *cache = Some(Self {
                texture: ui.ctx().load_texture("spectrogram", image, filtering),
                uv,
            });
        }
        if let Some(c) = cache {
            ui.painter()
                .image(c.texture.id(), rect, c.uv, Color32::WHITE);
        }
    }
}

fn palette() -> [Color32; 1001] {
    let stops = [
        color::LETTERBOX,
        Color32::from_rgb(27, 32, 54),
        Color32::from_rgb(65, 57, 108),
        Color32::from_rgb(149, 78, 123),
        Color32::from_rgb(234, 135, 89),
        Color32::from_rgb(255, 241, 165),
    ];
    std::array::from_fn(|i| {
        let step = (i / 200).min(4);
        let t = f32::from_f64((i - step * 200).to_f64() / 200.);
        stops[step].lerp_to_gamma(stops[step + 1], t)
    })
}

fn raster(graph: &Spectrogram, width: usize, height: usize) -> (ColorImage, Rect) {
    let colors = palette();
    let start = (graph.frames.start % HOP).to_f64() / HOP.to_f64();
    let span = (graph.frames.end - graph.frames.start).to_f64() / HOP.to_f64();
    let mut uv = Rect::from_min_max(pos2(0., 0.), pos2(1., 1.));
    let full = width == graph.columns.len();
    if full {
        uv.min.x = f32::from_f64(start / width.to_f64());
        uv.max.x = f32::from_f64((start + span) / width.to_f64());
    }
    let mut image = ColorImage::filled([width, height], color::LETTERBOX);
    let bin = |y: usize| frequency(y.to_f64() / height.to_f64()) / BIN_HZ + 0.5;
    let bands: Vec<_> = (0..height)
        .rev()
        .map(|y| usize::from_f64(bin(y))..usize::from_f64(bin(y + 1).ceil()).min(BINS))
        .collect();
    let column = |x: usize| start + span * x.to_f64() / width.to_f64();
    for x in 0..width {
        let columns = if full {
            x..x + 1
        } else {
            usize::from_f64(column(x))
                ..usize::from_f64(column(x + 1).ceil()).min(graph.columns.len())
        };
        for (row, band) in bands.iter().enumerate() {
            let peak = graph.columns[columns.clone()]
                .iter()
                .flat_map(|levels| &levels[band.clone()])
                .max()
                .copied()
                .unwrap_or(-1200);
            image[(x, row)] = colors[1000 - usize::from(peak.clamp(-1000, 0).unsigned_abs())];
        }
    }
    (image, uv)
}
