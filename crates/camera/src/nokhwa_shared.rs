use crate::error::{CameraError, Result};
use crate::types::{CameraControlSupport, CameraDeviceInfo, CapturedBurst};
use ab_core::{CameraConfig, CameraExposureInfo, ExposureMode, compute_frame_luma};
use nokhwa::Camera;
use nokhwa::pixel_format::RgbFormat;
use nokhwa::utils::{
    ApiBackend, CameraFormat, CameraIndex, ControlValueDescription, ControlValueSetter,
    FrameFormat, KnownCameraControl, KnownCameraControlFlag, RequestedFormat, RequestedFormatType,
};
use std::thread;
use std::time::{Duration, Instant};

pub fn nokhwa_list_cameras(backend: ApiBackend, backend_name: &str) -> Result<Vec<CameraDeviceInfo>> {
    let infos = nokhwa::query(backend).map_err(|e| CameraError::Backend(e.to_string()))?;
    Ok(infos
        .into_iter()
        .enumerate()
        .map(|(i, info)| {
            let id = if info.misc().trim().is_empty() {
                format!("{backend_name}:{i}")
            } else {
                info.misc()
            };
            CameraDeviceInfo {
                id,
                name: info.human_name(),
                backend: backend_name.to_string(),
                index_hint: match info.index() {
                    CameraIndex::Index(idx) => *idx as usize,
                    CameraIndex::String(_) => i,
                },
            }
        })
        .collect())
}

pub fn nokhwa_inspect_controls(
    backend: ApiBackend,
    device: &CameraDeviceInfo,
) -> CameraControlSupport {
    let idx = CameraIndex::Index(device.index_hint as u32);
    let req = RequestedFormat::new::<RgbFormat>(RequestedFormatType::None);
    let Ok(cam) = Camera::with_backend(idx, req, backend) else {
        return CameraControlSupport::default();
    };

    let mut support = CameraControlSupport::default();
    if let Ok(ctrl) = cam.camera_control(KnownCameraControl::Exposure) {
        let flags = ctrl.flag();
        support.supports_auto_exposure = flags.contains(&KnownCameraControlFlag::Automatic);
        support.supports_manual_exposure = !flags.contains(&KnownCameraControlFlag::ReadOnly)
            && !flags.contains(&KnownCameraControlFlag::Disabled);
        support.exposure_range = extract_int_range(ctrl.description());
    }
    if let Ok(ctrl) = cam.camera_control(KnownCameraControl::Gain) {
        let flags = ctrl.flag();
        support.supports_gain = !flags.contains(&KnownCameraControlFlag::ReadOnly)
            && !flags.contains(&KnownCameraControlFlag::Disabled);
        support.gain_range = extract_int_range(ctrl.description());
    }
    support
}

