use super::{
    Compositor, CompositorInput, CompositorLayer, ModelFrame, ModelLook, OUTPUT_FORMAT,
    TransitionRenderParams, fixture_gpu_or_skip,
};
use crate::compositor::{CompositeSource, FrameResources, Raster, ledger_probes};

struct Display {
    model: ModelFrame,
    show: bool,
    size: (u32, u32),
}

impl CompositorInput for Display {
    const FORMAT: wgpu::TextureFormat = OUTPUT_FORMAT;
    const BYTES_PER_PIXEL: u32 = 8;
    const LINEAR: bool = true;

    fn width(&self) -> u32 {
        101
    }
    fn height(&self) -> u32 {
        81
    }
    fn upload_bytes(&self) -> Vec<u8> {
        panic!("a screen is drawn directly from a shot texture")
    }
    fn model(&self) -> Option<&ModelFrame> {
        Some(&self.model)
    }
    fn model_screen(&self) -> Option<(&str, CompositeSource<'_, Self>)> {
        self.show.then(|| {
            (
                self.model.scene.screen_part(0).unwrap().key.as_str(),
                CompositeSource {
                    resolution: self.size,
                    layers: vec![],
                },
            )
        })
    }
}

// An empty shot isolates the charge of its raster from the contents. Force
// retirement before submission so the pool cannot hide an early release.
#[test]
fn screen_retains_one_extra_working_texture_until_gpu_completion() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let bytes = crate::model_screen_fixture();
    let scene = crate::model::decode(&bytes, &|| false).unwrap();
    let model = ModelFrame {
        camera: None,
        exposure: None,
        draws: scene.pose(0.).unwrap().into(),
        scene: scene.into(),
        look: ModelLook::default(),
        floor: None,
    };
    let charge = |show, exposed| {
        use crate::{
            mo2_fixtures::{effect, solid},
            model::exposure::{Exposure, Shutter},
        };
        use kinewright_core::{BlendMode, TimeCode};
        use std::sync::Arc;
        let mut model = model.clone();
        if exposed {
            let clip = solid(
                1,
                [0; 3],
                BlendMode::Normal,
                vec![effect(1, "model_shutter", &[("shutter_degrees", 180)])],
            );
            let shutter = Shutter::at(&clip, TimeCode(3), &clip.effects).unwrap();
            model.exposure = Some(Arc::new(Exposure {
                shutter: Arc::new(shutter),
                seconds: 0.125,
                frame_duration: 1. / 24.,
                camera: None,
            }));
        }
        let compositor = Compositor::new(gpu.clone());
        let before = gpu.ledger().live_bytes();
        let input = Display {
            model,
            show,
            size: (57, 39),
        };
        let layer = CompositorLayer {
            frame: &input,
            effects: &[],
            mode: super::LayerMode::NORMAL,
            transition: TransitionRenderParams::default(),
        };
        let mut frame = FrameResources::default();
        let (steps, sources) = compositor
            .stage_frame(
                Raster::frame(input.width(), input.height()),
                &[layer],
                None,
                None,
                &mut frame,
            )
            .unwrap();
        let samples = if exposed { 8 } else { 1 };
        assert_eq!(
            frame.snapshots.len(),
            1 + usize::from(show) + usize::from(exposed)
        );
        assert_eq!(sources.len(), samples + usize::from(show));
        assert_eq!(frame.models.len(), samples);
        for pass in &frame.models {
            assert_eq!(pass.accumulation.is_some(), exposed);
            assert_eq!(pass.screen.is_some(), show);
            assert!(Arc::ptr_eq(&pass.targets, &frame.models[0].targets));
            assert!(Arc::ptr_eq(&pass.geometry, &frame.models[0].geometry));
            assert_eq!(pass.resolved, frame.models[0].resolved);
        }
        assert_eq!(!steps.is_empty(), show);
        // Let the independent identity LUT upload retire before counting
        // the resources the unfinished model frame actually owns.
        gpu.device
            .poll(wgpu::PollType::wait_indefinitely())
            .unwrap();
        compositor.sweep_retired();
        let held = gpu.ledger().live_bytes();
        compositor.retire_failed(frame, |_, _| Err(wgpu::PollError::Timeout));
        compositor.clear_residency();
        assert_eq!(gpu.ledger().live_bytes(), held);
        gpu.device
            .poll(wgpu::PollType::wait_indefinitely())
            .unwrap();
        compositor.sweep_retired();
        assert_eq!(
            gpu.ledger().live_bytes(),
            ledger_probes::inventory(&compositor)
        );
        drop(compositor);
        assert_eq!(gpu.ledger().live_bytes(), 0);
        held - before
    };
    let single = charge(false, false);
    assert_eq!(charge(true, false), single + 57 * 39 * 8);
    let exposed = charge(false, true);
    // One scratch target and seven additional uniform records plus uploads.
    assert_eq!(exposed - single, 101 * 81 * 8 + 7 * 2 * 256);
    assert_eq!(charge(true, true), exposed + 57 * 39 * 8);
}

#[test]
fn only_drawable_surfaces_need_a_shot_texture_and_it_must_fit_the_device() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu.clone());
    let scene = crate::model::decode(&crate::model_screen_fixture(), &|| false).unwrap();
    let mut input = Display {
        model: ModelFrame {
            camera: None,
            exposure: None,
            draws: scene.pose(0.).unwrap().into(),
            scene: scene.into(),
            look: ModelLook::default(),
            floor: None,
        },
        show: true,
        size: (57, 39),
    };
    let stage = |input: &Display| {
        let mut frame = FrameResources::default();
        let layer = CompositorLayer {
            frame: input,
            effects: &[],
            mode: super::LayerMode::NORMAL,
            transition: TransitionRenderParams::default(),
        };
        compositor
            .stage_frame(
                Raster::frame(input.width(), input.height()),
                &[layer],
                None,
                None,
                &mut frame,
            )
            .map(|(_, sources)| (sources.len(), frame.snapshots.len()))
    };
    let draws = input.model.draws.clone();
    std::sync::Arc::make_mut(&mut input.model.draws)[0].transform = super::Mat4::ZERO;
    assert_eq!(stage(&input).unwrap(), (0, 0));
    input.size.0 = gpu.device.limits().max_texture_dimension_2d + 1;
    input.model.draws = draws;
    assert!(
        matches!(stage(&input),Err(kinewright_core::MediaError::Backend(message)) if message.contains("texture limit"))
    );
}
