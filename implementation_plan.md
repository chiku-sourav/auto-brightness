# Cross-Platform Rust Webcam Auto-Brightness — Implementation Plan

This plan defines the architecture, crate stack, platform-specific backends, ambient-light sensing pipeline, smart control loop, UI/tray design, and phased implementation roadmap for a cross-platform Rust application targeting **Linux (X11 & Wayland)**, **Windows (10/11)**, and **macOS (Apple Silicon & Intel)**.

---

## 1. Workspace Structure

Organize the repository as a Cargo workspace inside `/mnt/new_drive/Users/Sourav Ghosh/Downloads/PROJECTS/Rust/auto-brightness` so platform-independent control logic can be unit-tested thoroughly without webcam or display hardware:

```text
auto-brightness/
├── Cargo.toml                  # Workspace definition & shared dependencies
├── crates/
│   ├── core/                   # Pure logic: config, light math, curve, hysteresis, state machine
│   ├── camera/                 # Webcam capture (nokhwa), exposure normalization, passive busy check
│   ├── display/                # Display discovery & control: internal backlight, DDC/CI, gamma/overlay
│   ├── platform/               # OS hooks: power (AC/battery), sleep/wake, lid, autostart, hotkeys, IPC
│   └── app/                    # Binary crate: tray-icon, eframe/egui UI, background engine, CLI flags
├── assets/                     # Tray icons, .desktop template, udev rules, Info.plist template
└── .github/workflows/          # Cross-platform CI matrix (Linux, Windows, macOS)
```

---

## 2. Core Crate Stack (Verified Ecosystem Choices)

| Layer | Primary Crates / Mechanisms | Notes & Platform Considerations |
| :--- | :--- | :--- |
| **GUI & Event Loop** | `eframe` / `egui` | Single native binary, custom painter/curve editor; runs hidden-to-tray via `ViewportCommand::CancelClose` + `ViewportCommand::Visible(false)`. |
| **System Tray** | `tray-icon` (with `ksni` on Linux) | `ksni` uses pure-Rust D-Bus StatusNotifierItem on Linux Wayland/X11 without forcing a GTK event loop into `winit`. |
| **Webcam Capture** | `nokhwa` (`input-native`) | Abstracts V4L2 (Linux), Media Foundation (Windows), AVFoundation (macOS) plus UVC camera controls (`KnownCameraControl`). |
| **Built-in Backlight** | `brightness` / `monbcon` + native FFI | Linux (`/sys/class/backlight` via `systemd-logind` D-Bus), Windows (WMI), macOS (runtime-loaded `DisplayServices` via `libloading` / `objc2`). |
| **External DDC/CI** | `ddc-hi` + `ddc-macos` (or `monbcon` on Win/Linux) | Linux (`/dev/i2c-*`), Windows (DXVA2), macOS (`IOAVService` / IOKit via `ddc-macos`). |
| **Gamma / Color Temp** | `windows`, `core-graphics`, `x11rb`, `smithay-client-toolkit`, D-Bus | Win32 `SetDeviceGammaRamp`, macOS `CGSetDisplayTransferByTable`, X11 RandR, Wayland `wlr-gamma-control` + KDE/GNOME handling. |
| **Power & Battery** | `starship-battery` + OS power events | AC vs. Battery detection and charge state across Linux, Windows, and macOS. |
| **Autostart & Hotkeys** | `auto-launch`, `global-hotkey`, local IPC | `global-hotkey` covers Windows, macOS, and Linux X11; Linux Wayland uses XDG Portal `GlobalShortcuts` / CLI IPC commands. |
| **Config & Logging** | `serde`, `toml`, `directories`, `tracing` | XDG/KnownFolder/Application Support paths and structured diagnostics. |

---

## 3. System Architecture & Data Flow

