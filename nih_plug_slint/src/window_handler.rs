//! Baseview WindowHandler implementation for Slint (FemtoVG/WGPU backend).

use crate::editor::ParamChangedCallback;
use crate::event_translation::translate_event;
use crate::femtovg_window::NihPlugSlintWindow;
use crate::platform::set_pending_window;
use crate::{SlintMouseControl, SlintState};
use nih_plug::prelude::GuiContext;
use slint::platform::WindowAdapter;
use slint::{LogicalPosition, PhysicalSize};
use std::cell::RefCell;
use std::io::Write;
use std::num::{NonZeroIsize, NonZeroU32};
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

fn debug_log(msg: &str) {
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open("/tmp/nih_plug_slint_debug.log")
    {
        let _ = writeln!(file, "{}", msg);
    }
}

/// Install a panic hook that logs panic details to our debug log
fn install_panic_hook() {
    use std::sync::Once;
    static HOOK_INSTALLED: Once = Once::new();

    HOOK_INSTALLED.call_once(|| {
        let original_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |panic_info| {
            let msg = if let Some(s) = panic_info.payload().downcast_ref::<&str>() {
                s.to_string()
            } else if let Some(s) = panic_info.payload().downcast_ref::<String>() {
                s.clone()
            } else {
                "Unknown panic payload".to_string()
            };

            let location = if let Some(loc) = panic_info.location() {
                format!("{}:{}:{}", loc.file(), loc.line(), loc.column())
            } else {
                "unknown location".to_string()
            };

            debug_log(&format!("PANIC DETAILS: {} at {}", msg, location));

            let _ = &original_hook;
        }));
    });
}

/// The Slint window handler that implements baseview's WindowHandler trait.
pub struct SlintWindowHandler<C: slint::ComponentHandle + 'static> {
    #[allow(dead_code)]
    gui_context: Arc<dyn GuiContext>,
    slint_state: Arc<SlintState>,

    /// Our custom window adapter, which owns the FemtoVG/WGPU renderer.
    slint_window: Rc<NihPlugSlintWindow>,

    /// The Slint component instance
    component: C,

    /// Physical dimensions of the window
    physical_width: u32,
    physical_height: u32,

    /// Current scaling factor
    scale_factor: f32,

    /// Last known mouse position for events that don't include position
    last_mouse_position: RefCell<LogicalPosition>,

    /// Track whether a mouse button is currently pressed (for drag-outside-window handling)
    mouse_button_pressed: RefCell<bool>,

    /// Mouse control for unbounded movement
    mouse_control: SlintMouseControl,

    /// Whether unbounded mouse movement is currently active
    unbounded_active: RefCell<bool>,

    /// Optional callback invoked when parameter values change from the host.
    on_param_values_changed: Option<ParamChangedCallback<C>>,

    /// Flag set by the editor when parameters change. Checked in on_frame.
    emit_parameters_changed_event: Arc<AtomicBool>,
}

