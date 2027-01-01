use std::{cell::RefCell, ffi::c_void, num::NonZeroU32, ptr::NonNull, slice, str, time::Instant};

use kinewright_media::{GpuContext, compositor_required_limits};
use raw_window_handle::{
    WaylandDisplayHandle, WaylandWindowHandle, XcbDisplayHandle, XcbWindowHandle,
};
use wgpu::{CurrentSurfaceTexture, SurfaceTargetUnsafe, TextureFormat};

use crate::painter::{Band, Painter, Scene, Views};

struct Window {
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    configured: bool,
    lost: bool,
    painter: Painter,
    gpu: GpuContext,
}

thread_local! {
    static WINDOW: RefCell<Option<Window>> = const { RefCell::new(None) };
}

pub fn gpu() -> Result<GpuContext, String> {
    WINDOW.with_borrow(|w| {
        w.as_ref()
            .map(|w| w.gpu.clone())
            .ok_or_else(|| "No Blood surface".into())
    })
}

impl Window {
    unsafe fn open(target: SurfaceTargetUnsafe, shader: &str) -> Result<Self, String> {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = wgpu::Backends::VULKAN;
        let instance = wgpu::Instance::new(descriptor);
        // Blood destroys UiGpu before releasing its wl_surface or XCB connection.
        let surface =
            unsafe { instance.create_surface_unsafe(target) }.map_err(|e| e.to_string())?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
        }))
        .map_err(|e| e.to_string())?;
        let mut config = surface
            .get_default_config(&adapter, 1, 1)
            .ok_or("No surface configuration")?;
        config.present_mode = wgpu::PresentMode::Fifo;
        let caps = surface.get_capabilities(&adapter);
        config.usage |= caps.usages & wgpu::TextureUsages::COPY_DST;
        config.format = caps
            .formats
            .into_iter()
            .find(|f| {
                matches!(
                    f,
                    TextureFormat::Bgra8UnormSrgb | TextureFormat::Rgba8UnormSrgb
                )
            })
            .ok_or("Missing sRGB swapchain")?;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            required_limits: compositor_required_limits(wgpu::Limits::default()),
            required_features: adapter.features() & wgpu::Features::TIMESTAMP_QUERY,
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            ..Default::default()
        }))
        .map_err(|e| e.to_string())?;
        let info = adapter.get_info();
        eprintln!(
            "Blood and Kinewright sharing {} ({})",
            info.name, info.backend
        );
        let painter = Painter::new(&device, config.format, shader);
        let gpu = GpuContext::new_with_adapter_info(device, queue, info);
        Ok(Self {
            surface,
            config,
            configured: false,
            lost: false,
            painter,
            gpu,
        })
    }

    fn present(&mut self, scene: &Scene<'_>, views: &Views<'_>) -> bool {
        let device = &self.gpu.device;
        let pixels = |pt: u32| {
            ((pt as f32 * scene.scale).round() as u32)
                .clamp(1, device.limits().max_texture_dimension_2d)
        };
        let size = (pixels(scene.width), pixels(scene.height));
        if !self.configured || (self.config.width, self.config.height) != size {
            (self.config.width, self.config.height) = size;
            self.surface.configure(device, &self.config);
            self.configured = true;
        }
        let frame = match self.surface.get_current_texture() {
            CurrentSurfaceTexture::Success(frame) => frame,
            CurrentSurfaceTexture::Suboptimal(frame) => {
                self.configured = false;
                frame
            }
            CurrentSurfaceTexture::Occluded | CurrentSurfaceTexture::Timeout => return false,
            CurrentSurfaceTexture::Outdated => {
                self.configured = false;
                return false;
            }
            CurrentSurfaceTexture::Lost | CurrentSurfaceTexture::Validation => {
                eprintln!("Playback error: lost Blood surface");
                self.lost = true;
                return false;
            }
        };
        let target = frame.texture.create_view(&Default::default());
        self.painter
            .draw(device, &self.gpu.queue, &target, scene, views);
        frame.present();
        let _ = device.poll(wgpu::PollType::Poll);
        true
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn kw_surface_open(
    display: *mut c_void,
    wayland: *mut c_void,
    xcb: u32,
    shader: *const u8,
    bytes: usize,
) -> u32 {
    let Some(display) = NonNull::new(display) else {
        return 0;
    };
    let (display, window) = if let Some(wl) = NonNull::new(wayland) {
        (
            WaylandDisplayHandle::new(display).into(),
            WaylandWindowHandle::new(wl).into(),
        )
    } else if let Some(id) = NonZeroU32::new(xcb) {
        (
            XcbDisplayHandle::new(Some(display), 0).into(),
            XcbWindowHandle::new(id).into(),
        )
    } else {
        return 0;
    };
    let target = SurfaceTargetUnsafe::RawHandle {
        raw_display_handle: Some(display),
        raw_window_handle: window,
    };
    let Ok(shader) = str::from_utf8(unsafe { slice::from_raw_parts(shader, bytes) }) else {
        return 0;
    };
    WINDOW.with_borrow_mut(|slot| {
        if slot.is_some() {
            return 0;
        }
        match unsafe { Window::open(target, shader) } {
            Ok(window) => {
                let max = window.gpu.device.limits().max_texture_dimension_2d;
                *slot = Some(window);
                max
            }
            Err(e) => {
                eprintln!("Cannot open Blood surface: {e}");
                0
            }
        }
    })
}

#[unsafe(no_mangle)]
extern "C" fn kw_lost_surface() -> u64 {
    WINDOW.with_borrow(|w| u64::from(w.as_ref().is_none_or(|w| w.lost)))
}

#[unsafe(no_mangle)]
extern "C" fn kw_surface_close() {
    if let Some(window) = WINDOW.take() {
        let _ = window.gpu.device.poll(wgpu::PollType::wait_indefinitely());
    }
}

#[unsafe(no_mangle)]
extern "C" fn kw_surface_retire() {
    WINDOW.with_borrow_mut(|slot| {
        if let Some(window) = slot {
            window.configured = false
        }
    });
}

#[repr(C)]
struct Bytes {
    data: *const u8,
    len: usize,
}

impl Bytes {
    unsafe fn borrow(&self) -> &[u8] {
        if self.len == 0 {
            &[]
        } else {
            unsafe { slice::from_raw_parts(self.data, self.len) }
        }
    }
}

#[repr(C)]
struct Draw {
    width: u32,
    height: u32,
    scale: f32,
    atlas_y: u32,
    quads: Bytes,
    glyphs: Bytes,
    clips: Bytes,
    images: Bytes,
    atlas: Bytes,
    bands: *const Band,
    band_count: usize,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn kw_surface_draw(draw: &Draw) -> u64 {
    let start = Instant::now();
    // The host keeps the scene arrays and dirty atlas rows alive through this synchronous call.
    let scene = unsafe {
        Scene {
            bands: slice::from_raw_parts(draw.bands, draw.band_count),
            width: draw.width,
            height: draw.height,
            scale: draw.scale,
            quads: draw.quads.borrow(),
            glyphs: draw.glyphs.borrow(),
            clips: draw.clips.borrow(),
            images: draw.images.borrow(),
            atlas_y: draw.atlas_y,
            atlas_rows: draw.atlas.borrow(),
        }
    };
    WINDOW.with_borrow_mut(|slot| {
        let Some(window) = slot else { return 0 };
        crate::with_player(|player| {
            let views: Views<'_> = std::array::from_fn(|i| {
                if i == 0 {
                    player.picture.as_ref().map(|p| &p.view)
                } else {
                    player.cameras.view(i - 1)
                }
            });
            let program = scene.has_program();
            if program && views[0].is_none() || !window.present(&scene, &views) {
                return 0;
            }
            if program {
                player.submitted()
            }
            start.elapsed().as_micros().max(1) as u64
        })
    })
}
