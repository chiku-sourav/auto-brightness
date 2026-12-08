pub mod ddc_shared;
pub mod error;
pub mod types;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

pub use error::{DisplayError, Result};
pub use types::{DisplayController, DisplayProbeReport, OverlayDirective};

#[cfg(target_os = "linux")]
pub fn default_display_controller() -> Box<dyn DisplayController> {
    Box::new(linux::LinuxDisplayController::new())
}

#[cfg(target_os = "windows")]
pub fn default_display_controller() -> Box<dyn DisplayController> {
    Box::new(windows::WindowsDisplayController::new())
}

#[cfg(target_os = "macos")]
pub fn default_display_controller() -> Box<dyn DisplayController> {
    Box::new(macos::MacosDisplayController::new())
}

#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
pub fn default_display_controller() -> Box<dyn DisplayController> {
    use ab_core::{BackendPreference, DisplaySnapshot};
    struct NullController;
    impl DisplayController for NullController {
        fn refresh_displays(&mut self) -> Result<Vec<DisplaySnapshot>> {
            Ok(Vec::new())
        }
        fn apply_display(
            &mut self,
            id: &str,
            _gen: u64,
            _hw: Option<f32>,
            _sw: f32,
            _k: u32,
            _pref: BackendPreference,
        ) -> Result<()> {
            Err(DisplayError::NotFound(id.to_string()))
        }
        fn is_os_night_light_active(&self) -> bool {
            false
        }
        fn active_overlays(&self) -> Vec<OverlayDirective> {
            Vec::new()
        }
        fn restore_all(&mut self) {}
        fn probe_diagnostics(&mut self) -> Vec<DisplayProbeReport> {
            Vec::new()
        }
    }
    Box::new(NullController)
}
