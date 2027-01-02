//! `shape.wgsl` by itself on the test GPU, so that it can be asked about a
//! matrix no transform makes yet and about a few places of a 4K frame.

use kinewright_core::{Effect, LineEnd, ShapeKind};

use super::{
    super::ShapeParams,
    counted::{Way, line, look, placed, polygon},
};
use crate::{
    compositor::{GpuContext, params_for},
    display::mapped_bytes,
    gpu_test_support::fixture_gpu_or_skip,
    mo2_fixtures::effect,
    shape_reference,
    timeline::TransitionRenderParams,
};

const FOUR_K: (u32, u32) = (3840, 2160);
/// What one draw holds. Its row is a multiple of what a copy has to be.
const CANVAS: (u32, u32) = (256, 144);

const FRAME: &str = "
struct Window { origin: vec2<f32>, step: vec2<f32> };
@group(0) @binding(0) var<uniform> window: Window;
@vertex fn whole(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let corner = vec2<f32>(f32((index << 1u) & 2u), f32(index & 2u));
    return vec4<f32>(corner * 2.0 - 1.0, 0.0, 1.0);
}
@fragment fn paint(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    return shape_color(window.origin + floor(at.xy) * window.step + 0.5, false);
}
";

struct Shader {
    gpu: GpuContext,
    pipeline: wgpu::RenderPipeline,
}

/// Whether an edge crosses a pixel the reference has drawn.
fn crossed(color: [f32; 4]) -> bool {
    [0, 1].iter().any(|channel| {
        let share = color[*channel] * color[3];
        share > 0.01 && share < 0.99
    })
}

/// Pixels an edge crosses on three rows and three columns of a 4K frame.
/// Edges a pixel wide slip between the places a wide look sees.
fn crossings(shape: &ShapeParams) -> Vec<[usize; 2]> {
    let rows = [540, 1_084, 1_620].map(|y| (0..3_840).map(move |x| [x, y]));
    let columns = [960, 1_911, 2_880].map(|x| (0..2_160).map(move |y| [x, y]));
    (rows.into_iter().flatten())
        .chain(columns.into_iter().flatten())
        .filter(|at| crossed(shape_reference::color(shape, *at)))
        .collect()
}

/// Which pixels of a frame are drawn: the first one, and the step to the next.
type Window = ([u32; 2], [u32; 2]);