```mermaid
flowchart LR
    T["Scheduler / Triggers (Timer, Wake, Hotkey, Tray)"] --> G{"Pre-Flight Guards (Lid, Busy Cam, Idle, Paused)"}
    G -- "Clear" --> C["Camera Burst (nokhwa: settle, sample, release)"]
    G -- "Blocked" --> S["Skip & Retry Later"]
    C --> L["Light Estimator (Hybrid EV + Rec.709 Luma)"]
    L --> M["Curve Mapper & Hysteresis (Profile + Adaptive Offset)"]
    M --> O{"Manual Override Check"}
    O -- "Changed externally" --> P["Pause or Adapt Curve"]
    O -- "Consistent" --> F["Smooth Transition Engine"]
    F --> D1["Built-in Backlight"]
    F --> D2["External DDC/CI (Rate-Limited)"]
    F --> D3["Software Gamma / Overlay + Color Temp"]
```

### Threading & Event Model
1. **Main Thread (UI + Tray)**: Runs `eframe` + `tray-icon`. Never blocks on camera opening or DDC/CI I2C reads/writes. On macOS, toggles `NSApplication` activation policy between `Accessory` (menu-bar-only when window hidden) and `Regular` (when settings window is open) via `objc2`.
2. **Engine Worker Thread**: Owns the sampling scheduler, state machine, curve evaluator, and manual-override tracker. Receives commands (`SampleNow`, `Pause(duration)`, `ReloadConfig`, `CalibratePoint`) over channels and pushes live telemetry back to UI/tray.
3. **Display Transition Workers**: Per-monitor or serialized display dispatchers so slow DDC/CI I2C writes (which take tens of milliseconds per transaction) never stall internal backlight smoothing or UI updates.
4. **Local IPC Listener**: Unix domain socket (Linux/macOS) or named pipe (Windows) so invoking `auto-brightness sample-now` or `auto-brightness toggle-pause` routes to the running tray instance (enabling Wayland compositor keyboard shortcuts and single-instance enforcement).

---

## 4. Ambient Light Sensing Pipeline (`crates/camera`)

Webcams use **Auto-Exposure (AE)** and **Auto-Gain (AGC)** by default, which pushes both dim and bright rooms toward mid-grey pixel values. The hybrid estimator handles this in three tiers:

1. **Passive Pre-Flight Busy & Lid Detection** *(never flashes the camera LED if unavailable)*:
   - **Linux**: Scan `/proc/<pid>/fd` symlinks for open `/dev/video*` handles (and optionally check PipeWire active camera stream state) before opening the device. Check lid switch via `/proc/acpi/button/lid/*/state` or `UPower` D-Bus (`LidIsClosed`).
   - **Windows**: Read `HKCU\Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\webcam` (and `NonPackaged` subkeys) for entries where `LastUsedTimeStop == 0`.
   - **macOS**: Query `CoreMediaIO` `CMIOObjectGetPropertyData` with `kCMIODevicePropertyDeviceIsRunningSomewhere` to detect any active capture session passively; handle `NSCameraUsageDescription` permission checks gracefully.
2. **Short Burst Capture & Immediate Release**:
   - Open selected webcam at a low resolution (e.g., `320x240` or `640x480`) to minimize startup latency and bandwidth.
   - Discard the first ~300–800 ms of warm-up frames while the sensor stabilizes.
   - Capture 3–5 frames, compute spatial-median / center-weighted **linearized Rec.709 luminance** (`0.2126 R + 0.7152 G + 0.0722 B` after sRGB-to-linear conversion), and drop highlights/saturated pixels to reduce monitor-reflection glare.
   - **Immediately close and drop the stream** (< 2 seconds total) so the privacy LED turns off and the camera stays free for video calls.