impl<C: slint::ComponentHandle + 'static> SlintWindowHandler<C> {
    pub fn new<F>(
        window: &mut baseview::Window<'_>,
        gui_context: Arc<dyn GuiContext>,
        slint_state: Arc<SlintState>,
        component_factory: Arc<F>,
        mouse_control: SlintMouseControl,
        scale_factor: f32,
        on_param_values_changed: Option<ParamChangedCallback<C>>,
        emit_parameters_changed_event: Arc<AtomicBool>,
    ) -> Self
    where
        F: Fn(Arc<dyn GuiContext>, SlintMouseControl) -> C + Send + Sync + 'static,
    {
        install_panic_hook();
        debug_log("SlintWindowHandler::new() starting");

        let (unscaled_width, unscaled_height) = slint_state.size();
        let physical_width = (unscaled_width as f32 * scale_factor).round() as u32;
        let physical_height = (unscaled_height as f32 * scale_factor).round() as u32;
        debug_log(&format!(
            "Window size: {}x{} (scale: {})",
            physical_width, physical_height, scale_factor
        ));

        // Build our custom Slint window adapter (owns the FemtoVG/WGPU renderer).
        debug_log("Creating NihPlugSlintWindow...");
        let slint_window = NihPlugSlintWindow::new();
        slint_window.set_scale_factor(scale_factor);
        slint_window.set_physical_size(PhysicalSize::new(physical_width, physical_height));

        // Tell Slint about the scale factor before rendering begins.
        slint_window
            .window()
            .dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged { scale_factor });

        // Bring up the wgpu surface using the baseview parent window's raw handles.
        debug_log("Bringing up FemtoVG/WGPU renderer with window handle...");
        let handle_adapter = BaseviewWindowHandleAdapter::from_baseview(window);
        match slint_window.bring_up(
            Box::new(handle_adapter),
            PhysicalSize::new(physical_width, physical_height),
        ) {
            Ok(()) => debug_log("FemtoVG/WGPU renderer initialized"),
            Err(e) => {
                debug_log(&format!("FAILED to bring up FemtoVG/WGPU renderer: {:?}", e));
                panic!("FemtoVG/WGPU renderer init failed: {:?}", e);
            }
        }

        // Stash the window so the component factory's Slint instance uses it.
        debug_log("Setting pending window...");
        set_pending_window(slint_window.clone());

        // Create the component.
        debug_log("Creating Slint component...");
        let component = component_factory(Arc::clone(&gui_context), mouse_control.clone());
        debug_log("Slint component created");

        debug_log("Showing Slint component...");
        component.show().expect("Failed to show Slint component");
        debug_log("Slint component shown");

        slint_window
            .window()
            .dispatch_event(slint::platform::WindowEvent::WindowActiveChanged(true));
        debug_log("Window marked as active");

        slint_window.force_redraw();

        Self {
            gui_context,
            slint_state,
            slint_window,
            component,
            physical_width,
            physical_height,
            scale_factor,
            last_mouse_position: RefCell::new(LogicalPosition::default()),
            mouse_button_pressed: RefCell::new(false),
            mouse_control,
            unbounded_active: RefCell::new(false),
            on_param_values_changed,
            emit_parameters_changed_event,
        }
    }
}

impl<C: slint::ComponentHandle + 'static> SlintWindowHandler<C> {
    /// Process any pending cursor control requests immediately.
    fn process_cursor_requests(&mut self, window: &mut baseview::Window) {
        if let Some((enable, restore_position)) = self.mouse_control.take_request() {
            if enable && !*self.unbounded_active.borrow() {
                window.enable_unbounded_mouse_movement(true, restore_position);
                *self.unbounded_active.borrow_mut() = true;
            } else if !enable && *self.unbounded_active.borrow() {
                window.enable_unbounded_mouse_movement(false, false);
                *self.unbounded_active.borrow_mut() = false;
            }
        }
    }

    fn on_frame_inner(&mut self) {
        // Check if parameters changed and invoke callback if needed.
        let flag_value = self.emit_parameters_changed_event.load(Ordering::Relaxed);
        if flag_value {
            debug_log("Flag is true, attempting compare_exchange");
        }
        if self
            .emit_parameters_changed_event
            .compare_exchange(true, false, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
        {
            debug_log("emit_parameters_changed_event flag was set, calling callback");
            if let Some(callback) = &self.on_param_values_changed {
                callback(&self.component);
                debug_log("callback completed");
            } else {
                debug_log("no callback set");
            }
        }

        // Update Slint timers and animations.
        slint::platform::update_timers_and_animations();

        // Render if the adapter has been marked dirty. Slint calls request_redraw()
        // internally when bindings invalidate, so we don't force a redraw every tick.
        self.slint_window.draw_if_needed();
    }
}

impl<C: slint::ComponentHandle + 'static> baseview::WindowHandler for SlintWindowHandler<C> {
    fn on_frame(&mut self, window: &mut baseview::Window) {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.process_cursor_requests(window);
            self.on_frame_inner();
        }));

        if let Err(e) = result {
            debug_log(&format!("PANIC in on_frame: {:?}", e));
        }
    }

    fn on_event(
        &mut self,
        window: &mut baseview::Window,
        event: baseview::Event,
    ) -> baseview::EventStatus {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let status = self.on_event_inner(event);
            self.process_cursor_requests(window);
            status
        }));

        match result {
            Ok(status) => status,
            Err(e) => {
                debug_log(&format!("PANIC in on_event: {:?}", e));
                baseview::EventStatus::Ignored
            }
        }
    }
}

