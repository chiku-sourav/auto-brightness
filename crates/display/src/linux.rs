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
use std::ffi::CString;
use std::fs;
use std::io::Write;
use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use wayland_client::protocol::{wl_output, wl_registry};
use wayland_client::{Connection as WaylandConnection, Dispatch, EventQueue, QueueHandle};
use wayland_protocols_wlr::gamma_control::v1::client::{
    zwlr_gamma_control_manager_v1::ZwlrGammaControlManagerV1,
    zwlr_gamma_control_v1::{self, ZwlrGammaControlV1},
};
use x11rb::connection::Connection as X11Connection;
use x11rb::protocol::randr;
use x11rb::rust_connection::RustConnection;

#[derive(Debug, Clone)]
struct BacklightDevice {
    id: String,
    sysfs_name: String,
    display_name: String,
    path: PathBuf,
    max_brightness: u32,
}

#[derive(Debug, Clone)]
struct X11CrtcBackup {
    crtc: randr::Crtc,
    size: usize,
    red: Vec<u16>,
    green: Vec<u16>,
    blue: Vec<u16>,
}

struct X11GammaState {
    conn: RustConnection,
    crtcs: Vec<X11CrtcBackup>,
}

impl X11GammaState {
    fn try_connect() -> Option<Self> {
        let (conn, screen_num) = RustConnection::connect(None).ok()?;
        let root = conn.setup().roots.get(screen_num)?.root;
        let res = randr::get_screen_resources_current(&conn, root)
            .ok()?
            .reply()
            .ok()?;

        let mut crtcs = Vec::new();
        for &crtc in &res.crtcs {
            let size_reply = match randr::get_crtc_gamma_size(&conn, crtc) {
                Ok(c) => match c.reply() {
                    Ok(r) => r,
                    Err(_) => continue,
                },
                Err(_) => continue,
            };
            if size_reply.size < 2 {
                continue;
            }
            if let Ok(cookie) = randr::get_crtc_gamma(&conn, crtc)
                && let Ok(gamma) = cookie.reply()
            {
                crtcs.push(X11CrtcBackup {
                    crtc,
                    size: size_reply.size as usize,
                    red: gamma.red,
                    green: gamma.green,
                    blue: gamma.blue,
                });
            }
        }
        if crtcs.is_empty() {
            return None;
        }
        Some(Self { conn, crtcs })
    }

    fn apply(&self, kelvin: u32, factor: f32) -> Result<()> {
        for crtc in &self.crtcs {
            let [r, g, b] = build_gamma_ramp_u16(kelvin, factor, crtc.size);
            randr::set_crtc_gamma(&self.conn, crtc.crtc, &r, &g, &b)
                .map_err(|e| DisplayError::Backend(format!("X11 RandR gamma failed: {e}")))?
                .check()
                .map_err(|e| DisplayError::Backend(format!("X11 RandR gamma error: {e}")))?;
        }
        let _ = self.conn.flush();
        Ok(())
    }

    fn restore(&self) {
        for crtc in &self.crtcs {
            let _ = randr::set_crtc_gamma(&self.conn, crtc.crtc, &crtc.red, &crtc.green, &crtc.blue);
        }
        let _ = self.conn.flush();
    }
}

struct WlrOutputEntry {
    output: wl_output::WlOutput,
    control: Option<ZwlrGammaControlV1>,
    gamma_size: Option<usize>,
    failed: bool,
}

struct WlrGammaState {
    manager: Option<ZwlrGammaControlManagerV1>,
    outputs: Vec<WlrOutputEntry>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for WlrGammaState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &WaylandConnection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            if interface == "zwlr_gamma_control_manager_v1" {
                let mgr = registry.bind::<ZwlrGammaControlManagerV1, _, _>(name, version.min(1), qh, ());
                state.manager = Some(mgr);
            } else if interface == "wl_output" {
                let output = registry.bind::<wl_output::WlOutput, _, _>(name, version.min(4), qh, ());
                state.outputs.push(WlrOutputEntry {
                    output,
                    control: None,
                    gamma_size: None,
                    failed: false,
                });
            }
        }
    }
}

