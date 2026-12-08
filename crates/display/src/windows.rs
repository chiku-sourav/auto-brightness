use crate::ddc_shared::{
    DdcMonitorEntry, enumerate_ddc_monitors, read_ddc_brightness, write_ddc_brightness,
};
use crate::error::{DisplayError, Result};
use crate::types::{DisplayController, DisplayProbeReport, OverlayDirective};
use ab_core::{
    BackendPreference, DisplayCapabilities, DisplaySnapshot, build_gamma_ramp_u16,
    overlay_alpha_from_factor,
};
use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::{self, ManuallyDrop};
use windows::Win32::Foundation::{BOOL, LPARAM, RECT, RPC_E_CHANGED_MODE};
use windows::Win32::Graphics::Gdi::{
    CreateDCW, DeleteDC, EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoSetProxyBlanket, CoUninitialize, RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE,
};
use windows::Win32::System::Variant::{
    VARIANT, VARIANT_0_0, VARIANT_0_0_0, VT_BSTR, VT_I4, VT_UI1, VariantClear,
};
use windows::Win32::System::Wmi::{
    IWbemClassObject, IWbemLocator, IWbemServices, WBEM_FLAG_FORWARD_ONLY,
    WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_GENERIC_FLAG_TYPE, WbemLocator,
};
use windows::core::{BSTR, Interface, PCWSTR};

const RPC_C_AUTHN_WINNT: u32 = 10;
const RPC_C_AUTHZ_NONE: u32 = 0;

#[derive(Clone)]
struct GdiMonitorRamp {
    device_name: Vec<u16>,
    original_ramp: [u16; 256 * 3],
}

#[derive(Clone)]
struct WmiDisplay {
    id: String,
    instance_name: String,
    name: String,
}

struct ComGuard(bool);
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

fn connect_wmi_root() -> Result<(ComGuard, IWbemServices)> {
    unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let should_uninit = hr.is_ok();
        if hr.is_err() && hr != RPC_E_CHANGED_MODE {
            return Err(DisplayError::Backend(format!("CoInitializeEx failed: {hr:?}")));
        }
        let guard = ComGuard(should_uninit);

        let locator: IWbemLocator = CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| DisplayError::Backend(format!("WbemLocator failed: {e}")))?;

        let ns = BSTR::from(r"ROOT\WMI");
        let empty = BSTR::new();
        let services = locator
            .ConnectServer(&ns, &empty, &empty, &empty, 0, &empty, None)
            .map_err(|e| DisplayError::Backend(format!("WMI ConnectServer failed: {e}")))?;

        CoSetProxyBlanket(
            &services,
            RPC_C_AUTHN_WINNT,
            RPC_C_AUTHZ_NONE,
            None,
            RPC_C_AUTHN_LEVEL_CALL,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            Default::default(),
        )
        .map_err(|e| DisplayError::Backend(format!("CoSetProxyBlanket failed: {e}")))?;

        Ok((guard, services))
    }
}

fn read_wmi_displays() -> Vec<(WmiDisplay, Option<f32>)> {
    let Ok((_guard, services)) = connect_wmi_root() else {
        return Vec::new();
    };
    let wql = BSTR::from("WQL");
    let query = BSTR::from("SELECT InstanceName, CurrentBrightness FROM WmiMonitorBrightness");
    let flags = WBEM_GENERIC_FLAG_TYPE(WBEM_FLAG_FORWARD_ONLY.0 | WBEM_FLAG_RETURN_IMMEDIATELY.0);
    let Ok(enumerator) = (unsafe { services.ExecQuery(&wql, &query, flags, None) }) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    loop {
        let mut objs = [None];
        let mut returned = 0u32;
        let hr = unsafe { enumerator.Next(-1, &mut objs, &mut returned) };
        if hr.is_err() || returned == 0 {
            break;
        }
        let Some(obj) = objs[0].take() else {
            continue;
        };
        if let Some(instance_name) = get_wmi_bstr(&obj, "InstanceName") {
            let cur = get_wmi_u8(&obj, "CurrentBrightness").map(f32::from);
            let idx = out.len();
            out.push((
                WmiDisplay {
                    id: format!("wmi:{instance_name}"),
                    instance_name,
                    name: if idx == 0 {
                        "Built-in Laptop Display".to_string()
                    } else {
                        format!("Built-in Display {}", idx + 1)
                    },
                },
                cur,
            ));
        }
    }
    out
}

