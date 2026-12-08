use crate::error::{DisplayError, Result};
use ddc_hi::{Ddc, Display};

pub const VCP_LUMINANCE: u8 = 0x10;

pub struct DdcMonitorEntry {
    pub id: String,
    pub name: String,
    pub display: Display,
    pub max_value: u16,
    pub last_pct: Option<f32>,
}

pub fn enumerate_ddc_monitors() -> Vec<DdcMonitorEntry> {
    let mut entries = Vec::new();
    for mut display in Display::enumerate() {
        let model = display
            .info
            .model_name
            .clone()
            .or_else(|| display.info.manufacturer_id.clone())
            .unwrap_or_else(|| display.info.id.clone());
        let id = format!("ddc:{}", display.info.id);

        // Probe VCP 0x10 (Luminance) to confirm the monitor supports hardware brightness over DDC/CI.
        let Ok(vcp) = display.handle.get_vcp_feature(VCP_LUMINANCE) else {
            continue;
        };
        let max_val = vcp.maximum().max(1);
        let pct = (f32::from(vcp.value()) / f32::from(max_val) * 100.0).clamp(0.0, 100.0);

        entries.push(DdcMonitorEntry {
            id,
            name: model,
            display,
            max_value: max_val,
            last_pct: Some(pct),
        });
    }
    entries
}

pub fn read_ddc_brightness(entry: &mut DdcMonitorEntry) -> Option<f32> {
    if let Ok(vcp) = entry.display.handle.get_vcp_feature(VCP_LUMINANCE) {
        let max_val = vcp.maximum().max(entry.max_value).max(1);
        entry.max_value = max_val;
        let pct = (f32::from(vcp.value()) / f32::from(max_val) * 100.0).clamp(0.0, 100.0);
        entry.last_pct = Some(pct);
        Some(pct)
    } else {
        entry.last_pct
    }
}

pub fn write_ddc_brightness(entry: &mut DdcMonitorEntry, pct: f32) -> Result<()> {
    let clamped = pct.clamp(0.0, 100.0);
    let raw = ((clamped / 100.0) * f32::from(entry.max_value))
        .round()
        .clamp(0.0, f32::from(entry.max_value)) as u16;
    entry
        .display
        .handle
        .set_vcp_feature(VCP_LUMINANCE, raw)
        .map_err(|e| DisplayError::Backend(format!("DDC write failed for {}: {e}", entry.name)))?;
    entry.last_pct = Some(clamped);
    Ok(())
}
