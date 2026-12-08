# Auto-Brightness

A cross-platform Rust tray daemon and `eframe`/`egui` settings app that uses your laptop webcam to automatically adjust monitor brightness and optional color temperature across **Linux (X11 & Wayland)**, **Windows (10/11)**, and **macOS (Apple Silicon & Intel)**.

## Workspace Architecture

- [`crates/core`](crates/core/src/lib.rs) (`ab-core`): TOML configuration schema, Rec.709 linearized luminance & hybrid EV exposure normalization, Fritsch-Carlson monotonic PCHIP curves, Kelvin-to-RGB gamma LUTs, hysteresis deadband, manual-override cooldown/adaptive bias, and rate-limited smooth transitions.
- [`crates/camera`](crates/camera/src/lib.rs) (`ab-camera`): Passive webcam-busy detection (Linux `/proc/*/fd`, Windows `ConsentStore`, macOS `CoreMediaIO`) and short-burst capture with immediate device release (pure-Rust V4L2 ioctls on Linux; `nokhwa` Media Foundation / AVFoundation on Windows and macOS).
- [`crates/display`](crates/display/src/lib.rs) (`ab-display`): Topology-tracked display discovery and control across built-in panels (`systemd-logind`/sysfs, WMI, `DisplayServices`), external DDC/CI monitors (`ddc-hi` / `ddc-macos`), software gamma LUTs (X11 RandR, Wayland `zwlr_gamma_control_manager_v1`, Win32 `SetDeviceGammaRamp`, CoreGraphics `CGSetDisplayTransferByTable`), and overlay fallback.
- [`crates/platform`](crates/platform/src/lib.rs) (`ab-platform`): Battery/AC detection (`starship-battery`), lid-closed detection, wall-clock/monotonic sleep-wake drift detection, OS autostart (`auto-launch`, AppImage `APPIMAGE`-aware), global hotkeys (`global-hotkey`), and single-instance local socket IPC (`interprocess`).
- [`crates/app`](crates/app/src/main.rs) (`auto-brightness`): Background engine worker, CLI probe/IPC commands, `tray-icon` (`ksni` on Linux), and `eframe`/`egui` settings & interactive curve calibration UI.

## Quick Start

```bash
# Inspect detected webcams and exposure controls
cargo run --bin auto-brightness -- --probe-cameras

# Inspect detected monitors, backlights, DDC/CI buses, and gamma/overlay backends
cargo run --bin auto-brightness -- --probe-displays

# Run a single ambient sample without modifying displays
cargo run --bin auto-brightness -- --sample-once --dry-run

# Launch the system tray app + settings window
cargo run --bin auto-brightness
```

### IPC Commands (for running tray instance & Wayland shortcuts)

```bash
auto-brightness sample-now
auto-brightness toggle-pause
auto-brightness pause 30
auto-brightness resume
auto-brightness show
auto-brightness quit
```

## Fedora & AppImage Packaging

### Fedora (RPM & Source Build)

Install Fedora build dependencies:

```bash
sudo dnf install \
  rust cargo gcc pkgconf-pkg-config \
  systemd-devel dbus-devel wayland-devel libxkbcommon-devel \
  libX11-devel libXrandr-devel libXcursor-devel libXi-devel mesa-libGL-devel \
  rpm-build desktop-file-utils appstream
```

Build and install the RPM package (includes binary, desktop entry, icon, AppStream metadata, `i2c` udev rule, and `systemd --user` service):

```bash
./scripts/build-rpm.sh
sudo dnf install ./dist/auto-brightness-*.rpm
systemctl --user enable --now auto-brightness.service
```

For external monitor DDC/CI access without root, add your user to the `i2c` group and reload udev:

```bash
sudo groupadd -f i2c && sudo usermod -aG i2c "$USER"
sudo modprobe i2c-dev
```

### AppImage

Build a portable `x86_64` AppImage locally (requires `appimagetool` in `PATH` or `APPIMAGETOOL=/path/to/appimagetool`):

```bash
./scripts/build-appimage.sh
chmod +x ./dist/Auto-Brightness-*.AppImage
./dist/Auto-Brightness-*.AppImage
```

When enabling **Launch automatically at login** inside the AppImage, `auto-brightness` reads the `$APPIMAGE` environment variable so `~/.config/autostart/auto-brightness.desktop` persists the `.AppImage` path rather than the temporary FUSE mount directory.

## Platform Notes

### Linux (X11 & Wayland)
- **Built-in laptop panel**: Uses `systemd-logind` D-Bus (`SetBrightness`), falling back to `/sys/class/backlight/*` if writable.
- **External DDC/CI monitors**: Requires `i2c-dev` kernel module and `/dev/i2c-*` permissions (see [assets/45-auto-brightness-i2c.rules](assets/45-auto-brightness-i2c.rules)).
- **Wayland**: System tray uses `ksni` D-Bus StatusNotifierItem. Global hotkeys on Wayland compositors should bind `auto-brightness sample-now` / `auto-brightness toggle-pause` via your compositor settings (e.g., KDE Shortcuts). Software gamma uses `zwlr_gamma_control_manager_v1` on wlroots compositors (Sway/Hyprland) or `wl-gammarelay-rs` / overlay fallback on KDE Plasma & GNOME.
- **Systemd user unit / desktop entry**: Templates are provided in [assets/auto-brightness.service](assets/auto-brightness.service) and [assets/io.autobrightness.app.desktop](assets/io.autobrightness.app.desktop).

### Windows
- Controls built-in laptop panels via WMI (`WmiMonitorBrightnessMethods`), external monitors via DXVA2 DDC/CI, and software fallback via Win32 `SetDeviceGammaRamp` or click-through overlay.

### macOS
- Built-in Apple panels use runtime-loaded `DisplayServices`; external monitors use `ddc-macos` (supporting both Apple Silicon and Intel); software fallback uses CoreGraphics display transfer tables (`CGSetDisplayTransferByTable`).
- Bundle builds must include `NSCameraUsageDescription` in `Info.plist` (see [assets/Info.plist](assets/Info.plist)).
