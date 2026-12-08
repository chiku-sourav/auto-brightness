use ab_core::PowerSource;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

static LID_HINT_CLOSED: AtomicBool = AtomicBool::new(false);

pub fn set_lid_closed_hint(closed: bool) {
    LID_HINT_CLOSED.store(closed, Ordering::Relaxed);
}

/// Detect whether the device is currently running on AC power or battery.
pub fn read_power_source() -> PowerSource {
    let Ok(manager) = starship_battery::Manager::new() else {
        return PowerSource::Ac;
    };
    let Ok(batteries) = manager.batteries() else {
        return PowerSource::Ac;
    };

    let mut saw_battery = false;
    let mut any_discharging = false;
    for bat in batteries.flatten() {
        saw_battery = true;
        match bat.state() {
            starship_battery::State::Discharging => {
                any_discharging = true;
            }
            starship_battery::State::Charging
            | starship_battery::State::Full
            | starship_battery::State::Paused => {
                return PowerSource::Ac;
            }
            _ => {}
        }
    }

    if !saw_battery {
        PowerSource::Ac
    } else if any_discharging {
        PowerSource::Battery
    } else {
        PowerSource::Unknown
    }
}

/// Check whether the laptop lid is closed.
pub fn is_lid_closed() -> bool {
    if LID_HINT_CLOSED.load(Ordering::Relaxed) {
        return true;
    }

    #[cfg(target_os = "linux")]
    {
        if linux_lid_closed() {
            return true;
        }
    }

    #[cfg(target_os = "macos")]
    {
        if macos_clamshell_closed() {
            return true;
        }
    }

    false
}

#[cfg(target_os = "linux")]
fn linux_lid_closed() -> bool {
    if let Ok(entries) = std::fs::read_dir("/proc/acpi/button/lid") {
        for entry in entries.flatten() {
            let state_path = entry.path().join("state");
            if let Ok(text) = std::fs::read_to_string(state_path)
                && text.to_ascii_lowercase().contains("closed")
            {
                return true;
            }
        }
    }

    if let Ok(conn) = zbus::blocking::Connection::system()
        && let Ok(dbus) = zbus::blocking::fdo::DBusProxy::new(&conn)
        && let Ok(name) = zbus::names::BusName::try_from("org.freedesktop.UPower")
        && dbus.name_has_owner(name).unwrap_or(false)
        && let Ok(proxy) = zbus::blocking::proxy::Builder::<zbus::blocking::Proxy<'_>>::new(&conn)
            .destination("org.freedesktop.UPower")
            .and_then(|b| b.path("/org/freedesktop/UPower"))
            .and_then(|b| b.interface("org.freedesktop.UPower"))
            .map(|b| b.cache_properties(zbus::proxy::CacheProperties::No))
            .and_then(|b| b.build())
        && let Ok(closed) = proxy.get_property::<bool>("LidIsClosed")
    {
        return closed;
    }

    false
}

#[cfg(target_os = "macos")]
fn macos_clamshell_closed() -> bool {
    use core_foundation::base::{CFRelease, CFTypeRef, TCFType};
    use core_foundation::boolean::CFBoolean;
    use core_foundation::string::CFString;
    use libloading::{Library, Symbol};
    use std::ffi::{CString, c_char, c_void};

    type IoServiceMatchingFn = unsafe extern "C" fn(*const c_char) -> *const c_void;
    type IoServiceGetMatchingServiceFn = unsafe extern "C" fn(u32, *const c_void) -> u32;
    type IoRegistryCreateCfPropFn =
        unsafe extern "C" fn(u32, CFTypeRef, CFTypeRef, u32) -> CFTypeRef;
    type IoObjectReleaseFn = unsafe extern "C" fn(u32) -> i32;

    unsafe {
        let Ok(lib) = Library::new("/System/Library/Frameworks/IOKit.framework/Versions/A/IOKit")
        else {
            return false;
        };
        let Ok(matching): Result<Symbol<IoServiceMatchingFn>, _> = lib.get(b"IOServiceMatching\0")
        else {
            return false;
        };
        let Ok(get_service): Result<Symbol<IoServiceGetMatchingServiceFn>, _> =
            lib.get(b"IOServiceGetMatchingService\0")
        else {
            return false;
        };
        let Ok(get_prop): Result<Symbol<IoRegistryCreateCfPropFn>, _> =
            lib.get(b"IORegistryEntryCreateCFProperty\0")
        else {
            return false;
        };
        let Ok(release): Result<Symbol<IoObjectReleaseFn>, _> = lib.get(b"IOObjectRelease\0")
        else {
            return false;
        };

        let cname = CString::new("IOPMrootDomain").unwrap();
        let dict = matching(cname.as_ptr());
        if dict.is_null() {
            return false;
        }
        let service = get_service(0, dict);
        if service == 0 {
            return false;
        }
        let key = CFString::new("AppleClamshellState");
        let prop = get_prop(service, key.as_CFTypeRef(), std::ptr::null(), 0);
        release(service);
        if prop.is_null() {
            return false;
        }
        let bool_ref = CFBoolean::wrap_under_create_rule(prop.cast());
        let closed: bool = bool_ref.into();
        let _ = CFRelease;
        closed
    }
}

/// Cross-platform system sleep/resume detector using wall-clock vs monotonic drift.
#[derive(Debug, Clone)]
pub struct SleepWakeDetector {
    last_wall: SystemTime,
    last_mono: Instant,
    drift_threshold: Duration,
}

impl Default for SleepWakeDetector {
    fn default() -> Self {
        Self::new(Duration::from_secs(12))
    }
}

impl SleepWakeDetector {
    pub fn new(drift_threshold: Duration) -> Self {
        Self {
            last_wall: SystemTime::now(),
            last_mono: Instant::now(),
            drift_threshold,
        }
    }

    /// Returns `true` if a sleep/resume jump occurred since the previous poll.
    pub fn poll_woke_from_sleep(&mut self) -> bool {
        let now_wall = SystemTime::now();
        let now_mono = Instant::now();

        let woke = Self::check_jump(
            self.last_wall,
            now_wall,
            self.last_mono,
            now_mono,
            self.drift_threshold,
        );

        self.last_wall = now_wall;
        self.last_mono = now_mono;
        woke
    }

    pub fn check_jump(
        prev_wall: SystemTime,
        now_wall: SystemTime,
        prev_mono: Instant,
        now_mono: Instant,
        threshold: Duration,
    ) -> bool {
        let Ok(wall_elapsed) = now_wall.duration_since(prev_wall) else {
            return false;
        };
        let mono_elapsed = now_mono.saturating_duration_since(prev_mono);
        wall_elapsed.saturating_sub(mono_elapsed) >= threshold
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sleep_detector_flags_wall_clock_jump() {
        let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
        let t1 = t0 + Duration::from_secs(120);
        let m0 = Instant::now();
        let m1 = m0 + Duration::from_secs(2);
        assert!(SleepWakeDetector::check_jump(
            t0,
            t1,
            m0,
            m1,
            Duration::from_secs(12)
        ));
    }

    #[test]
    fn sleep_detector_ignores_normal_tick() {
        let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
        let t1 = t0 + Duration::from_secs(5);
        let m0 = Instant::now();
        let m1 = m0 + Duration::from_secs(5);
        assert!(!SleepWakeDetector::check_jump(
            t0,
            t1,
            m0,
            m1,
            Duration::from_secs(12)
        ));
    }
}