impl Shader {
    fn new() -> Option<Self> {
        let gpu = fixture_gpu_or_skip()?;
        let source = [include_str!("../../shape.wgsl"), FRAME].concat();
        let module = gpu
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("shape alone"),
                source: wgpu::ShaderSource::Wgsl(source.into()),
            });
        let pipeline = gpu
            .device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("shape alone"),
                layout: None,
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("whole"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some("paint"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(wgpu::TextureFormat::Rgba32Float.into())],
                }),
                multiview_mask: None,
                cache: None,
            });
        Some(Self { gpu, pipeline })
    }

    fn uniform(&self, bytes: &[u8]) -> wgpu::Buffer {
        let buffer = self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: bytes.len() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        self.gpu.queue.write_buffer(&buffer, 0, bytes);
        buffer
    }

    #[allow(clippy::cast_precision_loss, reason = "pixels of a frame")]
    fn draw(&self, shape: &ShapeParams, (origin, step): Window) -> Vec<[f32; 4]> {
        let device = &self.gpu.device;
        let place = [origin[0], origin[1], step[0], step[1]].map(|v| v as f32);
        let buffers = [
            self.uniform(bytemuck::cast_slice(&place)),
            self.uniform(&shape.as_bytes()),
        ];
        let entries = [0, 1].map(|index| wgpu::BindGroupEntry {
            binding: [0, 9][index],
            resource: buffers[index].as_entire_binding(),
        });
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.pipeline.get_bind_group_layout(0),
            entries: &entries,
        });
        let size = wgpu::Extent3d {
            width: CANVAS.0,
            height: CANVAS.1,
            depth_or_array_layers: 1,
        };
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let out = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(CANVAS.0 * CANVAS.1 * 16),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let view = target.create_view(&wgpu::TextureViewDescriptor::default());
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations::default(),
                })],
                ..wgpu::RenderPassDescriptor::default()
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &group, &[]);
            pass.draw(0..3, 0..1);
        }
        let layout = wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(CANVAS.0 * 16),
            rows_per_image: None,
        };
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &out,
                layout,
            },
            size,
        );
        let submitted = self.gpu.queue.submit([encoder.finish()]);
        let bytes = mapped_bytes(&self.gpu, &out, submitted).expect("the canvas is read");
        (bytes.as_chunks::<16>().0.iter())
            .map(|pixel| {
                let words = pixel.as_chunks::<4>().0;
                std::array::from_fn(|channel| f32::from_ne_bytes(words[channel]))
            })
            .collect()
    }

    /// The most the shader and the reference differ by in this window, and the
    /// pixels an edge crosses.
    fn apart(&self, shape: &ShapeParams, window: Window, label: &str) -> Compared {
        let (origin, step) = window;
        let drawn = self.draw(shape, window);
        let mut found = Compared::default();
        for (index, pixel) in drawn.iter().enumerate() {
            let place = [index % CANVAS.0 as usize, index / CANVAS.0 as usize];
            let at = [0, 1].map(|axis| origin[axis] as usize + place[axis] * step[axis] as usize);
            let expected = shape_reference::color(shape, at);
            assert!(
                pixel.iter().chain(&expected).all(|value| value.is_finite()),
                "{label} at {at:?}: {pixel:?} and {expected:?}"
            );
            let part = |color: &[f32; 4], channel: usize| color[channel] * color[3];
            for channel in 0..2 {
                let apart = (part(pixel, channel) - part(&expected, channel)).abs();
                if apart > found.worst {
                    (found.worst, found.at) = (apart, at);
                }
            }
            let alpha = (pixel[3] - expected[3]).abs();
            found.worst = found.worst.max(alpha);
            if crossed(expected) {
                found.edges.push(at);
            }
        }
        found
    }

    /// Hold the shader to the reference over a whole 4K frame, a pixel here and
    /// there, and then closely around a few that an edge crosses.
    fn holds(&self, shape: &ShapeParams, label: &str) -> f32 {
        let mut worst = self.apart(shape, ([0, 0], [15, 15]), label);
        let wide = self.apart(shape, ([7, 7], [15, 15]), label);
        let mut edges = crossings(shape);
        edges.extend(worst.edges.iter().chain(&wide.edges));
        assert!(!edges.is_empty(), "{label}: no edge was found");
        let close = [edges.len() / 5, edges.len() / 2, edges.len() * 5 / 6].map(|index| {
            let [x, y] = edges[index];
            let origin = |at: usize, canvas: u32, frame: u32| {
                u32::try_from(at)
                    .unwrap()
                    .saturating_sub(canvas / 2)
                    .min(frame - canvas)
            };
            let origin = [origin(x, CANVAS.0, FOUR_K.0), origin(y, CANVAS.1, FOUR_K.1)];
            self.apart(shape, (origin, [1, 1]), label)
        });
        for found in close.into_iter().chain([wide]) {
            if found.worst > worst.worst {
                worst = found;
            }
        }
        assert!(
            worst.worst <= 1e-3,
            "{label}: {} at {:?}",
            worst.worst,
            worst.at
        );
        worst.worst
    }
}

#[derive(Default)]
struct Compared {
    worst: f32,
    at: [usize; 2],
    edges: Vec<[usize; 2]>,
}

/// The largest, the smallest and the flattest the parameters allow.
const EXTREMES: [(ShapeKind, [i64; 5]); 18] = {
    use LineEnd::{Arrow, Flat, Round};
    use ShapeKind::{Ellipse, Rectangle};
    [
        (Ellipse, [100_000, 10, 0, 5, 10_000]),
        (Ellipse, [100_000, 1, 0, 1, 6_200]),
        (Ellipse, [100_000, 25, 0, 5, 10_000]),
        (Ellipse, [12, 100_000, 0, 3, 3_300]),
        (Ellipse, [100_000, 2_778, 0, 300, 6_200]),
        (Ellipse, [17_000, 12, 0, 3, 10_000]),
        (Ellipse, [17_000, 9_000, 0, 20_000, 7_100]),
        (Rectangle, [17_000, 5, 50_000, 1, 10_000]),
        (Rectangle, [17_000, 9_000, 2_000, 300, 6_200]),
        (Rectangle, [9_500, 9_500, 50_000, 20_000, 6_200]),
        (polygon(3), [17_000, 9_500, 50_000, 700, 6_200]),
        (polygon(12), [17_000, 8, 50_000, 1, 10_000]),
        (polygon(12), [17_000, 9_500, 1_000, 300, 6_200]),
        (line(Arrow, Arrow), [17_000, 0, 0, 2_000, 9_900]),
        (line(Round, Round), [100_000, 0, 0, 2, 10_000]),
        (line(Round, Arrow), [17_000, 0, 0, 1_000, 6_200]),
        (line(Flat, Flat), [100_000, 0, 0, 20_000, 5_301]),
        (line(Flat, Arrow), [17_000, 0, 0, 5, 10_000]),
    ]
};

