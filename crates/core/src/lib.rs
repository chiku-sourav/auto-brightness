pub mod color;
pub mod config;
pub mod controller;
pub mod curve;
pub mod error;
pub mod light;

pub use color::{
    build_gamma_ramp_f32, build_gamma_ramp_u16, kelvin_to_rgb, overlay_alpha_from_factor,
};
pub use config::{
    AppConfig, BackendPreference, CameraConfig, ColorTempConfig, ColorTempMode, ColorTempPoint,
    ControlConfig, CurvePoint, ExposureMode, GeneralConfig, ManualOverrideMode, MonitorConfig,
    PowerProfile, PowerSource, default_brightness_curve, default_color_temp_curve,
};
pub use controller::{
    AutoBrightnessEngine, DisplayCapabilities, DisplaySnapshot, EngineDecision, MonitorDecision,
    MonitorRuntimeState, SampleContext, TransitionManager, TransitionRequest, TransitionStep,
};
pub use curve::{build_calibration_curve, evaluate_brightness, evaluate_kelvin};
pub use error::{CoreError, Result};
pub use light::{
    AmbientEstimate, CameraExposureInfo, EstimationSource, FrameLumaStats, compute_frame_luma,
    estimate_ambient_level, srgb_to_linear,
};
