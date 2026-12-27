use std::{cell::Cell, rc::Rc, sync::Arc};

use kinewright_core::{MediaError, ModelFloorLook, WorkingReference};

use super::{Compositor, Input, fixture_gpu_or_skip, panel};
use crate::compositor::ledger_probes;

fn failed_frame(compositor: &Compositor, inputs: [&Input; 3]) -> u64 {
    let gpu = &compositor.gpu;
    compositor.clear_residency();
    let held = Rc::new(Cell::new(0));
    let at_poll = held.clone();
    let tracker = gpu.clone();
    let result = ledger_probes::with_hook(
        move |_, _| {
            at_poll.set(tracker.ledger().live_bytes());
            Some(Err(wgpu::PollError::Timeout))
        },
        || compositor.render_transparent(inputs[0].size, &inputs.map(Input::layer), None),
    );
    assert!(matches!(result, Err(MediaError::Backend(_))));
    assert!(held.get() > 0);
    compositor.clear_residency();
    compositor.sweep_retired();
    assert_eq!(gpu.ledger().live_bytes(), held.get());
    gpu.device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    compositor.sweep_retired();
    assert_eq!(
        gpu.ledger().live_bytes(),
        ledger_probes::inventory(compositor)
    );
    held.get()
}

#[test]
fn masks_are_shared_per_frame_and_stay_charged_until_failed_readback_retires() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu.clone());
    let plain = panel();
    // Settle the separate identity LUT upload before measuring frame retirement.
    let _ = plain.render(&compositor, WorkingReference::default());
    let input = |softness| {
        let mut frame = plain.frame.clone();
        frame.floor = Some(ModelFloorLook {
            softness_basis_points: softness,
            ..ModelFloorLook::default()
        });
        Input {
            frame,
            size: plain.size,
        }
    };
    let hard = input(0);
    let soft = input(600);
    let off = failed_frame(&compositor, [&plain; 3]);
    let hard_bytes = failed_frame(&compositor, [&hard; 3]) - off;
    let mixed_bytes = failed_frame(&compositor, [&hard, &soft, &soft]) - off;
    let texels = 1024 * 1024;
    let parameters = 3 * 2 * (7 + 12) * 16;
    println!("3 layers hard={hard_bytes} mixed={mixed_bytes} uniform_and_staging={parameters}");
    assert_eq!(hard_bytes, texels + parameters);
    assert_eq!(mixed_bytes, 2 * texels + parameters);
    let weak = Arc::downgrade(&plain.frame.scene);
    drop((plain, hard, soft));
    assert!(weak.upgrade().is_none());
    drop(compositor);
    assert_eq!(gpu.ledger().live_bytes(), 0);
}

#[test]
fn disabled_dark_grazing_and_underfloor_views_are_bit_exact_and_free() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu);
    let mut input = panel();
    for (power, elevation, tilt, opacity) in [
        (10_000, 450, 0, 0),
        (0, 450, 0, 4500),
        (10_000, 0, 0, 4500),
        (10_000, -240, -240, 4500),
        (10_000, -300, 0, 4500),
        (10_000, 600, 300, 4500),
    ] {
        input.frame.look.light_basis_points = power;
        input.frame.look.light_elevation_tenths = elevation;
        input.frame.floor = None;
        let plain = input.render(&compositor, WorkingReference::default());
        let before = compositor.gpu.ledger().peak_bytes();
        input.frame.floor = Some(ModelFloorLook {
            tilt_tenths: tilt,
            opacity_basis_points: opacity,
            ..ModelFloorLook::default()
        });
        compositor.clear_residency();
        let inactive = input.render(&compositor, WorkingReference::default());
        assert_eq!(
            bytemuck::cast_slice::<_, u32>(&plain),
            bytemuck::cast_slice::<_, u32>(&inactive)
        );
        assert!(compositor.model_pipelines.floor.get().is_none());
        assert_eq!(compositor.gpu.ledger().peak_bytes(), before);
    }
    input.frame.draws = Arc::from([]);
    input.frame.floor = Some(ModelFloorLook::default());
    let empty = input.render(&compositor, WorkingReference::default());
    assert!(empty.iter().all(|v| v.to_bits() == 0));
    assert!(compositor.model_pipelines.floor.get().is_none());
}

#[test]
fn consecutive_hard_and_soft_masks_match_isolated_layers_in_either_order() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu);
    let mut left = panel();
    left.size = (321, 181);
    left.frame.look.x_basis_points = 2500;
    left.frame.floor = Some(ModelFloorLook::default());
    let mut right = Input {
        frame: left.frame.clone(),
        size: left.size,
    };
    right.frame.look.x_basis_points = 7500;
    right.frame.look.rotation_y_tenths = 350;
    right.frame.floor = Some(ModelFloorLook {
        tilt_tenths: 30,
        softness_basis_points: 0,
        ..ModelFloorLook::default()
    });
    let left_pixels = left.render(&compositor, WorkingReference::default());
    let right_pixels = right.render(&compositor, WorkingReference::default());
    for (first, second) in [(&left, &right), (&right, &left)] {
        let merged = compositor
            .render_transparent(left.size, &[first.layer(), second.layer()], None)
            .unwrap()
            .image;
        for ((l, r), combined) in left_pixels.iter().zip(&right_pixels).zip(&merged.pixels) {
            assert_eq!(l * r, 0.0);
            assert_eq!(combined.to_bits(), (l + r).to_bits());
        }
    }
}
