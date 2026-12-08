use crate::ddc_shared::{
    DdcMonitorEntry, enumerate_ddc_monitors, read_ddc_brightness, write_ddc_brightness,
};
use crate::error::{DisplayError, Result};
use crate::types::{DisplayController, DisplayProbeReport, OverlayDirective};
use ab_core::{
    BackendPreference, DisplayCapabilities, DisplaySnapshot, build_gamma_ramp_f32,
    overlay_alpha_from_factor,
};
use core_graphics::display::CGDisplay;
use libloading::{Library, Symbol};
use std::collections::HashMap;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGGetDisplayTransferByTable(
        display: u32,
        capacity: u32,
        red_table: *mut f32,
        green_table: *mut f32,
        blue_table: *mut f32,
        sample_count: *mut u32,
    ) -> i32;

    fn CGSetDisplayTransferByTable(
        display: u32,
        table_size: u32,
        red_table: *const f32,
        green_table: *const f32,
        blue_table: *const f32,
    ) -> i32;

    fn CGDisplayRestoreColorSyncSettings();
}

type DisplayServicesGetBrightnessFn = unsafe extern "C" fn(u32, *mut f32) -> i32;
type DisplayServicesSetBrightnessFn = unsafe extern "C" fn(u32, f32) -> i32;

struct DisplayServicesApi {
    _lib: Library,
    get_fn: DisplayServicesGetBrightnessFn,
    set_fn: DisplayServicesSetBrightnessFn,
}

impl DisplayServicesApi {
    fn load() -> Option<Self> {
        unsafe {
            let lib = Library::new(
                "/System/Library/PrivateFrameworks/DisplayServices.framework/Versions/A/DisplayServices",
            )
            .ok()?;
            let get_sym: Symbol<DisplayServicesGetBrightnessFn> =
                lib.get(b"DisplayServicesGetBrightness\0").ok()?;
            let set_sym: Symbol<DisplayServicesSetBrightnessFn> =
                lib.get(b"DisplayServicesSetBrightness\0").ok()?;
            Some(Self {
                get_fn: *get_sym,
                set_fn: *set_sym,
                _lib: lib,
            })
        }
    }

    fn get_brightness(&self, display_id: u32) -> Option<f32> {
        let mut val = 0.0_f32;
        let rc = unsafe { (self.get_fn)(display_id, &mut val) };
        if rc == 0 {
            Some((val * 100.0).clamp(0.0, 100.0))
        } else {
            None
        }
    }

    fn set_brightness(&self, display_id: u32, pct: f32) -> Result<()> {
        let clamped = (pct / 100.0).clamp(0.0, 1.0);
        let rc = unsafe { (self.set_fn)(display_id, clamped) };
        if rc == 0 {
            Ok(())
        } else {
            Err(DisplayError::Backend(format!(
                "DisplayServicesSetBrightness failed with status {rc}"
            )))
        }
    }
}

#[derive(Clone)]
struct BuiltinMacDisplay {
    id: String,
    cg_id: u32,
    name: String,
}

pub struct MacosDisplayController {
    generation: u64,
    display_services: Option<DisplayServicesApi>,
    builtin_displays: Vec<BuiltinMacDisplay>,
    ddc_monitors: Vec<DdcMonitorEntry>,
    gamma_display_ids: Vec<u32>,
    overlays: HashMap<String, f32>,
    last_snapshots: Vec<DisplaySnapshot>,
}

impl MacosDisplayController {
    pub fn new() -> Self {
        let mut ctrl = Self {
            generation: 0,
            display_services: DisplayServicesApi::load(),
            builtin_displays: Vec::new(),
            ddc_monitors: Vec::new(),
            gamma_display_ids: Vec::new(),
            overlays: HashMap::new(),
            last_snapshots: Vec::new(),
        };
        let _ = ctrl.refresh_displays();
        ctrl
    }

    fn apply_gamma_for_display(&self, cg_id: u32, factor: f32, kelvin: u32) -> Result<()> {
        let [r, g, b] = build_gamma_ramp_f32(kelvin, factor, 256);
        let rc = unsafe { CGSetDisplayTransferByTable(cg_id, 256, r.as_ptr(), g.as_ptr(), b.as_ptr()) };
        if rc == 0 {
            Ok(())
        } else {
            Err(DisplayError::Backend(format!(
                "CGSetDisplayTransferByTable failed with status {rc}"
            )))
        }
    }
}

