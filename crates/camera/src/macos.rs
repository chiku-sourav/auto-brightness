use crate::error::Result;
use crate::nokhwa_shared::{
    nokhwa_capture_burst, nokhwa_inspect_controls, nokhwa_list_cameras,
};
use crate::types::{CameraBackend, CameraDeviceInfo, CameraProbeReport, CapturedBurst};
use ab_core::CameraConfig;
use libloading::{Library, Symbol};
use nokhwa::utils::ApiBackend;
use std::ffi::c_void;
use std::mem;
use std::ptr;

pub struct MacosCameraBackend;

impl CameraBackend for MacosCameraBackend {
    fn list_cameras(&self) -> Result<Vec<CameraDeviceInfo>> {
        nokhwa_list_cameras(ApiBackend::AVFoundation, "avfoundation")
    }

    fn probe_cameras(&self) -> Result<Vec<CameraProbeReport>> {
        let cams = self.list_cameras()?;
        let busy = is_any_camera_running_macos();
        Ok(cams
            .into_iter()
            .map(|info| {
                let controls = nokhwa_inspect_controls(ApiBackend::AVFoundation, &info);
                CameraProbeReport {
                    info,
                    busy,
                    controls,
                }
            })
            .collect())
    }

    fn is_camera_busy(&self, _device_id: &str) -> bool {
        is_any_camera_running_macos()
    }

    fn capture_burst(&self, cfg: &CameraConfig, device: &CameraDeviceInfo) -> Result<CapturedBurst> {
        if cfg.skip_when_busy && is_any_camera_running_macos() {
            return Err(crate::error::CameraError::DeviceBusy(device.name.clone()));
        }
        nokhwa_capture_burst(ApiBackend::AVFoundation, cfg, device)
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CmioObjectPropertyAddress {
    selector: u32,
    scope: u32,
    element: u32,
}

const CMIO_OBJECT_SYSTEM_OBJECT: u32 = 1;
const CMIO_OBJECT_PROPERTY_SCOPE_GLOBAL: u32 = u32::from_be_bytes(*b"glob");
const CMIO_OBJECT_PROPERTY_ELEMENT_MAIN: u32 = 0;
const CMIO_HARDWARE_PROPERTY_DEVICES: u32 = u32::from_be_bytes(*b"dev#");
const CMIO_DEVICE_PROPERTY_IS_RUNNING_SOMEWHERE: u32 = u32::from_be_bytes(*b"gone");

type CmioGetDataSizeFn = unsafe extern "C" fn(
    u32,
    *const CmioObjectPropertyAddress,
    u32,
    *const c_void,
    *mut u32,
) -> i32;

type CmioGetDataFn = unsafe extern "C" fn(
    u32,
    *const CmioObjectPropertyAddress,
    u32,
    *const c_void,
    u32,
    *mut u32,
    *mut c_void,
) -> i32;

/// Passive CoreMediaIO check (`kCMIODevicePropertyDeviceIsRunningSomewhere`) — never activates camera LED.
fn is_any_camera_running_macos() -> bool {
    unsafe {
        let Ok(lib) = Library::new(
            "/System/Library/Frameworks/CoreMediaIO.framework/Versions/A/CoreMediaIO",
        ) else {
            return false;
        };
        let Ok(get_size): std::result::Result<Symbol<CmioGetDataSizeFn>, _> =
            lib.get(b"CMIOObjectGetPropertyDataSize\0")
        else {
            return false;
        };
        let Ok(get_data): std::result::Result<Symbol<CmioGetDataFn>, _> =
            lib.get(b"CMIOObjectGetPropertyData\0")
        else {
            return false;
        };

        let dev_addr = CmioObjectPropertyAddress {
            selector: CMIO_HARDWARE_PROPERTY_DEVICES,
            scope: CMIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
            element: CMIO_OBJECT_PROPERTY_ELEMENT_MAIN,
        };
        let mut data_size = 0u32;
        if get_size(CMIO_OBJECT_SYSTEM_OBJECT, &dev_addr, 0, ptr::null(), &mut data_size) != 0
            || data_size == 0
        {
            return false;
        }

        let count = (data_size as usize) / mem::size_of::<u32>();
        let mut devices = vec![0u32; count];
        let mut used = 0u32;
        if get_data(
            CMIO_OBJECT_SYSTEM_OBJECT,
            &dev_addr,
            0,
            ptr::null(),
            data_size,
            &mut used,
            devices.as_mut_ptr().cast::<c_void>(),
        ) != 0
        {
            return false;
        }

        let running_addr = CmioObjectPropertyAddress {
            selector: CMIO_DEVICE_PROPERTY_IS_RUNNING_SOMEWHERE,
            scope: CMIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
            element: CMIO_OBJECT_PROPERTY_ELEMENT_MAIN,
        };
        for dev_id in devices {
            let mut is_running = 0u32;
            let mut out_used = 0u32;
            let rc = get_data(
                dev_id,
                &running_addr,
                0,
                ptr::null(),
                mem::size_of::<u32>() as u32,
                &mut out_used,
                (&mut is_running as *mut u32).cast::<c_void>(),
            );
            if rc == 0 && is_running != 0 {
                return true;
            }
        }
        false
    }
}
