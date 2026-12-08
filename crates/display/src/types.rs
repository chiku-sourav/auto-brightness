use crate::error::Result;
use ab_core::{BackendPreference, DisplaySnapshot};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DisplayProbeReport {
    pub snapshot: DisplaySnapshot,
    pub active_method: String,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OverlayDirective {
    pub monitor_id: String,
    pub alpha: f32,
}

pub trait DisplayController: Send {
    fn refresh_displays(&mut self) -> Result<Vec<DisplaySnapshot>>;
    fn apply_display(
        &mut self,
        id: &str,
        generation: u64,
        hardware_pct: Option<f32>,
        software_factor: f32,
        kelvin: u32,
        preference: BackendPreference,
    ) -> Result<()>;
    fn is_os_night_light_active(&self) -> bool;
    fn active_overlays(&self) -> Vec<OverlayDirective>;
    fn restore_all(&mut self);
    fn probe_diagnostics(&mut self) -> Vec<DisplayProbeReport>;
}
