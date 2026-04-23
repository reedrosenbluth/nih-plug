//! Custom [`WindowAdapter`] backed by a FemtoVG/WGPU renderer.
//!
//! This replaces the previous `MinimalSoftwareWindow` + softbuffer blit path. The adapter
//! owns a [`FemtoVGRenderer<WGPUBackend>`], which in turn owns the wgpu `Instance`, `Device`,
//! `Queue`, and `Surface` once [`bring_up`](Self::bring_up) is called with the baseview
//! window's raw handles.
//!
//! Pattern mirrors Slint's own `SkiaTestWindow` test harness.

use i_slint_renderer_femtovg::wgpu::WGPUBackend;
use i_slint_renderer_femtovg::{FemtoVGRenderer, FemtoVGRendererExt};
use slint::platform::{Renderer, WindowAdapter, WindowEvent};
use slint::{PhysicalSize, WindowSize};
use std::cell::Cell;
use std::io::Write;
use std::rc::{Rc, Weak};

fn debug_log(msg: &str) {
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open("/tmp/nih_plug_slint_debug.log")
    {
        let _ = writeln!(file, "{}", msg);
    }
}

/// Window adapter injected into Slint via our custom `Platform` impl.
///
/// Owns the FemtoVG/WGPU renderer and the `slint::Window` that routes events into it.
pub(crate) struct NihPlugSlintWindow {
    window: slint::Window,
    renderer: FemtoVGRenderer<WGPUBackend>,
    needs_redraw: Cell<bool>,
    size: Cell<PhysicalSize>,
    scale_factor: Cell<f32>,
}

impl NihPlugSlintWindow {
    pub fn new() -> Rc<Self> {
        let renderer = <FemtoVGRenderer<WGPUBackend> as FemtoVGRendererExt>::new_suspended();
        Rc::new_cyclic(|w: &Weak<Self>| Self {
            window: slint::Window::new(w.clone()),
            renderer,
            needs_redraw: Cell::new(true),
            size: Cell::new(PhysicalSize::default()),
            scale_factor: Cell::new(1.0),
        })
    }

    /// Initialize the wgpu surface and device using the given native window handle.
    ///
    /// Must be called after [`set_physical_size`](Self::set_physical_size) has set a non-zero
    /// size, and before any render or event dispatch.
    pub fn bring_up(
        &self,
        window_handle: Box<dyn wgpu::WindowHandle>,
        physical_size: PhysicalSize,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.renderer
            .set_window_handle(window_handle, physical_size, None)
    }

    pub fn set_physical_size(&self, size: PhysicalSize) {
        self.size.set(size);
    }

    pub fn set_scale_factor(&self, scale: f32) {
        self.scale_factor.set(scale);
    }

    /// Render a frame if a redraw was requested. Returns `true` if a frame was drawn.
    pub fn draw_if_needed(&self) -> bool {
        if self.needs_redraw.replace(false) {
            if let Err(e) = self.renderer.render() {
                debug_log(&format!("FemtoVG render error: {:?}", e));
            }
            true
        } else {
            false
        }
    }

    /// Force a redraw on the next frame.
    pub fn force_redraw(&self) {
        self.needs_redraw.set(true);
    }
}

impl WindowAdapter for NihPlugSlintWindow {
    fn window(&self) -> &slint::Window {
        &self.window
    }

    fn size(&self) -> PhysicalSize {
        self.size.get()
    }

    fn renderer(&self) -> &dyn Renderer {
        &self.renderer
    }

    fn set_size(&self, size: WindowSize) {
        let scale = self.scale_factor.get();
        let physical = size.to_physical(scale);
        let logical = size.to_logical(scale);
        self.size.set(physical);
        self.window
            .dispatch_event(WindowEvent::Resized { size: logical });
    }

    fn request_redraw(&self) {
        self.needs_redraw.set(true);
    }
}

