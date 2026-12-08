use crate::error::{PlatformError, Result};
use auto_launch::{AutoLaunch, AutoLaunchBuilder};
use std::ffi::OsString;
use std::path::PathBuf;

#[cfg(target_os = "linux")]
use auto_launch::LinuxLaunchMode;
#[cfg(target_os = "macos")]
use auto_launch::MacOSLaunchMode;
#[cfg(target_os = "windows")]
use auto_launch::WindowsEnableMode;

fn resolve_launch_executable_with(
    appimage_env: Option<OsString>,
    current_exe: std::io::Result<PathBuf>,
) -> Result<String> {
    #[cfg(target_os = "linux")]
    if let Some(appimage_val) = appimage_env {
        let p = PathBuf::from(&appimage_val);
        if !appimage_val.is_empty() && p.is_absolute() {
            return p
                .into_os_string()
                .into_string()
                .map_err(|_| PlatformError::Autostart("non-UTF8 APPIMAGE path".into()));
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = appimage_env;

    let exe_path = current_exe.map_err(|e| PlatformError::Autostart(e.to_string()))?;
    exe_path
        .into_os_string()
        .into_string()
        .map_err(|_| PlatformError::Autostart("non-UTF8 executable path".into()))
}

fn build_auto_launch() -> Result<AutoLaunch> {
    let exe_str =
        resolve_launch_executable_with(std::env::var_os("APPIMAGE"), std::env::current_exe())?;

    let mut builder = AutoLaunchBuilder::new();
    builder
        .set_app_name("auto-brightness")
        .set_app_path(&exe_str)
        .set_args(&["--minimized"]);

    #[cfg(target_os = "linux")]
    builder.set_linux_launch_mode(LinuxLaunchMode::XdgAutostart);

    #[cfg(target_os = "windows")]
    builder.set_windows_enable_mode(WindowsEnableMode::CurrentUser);

    #[cfg(target_os = "macos")]
    builder.set_macos_launch_mode(MacOSLaunchMode::LaunchAgent);

    builder
        .build()
        .map_err(|e| PlatformError::Autostart(e.to_string()))
}

pub fn is_autostart_enabled() -> Result<bool> {
    let auto = build_auto_launch()?;
    auto.is_enabled()
        .map_err(|e| PlatformError::Autostart(e.to_string()))
}

pub fn sync_autostart(enabled: bool) -> Result<()> {
    let auto = build_auto_launch()?;
    let currently = auto
        .is_enabled()
        .map_err(|e| PlatformError::Autostart(e.to_string()))?;
    if enabled && !currently {
        auto.enable()
            .map_err(|e| PlatformError::Autostart(e.to_string()))?;
    } else if !enabled && currently {
        auto.disable()
            .map_err(|e| PlatformError::Autostart(e.to_string()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_current_exe_when_not_in_appimage() {
        let resolved = resolve_launch_executable_with(
            None,
            Ok(PathBuf::from("/usr/bin/auto-brightness")),
        )
        .unwrap();
        assert_eq!(resolved, "/usr/bin/auto-brightness");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn prefers_appimage_env_path_over_ephemeral_mount_exe() {
        let resolved = resolve_launch_executable_with(
            Some(OsString::from("/home/user/Applications/Auto-Brightness.AppImage")),
            Ok(PathBuf::from("/tmp/.mount_auto-b12345/usr/bin/auto-brightness")),
        )
        .unwrap();
        assert_eq!(
            resolved,
            "/home/user/Applications/Auto-Brightness.AppImage"
        );
    }
}