3. **Hybrid Exposure Compensation**:
   - **Tier 1 (Manual Exposure Lock / Probe)**: If `KnownCameraControl::AutoExposure` and `Exposure` (and optionally `Gain`) are writable, save current camera settings, apply a calibrated reference exposure/gain (or 2-step bracketing if the frame clips at pure black/white), sample, and restore original camera settings before closing.
   - **Tier 2 (Metadata-Normalized EV)**: When manual lock isn't permitted (common on macOS built-in FaceTime cameras) but exposure/gain values can be read, compute an exposure-value (EV) compensated ambient index combining normalized frame luminance with reported exposure/gain.
   - **Tier 3 (Pure Frame Luma Fallback)**: If neither control write nor readback is supported by the driver, fall back to stabilized linear frame luminance with user-guided calibration bounds.

---

## 5. Cross-Platform Display, Software Fallback & Color Temp (`crates/display`)

Every discovered display exposes normalized capabilities (`supports_hardware_brightness`, `supports_ddc`, `supports_gamma_ramp`, `supports_overlay`, `supports_color_temp`) behind a common `DisplayController` trait with **topology generation IDs** so monitor hotplug never targets stale displays.

### A. Built-in Laptop Panels
- **Linux**: Prefer `systemd-logind` D-Bus `SetBrightness` (`org.freedesktop.login1.Session`) so no root privileges or custom backlight udev rules are needed; fall back to `/sys/class/backlight` when accessible.
- **Windows**: WMI (`WmiMonitorBrightness` / `WmiMonitorBrightnessMethods`) via `monbcon` / `brightness` / `windows`.
- **macOS**: Enumerate via `CoreGraphics` (`CGGetActiveDisplayList`), detect built-in/Apple panels, and load `DisplayServices.framework` (`DisplayServicesGetBrightness` / `DisplayServicesSetBrightness`) dynamically via `libloading` (returning clear capability diagnostics if unavailable on a future OS release).

### B. External Monitors (DDC/CI)
- **Linux**: `ddc-hi` / `ddc-i2c` over `/dev/i2c-*`. App diagnostics check whether `i2c-dev` is loaded and whether the user has read/write permission (`i2c` group or udev rule), offering one-click copyable setup instructions.
- **Windows**: DXVA2 Monitor Configuration (`ddc-winapi` / `monbcon`).
- **macOS**: `ddc-macos` (`IOAVService` for Apple Silicon M-series and IOKit framebuffer for Intel Macs) + `ddc-hi`.
- **DDC/CI Safeguards**:
  - Read current VCP `0x10` (Luminance) before starting auto-control to respect monitor state and detect manual monitor button changes.
  - Quantize transitions (e.g., >= 2% steps at ~100 ms intervals) and coalesce pending target changes so slow I2C buses never queue stale brightness animations.