impl Dispatch<wl_output::WlOutput, ()> for WlrGammaState {
    fn event(
        _: &mut Self,
        _: &wl_output::WlOutput,
        _: wl_output::Event,
        _: &(),
        _: &WaylandConnection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwlrGammaControlManagerV1, ()> for WlrGammaState {
    fn event(
        _: &mut Self,
        _: &ZwlrGammaControlManagerV1,
        _: wayland_protocols_wlr::gamma_control::v1::client::zwlr_gamma_control_manager_v1::Event,
        _: &(),
        _: &WaylandConnection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwlrGammaControlV1, usize> for WlrGammaState {
    fn event(
        state: &mut Self,
        _: &ZwlrGammaControlV1,
        event: zwlr_gamma_control_v1::Event,
        idx: &usize,
        _: &WaylandConnection,
        _: &QueueHandle<Self>,
    ) {
        if let Some(entry) = state.outputs.get_mut(*idx) {
            match event {
                zwlr_gamma_control_v1::Event::GammaSize { size } => {
                    entry.gamma_size = Some(size as usize);
                }
                zwlr_gamma_control_v1::Event::Failed => {
                    entry.failed = true;
                }
                _ => {}
            }
        }
    }
}

struct WaylandGammaSession {
    conn: WaylandConnection,
    queue: EventQueue<WlrGammaState>,
    state: WlrGammaState,
}

impl WaylandGammaSession {
    fn try_connect() -> Option<Self> {
        let conn = WaylandConnection::connect_to_env().ok()?;
        let display = conn.display();
        let mut queue = conn.new_event_queue();
        let qh = queue.handle();
        let mut state = WlrGammaState {
            manager: None,
            outputs: Vec::new(),
        };
        let _registry = display.get_registry(&qh, ());
        queue.roundtrip(&mut state).ok()?;

        let manager = state.manager.as_ref()?.clone();
        if state.outputs.is_empty() {
            return None;
        }
        for (idx, entry) in state.outputs.iter_mut().enumerate() {
            let ctrl = manager.get_gamma_control(&entry.output, &qh, idx);
            entry.control = Some(ctrl);
        }
        queue.roundtrip(&mut state).ok()?;

        if state.outputs.iter().any(|o| o.gamma_size.is_some() && !o.failed) {
            Some(Self { conn, queue, state })
        } else {
            None
        }
    }

    fn apply(&mut self, kelvin: u32, factor: f32) -> Result<()> {
        for entry in &self.state.outputs {
            if entry.failed {
                continue;
            }
            let (Some(ctrl), Some(size)) = (&entry.control, entry.gamma_size) else {
                continue;
            };
            let [r, g, b] = build_gamma_ramp_u16(kelvin, factor, size);
            let fd = write_gamma_memfd(&r, &g, &b)?;
            ctrl.set_gamma(fd.as_fd());
        }
        self.queue
            .roundtrip(&mut self.state)
            .map_err(|e| DisplayError::Backend(format!("Wayland gamma dispatch failed: {e}")))?;
        let _ = self.conn.flush();
        Ok(())
    }

    fn restore(&mut self) {
        for entry in &mut self.state.outputs {
            if let Some(ctrl) = entry.control.take() {
                ctrl.destroy();
            }
        }
        let _ = self.queue.roundtrip(&mut self.state);
        if let Some(mgr) = &self.state.manager {
            let qh = self.queue.handle();
            for (idx, entry) in self.state.outputs.iter_mut().enumerate() {
                if !entry.failed {
                    entry.control = Some(mgr.get_gamma_control(&entry.output, &qh, idx));
                }
            }
            let _ = self.queue.roundtrip(&mut self.state);
        }
    }
}

fn write_gamma_memfd(r: &[u16], g: &[u16], b: &[u16]) -> Result<OwnedFd> {
    let cname = CString::new("ab-gamma").unwrap();
    let raw_fd = unsafe { libc::syscall(libc::SYS_memfd_create, cname.as_ptr(), libc::MFD_CLOEXEC) };
    if raw_fd < 0 {
        return Err(DisplayError::Io(std::io::Error::last_os_error()));
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw_fd as i32) };
    let mut file = fs::File::from(fd);

    let mut bytes = Vec::with_capacity((r.len() + g.len() + b.len()) * 2);
    for slice in [r, g, b] {
        for &val in slice {
            bytes.extend_from_slice(&val.to_ne_bytes());
        }
    }
    file.write_all(&bytes)?;
    Ok(OwnedFd::from(file))
}

pub struct LinuxDisplayController {
    generation: u64,
    backlights: Vec<BacklightDevice>,
    ddc_monitors: Vec<DdcMonitorEntry>,
    x11_gamma: Option<X11GammaState>,
    wlr_gamma: Option<WaylandGammaSession>,
    has_wl_gammarelay: bool,
    overlays: HashMap<String, f32>,
    last_snapshots: Vec<DisplaySnapshot>,
}

impl LinuxDisplayController {
    pub fn new() -> Self {
        let is_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
        let wlr_gamma = if is_wayland {
            WaylandGammaSession::try_connect()
        } else {
            None
        };
        let x11_gamma = if !is_wayland || wlr_gamma.is_none() && std::env::var_os("DISPLAY").is_some()
        {
            if is_wayland {
                None
            } else {
                X11GammaState::try_connect()
            }
        } else {
            None
        };
        let has_wl_gammarelay = is_wayland && check_wl_gammarelay_available();

        let mut controller = Self {
            generation: 0,
            backlights: Vec::new(),
            ddc_monitors: Vec::new(),
            x11_gamma,
            wlr_gamma,
            has_wl_gammarelay,
            overlays: HashMap::new(),
            last_snapshots: Vec::new(),
        };
        let _ = controller.refresh_displays();
        controller
    }

    fn discover_backlights() -> Vec<BacklightDevice> {
        let mut out = Vec::new();
        let Ok(entries) = fs::read_dir("/sys/class/backlight") else {
            return out;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let sysfs_name = entry.file_name().to_string_lossy().into_owned();
            let Some(max_brightness) = read_sysfs_u32(&path.join("max_brightness")) else {
                continue;
            };
            if max_brightness == 0 {
                continue;
            }
            let display_name = format!("Built-in Display ({sysfs_name})");
            out.push(BacklightDevice {
                id: format!("backlight:{sysfs_name}"),
                sysfs_name,
                display_name,
                path,
                max_brightness,
            });
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    fn read_backlight_pct(dev: &BacklightDevice) -> Option<f32> {
        let raw = read_sysfs_u32(&dev.path.join("brightness"))
            .or_else(|| read_sysfs_u32(&dev.path.join("actual_brightness")))?;
        Some((raw as f32 / dev.max_brightness as f32 * 100.0).clamp(0.0, 100.0))
    }

    fn write_backlight_pct(dev: &BacklightDevice, pct: f32) -> Result<()> {
        let clamped = pct.clamp(0.0, 100.0);
        let raw = ((clamped / 100.0) * dev.max_brightness as f32)
            .round()
            .clamp(0.0, dev.max_brightness as f32) as u32;

        // Try systemd-logind D-Bus first (works cleanly without root or custom udev rules).
        if set_brightness_via_logind(&dev.sysfs_name, raw).is_ok() {
            return Ok(());
        }

        // Fall back to direct sysfs write if permissions/udev allow it.
        fs::write(dev.path.join("brightness"), raw.to_string()).map_err(|e| {
            DisplayError::PermissionDenied(
                dev.id.clone(),
                format!("logind SetBrightness unavailable and sysfs write failed: {e}"),
            )
        })
    }

    fn supports_gamma(&self) -> bool {
        self.wlr_gamma.is_some() || self.x11_gamma.is_some() || self.has_wl_gammarelay
    }

    fn apply_software_gamma_or_overlay(
        &mut self,
        monitor_id: &str,
        software_factor: f32,
        kelvin: u32,
        preference: BackendPreference,
    ) -> Result<()> {
        let prefer_overlay = preference == BackendPreference::SoftwareOverlay;
        if !prefer_overlay {
            if let Some(wlr) = &mut self.wlr_gamma {
                self.overlays.remove(monitor_id);
                return wlr.apply(kelvin, software_factor);
            }
            if let Some(x11) = &self.x11_gamma {
                self.overlays.remove(monitor_id);
                return x11.apply(kelvin, software_factor);
            }
            if self.has_wl_gammarelay && apply_wl_gammarelay(kelvin, software_factor).is_ok() {
                self.overlays.remove(monitor_id);
                return Ok(());
            }
        }

        // Overlay dimming fallback when gamma protocols aren't exposed (e.g. KDE/GNOME Wayland).
        let alpha = overlay_alpha_from_factor(software_factor);
        if alpha > 0.01 {
            self.overlays.insert(monitor_id.to_string(), alpha);
        } else {
            self.overlays.remove(monitor_id);
        }
        Ok(())
    }
}

impl DisplayController for LinuxDisplayController {
    fn refresh_displays(&mut self) -> Result<Vec<DisplaySnapshot>> {
        self.generation += 1;
        self.backlights = Self::discover_backlights();
        self.ddc_monitors = enumerate_ddc_monitors();
        let supports_gamma = self.supports_gamma();

        let mut snapshots = Vec::new();
        for bl in &self.backlights {
            snapshots.push(DisplaySnapshot {
                id: bl.id.clone(),
                name: bl.display_name.clone(),
                is_builtin: true,
                generation: self.generation,
                current_hardware_pct: Self::read_backlight_pct(bl),
                capabilities: DisplayCapabilities {
                    supports_builtin_backlight: true,
                    supports_ddc: false,
                    supports_gamma_ramp: supports_gamma,
                    supports_overlay: true,
                    supports_color_temp: supports_gamma,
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
                    supports_gamma_ramp: supports_gamma,
                    supports_overlay: true,
                    supports_color_temp: supports_gamma,
                },
            });
        }

        // Guarantee at least a software-dimmable virtual primary entry when no hardware panel/DDC is accessible.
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
                    supports_gamma_ramp: supports_gamma,
                    supports_overlay: true,
                    supports_color_temp: supports_gamma,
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
        if let Some(hw_pct) = hardware_pct {
            if let Some(bl) = self.backlights.iter().find(|b| b.id == id) {
                Self::write_backlight_pct(bl, hw_pct)?;
                handled = true;
            } else if let Some(ddc_mon) = self.ddc_monitors.iter_mut().find(|d| d.id == id) {
                write_ddc_brightness(ddc_mon, hw_pct)?;
                handled = true;
            }
        } else if self.backlights.iter().any(|b| b.id == id)
            || self.ddc_monitors.iter().any(|d| d.id == id)
            || id == "software:primary"
        {
            handled = true;
        }

        if !handled {
            return Err(DisplayError::NotFound(id.to_string()));
        }

        if (software_factor - 1.0).abs() > 0.01 || kelvin != 6500 {
            self.apply_software_gamma_or_overlay(id, software_factor, kelvin, preference)?;
        } else {
            self.overlays.remove(id);
            if let Some(wlr) = &mut self.wlr_gamma {
                let _ = wlr.apply(6500, 1.0);
            } else if let Some(x11) = &self.x11_gamma {
                x11.restore();
            } else if self.has_wl_gammarelay {
                let _ = apply_wl_gammarelay(6500, 1.0);
            }
        }
        Ok(())
    }

    fn is_os_night_light_active(&self) -> bool {
        check_kde_night_light_active() || check_gnome_night_light_active()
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
        if let Some(x11) = &self.x11_gamma {
            x11.restore();
        }
        if let Some(wlr) = &mut self.wlr_gamma {
            wlr.restore();
        }
        if self.has_wl_gammarelay {
            let _ = apply_wl_gammarelay(6500, 1.0);
        }
    }

    fn probe_diagnostics(&mut self) -> Vec<DisplayProbeReport> {
        let _ = self.refresh_displays();
        let i2c_notes = inspect_linux_i2c_permissions();
        let session_note = if self.wlr_gamma.is_some() {
            "Wayland wlroots gamma control active (zwlr_gamma_control_manager_v1)".to_string()
        } else if self.x11_gamma.is_some() {
            "X11 RandR gamma control active".to_string()
        } else if self.has_wl_gammarelay {
            "wl-gammarelay D-Bus color/gamma relay detected".to_string()
        } else {
            let de = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_else(|_| "unknown".into());
            format!(
                "Wayland compositor ({de}) does not expose wlr-gamma-control; software dimming uses overlay fallback"
            )
        };

        self.last_snapshots
            .iter()
            .map(|snap| {
                let active_method = if snap.capabilities.supports_builtin_backlight {
                    "sysfs/logind Backlight"
                } else if snap.capabilities.supports_ddc {
                    "DDC/CI (i2c-dev)"
                } else if snap.capabilities.supports_gamma_ramp {
                    "Software Gamma LUT"
                } else {
                    "Software Dimming Overlay"
                }
                .to_string();

                let mut notes = vec![session_note.clone()];
                if !snap.capabilities.supports_builtin_backlight {
                    notes.extend(i2c_notes.clone());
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

impl Drop for LinuxDisplayController {
    fn drop(&mut self) {
        self.restore_all();
    }
}

fn read_sysfs_u32(path: &Path) -> Option<u32> {
    fs::read_to_string(path).ok()?.trim().parse::<u32>().ok()
}

fn set_brightness_via_logind(backlight_name: &str, value: u32) -> std::result::Result<(), String> {
    let conn = zbus::blocking::Connection::system().map_err(|e| e.to_string())?;
    conn.call_method(
        Some("org.freedesktop.login1"),
        "/org/freedesktop/login1/session/auto",
        Some("org.freedesktop.login1.Session"),
        "SetBrightness",
        &("backlight", backlight_name, value),
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

fn read_session_bool_prop(dest: &str, path: &str, iface: &str, prop: &str) -> bool {
    let Ok(conn) = zbus::blocking::Connection::session() else {
        return false;
    };
    let Ok(dbus) = zbus::blocking::fdo::DBusProxy::new(&conn) else {
        return false;
    };
    let Ok(bus_name) = zbus::names::BusName::try_from(dest) else {
        return false;
    };
    if !dbus.name_has_owner(bus_name).unwrap_or(false) {
        return false;
    }
    let Ok(proxy) = zbus::blocking::proxy::Builder::<zbus::blocking::Proxy<'_>>::new(&conn)
        .destination(dest)
        .and_then(|b| b.path(path))
        .and_then(|b| b.interface(iface))
        .map(|b| b.cache_properties(zbus::proxy::CacheProperties::No))
        .and_then(|b| b.build())
    else {
        return false;
    };
    proxy.get_property::<bool>(prop).unwrap_or(false)
}

fn check_kde_night_light_active() -> bool {
    read_session_bool_prop(
        "org.kde.KWin.NightLight",
        "/org/kde/KWin/NightLight",
        "org.kde.KWin.NightLight",
        "running",
    )
}

fn check_gnome_night_light_active() -> bool {
    read_session_bool_prop(
        "org.gnome.SettingsDaemon.Color",
        "/org/gnome/SettingsDaemon/Color",
        "org.gnome.SettingsDaemon.Color",
        "NightLightActive",
    )
}

fn check_wl_gammarelay_available() -> bool {
    let Ok(conn) = zbus::blocking::Connection::session() else {
        return false;
    };
    let Ok(proxy) = zbus::blocking::fdo::DBusProxy::new(&conn) else {
        return false;
    };
    let Ok(name) = zbus::names::BusName::try_from("rs.wl-gammarelay") else {
        return false;
    };
    proxy.name_has_owner(name).unwrap_or(false)
}

fn apply_wl_gammarelay(kelvin: u32, factor: f32) -> std::result::Result<(), String> {
    let conn = zbus::blocking::Connection::session().map_err(|e| e.to_string())?;
    let proxy = zbus::blocking::Proxy::new(&conn, "rs.wl-gammarelay", "/", "rs.wl.gammarelay")
        .map_err(|e| e.to_string())?;
    proxy
        .set_property("Temperature", kelvin.clamp(1900, 10_000) as u16)
        .map_err(|e| e.to_string())?;
    proxy
        .set_property("Brightness", f64::from(factor.clamp(0.1, 1.0)))
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn inspect_linux_i2c_permissions() -> Vec<String> {
    let mut notes = Vec::new();
    let Ok(entries) = fs::read_dir("/dev") else {
        return notes;
    };
    let mut found_i2c = 0usize;
    let mut rw_i2c = 0usize;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.starts_with("i2c-") {
            continue;
        }
        found_i2c += 1;
        if fs::OpenOptions::new().read(true).write(true).open(entry.path()).is_ok() {
            rw_i2c += 1;
        }
    }
    if found_i2c == 0 {
        notes.push("No /dev/i2c-* nodes found (load kernel module `i2c-dev` for DDC/CI).".into());
    } else if rw_i2c == 0 {
        notes.push(format!(
            "{found_i2c} /dev/i2c-* devices exist but none are writable; install udev rule or join `i2c` group."
        ));
    } else {
        notes.push(format!("{rw_i2c}/{found_i2c} /dev/i2c-* buses are accessible for DDC/CI."));
    }
    notes
}
