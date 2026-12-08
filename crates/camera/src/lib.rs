pub mod error;
pub mod types;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(target_os = "windows", target_os = "macos"))]
mod nokhwa_shared;
#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "macos")]
mod macos;

pub use error::{CameraError, Result};
pub use types::{
    CameraBackend, CameraControlSupport, CameraDeviceInfo, CameraProbeReport, CapturedBurst,
    mjpeg_to_rgb24, select_camera, yuyv_to_rgb24,
};

use ab_core::{AmbientEstimate, CameraConfig, estimate_ambient_level};

#[cfg(target_os = "linux")]
pub fn default_camera_backend() -> Box<dyn CameraBackend> {
    Box::new(linux::LinuxCameraBackend)
}

#[cfg(target_os = "windows")]
pub fn default_camera_backend() -> Box<dyn CameraBackend> {
    Box::new(windows::WindowsCameraBackend)
}

#[cfg(target_os = "macos")]
pub fn default_camera_backend() -> Box<dyn CameraBackend> {
    Box::new(macos::MacosCameraBackend)
}

#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
pub fn default_camera_backend() -> Box<dyn CameraBackend> {
    struct UnsupportedBackend;
    impl CameraBackend for UnsupportedBackend {
        fn list_cameras(&self) -> Result<Vec<CameraDeviceInfo>> {
            Ok(Vec::new())
        }
        fn probe_cameras(&self) -> Result<Vec<CameraProbeReport>> {
            Ok(Vec::new())
        }
        fn is_camera_busy(&self, _device_id: &str) -> bool {
            false
        }
        fn capture_burst(&self, _cfg: &CameraConfig, _dev: &CameraDeviceInfo) -> Result<CapturedBurst> {
            Err(CameraError::NoCamerasFound)
        }
    }
    Box::new(UnsupportedBackend)
}

/// Capture a burst and estimate normalized ambient light using the configured camera.
pub fn sample_ambient_with_backend(
    backend: &dyn CameraBackend,
    cfg: &CameraConfig,
) -> Result<(CapturedBurst, AmbientEstimate)> {
    let devices = backend.list_cameras()?;
    let device = select_camera(&devices, cfg.preferred_device_id.as_deref())
        .ok_or(CameraError::NoCamerasFound)?
        .clone();
    let burst = backend.capture_burst(cfg, &device)?;
    let estimate = estimate_ambient_level(
        &burst.frame_stats,
        burst.exposure_info.as_ref(),
        cfg.exposure_mode,
        cfg.reference_exposure,
        cfg.reference_gain,
    )
    .ok_or_else(|| CameraError::Decode("unable to compute ambient estimate".into()))?;
    Ok((burst, estimate))
}