impl<C: slint::ComponentHandle + 'static> SlintWindowHandler<C> {
    fn on_event_inner(&mut self, event: baseview::Event) -> baseview::EventStatus {
        // Handle window resize specially.
        if let baseview::Event::Window(baseview::WindowEvent::Resized(window_info)) = &event {
            let logical_size = window_info.logical_size();
            let physical_size = window_info.physical_size();
            let new_scale_factor = window_info.scale() as f32;

            debug_log(&format!(
                "RESIZE: logical={}x{}, physical={}x{}, scale={}, old_scale={}",
                logical_size.width,
                logical_size.height,
                physical_size.width,
                physical_size.height,
                new_scale_factor,
                self.scale_factor
            ));

            self.slint_state.size.store((
                logical_size.width.round() as u32,
                logical_size.height.round() as u32,
            ));

            self.physical_width = physical_size.width;
            self.physical_height = physical_size.height;

            if (new_scale_factor - self.scale_factor).abs() > 0.001 {
                debug_log(&format!(
                    "Updating scale factor from {} to {}",
                    self.scale_factor, new_scale_factor
                ));
                self.scale_factor = new_scale_factor;
                self.slint_window.set_scale_factor(new_scale_factor);
                self.slint_window.window().dispatch_event(
                    slint::platform::WindowEvent::ScaleFactorChanged {
                        scale_factor: new_scale_factor,
                    },
                );
            }

            // Update our adapter's reported physical size, then dispatch a logical Resized
            // to Slint. Slint core will in turn call the renderer's RendererSealed::resize,
            // which reconfigures the wgpu surface.
            self.slint_window
                .set_physical_size(PhysicalSize::new(self.physical_width, self.physical_height));
            self.slint_window.window().dispatch_event(
                slint::platform::WindowEvent::Resized {
                    size: slint::LogicalSize::new(
                        logical_size.width as f32,
                        logical_size.height as f32,
                    ),
                },
            );

            self.slint_window.force_redraw();
        }

        // Track mouse position for events that need it.
        if let baseview::Event::Mouse(baseview::MouseEvent::CursorMoved { position, .. }) = &event {
            let logical_x = (position.x as f32).max(0.0);
            let logical_y = (position.y as f32).max(0.0);
            *self.last_mouse_position.borrow_mut() = LogicalPosition::new(logical_x, logical_y);
        }

        if let baseview::Event::Mouse(baseview::MouseEvent::ButtonPressed { .. }) = &event {
            *self.mouse_button_pressed.borrow_mut() = true;
        }
        if let baseview::Event::Mouse(baseview::MouseEvent::ButtonReleased { .. }) = &event {
            *self.mouse_button_pressed.borrow_mut() = false;
        }

        let is_button_pressed = *self.mouse_button_pressed.borrow();
        if let Some(mut slint_event) = translate_event(&event, self.scale_factor, is_button_pressed) {
            let last_pos = *self.last_mouse_position.borrow();
            match &mut slint_event {
                slint::platform::WindowEvent::PointerPressed { position, .. } => {
                    *position = last_pos;
                }
                slint::platform::WindowEvent::PointerReleased { position, .. } => {
                    *position = last_pos;
                }
                slint::platform::WindowEvent::PointerScrolled { position, .. } => {
                    *position = last_pos;
                }
                _ => {}
            }

            match self.slint_window.window().try_dispatch_event(slint_event) {
                Ok(()) => {}
                Err(e) => {
                    debug_log(&format!("Event dispatch error: {:?}", e));
                }
            }

            slint::platform::update_timers_and_animations();

            baseview::EventStatus::Captured
        } else {
            baseview::EventStatus::Ignored
        }
    }
}

/// Adapter that bridges baseview's `raw_window_handle = 0.5` to `raw-window-handle = 0.6`
/// (which wgpu and Slint's femtovg-wgpu backend require).
///
/// Owned by the FemtoVG renderer via `Box<dyn wgpu::WindowHandle>`. The raw handles are
/// valid for as long as the baseview window lives, which outlives the renderer.
#[derive(Clone)]
struct BaseviewWindowHandleAdapter {
    raw_display_handle: raw_window_handle_06::RawDisplayHandle,
    raw_window_handle: raw_window_handle_06::RawWindowHandle,
}