fn write_wmi_brightness(instance_name: &str, pct: f32) -> Result<()> {
    let (_guard, services) = connect_wmi_root()?;
    let class_name = BSTR::from("WmiMonitorBrightnessMethods");
    let mut class_obj: Option<IWbemClassObject> = None;
    unsafe {
        services
            .GetObject(&class_name, WBEM_GENERIC_FLAG_TYPE(0), None, Some(&mut class_obj), None)
            .map_err(|e| DisplayError::Backend(format!("WMI GetObject failed: {e}")))?;
    }
    let class_obj = class_obj.ok_or_else(|| DisplayError::Backend("missing WMI class".into()))?;

    let method_name = BSTR::from("WmiSetBrightness");
    let mut in_sig: Option<IWbemClassObject> = None;
    unsafe {
        class_obj
            .GetMethod(
                PCWSTR(to_wide("WmiSetBrightness").as_ptr()),
                0,
                &mut in_sig,
                None,
            )
            .map_err(|e| DisplayError::Backend(format!("WMI GetMethod failed: {e}")))?;
    }
    let in_sig = in_sig.ok_or_else(|| DisplayError::Backend("missing WMI method sig".into()))?;
    let in_params = unsafe {
        in_sig
            .SpawnInstance(0)
            .map_err(|e| DisplayError::Backend(format!("WMI SpawnInstance failed: {e}")))?
    };

    let brightness_u8 = pct.round().clamp(0.0, 100.0) as u8;
    let mut v_timeout = make_variant_i32(0);
    let mut v_brightness = make_variant_u8(brightness_u8);
    unsafe {
        let _ = in_params.Put(PCWSTR(to_wide("Timeout").as_ptr()), 0, &v_timeout, 0);
        let _ = in_params.Put(PCWSTR(to_wide("Brightness").as_ptr()), 0, &v_brightness, 0);
        let _ = VariantClear(&mut v_timeout);
        let _ = VariantClear(&mut v_brightness);
    }

    let escaped = instance_name.replace('\\', "\\\\").replace('\'', "\\'");
    let obj_path = BSTR::from(format!("WmiMonitorBrightnessMethods.InstanceName='{escaped}'"));
    unsafe {
        services
            .ExecMethod(
                &obj_path,
                &method_name,
                WBEM_GENERIC_FLAG_TYPE(0),
                None,
                &in_params,
                None,
                None,
            )
            .map_err(|e| DisplayError::Backend(format!("WmiSetBrightness failed: {e}")))?;
    }
    Ok(())
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn make_variant_u8(val: u8) -> VARIANT {
    VARIANT {
        Anonymous: windows::Win32::System::Variant::VARIANT_0 {
            Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                vt: VT_UI1,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: VARIANT_0_0_0 { bVal: val },
            }),
        },
    }
}

fn make_variant_i32(val: i32) -> VARIANT {
    VARIANT {
        Anonymous: windows::Win32::System::Variant::VARIANT_0 {
            Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                vt: VT_I4,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: VARIANT_0_0_0 { lVal: val },
            }),
        },
    }
}

fn get_wmi_bstr(obj: &IWbemClassObject, prop: &str) -> Option<String> {
    let mut var = VARIANT::default();
    let rc = unsafe { obj.Get(PCWSTR(to_wide(prop).as_ptr()), 0, &mut var, None, None) };
    if rc.is_err() {
        return None;
    }
    let out = unsafe {
        if var.Anonymous.Anonymous.vt == VT_BSTR {
            Some(var.Anonymous.Anonymous.Anonymous.bstrVal.to_string())
        } else {
            None
        }
    };
    unsafe {
        let _ = VariantClear(&mut var);
    }
    out
}

