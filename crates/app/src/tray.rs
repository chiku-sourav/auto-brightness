use crate::engine::TelemetrySnapshot;
use muda::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    SampleNow,
    PauseMinutes(Option<u64>),
    Resume,
    OpenSettings,
    Quit,
}

pub struct TrayController {
    _tray: TrayIcon,
    status_item: MenuItem,
    id_sample_now: MenuId,
    id_pause_15: MenuId,
    id_pause_60: MenuId,
    id_pause_forever: MenuId,
    id_resume: MenuId,
    id_settings: MenuId,
    id_quit: MenuId,
}

impl TrayController {
    pub fn try_new() -> anyhow::Result<Self> {
        let icon = build_sun_icon(32)?;
        let menu = Menu::new();

        let status_item = MenuItem::new("Auto-Brightness: Starting...", false, None);
        let sample_now = MenuItem::new("Sample Now", true, None);
        let pause_15 = MenuItem::new("For 15 minutes", true, None);
        let pause_60 = MenuItem::new("For 1 hour", true, None);
        let pause_forever = MenuItem::new("Until resumed", true, None);
        let resume = MenuItem::new("Resume Auto-Adjust", true, None);
        let pause_sub = Submenu::with_items(
            "Pause Auto-Adjust",
            true,
            &[&pause_15, &pause_60, &pause_forever],
        )?;
        let settings = MenuItem::new("Settings & Calibration...", true, None);
        let quit = MenuItem::new("Quit", true, None);

        menu.append(&status_item)?;
        menu.append(&PredefinedMenuItem::separator())?;
        menu.append(&sample_now)?;
        menu.append(&pause_sub)?;
        menu.append(&resume)?;
        menu.append(&PredefinedMenuItem::separator())?;
        menu.append(&settings)?;
        menu.append(&quit)?;

        let id_sample_now = sample_now.id().clone();
        let id_pause_15 = pause_15.id().clone();
        let id_pause_60 = pause_60.id().clone();
        let id_pause_forever = pause_forever.id().clone();
        let id_resume = resume.id().clone();
        let id_settings = settings.id().clone();
        let id_quit = quit.id().clone();

        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("Auto-Brightness")
            .with_icon(icon)
            .with_menu_on_left_click(false)
            .build()?;

        Ok(Self {
            _tray: tray,
            status_item,
            id_sample_now,
            id_pause_15,
            id_pause_60,
            id_pause_forever,
            id_resume,
            id_settings,
            id_quit,
        })
    }

    pub fn update_status(&self, snap: &TelemetrySnapshot) {
        let amb = snap
            .smoothed_ambient
            .map(|a| format!("{:.0}%", a * 100.0))
            .unwrap_or_else(|| "--".to_string());
        let state_label = if snap.paused_indefinitely || snap.paused_until_epoch_secs.is_some() {
            "Paused"
        } else if snap.camera_busy {
            "Cam Busy"
        } else if snap.lid_closed {
            "Lid Closed"
        } else {
            "Active"
        };
        let label = format!("Ambient: {amb} | {state_label} ({:?})", snap.power_source);
        self.status_item.set_text(label);
        let _ = self._tray.set_tooltip(Some(format!(
            "Auto-Brightness — Ambient {amb} ({state_label})"
        )));
    }

    pub fn poll_actions(&self) -> Vec<TrayAction> {
        let mut actions = Vec::new();

        while let Ok(ev) = MenuEvent::receiver().try_recv() {
            if ev.id == self.id_sample_now {
                actions.push(TrayAction::SampleNow);
            } else if ev.id == self.id_pause_15 {
                actions.push(TrayAction::PauseMinutes(Some(15)));
            } else if ev.id == self.id_pause_60 {
                actions.push(TrayAction::PauseMinutes(Some(60)));
            } else if ev.id == self.id_pause_forever {
                actions.push(TrayAction::PauseMinutes(None));
            } else if ev.id == self.id_resume {
                actions.push(TrayAction::Resume);
            } else if ev.id == self.id_settings {
                actions.push(TrayAction::OpenSettings);
            } else if ev.id == self.id_quit {
                actions.push(TrayAction::Quit);
            }
        }

        while let Ok(ev) = TrayIconEvent::receiver().try_recv() {
            if let TrayIconEvent::Click {
                button: tray_icon::MouseButton::Left,
                button_state: tray_icon::MouseButtonState::Up,
                ..
            } = ev
            {
                actions.push(TrayAction::OpenSettings);
            }
        }

        actions
    }
}

fn build_sun_icon(size: u32) -> anyhow::Result<Icon> {
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    let center = (size as f32) * 0.5;
    let r_core = (size as f32) * 0.24;
    let r_ray_in = (size as f32) * 0.32;
    let r_ray_out = (size as f32) * 0.45;

    for y in 0..size {
        for x in 0..size {
            let dx = (x as f32 + 0.5) - center;
            let dy = (y as f32 + 0.5) - center;
            let dist = (dx * dx + dy * dy).sqrt();
            let angle = dy.atan2(dx);

            let mut alpha = 0.0_f32;
            if dist <= r_core {
                alpha = (r_core - dist + 0.8).clamp(0.0, 1.0);
            } else if dist >= r_ray_in && dist <= r_ray_out {
                // 8 rays spaced every 45 degrees.
                let sector = (angle * 8.0 / std::f32::consts::TAU).round();
                let target_angle = sector * std::f32::consts::TAU / 8.0;
                let ang_dist = (angle - target_angle).abs() * dist;
                if ang_dist < 1.35 {
                    alpha = ((1.35 - ang_dist) * 0.9).clamp(0.0, 1.0);
                }
            }

            if alpha > 0.0 {
                let idx = ((y * size + x) * 4) as usize;
                rgba[idx] = 255;
                rgba[idx + 1] = 205;
                rgba[idx + 2] = 65;
                rgba[idx + 3] = (alpha * 255.0).round() as u8;
            }
        }
    }

    Ok(Icon::from_rgba(rgba, size, size)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn procedural_sun_icon_builds() {
        assert!(build_sun_icon(32).is_ok());
    }
}
