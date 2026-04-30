//! Custom Slint Platform implementation for NIH-plug.
//!
//! Since `slint::platform::set_platform()` can only be called once per process,
//! we use a global platform that can handle multiple plugin instances. The platform
//! injects our custom [`NihPlugSlintWindow`] (FemtoVG/WGPU-backed) into each Slint
//! component via a thread-local stash populated right before component creation.

use crate::femtovg_window::NihPlugSlintWindow;
use slint::platform::{Platform, PlatformError, WindowAdapter};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

static PLATFORM_START_TIME: OnceLock<Instant> = OnceLock::new();

thread_local! {
    /// Thread-local storage for the window to use when creating a component.
    /// This allows us to inject our own window adapter into component creation.
    static PENDING_WINDOW: RefCell<Option<Rc<NihPlugSlintWindow>>> = const { RefCell::new(None) };
}

/// Sets the window that should be used for the next component creation on this thread.
/// The window will be consumed when `create_window_adapter` is called.
pub fn set_pending_window(window: Rc<NihPlugSlintWindow>) {
    PENDING_WINDOW.with(|cell| {
        *cell.borrow_mut() = Some(window);
    });
}

/// Ensures the Slint platform is initialized. This function is idempotent and safe
/// to call multiple times - it will only initialize the platform once.
pub fn ensure_slint_platform() {
    PLATFORM_START_TIME.get_or_init(|| {
        let start_time = Instant::now();

        let platform = NihPlugSlintPlatform;
        if let Err(e) = slint::platform::set_platform(Box::new(platform)) {
            panic!(
                "Failed to set Slint platform - another platform may already be set: {:?}",
                e
            );
        }

        start_time
    });
}

/// Custom Slint platform for NIH-plug integration.
///
/// - Hands out the pre-built [`NihPlugSlintWindow`] stashed via [`set_pending_window`].
/// - Provides timing information via `duration_since_start()`.
///
/// Does NOT implement `run_event_loop()` — baseview drives the event loop.
struct NihPlugSlintPlatform;

impl Platform for NihPlugSlintPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let pending = PENDING_WINDOW.with(|cell| cell.borrow_mut().take());

        if let Some(window) = pending {
            Ok(window)
        } else {
            Err(PlatformError::Other(
                "nih_plug_slint: no pending window available. \
                 The Slint component must be created from inside the baseview \
                 window factory via create_slint_editor."
                    .into(),
            ))
        }
    }

    fn duration_since_start(&self) -> Duration {
        PLATFORM_START_TIME
            .get()
            .map(|start| start.elapsed())
            .unwrap_or_default()
    }
}
