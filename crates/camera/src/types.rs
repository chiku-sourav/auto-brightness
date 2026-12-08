use ab_core::{CameraConfig, CameraExposureInfo, FrameLumaStats};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CameraDeviceInfo {
    pub id: String,
    pub name: String,
    pub backend: String,
    pub index_hint: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CameraControlSupport {
    pub supports_auto_exposure: bool,
    pub supports_manual_exposure: bool,
    /// (min, max, default)
    pub exposure_range: Option<(i32, i32, i32)>,
    pub supports_gain: bool,
    /// (min, max, default)
    pub gain_range: Option<(i32, i32, i32)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CameraProbeReport {
    pub info: CameraDeviceInfo,
    pub busy: bool,
    pub controls: CameraControlSupport,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CapturedBurst {
    pub device: CameraDeviceInfo,
    pub frame_stats: Vec<FrameLumaStats>,
    pub exposure_info: Option<CameraExposureInfo>,
    pub capture_ms: u64,
}

/// Convert packed YUYV (YUV 4:2:2) bytes into RGB24.
pub fn yuyv_to_rgb24(yuyv: &[u8], width: u32, height: u32) -> Vec<u8> {
    let expected_pixels = (width as usize).saturating_mul(height as usize);
    let mut rgb = vec![0u8; expected_pixels * 3];
    let pairs = expected_pixels / 2;
    let available_pairs = yuyv.len() / 4;
    let count = pairs.min(available_pairs);

    for i in 0..count {
        let src = i * 4;
        let y0 = f32::from(yuyv[src]);
        let u = f32::from(yuyv[src + 1]) - 128.0;
        let y1 = f32::from(yuyv[src + 2]);
        let v = f32::from(yuyv[src + 3]) - 128.0;

        let dst = i * 6;
        write_yuv_pixel(y0, u, v, &mut rgb[dst..dst + 3]);
        write_yuv_pixel(y1, u, v, &mut rgb[dst + 3..dst + 6]);
    }
    rgb
}

#[inline]
fn write_yuv_pixel(y: f32, u: f32, v: f32, out: &mut [u8]) {
    // ITU-R BT.601 full-range YCbCr -> sRGB conversion used by USB UVC webcams.
    let r = (y + 1.402 * v).clamp(0.0, 255.0) as u8;
    let g = (y - 0.344_136 * u - 0.714_136 * v).clamp(0.0, 255.0) as u8;
    let b = (y + 1.772 * u).clamp(0.0, 255.0) as u8;
    out[0] = r;
    out[1] = g;
    out[2] = b;
}

/// Decode compressed MJPEG frame bytes into `(width, height, rgb24)`.
pub fn mjpeg_to_rgb24(bytes: &[u8]) -> crate::error::Result<(u32, u32, Vec<u8>)> {
    let img = image::load_from_memory_with_format(bytes, image::ImageFormat::Jpeg)
        .map_err(|e| crate::error::CameraError::Decode(e.to_string()))?;
    let rgb = img.to_rgb8();
    Ok((rgb.width(), rgb.height(), rgb.into_raw()))
}

pub fn select_camera<'a>(
    devices: &'a [CameraDeviceInfo],
    preferred_id: Option<&str>,
) -> Option<&'a CameraDeviceInfo> {
    if let Some(pref) = preferred_id
        && let Some(found) = devices.iter().find(|d| d.id == pref || d.name == pref)
    {
        return Some(found);
    }
    devices.first()
}

pub trait CameraBackend: Send + Sync {
    fn list_cameras(&self) -> crate::error::Result<Vec<CameraDeviceInfo>>;
    fn probe_cameras(&self) -> crate::error::Result<Vec<CameraProbeReport>>;
    fn is_camera_busy(&self, device_id: &str) -> bool;
    fn capture_burst(
        &self,
        cfg: &CameraConfig,
        device: &CameraDeviceInfo,
    ) -> crate::error::Result<CapturedBurst>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yuyv_conversion_handles_grey_and_white() {
        // Pure white in YUV: Y=255, U=128, V=128
        let yuyv = [255u8, 128, 255, 128];
        let rgb = yuyv_to_rgb24(&yuyv, 2, 1);
        assert_eq!(rgb, vec![255, 255, 255, 255, 255, 255]);
    }
}