fn get_wmi_u8(obj: &IWbemClassObject, prop: &str) -> Option<u8> {
    let mut var = VARIANT::default();
    let rc = unsafe { obj.Get(PCWSTR(to_wide(prop).as_ptr()), 0, &mut var, None, None) };
    if rc.is_err() {
        return None;
    }
    let out = unsafe {
        let inner = &var.Anonymous.Anonymous;
        if inner.vt == VT_UI1 {
            Some(inner.Anonymous.bVal)
        } else if inner.vt == VT_I4 {
            Some(inner.Anonymous.lVal.clamp(0, 100) as u8)
        } else {
            None
        }
    };
    unsafe {
        let _ = VariantClear(&mut var);
    }
    out
}

unsafe extern "system" fn enum_monitor_cb(
    hmonitor: HMONITOR,
    _hdc: HDC,
    _rect: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let list = unsafe { &mut *(lparam.0 as *mut Vec<GdiMonitorRamp>) };
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = mem::size_of::<MONITORINFOEXW>() as u32;
    if unsafe { GetMonitorInfoW(hmonitor, (&raw mut info).cast()) }.as_bool() {
        let end = info
            .szDevice
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(info.szDevice.len());
        let dev_wide: Vec<u16> = info.szDevice[..end]
            .iter()
            .copied()
            .chain(std::iter::once(0))
            .collect();
        let hdc = unsafe { CreateDCW(PCWSTR(dev_wide.as_ptr()), PCWSTR(dev_wide.as_ptr()), None, None) };
        if !hdc.is_invalid() {
            let mut ramp = [0u16; 256 * 3];
            let ok = unsafe {
                windows::Win32::UI::ColorSystem::GetDeviceGammaRamp(
                    hdc,
                    ramp.as_mut_ptr().cast::<c_void>(),
                )
            }
            .as_bool();
            unsafe {
                let _ = DeleteDC(hdc);
            }
            if ok {
                list.push(GdiMonitorRamp {
                    device_name: dev_wide,
                    original_ramp: ramp,
                });
            }
        }
    }
    BOOL(1)
}

fn enumerate_gdi_ramps() -> Vec<GdiMonitorRamp> {
    let mut list: Vec<GdiMonitorRamp> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_monitor_cb),
            LPARAM((&raw mut list) as isize),
        );
    }
    list
}

fn set_gdi_ramp(device_name: &[u16], ramp: &[u16; 256 * 3]) -> Result<()> {
    let hdc = unsafe {
        CreateDCW(
            PCWSTR(device_name.as_ptr()),
            PCWSTR(device_name.as_ptr()),
            None,
            None,
        )
    };
    if hdc.is_invalid() {
        return Err(DisplayError::Backend("CreateDCW returned invalid HDC".into()));
    }
    let ok = unsafe {
        windows::Win32::UI::ColorSystem::SetDeviceGammaRamp(hdc, ramp.as_ptr().cast::<c_void>())
    }
    .as_bool();
    unsafe {
        let _ = DeleteDC(hdc);
    }
    if ok {
        Ok(())
    } else {
        Err(DisplayError::Unsupported(
            "GDI gamma".into(),
            "driver or HDR mode rejected SetDeviceGammaRamp".into(),
        ))
    }
}

pub struct WindowsDisplayController {
    generation: u64,
    wmi_displays: Vec<WmiDisplay>,
    ddc_monitors: Vec<DdcMonitorEntry>,
    gdi_ramps: Vec<GdiMonitorRamp>,
    overlays: HashMap<String, f32>,
    last_snapshots: Vec<DisplaySnapshot>,
}