#[test]
fn the_shader_agrees_at_4k_for_every_size() {
    let Some(shader) = Shader::new() else {
        return;
    };
    let mut worst = 0.0_f32;
    for (kind, stored) in EXTREMES {
        for turn in [0, 700] {
            let look = look(stored);
            // Off the middle of the frame, so that an end of the larger ones
            // is seen too.
            let transform = [("rotation_centidegrees", turn), ("y_basis_points", 370)];
            let mut effects: Vec<Effect> = look.to_vec();
            effects.push(effect(2, "transform", &transform));
            let layer = params_for(&effects, TransitionRenderParams::default());
            let shape = ShapeParams::new(kind, &effects, &layer, FOUR_K);
            let label = format!("{kind:?} {stored:?} turned {turn}");
            worst = worst.max(shader.holds(&shape, &label));
        }
    }
    println!("SHAPE_SHADER 4k: worst {worst:.6}");
}

#[test]
fn the_shader_agrees_for_shapes_that_are_stretched_and_slanted() {
    let Some(shader) = Shader::new() else {
        return;
    };
    let middle = [1_911.3, 1_083.7];
    let ways: [(&str, Way); 3] = [
        ("uneven", ([[2.3, 0.0], [0.0, 0.11]], middle)),
        ("turned uneven", ([[0.05, -0.8], [0.03, 1.1]], middle)),
        ("sheared", ([[1.0, 0.8], [0.2, 0.9]], middle)),
    ];
    for (name, way) in ways {
        let mut worst = 0.0_f32;
        for (kind, stored) in [
            (ShapeKind::Rectangle, [12_000, 7_000, 1_500, 600, 6_200]),
            (ShapeKind::Ellipse, [15_000, 4_000, 0, 700, 6_200]),
            (ShapeKind::Ellipse, [100_000, 10, 0, 5, 10_000]),
            (polygon(5), [9_000, 9_000, 0, 600, 4_300]),
            (polygon(3), [9_000, 9_000, 1_500, 600, 8_300]),
            (LINE_BOTH, [12_000, 0, 0, 700, 10_000]),
            (LINE_ROUND, [12_000, 0, 0, 1_700, 9_000]),
        ] {
            let shape = placed(kind, &look(stored), way, FOUR_K);
            worst = worst.max(shader.holds(&shape, &format!("{name} {kind:?} {stored:?}")));
        }
        println!("SHAPE_SHADER {name}: worst {worst:.6}");
    }
}

const LINE_BOTH: ShapeKind = line(LineEnd::Arrow, LineEnd::Arrow);
const LINE_ROUND: ShapeKind = line(LineEnd::Round, LineEnd::Flat);

/// The case the first review worked out by hand: the top edge of an ellipse ten
/// thousand times as wide as it is high.
#[test]
fn a_flat_ellipse_keeps_its_outline() {
    let Some(shader) = Shader::new() else {
        return;
    };
    let look = look([100_000, 10, 0, 5, 10_000]);
    let way = ([[1.0, 0.0], [0.0, 1.0]], [960.0, 540.0]);
    let shape = placed(ShapeKind::Ellipse, &look, way, (1920, 1080));
    let drawn = shader.draw(&shape, ([1_400, 500], [1, 1]));
    // 1.08 pixels high, half of it outline: a quarter at the top and at the
    // bottom, each of 0.54 pixels. Both rows by the middle hold half of all.
    let row = |y: usize| drawn[(y - 500) * CANVAS.0 as usize + 60];
    for y in [539, 540] {
        let [red, green, _, alpha] = row(y);
        assert!((alpha - 0.538).abs() < 0.002, "row {y}: {alpha}");
        assert!(red > 0.99 && green < 0.01, "row {y}: {red} and {green}");
    }
    assert!(row(538)[3] < 0.001 && row(541)[3] < 0.001);
}
