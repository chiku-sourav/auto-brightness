use crate::error::{CoreError, Result};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExposureMode {
    Hybrid,
    ManualLock,
    LumaOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManualOverrideMode {
    CooldownPause,
    AdaptiveOffset,
    Ignore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendPreference {
    Auto,
    BuiltInBacklight,
    DdcCi,
    SoftwareGamma,
    SoftwareOverlay,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorTempMode {
    AmbientLinked,
    Fixed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerSource {
    Ac,
    Battery,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CurvePoint {
    pub ambient: f32,
    pub brightness: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColorTempPoint {
    pub ambient: f32,
    pub kelvin: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralConfig {
    pub enabled: bool,
    pub start_minimized: bool,
    pub autostart: bool,
    pub hotkey_sample_now: String,
    pub hotkey_toggle_pause: String,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            start_minimized: true,
            autostart: false,
            hotkey_sample_now: "Ctrl+Alt+B".to_string(),
            hotkey_toggle_pause: "Ctrl+Alt+P".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CameraConfig {
    pub preferred_device_id: Option<String>,
    pub exposure_mode: ExposureMode,
    pub warmup_ms: u64,
    pub sample_frames: usize,
    pub max_capture_width: u32,
    pub max_capture_height: u32,
    pub skip_when_busy: bool,
    pub skip_when_lid_closed: bool,
    pub reference_exposure: Option<i32>,
    pub reference_gain: Option<i32>,
}

impl Default for CameraConfig {
    fn default() -> Self {
        Self {
            preferred_device_id: None,
            exposure_mode: ExposureMode::Hybrid,
            warmup_ms: 450,
            sample_frames: 3,
            max_capture_width: 640,
            max_capture_height: 480,
            skip_when_busy: true,
            skip_when_lid_closed: true,
            reference_exposure: None,
            reference_gain: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ControlConfig {
    pub deadband_pct: f32,
    pub fast_jump_ambient_delta: f32,
    pub ewma_alpha: f32,
    pub transition_duration_ms: u64,
    pub ddc_step_interval_ms: u64,
    pub ddc_min_step_pct: f32,
    pub manual_override_mode: ManualOverrideMode,
    pub manual_override_threshold_pct: f32,
    pub manual_override_cooldown_secs: u64,
    pub manual_override_break_ambient_delta: f32,
    pub adaptive_offset_max_pct: f32,
    pub adaptive_offset_decay_per_hour: f32,
}

impl Default for ControlConfig {
    fn default() -> Self {
        Self {
            deadband_pct: 4.0,
            fast_jump_ambient_delta: 0.15,
            ewma_alpha: 0.45,
            transition_duration_ms: 1200,
            ddc_step_interval_ms: 110,
            ddc_min_step_pct: 2.0,
            manual_override_mode: ManualOverrideMode::CooldownPause,
            manual_override_threshold_pct: 3.5,
            manual_override_cooldown_secs: 1800,
            manual_override_break_ambient_delta: 0.18,
            adaptive_offset_max_pct: 25.0,
            adaptive_offset_decay_per_hour: 4.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ColorTempConfig {
    pub enabled: bool,
    pub defer_to_os_night_light: bool,
    pub mode: ColorTempMode,
    pub min_kelvin: u32,
    pub max_kelvin: u32,
    pub fixed_kelvin: u32,
    pub curve: Vec<ColorTempPoint>,
}

impl Default for ColorTempConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            defer_to_os_night_light: true,
            mode: ColorTempMode::AmbientLinked,
            min_kelvin: 3800,
            max_kelvin: 6500,
            fixed_kelvin: 5000,
            curve: default_color_temp_curve(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PowerProfile {
    pub sample_interval_secs: u64,
    pub min_brightness_pct: f32,
    pub max_brightness_pct: f32,
    pub allow_software_dimming: bool,
    pub software_min_factor: f32,
}

impl Default for PowerProfile {
    fn default() -> Self {
        Self {
            sample_interval_secs: 60,
            min_brightness_pct: 10.0,
            max_brightness_pct: 100.0,
            allow_software_dimming: true,
            software_min_factor: 0.25,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MonitorConfig {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub backend_preference: BackendPreference,
    pub min_brightness_pct: f32,
    pub max_brightness_pct: f32,
    pub offset_pct: f32,
    pub custom_curve: Option<Vec<CurvePoint>>,
}

impl Default for MonitorConfig {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            enabled: true,
            backend_preference: BackendPreference::Auto,
            min_brightness_pct: 5.0,
            max_brightness_pct: 100.0,
            offset_pct: 0.0,
            custom_curve: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub schema_version: u32,
    pub general: GeneralConfig,
    pub camera: CameraConfig,
    pub control: ControlConfig,
    pub color_temp: ColorTempConfig,
    pub ac_profile: PowerProfile,
    pub battery_profile: PowerProfile,
    pub curve: Vec<CurvePoint>,
    pub monitors: BTreeMap<String, MonitorConfig>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            schema_version: 1,
            general: GeneralConfig::default(),
            camera: CameraConfig::default(),
            control: ControlConfig::default(),
            color_temp: ColorTempConfig::default(),
            ac_profile: PowerProfile {
                sample_interval_secs: 60,
                min_brightness_pct: 10.0,
                max_brightness_pct: 100.0,
                allow_software_dimming: true,
                software_min_factor: 0.25,
            },
            battery_profile: PowerProfile {
                sample_interval_secs: 180,
                min_brightness_pct: 5.0,
                max_brightness_pct: 85.0,
                allow_software_dimming: true,
                software_min_factor: 0.25,
            },
            curve: default_brightness_curve(),
            monitors: BTreeMap::new(),
        }
    }
}

pub fn default_brightness_curve() -> Vec<CurvePoint> {
    vec![
        CurvePoint {
            ambient: 0.0,
            brightness: 12.0,
        },
        CurvePoint {
            ambient: 0.2,
            brightness: 32.0,
        },
        CurvePoint {
            ambient: 0.5,
            brightness: 62.0,
        },
        CurvePoint {
            ambient: 0.8,
            brightness: 88.0,
        },
        CurvePoint {
            ambient: 1.0,
            brightness: 100.0,
        },
    ]
}

pub fn default_color_temp_curve() -> Vec<ColorTempPoint> {
    vec![
        ColorTempPoint {
            ambient: 0.0,
            kelvin: 3800,
        },
        ColorTempPoint {
            ambient: 0.25,
            kelvin: 4600,
        },
        ColorTempPoint {
            ambient: 0.6,
            kelvin: 5800,
        },
        ColorTempPoint {
            ambient: 1.0,
            kelvin: 6500,
        },
    ]
}

impl AppConfig {
    pub fn default_path() -> Result<PathBuf> {
        let dirs = ProjectDirs::from("io", "auto-brightness", "auto-brightness")
            .ok_or(CoreError::ConfigDirUnavailable)?;
        Ok(dirs.config_dir().join("config.toml"))
    }

    pub fn load_from_path(path: &Path) -> Result<Self> {
        if !path.exists() {
            let mut cfg = Self::default();
            cfg.validate_and_normalize()?;
            return Ok(cfg);
        }
        let raw = fs::read_to_string(path).map_err(|source| CoreError::ConfigIo {
            path: path.to_path_buf(),
            source,
        })?;
        let mut cfg: Self = toml::from_str(&raw)?;
        cfg.validate_and_normalize()?;
        Ok(cfg)
    }

    pub fn load_or_create(path: &Path) -> Result<Self> {
        if !path.exists() {
            let mut cfg = Self::default();
            cfg.validate_and_normalize()?;
            cfg.save_to_path(path)?;
            return Ok(cfg);
        }
        Self::load_from_path(path)
    }

    pub fn save_to_path(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|source| CoreError::ConfigIo {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let serialized = toml::to_string_pretty(self)?;
        fs::write(path, serialized).map_err(|source| CoreError::ConfigIo {
            path: path.to_path_buf(),
            source,
        })?;
        Ok(())
    }

    pub fn profile_for(&self, power: PowerSource) -> &PowerProfile {
        match power {
            PowerSource::Battery => &self.battery_profile,
            PowerSource::Ac | PowerSource::Unknown => &self.ac_profile,
        }
    }

    pub fn validate_and_normalize(&mut self) -> Result<()> {
        self.camera.warmup_ms = self.camera.warmup_ms.clamp(50, 5000);
        self.camera.sample_frames = self.camera.sample_frames.clamp(1, 15);
        self.camera.max_capture_width = self.camera.max_capture_width.clamp(160, 1920);
        self.camera.max_capture_height = self.camera.max_capture_height.clamp(120, 1080);

        self.control.deadband_pct = self.control.deadband_pct.clamp(0.5, 25.0);
        self.control.fast_jump_ambient_delta = self.control.fast_jump_ambient_delta.clamp(0.02, 0.9);
        self.control.ewma_alpha = self.control.ewma_alpha.clamp(0.05, 1.0);
        self.control.transition_duration_ms = self.control.transition_duration_ms.clamp(0, 10_000);
        self.control.ddc_step_interval_ms = self.control.ddc_step_interval_ms.clamp(40, 2000);
        self.control.ddc_min_step_pct = self.control.ddc_min_step_pct.clamp(1.0, 20.0);
        self.control.manual_override_threshold_pct =
            self.control.manual_override_threshold_pct.clamp(1.0, 25.0);
        self.control.manual_override_break_ambient_delta = self
            .control
            .manual_override_break_ambient_delta
            .clamp(0.03, 0.9);
        self.control.adaptive_offset_max_pct = self.control.adaptive_offset_max_pct.clamp(0.0, 50.0);
        self.control.adaptive_offset_decay_per_hour =
            self.control.adaptive_offset_decay_per_hour.clamp(0.0, 30.0);

        normalize_profile(&mut self.ac_profile);
        normalize_profile(&mut self.battery_profile);

        if self.curve.is_empty() {
            self.curve = default_brightness_curve();
        }
        normalize_brightness_curve(&mut self.curve);

        self.color_temp.min_kelvin = self.color_temp.min_kelvin.clamp(1900, 10_000);
        self.color_temp.max_kelvin = self
            .color_temp
            .max_kelvin
            .clamp(self.color_temp.min_kelvin, 10_000);
        self.color_temp.fixed_kelvin = self
            .color_temp
            .fixed_kelvin
            .clamp(self.color_temp.min_kelvin, self.color_temp.max_kelvin);
        if self.color_temp.curve.is_empty() {
            self.color_temp.curve = default_color_temp_curve();
        }
        normalize_color_curve(&mut self.color_temp.curve);

        for (key, mon) in &mut self.monitors {
            if mon.id.is_empty() {
                mon.id = key.clone();
            }
            mon.min_brightness_pct = mon.min_brightness_pct.clamp(0.0, 100.0);
            mon.max_brightness_pct = mon
                .max_brightness_pct
                .clamp(mon.min_brightness_pct, 100.0);
            mon.offset_pct = mon.offset_pct.clamp(-50.0, 50.0);
            if let Some(custom) = &mut mon.custom_curve {
                if custom.is_empty() {
                    *custom = default_brightness_curve();
                } else {
                    normalize_brightness_curve(custom);
                }
            }
        }
        Ok(())
    }
}

fn normalize_profile(profile: &mut PowerProfile) {
    profile.sample_interval_secs = profile.sample_interval_secs.clamp(5, 3600);
    profile.min_brightness_pct = profile.min_brightness_pct.clamp(0.0, 100.0);
    profile.max_brightness_pct = profile
        .max_brightness_pct
        .clamp(profile.min_brightness_pct, 100.0);
    profile.software_min_factor = profile.software_min_factor.clamp(0.10, 1.0);
}

fn normalize_brightness_curve(points: &mut Vec<CurvePoint>) {
    for pt in points.iter_mut() {
        pt.ambient = pt.ambient.clamp(0.0, 1.0);
        pt.brightness = pt.brightness.clamp(0.0, 100.0);
    }
    points.sort_by(|a, b| a.ambient.total_cmp(&b.ambient));
    points.dedup_by(|a, b| (a.ambient - b.ambient).abs() < 1e-4);
    // Keep non-decreasing brightness along ambient luminance.
    for i in 1..points.len() {
        if points[i].brightness < points[i - 1].brightness {
            points[i].brightness = points[i - 1].brightness;
        }
    }
}

fn normalize_color_curve(points: &mut Vec<ColorTempPoint>) {
    for pt in points.iter_mut() {
        pt.ambient = pt.ambient.clamp(0.0, 1.0);
        pt.kelvin = pt.kelvin.clamp(1900, 10_000);
    }
    points.sort_by(|a, b| a.ambient.total_cmp(&b.ambient));
    points.dedup_by(|a, b| (a.ambient - b.ambient).abs() < 1e-4);
    for i in 1..points.len() {
        if points[i].kelvin < points[i - 1].kelvin {
            points[i].kelvin = points[i - 1].kelvin;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_toml_config() {
        let mut cfg = AppConfig::default();
        cfg.monitors.insert(
            "eDP-1".to_string(),
            MonitorConfig {
                id: "eDP-1".to_string(),
                name: "Laptop Screen".to_string(),
                offset_pct: 5.0,
                ..Default::default()
            },
        );
        cfg.validate_and_normalize().unwrap();

        let serialized = toml::to_string_pretty(&cfg).unwrap();
        let mut parsed: AppConfig = toml::from_str(&serialized).unwrap();
        parsed.validate_and_normalize().unwrap();
        assert_eq!(cfg, parsed);
    }

    #[test]
    fn normalizes_out_of_order_curve() {
        let mut cfg = AppConfig {
            curve: vec![
                CurvePoint {
                    ambient: 0.9,
                    brightness: 70.0,
                },
                CurvePoint {
                    ambient: 0.1,
                    brightness: 80.0,
                },
            ],
            ..Default::default()
        };
        cfg.validate_and_normalize().unwrap();
        assert_eq!(cfg.curve[0].ambient, 0.1);
        assert_eq!(cfg.curve[1].brightness, 80.0);
    }
}
