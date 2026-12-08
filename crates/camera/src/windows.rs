use crate::error::Result;
use crate::nokhwa_shared::{
    nokhwa_capture_burst, nokhwa_inspect_controls, nokhwa_list_cameras,
};
use crate::types::{CameraBackend, CameraDeviceInfo, CameraProbeReport, CapturedBurst};
use ab_core::CameraConfig;
use nokhwa::utils::ApiBackend;
use std::mem;
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, REG_QWORD, REG_VALUE_TYPE, RegCloseKey, RegEnumKeyExW,
    RegOpenKeyExW, RegQueryValueExW,
};
use windows::core::PCWSTR;

pub struct WindowsCameraBackend;

impl CameraBackend for WindowsCameraBackend {
    fn list_cameras(&self) -> Result<Vec<CameraDeviceInfo>> {
        nokhwa_list_cameras(ApiBackend::MediaFoundation, "msmf")
    }

    fn probe_cameras(&self) -> Result<Vec<CameraProbeReport>> {
        let cams = self.list_cameras()?;
        let busy = is_any_webcam_busy_windows();
        Ok(cams
            .into_iter()
            .map(|info| {
                let controls = nokhwa_inspect_controls(ApiBackend::MediaFoundation, &info);
                CameraProbeReport {
                    info,
                    busy,
                    controls,
                }
            })
            .collect())
    }

    fn is_camera_busy(&self, _device_id: &str) -> bool {
        is_any_webcam_busy_windows()
    }

    fn capture_burst(&self, cfg: &CameraConfig, device: &CameraDeviceInfo) -> Result<CapturedBurst> {
        if cfg.skip_when_busy && is_any_webcam_busy_windows() {
            return Err(crate::error::CameraError::DeviceBusy(device.name.clone()));
        }
        nokhwa_capture_burst(ApiBackend::MediaFoundation, cfg, device)
    }
}

/// Passive registry inspection of Windows CapabilityAccessManager webcam sessions.
fn is_any_webcam_busy_windows() -> bool {
    let base = r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\webcam";
    check_consent_store_key(HKEY_CURRENT_USER, base, 0)
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn check_consent_store_key(root: HKEY, subkey: &str, depth: u8) -> bool {
    if depth > 2 {
        return false;
    }
    let wide = to_wide(subkey);
    let mut hkey = HKEY::default();
    let status = unsafe { RegOpenKeyExW(root, PCWSTR(wide.as_ptr()), Some(0), KEY_READ, &mut hkey) };
    if status != ERROR_SUCCESS {
        return false;
    }

    let active_here = read_reg_u64(hkey, "LastUsedTimeStart").unwrap_or(0) > 0
        && read_reg_u64(hkey, "LastUsedTimeStop").unwrap_or(1) == 0;
    if active_here {
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        return true;
    }

    let mut idx = 0u32;
    let mut buf = [0u16; 256];
    loop {
        let mut len = buf.len() as u32;
        let rc = unsafe {
            RegEnumKeyExW(
                hkey,
                idx,
                Some(windows::core::PWSTR(buf.as_mut_ptr())),
                &mut len,
                None,
                None,
                None,
                None,
            )
        };
        if rc != ERROR_SUCCESS {
            break;
        }
        let child = String::from_utf16_lossy(&buf[..len as usize]);
        let child_path = format!("{subkey}\\{child}");
        if check_consent_store_key(root, &child_path, depth + 1) {
            unsafe {
                let _ = RegCloseKey(hkey);
            }
            return true;
        }
        idx += 1;
    }

    unsafe {
        let _ = RegCloseKey(hkey);
    }
    false
}

fn read_reg_u64(hkey: HKEY, value_name: &str) -> Option<u64> {
    let wname = to_wide(value_name);
    let mut reg_type = REG_VALUE_TYPE::default();
    let mut val = 0u64;
    let mut size = mem::size_of::<u64>() as u32;
    let rc = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(wname.as_ptr()),
            None,
            Some(&mut reg_type),
            Some((&mut val as *mut u64).cast::<u8>()),
            Some(&mut size),
        )
    };
    if rc == ERROR_SUCCESS && reg_type == REG_QWORD && size == 8 {
        Some(val)
    } else {
        None
    }
}