impl DisplayController for MacosDisplayController {
    fn refresh_displays(&mut self) -> Result<Vec<DisplaySnapshot>> {
        self.generation += 1;
        self.builtin_displays.clear();
        self.gamma_display_ids.clear();

        let active_ids = CGDisplay::active_displays().unwrap_or_default();
        self.ddc_monitors = enumerate_ddc_monitors();

        let mut snapshots = Vec::new();
        for cg_id in active_ids {
            self.gamma_display_ids.push(cg_id);
            let cg = CGDisplay::new(cg_id);
            if cg.is_builtin() {
                let id = format!("apple:{cg_id}");
                let current_hw = self
                    .display_services
                    .as_ref()
                    .and_then(|ds| ds.get_brightness(cg_id));
                let can_hw = current_hw.is_some();
                let name = "Built-in Retina Display".to_string();
                self.builtin_displays.push(BuiltinMacDisplay {
                    id: id.clone(),
                    cg_id,
                    name: name.clone(),
                });
                snapshots.push(DisplaySnapshot {
                    id,
                    name,
                    is_builtin: true,
                    generation: self.generation,
                    current_hardware_pct: current_hw,
                    capabilities: DisplayCapabilities {
                        supports_builtin_backlight: can_hw,
                        supports_ddc: false,
                        supports_gamma_ramp: true,
                        supports_overlay: true,
                        supports_color_temp: true,
                    },
                });
            }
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
                    supports_gamma_ramp: !self.gamma_display_ids.is_empty(),
                    supports_overlay: true,
                    supports_color_temp: !self.gamma_display_ids.is_empty(),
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
                    supports_gamma_ramp: !self.gamma_display_ids.is_empty(),
                    supports_overlay: true,
                    supports_color_temp: !self.gamma_display_ids.is_empty(),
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

        let mut target_cg_id = None;
        let mut handled = false;
        if let Some(builtin) = self.builtin_displays.iter().find(|b| b.id == id) {
            target_cg_id = Some(builtin.cg_id);
            if let Some(hw) = hardware_pct
                && let Some(ds) = &self.display_services
            {
                ds.set_brightness(builtin.cg_id, hw)?;
            }
            handled = true;
        } else if let Some(ddc_mon) = self.ddc_monitors.iter_mut().find(|d| d.id == id) {
            if let Some(hw) = hardware_pct {
                write_ddc_brightness(ddc_mon, hw)?;
            }
            handled = true;
        } else if id == "software:primary" {
            handled = true;
        }

        if !handled {
            return Err(DisplayError::NotFound(id.to_string()));
        }

        if (software_factor - 1.0).abs() > 0.01 || kelvin != 6500 {
            if preference != BackendPreference::SoftwareOverlay {
                if let Some(cg_id) = target_cg_id {
                    self.overlays.remove(id);
                    return self.apply_gamma_for_display(cg_id, software_factor, kelvin);
                } else if !self.gamma_display_ids.is_empty() {
                    for &cg_id in &self.gamma_display_ids {
                        let _ = self.apply_gamma_for_display(cg_id, software_factor, kelvin);
                    }
                    self.overlays.remove(id);
                    return Ok(());
                }
            }
            let alpha = overlay_alpha_from_factor(software_factor);
            if alpha > 0.01 {
                self.overlays.insert(id.to_string(), alpha);
            } else {
                self.overlays.remove(id);
            }
        } else {
            self.overlays.remove(id);
            unsafe {
                CGDisplayRestoreColorSyncSettings();
            }
        }
        Ok(())
    }

    fn is_os_night_light_active(&self) -> bool {
        // Probe ColorSync transfer table asymmetry as a non-invasive fallback indicator
        // when CoreBrightness private APIs aren't queried directly.
        let Some(&main_id) = self.gamma_display_ids.first() else {
            return false;
        };
        let mut r = [0.0_f32; 256];
        let mut g = [0.0_f32; 256];
        let mut b = [0.0_f32; 256];
        let mut count = 0u32;
        let rc = unsafe {
            CGGetDisplayTransferByTable(
                main_id,
                256,
                r.as_mut_ptr(),
                g.as_mut_ptr(),
                b.as_mut_ptr(),
                &mut count,
            )
        };
        if rc == 0 && count > 16 {
            let idx = (count as usize) - 1;
            // Noticeable blue attenuation while red stays near 1.0 indicates Night Shift / f.lux.
            r[idx] > 0.90 && b[idx] < r[idx] * 0.88
        } else {
            false
        }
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
        unsafe {
            CGDisplayRestoreColorSyncSettings();
        }
    }

    fn probe_diagnostics(&mut self) -> Vec<DisplayProbeReport> {
        let _ = self.refresh_displays();
        let ds_ok = self.display_services.is_some();
        self.last_snapshots
            .iter()
            .map(|snap| {
                let active_method = if snap.capabilities.supports_builtin_backlight {
                    "macOS DisplayServices"
                } else if snap.capabilities.supports_ddc {
                    "DDC/CI (ddc-macos IOKit/IOAVService)"
                } else {
                    "CoreGraphics Gamma / Overlay"
                }
                .to_string();
                let mut notes = Vec::new();
                if snap.is_builtin && !ds_ok {
                    notes.push(
                        "DisplayServices private framework unavailable; falling back to CoreGraphics gamma"
                            .into(),
                    );
                }
                DisplayProbeReport {
                    snapshot: snap.clone(),
                    active_method,
                    notes,
                }
            })
            .collect()
    }
}

impl Drop for MacosDisplayController {
    fn drop(&mut self) {
        self.restore_all();
    }
}
