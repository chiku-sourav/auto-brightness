use crate::config::ExposureMode;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CameraExposureInfo {
    /// Exposure duration in microseconds if reported by the OS/driver.
    pub exposure_time_us: Option<f32>,
    /// Driver-specific raw exposure integer control value.
    pub exposure_raw: Option<i32>,
    /// Driver-specific raw gain integer control value.
    pub gain_raw: Option<i32>,
    /// Normalized sensor ISO or gain multiplier when known (1.0 = base gain).
    pub gain_multiplier: Option<f32>,
    /// Whether auto-exposure was active during capture.
    pub auto_exposure: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FrameLumaStats {
    pub weighted_linear_luma: f32,
    pub mean_linear_luma: f32,
    pub median_linear_luma: f32,
    pub p10_linear_luma: f32,
    pub p90_linear_luma: f32,
    pub clipped_fraction: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EstimationSource {
    ManualExposureLock,
    ExposureMetadataNormalized,
    AutoExposureLuma,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AmbientEstimate {
    /// Normalized ambient light value in [0.0, 1.0].
    pub ambient: f32,
    /// Linearized Rec.709 frame luminance before exposure normalization.
    pub raw_linear_luma: f32,
    /// Relative EV proxy when exposure metadata is present.
    pub exposure_ev_proxy: Option<f32>,
    pub source: EstimationSource,
    pub clipped_fraction: f32,
}

/// Convert an 8-bit sRGB channel to linear light in [0.0, 1.0].
#[inline]
pub fn srgb_to_linear(channel: u8) -> f32 {
    let v = f32::from(channel) / 255.0;
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

/// Compute center-weighted linearized Rec.709 luminance statistics for an RGB24 frame.
pub fn compute_frame_luma(rgb: &[u8], width: u32, height: u32) -> Option<FrameLumaStats> {
    let pixel_count = (width as usize).checked_mul(height as usize)?;
    if pixel_count == 0 || rgb.len() < pixel_count * 3 {
        return None;
    }

    // Subsample large frames to keep CPU overhead negligible during sampling bursts.
    let stride_x = ((width / 160).max(1)) as usize;
    let stride_y = ((height / 120).max(1)) as usize;

    let mut samples = Vec::with_capacity((width as usize / stride_x + 1) * (height as usize / stride_y + 1));
    let mut sum = 0.0_f64;
    let mut weighted_sum = 0.0_f64;
    let mut weight_total = 0.0_f64;
    let mut clipped = 0usize;

    let half_w = (width as f32) * 0.5;
    let half_h = (height as f32) * 0.5;

    for y in (0..height as usize).step_by(stride_y) {
        let dy = ((y as f32 + 0.5) - half_h) / half_h.max(1.0);
        for x in (0..width as usize).step_by(stride_x) {
            let idx = (y * width as usize + x) * 3;
            let r = srgb_to_linear(rgb[idx]);
            let g = srgb_to_linear(rgb[idx + 1]);
            let b = srgb_to_linear(rgb[idx + 2]);
            let luma = (0.2126 * r + 0.7152 * g + 0.0722 * b).clamp(0.0, 1.0);

            if luma >= 0.98 {
                clipped += 1;
            }

            let dx = ((x as f32 + 0.5) - half_w) / half_w.max(1.0);
            let dist_sq = (dx * dx + dy * dy).min(2.0);
            // Mild center bias while still sampling ambient room surroundings.
            let weight = (1.0 - 0.35 * dist_sq).max(0.30) as f64;
            // Downweight blown-out monitor/lamp highlights unless whole frame is saturated.
            let glare_weight = if luma >= 0.97 { weight * 0.25 } else { weight };

            samples.push(luma);
            sum += f64::from(luma);
            weighted_sum += f64::from(luma) * glare_weight;
            weight_total += glare_weight;
        }
    }

    if samples.is_empty() {
        return None;
    }

    samples.sort_by(|a, b| a.total_cmp(b));
    let n = samples.len();
    let median_linear_luma = if n % 2 == 0 {
        0.5 * (samples[n / 2 - 1] + samples[n / 2])
    } else {
        samples[n / 2]
    };

    Some(FrameLumaStats {
        weighted_linear_luma: (weighted_sum / weight_total.max(1e-6)) as f32,
        mean_linear_luma: (sum / n as f64) as f32,
        median_linear_luma,
        p10_linear_luma: samples[(n as f32 * 0.10) as usize],
        p90_linear_luma: samples[((n as f32 * 0.90) as usize).min(n - 1)],
        clipped_fraction: clipped as f32 / n as f32,
    })
}

/// Estimate normalized ambient light [0.0, 1.0] from burst frames and optional exposure metadata.
pub fn estimate_ambient_level(
    frames: &[FrameLumaStats],
    exposure: Option<&CameraExposureInfo>,
    mode: ExposureMode,
    reference_exposure: Option<i32>,
    reference_gain: Option<i32>,
) -> Option<AmbientEstimate> {
    if frames.is_empty() {
        return None;
    }

    let mut lumas: Vec<f32> = frames.iter().map(|f| f.weighted_linear_luma).collect();
    lumas.sort_by(|a, b| a.total_cmp(b));
    let raw_linear_luma = lumas[lumas.len() / 2].clamp(0.0, 1.0);

    let mut clipped: Vec<f32> = frames.iter().map(|f| f.clipped_fraction).collect();
    clipped.sort_by(|a, b| a.total_cmp(b));
    let clipped_fraction = clipped[clipped.len() / 2];

    // If exposure was locked to a fixed manual value, linear luma is proportional to scene radiance.
    if matches!(mode, ExposureMode::ManualLock | ExposureMode::Hybrid)
        && let Some(exp) = exposure
        && exp.auto_exposure == Some(false)
        && (reference_exposure.is_none() || exp.exposure_raw == reference_exposure)
        && (reference_gain.is_none() || exp.gain_raw == reference_gain)
    {
        // Perceptual compression maps wide dynamic range into smooth [0.0, 1.0] control axis.
        let ambient = raw_linear_luma.max(1e-5).powf(0.42).clamp(0.0, 1.0);
        return Some(AmbientEstimate {
            ambient,
            raw_linear_luma,
            exposure_ev_proxy: None,
            source: EstimationSource::ManualExposureLock,
            clipped_fraction,
        });
    }

    // Hybrid EV compensation when auto-exposure metadata (time & gain) is available.
    if mode == ExposureMode::Hybrid
        && let Some(exp) = exposure
        && let Some((ev_proxy, normalized_ambient)) = compute_ev_normalized(raw_linear_luma, exp)
    {
        return Some(AmbientEstimate {
            ambient: normalized_ambient,
            raw_linear_luma,
            exposure_ev_proxy: Some(ev_proxy),
            source: EstimationSource::ExposureMetadataNormalized,
            clipped_fraction,
        });
    }

    // Fallback: perceptual mapping from stabilized auto-exposed frame luma.
    let ambient = raw_linear_luma.powf(0.48).clamp(0.0, 1.0);
    Some(AmbientEstimate {
        ambient,
        raw_linear_luma,
        exposure_ev_proxy: None,
        source: EstimationSource::AutoExposureLuma,
        clipped_fraction,
    })
}

fn compute_ev_normalized(raw_luma: f32, exp: &CameraExposureInfo) -> Option<(f32, f32)> {
    // Prefer physical exposure time in microseconds; fall back to UVC 100us units if positive.
    let exposure_sec = if let Some(us) = exp.exposure_time_us {
        if us <= 1.0 {
            return None;
        }
        us / 1_000_000.0
    } else {
        let raw = exp.exposure_raw?;
        if raw <= 0 {
            return None;
        }
        // Standard V4L2/UVC EXPOSURE_ABSOLUTE units are 100 microseconds.
        (raw as f32) * 100e-6
    };

    let gain = exp
        .gain_multiplier
        .filter(|g| *g > 0.0)
        .or_else(|| exp.gain_raw.filter(|g| *g >= 0).map(|g| 1.0 + (g as f32) * 0.05))
        .unwrap_or(1.0);

    // Scene radiance proxy proportional to luma / (exposure_sec * gain).
    let radiance_proxy = (raw_luma.max(0.004)) / (exposure_sec * gain).max(1e-5);
    let ev_proxy = radiance_proxy.log2();

    // Map typical indoor-to-daylight webcams (roughly EV -2 .. +10 on this proxy scale) to [0, 1].
    let ambient = ((ev_proxy + 1.5) / 11.0).clamp(0.0, 1.0);
    Some((ev_proxy, ambient))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dark_and_bright_frames_produce_ordered_luma() {
        let dark = vec![20u8; 64 * 48 * 3];
        let bright = vec![220u8; 64 * 48 * 3];

        let s_dark = compute_frame_luma(&dark, 64, 48).unwrap();
        let s_bright = compute_frame_luma(&bright, 64, 48).unwrap();
        assert!(s_dark.weighted_linear_luma < 0.02);
        assert!(s_bright.weighted_linear_luma > 0.65);
    }

    #[test]
    fn hybrid_ev_differentiates_identical_auto_exposed_luma() {
        let frame = FrameLumaStats {
            weighted_linear_luma: 0.22,
            mean_linear_luma: 0.22,
            median_linear_luma: 0.22,
            p10_linear_luma: 0.15,
            p90_linear_luma: 0.30,
            clipped_fraction: 0.0,
        };
        let dim_room_exp = CameraExposureInfo {
            exposure_time_us: Some(66_000.0), // 1/15s long exposure in dim room
            exposure_raw: Some(660),
            gain_raw: Some(80),
            gain_multiplier: Some(4.0),
            auto_exposure: Some(true),
        };
        let bright_room_exp = CameraExposureInfo {
            exposure_time_us: Some(2_000.0), // 1/500s short exposure in bright room
            exposure_raw: Some(20),
            gain_raw: Some(0),
            gain_multiplier: Some(1.0),
            auto_exposure: Some(true),
        };

        let dim_est =
            estimate_ambient_level(&[frame], Some(&dim_room_exp), ExposureMode::Hybrid, None, None)
                .unwrap();
        let bright_est = estimate_ambient_level(
            &[frame],
            Some(&bright_room_exp),
            ExposureMode::Hybrid,
            None,
            None,
        )
        .unwrap();

        assert_eq!(dim_est.source, EstimationSource::ExposureMetadataNormalized);
        assert!(
            bright_est.ambient > dim_est.ambient + 0.3,
            "expected bright_est {} > dim_est {}",
            bright_est.ambient,
            dim_est.ambient
        );
    }
}
