use crate::error::{PlatformError, Result};
use auto_launch::{AutoLaunch, AutoLaunchBuilder};

#[cfg(target_os = "linux")]
use auto_launch::LinuxLaunchMode;
#[cfg(target_os = "macos")]
use auto_launch::MacOSLaunchMode;
#[cfg(target_os = "windows")]
use auto_launch::WindowsEnableMode;

fn build_auto_launch() -> Result<AutoLaunch> {
    let exe_path = std::env::current_exe().map_err(|e| PlatformError::Autostart(e.to_string()))?;
    let exe_str = exe_path
        .to_str()
        .ok_or_else(|| PlatformError::Autostart("non-UTF8 executable path".into()))?;

    let mut builder = AutoLaunchBuilder::new();
    builder
        .set_app_name("auto-brightness")
        .set_app_path(exe_str)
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