impl WindowsDisplayController {
    pub fn new() -> Self {
        let mut ctrl = Self {
            generation: 0,
            wmi_displays: Vec::new(),
            ddc_monitors: Vec::new(),
            gdi_ramps: enumerate_gdi_ramps(),
            overlays: HashMap::new(),
            last_snapshots: Vec::new(),
        };
        let _ = ctrl.refresh_displays();
        ctrl
    }

    fn apply_gamma_or_overlay(
        &mut self,
        id: &str,
        software_factor: f32,
        kelvin: u32,
        preference: BackendPreference,
    ) {
        if preference != BackendPreference::SoftwareOverlay && !self.gdi_ramps.is_empty() {
            let [r, g, b] = build_gamma_ramp_u16(kelvin, software_factor, 256);
            let mut packed = [0u16; 256 * 3];
            packed[..256].copy_from_slice(&r);
            packed[256..512].copy_from_slice(&g);
            packed[512..768].copy_from_slice(&b);

            let mut any_ok = false;
            for target in &self.gdi_ramps {
                if set_gdi_ramp(&target.device_name, &packed).is_ok() {
                    any_ok = true;
                }
            }
            if any_ok {
                self.overlays.remove(id);
                return;
            }
        }

        let alpha = overlay_alpha_from_factor(software_factor);
        if alpha > 0.01 {
            self.overlays.insert(id.to_string(), alpha);
        } else {
            self.overlays.remove(id);
        }
    }
}

impl DisplayController for WindowsDisplayController {
    fn refresh_displays(&mut self) -> Result<Vec<DisplaySnapshot>> {
        self.generation += 1;
        let wmi_entries = read_wmi_displays();
        self.wmi_displays = wmi_entries.iter().map(|(d, _)| d.clone()).collect();
        self.ddc_monitors = enumerate_ddc_monitors();
        if self.gdi_ramps.is_empty() {
            self.gdi_ramps = enumerate_gdi_ramps();
        }
        let has_gamma = !self.gdi_ramps.is_empty();

        let mut snapshots = Vec::new();
        for (disp, cur) in wmi_entries {
            snapshots.push(DisplaySnapshot {
                id: disp.id,
                name: disp.name,
                is_builtin: true,
                generation: self.generation,
                current_hardware_pct: cur,
                capabilities: DisplayCapabilities {
                    supports_builtin_backlight: true,
                    supports_ddc: false,
                    supports_gamma_ramp: has_gamma,
                    supports_overlay: true,
                    supports_color_temp: has_gamma,
                },
            });
        }

        for ddc_mon in &mut self.ddc_monitors {
            let current = read_ddc_brightness(ddc_mon);
            snapshots.push(DisplaySnapshot {
                id: ddc_mon.id.clone(),
                name: ddc_mon.name.clone(),
                is_builtin: false,
                generation: self.generation,
                current_hardware_pct: current,
                capabilities: DisplayCapabilities {
                    supports_builtin_backlight: false,
                    supports_ddc: true,
                    supports_gamma_ramp: has_gamma,
                    supports_overlay: true,
                    supports_color_temp: has_gamma,
                },
            });
        }

        if snapshots.is_empty() {
            snapshots.push(DisplaySnapshot {
                id: "software:primary".to_string(),
                name: "Primary Display (Software Fallback)".to_string(),
                is_builtin: false,
                generation: self.generation,
                current_hardware_pct: None,
                capabilities: DisplayCapabilities {
                    supports_builtin_backlight: false,
                    supports_ddc: false,
                    supports_gamma_ramp: has_gamma,
                    supports_overlay: true,
                    supports_color_temp: has_gamma,
                },
            });
        }

        self.last_snapshots = snapshots.clone();
        Ok(snapshots)
    }