// SAFETY: the underlying raw window/display handles are kept alive by the baseview
// window, which outlives this adapter (and therefore the renderer that stores it).
unsafe impl Send for BaseviewWindowHandleAdapter {}
unsafe impl Sync for BaseviewWindowHandleAdapter {}

impl raw_window_handle_06::HasDisplayHandle for BaseviewWindowHandleAdapter {
    fn display_handle(
        &self,
    ) -> Result<raw_window_handle_06::DisplayHandle<'_>, raw_window_handle_06::HandleError> {
        unsafe {
            Ok(raw_window_handle_06::DisplayHandle::borrow_raw(
                self.raw_display_handle,
            ))
        }
    }
}

impl raw_window_handle_06::HasWindowHandle for BaseviewWindowHandleAdapter {
    fn window_handle(
        &self,
    ) -> Result<raw_window_handle_06::WindowHandle<'_>, raw_window_handle_06::HandleError> {
        unsafe {
            Ok(raw_window_handle_06::WindowHandle::borrow_raw(
                self.raw_window_handle,
            ))
        }
    }
}

impl BaseviewWindowHandleAdapter {
    fn from_baseview(window: &baseview::Window<'_>) -> Self {
        use raw_window_handle::{HasRawDisplayHandle, HasRawWindowHandle};

        let raw_display_handle = window.raw_display_handle();
        let raw_window_handle = window.raw_window_handle();

        Self {
            raw_display_handle: match raw_display_handle {
                raw_window_handle::RawDisplayHandle::AppKit(_) => {
                    raw_window_handle_06::RawDisplayHandle::AppKit(
                        raw_window_handle_06::AppKitDisplayHandle::new(),
                    )
                }
                raw_window_handle::RawDisplayHandle::Xlib(handle) => {
                    raw_window_handle_06::RawDisplayHandle::Xlib(
                        raw_window_handle_06::XlibDisplayHandle::new(
                            NonNull::new(handle.display),
                            handle.screen,
                        ),
                    )
                }
                raw_window_handle::RawDisplayHandle::Xcb(handle) => {
                    raw_window_handle_06::RawDisplayHandle::Xcb(
                        raw_window_handle_06::XcbDisplayHandle::new(
                            NonNull::new(handle.connection),
                            handle.screen,
                        ),
                    )
                }
                raw_window_handle::RawDisplayHandle::Windows(_) => {
                    raw_window_handle_06::RawDisplayHandle::Windows(
                        raw_window_handle_06::WindowsDisplayHandle::new(),
                    )
                }
                _ => panic!("Unsupported display handle type"),
            },
            raw_window_handle: match raw_window_handle {
                raw_window_handle::RawWindowHandle::AppKit(handle) => {
                    raw_window_handle_06::RawWindowHandle::AppKit(
                        raw_window_handle_06::AppKitWindowHandle::new(
                            NonNull::new(handle.ns_view).unwrap(),
                        ),
                    )
                }
                raw_window_handle::RawWindowHandle::Xlib(handle) => {
                    raw_window_handle_06::RawWindowHandle::Xlib(
                        raw_window_handle_06::XlibWindowHandle::new(handle.window),
                    )
                }
                raw_window_handle::RawWindowHandle::Xcb(handle) => {
                    raw_window_handle_06::RawWindowHandle::Xcb(
                        raw_window_handle_06::XcbWindowHandle::new(
                            NonZeroU32::new(handle.window).unwrap(),
                        ),
                    )
                }
                raw_window_handle::RawWindowHandle::Win32(handle) => {
                    let mut raw_handle = raw_window_handle_06::Win32WindowHandle::new(
                        NonZeroIsize::new(handle.hwnd as isize).unwrap(),
                    );
                    raw_handle.hinstance = NonZeroIsize::new(handle.hinstance as isize);
                    raw_window_handle_06::RawWindowHandle::Win32(raw_handle)
                }
                _ => panic!("Unsupported window handle type"),
            },
        }
    }
}
