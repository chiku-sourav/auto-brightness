use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyAction {
    SampleNow,
    TogglePause,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotkeyBackendStatus {
    Active,
    DisabledWayland,
    Failed(String),
}

pub struct HotkeyController {
    _manager: Option<GlobalHotKeyManager>,
    sample_id: Option<u32>,
    pause_id: Option<u32>,
    pub status: HotkeyBackendStatus,
}

impl HotkeyController {
    pub fn register(sample_combo: &str, pause_combo: &str) -> Self {
        #[cfg(target_os = "linux")]
        if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            // global-hotkey supports Linux X11 only; Wayland users bind `auto-brightness sample-now`.
            return Self {
                _manager: None,
                sample_id: None,
                pause_id: None,
                status: HotkeyBackendStatus::DisabledWayland,
            };
        }

        let manager = match GlobalHotKeyManager::new() {
            Ok(m) => m,
            Err(e) => {
                return Self {
                    _manager: None,
                    sample_id: None,
                    pause_id: None,
                    status: HotkeyBackendStatus::Failed(e.to_string()),
                };
            }
        };

        let mut sample_id = None;
        if let Ok(hk) = HotKey::from_str(sample_combo)
            && manager.register(hk).is_ok()
        {
            sample_id = Some(hk.id());
        }

        let mut pause_id = None;
        if let Ok(hk) = HotKey::from_str(pause_combo)
            && manager.register(hk).is_ok()
        {
            pause_id = Some(hk.id());
        }

        Self {
            _manager: Some(manager),
            sample_id,
            pause_id,
            status: HotkeyBackendStatus::Active,
        }
    }

    pub fn poll_action(&self) -> Option<HotkeyAction> {
        while let Ok(ev) = GlobalHotKeyEvent::receiver().try_recv() {
            if ev.state != HotKeyState::Pressed {
                continue;
            }
            if Some(ev.id) == self.sample_id {
                return Some(HotkeyAction::SampleNow);
            }
            if Some(ev.id) == self.pause_id {
                return Some(HotkeyAction::TogglePause);
            }
        }
        None
    }
}