    fn apply_display(
        &mut self,
        id: &str,
        generation: u64,
        hardware_pct: Option<f32>,
        software_factor: f32,
        kelvin: u32,
        preference: BackendPreference,
    ) -> Result<()> {
        if generation != self.generation {
            return Err(DisplayError::StaleTopology(id.to_string()));
        }

        let mut handled = false;
        if let Some(hw) = hardware_pct {
            if let Some(wmi) = self.wmi_displays.iter().find(|w| w.id == id) {
                write_wmi_brightness(&wmi.instance_name, hw)?;
                handled = true;
            } else if let Some(ddc_mon) = self.ddc_monitors.iter_mut().find(|d| d.id == id) {
                write_ddc_brightness(ddc_mon, hw)?;
                handled = true;
            }
        } else if self.wmi_displays.iter().any(|w| w.id == id)
            || self.ddc_monitors.iter().any(|d| d.id == id)
            || id == "software:primary"
        {
            handled = true;
        }

        if !handled {
            return Err(DisplayError::NotFound(id.to_string()));
        }

        if (software_factor - 1.0).abs() > 0.01 || kelvin != 6500 {
            self.apply_gamma_or_overlay(id, software_factor, kelvin, preference);
        } else {
            self.overlays.remove(id);
            for target in &self.gdi_ramps {
                let _ = set_gdi_ramp(&target.device_name, &target.original_ramp);
            }
        }
        Ok(())
    }

    fn is_os_night_light_active(&self) -> bool {
        use windows::Win32::System::Registry::{
            HKEY_CURRENT_USER, KEY_READ, REG_BINARY, REG_VALUE_TYPE, RegCloseKey, RegOpenKeyExW,
            RegQueryValueExW,
        };
        let path = r"Software\Microsoft\Windows\CurrentVersion\CloudStore\Store\DefaultAccount\Current\default$windows.data.bluelightreduction.bluelightreductionstate\windows.data.bluelightreduction.bluelightreductionstate";
        let wide = to_wide(path);
        let mut hkey = windows::Win32::System::Registry::HKEY::default();
        if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(wide.as_ptr()), Some(0), KEY_READ, &mut hkey) }
            != windows::Win32::Foundation::ERROR_SUCCESS
        {
            return false;
        }
        let mut buf = [0u8; 64];
        let mut len = buf.len() as u32;
        let mut ty = REG_VALUE_TYPE::default();
        let rc = unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(to_wide("Data").as_ptr()),
                None,
                Some(&mut ty),
                Some(buf.as_mut_ptr()),
                Some(&mut len),
            )
        };
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        // Windows Night Light binary blob sets byte 18 == 0x15 when active.
        rc == windows::Win32::Foundation::ERROR_SUCCESS
            && ty == REG_BINARY
            && len > 18
            && buf[18] == 0x15
    }

    fn active_overlays(&self) -> Vec<OverlayDirective> {
        self.overlays
            .iter()
            .map(|(monitor_id, &alpha)| OverlayDirective {
                monitor_id: monitor_id.clone(),
                alpha,
            })
            .collect()
    }

    fn restore_all(&mut self) {
        self.overlays.clear();
        for target in &self.gdi_ramps {
            let _ = set_gdi_ramp(&target.device_name, &target.original_ramp);
        }
    }

    fn probe_diagnostics(&mut self) -> Vec<DisplayProbeReport> {
        let _ = self.refresh_displays();
        self.last_snapshots
            .iter()
            .map(|snap| {
                let active_method = if snap.capabilities.supports_builtin_backlight {
                    "WMI Laptop Backlight"
                } else if snap.capabilities.supports_ddc {
                    "DDC/CI (DXVA2)"
                } else if snap.capabilities.supports_gamma_ramp {
                    "Win32 GDI Gamma Ramp"
                } else {
                    "Software Dimming Overlay"
                }
                .to_string();
                DisplayProbeReport {
                    snapshot: snap.clone(),
                    active_method,
                    notes: vec![if snap.capabilities.supports_gamma_ramp {
                        "GDI SetDeviceGammaRamp available".into()
                    } else {
                        "Gamma ramp unavailable (using layered overlay fallback)".into()
                    }],
                }
            })
            .collect()
    }
}

impl Drop for WindowsDisplayController {
    fn drop(&mut self) {
        self.restore_all();
    }
}