### C. Software Dimming Fallback & Color Temperature
When a monitor lacks hardware brightness / DDC/CI support (or needs sub-minimum dimming below 0% hardware backlight):
- **Color Temperature Math**: Convert target Kelvin (e.g., `2700K–6500K`) into RGB channel multipliers (using a standard Kelvin-to-RGB curve) multiplied by software dimming factor (`0.15..1.0` when software dimming is active).
- **Windows**: Per-display `SetDeviceGammaRamp` via Win32 GDI (`CreateDCW` from `EnumDisplayMonitors`), plus an optional click-through translucent dark overlay window (`WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST`) fallback when HDR or GPU drivers reject gamma ramps.
- **macOS**: `CGSetDisplayTransferByTable` (backing up and restoring the user's original transfer table on quit/pause), plus optional click-through `NSWindow` dimming overlay fallback.
- **Linux**:
  - **X11**: `x11rb` RandR `set_crtc_gamma` per active CRTC.
  - **Wayland (wlroots: Sway, Hyprland, etc.)**: `smithay-client-toolkit` using `zwlr_gamma_control_manager_v1`.
  - **Wayland (KDE Plasma 6 & GNOME)**: Because KWin and Mutter do not expose `wlr-gamma-control`, integrate cleanly without hacks:
    - Detect compositor at runtime (`XDG_CURRENT_DESKTOP` / Wayland globals).
    - On KDE Plasma 6, optionally inspect/coordinate with `org.kde.KWin.NightLight` (`inhibit` / `preview` / `running` property) and rely on KWin/PowerDevil or DDC/CI for dimming, or offer an optional compositor-compatible overlay fallback / `wl-gammarelay-rs` interop if available.
    - Detect active OS Night Light / Night Shift (Windows, macOS, GNOME, KDE) and warn or defer so color temperature isn't double-applied.
- **Cleanup Guarantee**: Always restore original gamma tables / color ramps and destroy any dimming overlays on graceful exit, panic hook, or pause.

---

## 6. Smart Control Loop & Profiles (`crates/core`)

1. **Calibration Curve**:
   - Store `[ambient_value -> target_brightness_pct]` control points (default 3–5 points) plus optional `[ambient_value -> target_kelvin]` points.
   - Interpolate monotonically (piecewise cubic Hermite / PCHIP or smooth spline in log-ambient space) so brightness increases smoothly without overshoot.
   - **Guided Calibration Wizard**: Step-by-step capture in 2–3 lighting conditions (e.g., Dark Room, Normal Indoor, Bright Daylight) where the user sets their comfortable slider level while the app records the corresponding ambient sample.
2. **Anti-Flicker Filtering & Hysteresis**:
   - Maintain a short rolling median/EWMA buffer of recent valid samples to ignore transient shadows (e.g., leaning forward or passing clouds).
   - Apply a configurable **deadband** (default `±4%` brightness delta) and minimum interval before triggering a transition unless ambient light crosses a larger fast-jump threshold.
3. **Smooth Gradual Transitions**:
   - Ease brightness from current value to target over configurable duration (e.g., `1.2s`) with cancel/re-target support.
4. **Manual Override Detection & Adaptive Curve**:
   - Before applying an automatic change, query the display's current brightness and compare against `last_applied_brightness`.
   - If changed externally by more than `±3%`:
     - **Option A — Cooldown Pause**: Pause auto-adjust on that monitor for a configurable duration (e.g., 30 min) or until ambient light shifts significantly (`> ΔEV` threshold).
     - **Option B — Adaptive Offset**: Record a localized bias offset around the current ambient level (clamped and decayed smoothly) so future samples respect the user's preferred brightness without disabling automation.
5. **Power-Aware & Per-Monitor Profiles**:
   - Switch active profile automatically on AC vs. Battery (`starship-battery` / OS power events): e.g., longer sampling interval (`180s` vs `60s`), lower brightness ceiling, and slower poll rate on battery.
   - Per-monitor overrides: enable/disable auto-adjust, preferred control backend (`Auto / Backlight / DDC / Gamma / Overlay`), min/max brightness clamp, and per-display `%` offset.

---

## 7. UI & Tray UX (`crates/app`)

- **System Tray Menu**:
  - Live status header (e.g., `Ambient: 42% | Target: 68% | AC Profile`)
  - `Sample Now`
  - `Pause Auto-Adjust` submenu (`15 min`, `30 min`, `2 hours`, `Until Resume`)
  - `Profile` selector (`Auto (AC/Battery)`, `Custom...`)
  - `Settings & Calibration...`
  - `Quit`
- **Lightweight `egui` Settings Window** *(starts hidden when launched at OS login; hides back to tray on close)*:
  1. **Overview Tab**: Live ambient meter, last sample timestamp & exposure metadata, camera busy/idle state, per-monitor live brightness & color-temp readouts with manual test sliders.
  2. **Calibration & Curve Tab**: Interactive curve chart (showing current ambient dot, calibration anchor points, and adaptive offset preview), guided calibration wizard button, hysteresis & transition speed sliders.
  3. **Profiles & Night Light Tab**: AC vs. Battery rules (interval, min/max clamps), color-temp ambient/time linkage, OS Night Light conflict mode.
  4. **System & Diagnostics Tab**: Autostart toggle (`auto-launch`), webcam selector + live UVC capability list, display probe diagnostics (backlight paths, DDC VCP `0x10` status, Linux `/dev/i2c` & `logind` permission checks), global hotkey / Wayland IPC command snippets.

---

## 8. Phased Implementation Roadmap

### Phase 1 — Workspace, Core Logic & Diagnostics CLI
- Initialize Cargo workspace (`core`, `camera`, `display`, `platform`, `app`).
- Implement `Config` (TOML load/save/defaults), Kelvin-to-RGB math, calibration curve interpolation, hysteresis filter, and manual override state machine in `crates/core` with comprehensive unit tests.
- Add CLI inspection flags (`--probe-cameras`, `--probe-displays`, `--sample-once --dry-run`) to validate hardware paths early.

### Phase 2 — Webcam Sampling & Hybrid Exposure Estimator (`crates/camera`)
- Implement passive webcam-busy checks (Linux `/proc` + PipeWire, Windows ConsentStore registry, macOS CoreMediaIO).
- Implement `nokhwa` burst capture (settle frames, linearized Rec.709 luma, immediate close).
- Implement Tier 1–3 hybrid exposure normalization and unit/integration tests with recorded test frames & mock camera traits.

### Phase 3 — Cross-Platform Display Backends (`crates/display`)
- Implement Linux backend (`logind`/sysfs backlight, `ddc-hi` I2C, X11 RandR gamma, wlroots gamma, KDE/GNOME capability detection & overlay fallback).
- Implement Windows backend (WMI backlight, DXVA2 DDC/CI, GDI `SetDeviceGammaRamp`, layered overlay fallback).
- Implement macOS backend (`CoreGraphics` + `DisplayServices` FFI, `ddc-macos` DDC/CI, `CGSetDisplayTransferByTable` + restore hook).
- Add quantized rate-limited DDC transition worker and topology generation IDs.

### Phase 4 — Engine Loop, Power Hooks, Autostart & IPC (`crates/platform` + `crates/app`)
- Wire sleep/wake, lid-close, AC/battery switching, single-instance IPC socket/pipe, `auto-launch`, and `global-hotkey` (plus Wayland portal/CLI fallback).
- Integrate manual override detection and adaptive offset modes.

### Phase 5 — System Tray & `eframe`/`egui` Settings UI
- Build `tray-icon` (`ksni` on Linux) + `muda` menu + close-to-tray + macOS `Accessory`/`Regular` activation policy switching.
- Implement the 4-tab `egui` settings window, guided calibration wizard, and interactive curve editor.

### Phase 6 — Packaging, CI & Verification
- Set up GitHub Actions cross-platform build/test matrix (`ubuntu-latest`, `windows-latest`, `macos-latest`).
- Add packaging templates: Linux `.desktop` + `udev` rules (`/etc/udev/rules.d/45-ddcutil-i2c.rules`) + `systemd --user` unit; macOS `.app` bundle `Info.plist` (`NSCameraUsageDescription`); Windows portable/MSI manifest.
- Verify locally on this Linux Wayland/KDE environment (`rustc 1.98.1`): run `cargo test --workspace`, `--probe-cameras`, `--probe-displays`, tray lifecycle on KWin Wayland, and manual hardware brightness verification.

---

## 9. Key Verification Strategy

- **Automated (`cargo test --workspace`)**: Deterministic mock-based tests for EV normalization, PCHIP/spline curve evaluation, hysteresis deadband, manual override cooldown/offset math, transition coalescing, and Kelvin-to-RGB ramps.
- **Hardware Smoke Tests (per OS)**:
  - Verify passive busy check does **not** trigger the webcam LED when Zoom/Meet/browser WebRTC is active.
  - Verify webcam privacy LED turns off promptly after burst capture.
  - Verify hardware backlight + external DDC/CI + software gamma restoration on clean exit (`SIGTERM` / Tray `Quit`).
  - Verify cross-platform compilation via CI (`cargo check --workspace` / `cargo test --workspace` on Linux, Windows, macOS).