pub fn nokhwa_capture_burst(
    backend: ApiBackend,
    cfg: &CameraConfig,
    device: &CameraDeviceInfo,
) -> Result<CapturedBurst> {
    let start = Instant::now();
    let idx = CameraIndex::Index(device.index_hint as u32);
    let target_fmt = CameraFormat::new_from(
        cfg.max_capture_width,
        cfg.max_capture_height,
        FrameFormat::MJPEG,
        30,
    );
    let req = RequestedFormat::new::<RgbFormat>(RequestedFormatType::Closest(target_fmt));

    let mut cam = Camera::with_backend(idx, req, backend).map_err(|e| {
        let msg = e.to_string();
        if msg.to_ascii_lowercase().contains("access") || msg.to_ascii_lowercase().contains("permission") {
            CameraError::PermissionDenied(device.name.clone())
        } else {
            CameraError::Backend(msg)
        }
    })?;

    // Save current exposure/gain before applying manual lock if requested.
    let prev_exp = cam
        .camera_control(KnownCameraControl::Exposure)
        .ok()
        .map(|c| (c.value(), c.flag().to_vec()));
    let prev_gain = cam
        .camera_control(KnownCameraControl::Gain)
        .ok()
        .map(|c| c.value());

    let want_manual_lock = cfg.exposure_mode == ExposureMode::ManualLock
        || (cfg.exposure_mode == ExposureMode::Hybrid && cfg.reference_exposure.is_some());

    let mut locked_exposure = false;
    if want_manual_lock {
        if let Some(ref_exp) = cfg.reference_exposure {
            if cam
                .set_camera_control(
                    KnownCameraControl::Exposure,
                    ControlValueSetter::Integer(i64::from(ref_exp)),
                )
                .is_ok()
            {
                locked_exposure = true;
            } else if cfg.exposure_mode == ExposureMode::ManualLock {
                return Err(CameraError::Backend(
                    "webcam does not allow manual exposure control".to_string(),
                ));
            }
        }
        if let Some(ref_gain) = cfg.reference_gain {
            let _ = cam.set_camera_control(
                KnownCameraControl::Gain,
                ControlValueSetter::Integer(i64::from(ref_gain)),
            );
        }
    }

    cam.open_stream().map_err(|e| {
        let msg = e.to_string();
        if msg.to_ascii_lowercase().contains("busy") || msg.to_ascii_lowercase().contains("in use") {
            CameraError::DeviceBusy(device.name.clone())
        } else {
            CameraError::Backend(msg)
        }
    })?;

    let warmup_deadline = Instant::now() + Duration::from_millis(cfg.warmup_ms);
    while Instant::now() < warmup_deadline {
        let _ = cam.frame();
        thread::sleep(Duration::from_millis(25));
    }

    let mut frame_stats = Vec::with_capacity(cfg.sample_frames);
    for _ in 0..cfg.sample_frames {
        let buf = cam.frame().map_err(|e| CameraError::Backend(e.to_string()))?;
        let rgb = buf
            .decode_image::<RgbFormat>()
            .map_err(|e| CameraError::Decode(e.to_string()))?;
        let w = rgb.width();
        let h = rgb.height();
        if let Some(stats) = compute_frame_luma(&rgb.into_raw(), w, h) {
            frame_stats.push(stats);
        }
    }

    let exposure_info = read_exposure_info(&cam);

    if locked_exposure {
        if let Some((val, _flags)) = prev_exp {
            let _ = cam.set_camera_control(KnownCameraControl::Exposure, val);
        }
        if let Some(val) = prev_gain {
            let _ = cam.set_camera_control(KnownCameraControl::Gain, val);
        }
    }

    let _ = cam.stop_stream();
    drop(cam);

    if frame_stats.is_empty() {
        return Err(CameraError::Decode("no valid webcam frames decoded".to_string()));
    }

    Ok(CapturedBurst {
        device: device.clone(),
        frame_stats,
        exposure_info,
        capture_ms: start.elapsed().as_millis() as u64,
    })
}

fn read_exposure_info(cam: &Camera) -> Option<CameraExposureInfo> {
    let exp = cam.camera_control(KnownCameraControl::Exposure).ok();
    let gain = cam.camera_control(KnownCameraControl::Gain).ok();
    if exp.is_none() && gain.is_none() {
        return None;
    }

    let auto_exposure = exp.as_ref().map(|c| {
        let flags = c.flag();
        flags.contains(&KnownCameraControlFlag::Automatic)
            && !flags.contains(&KnownCameraControlFlag::Manual)
    });
    let exposure_raw = exp.as_ref().and_then(|c| extract_current_int(c.description()));
    let exposure_time_us = exp
        .as_ref()
        .and_then(|c| extract_current_float(c.description()))
        .map(|s| s * 1_000_000.0);
    let gain_raw = gain.as_ref().and_then(|c| extract_current_int(c.description()));

    Some(CameraExposureInfo {
        exposure_time_us,
        exposure_raw,
        gain_raw,
        gain_multiplier: None,
        auto_exposure,
    })
}

fn extract_int_range(desc: &ControlValueDescription) -> Option<(i32, i32, i32)> {
    match desc {
        ControlValueDescription::IntegerRange {
            min, max, default, ..
        } => Some((*min as i32, *max as i32, *default as i32)),
        ControlValueDescription::FloatRange {
            min, max, default, ..
        } => Some((*min as i32, *max as i32, *default as i32)),
        _ => None,
    }
}

fn extract_current_int(desc: &ControlValueDescription) -> Option<i32> {
    match desc {
        ControlValueDescription::Integer { value, .. }
        | ControlValueDescription::IntegerRange { value, .. } => Some(*value as i32),
        _ => None,
    }
}

fn extract_current_float(desc: &ControlValueDescription) -> Option<f32> {
    match desc {
        ControlValueDescription::Float { value, .. }
        | ControlValueDescription::FloatRange { value, .. } => Some(*value as f32),
        _ => None,
    }
}
