pub mod autostart;
pub mod error;
pub mod hotkey;
pub mod ipc;
pub mod power;

pub use autostart::{is_autostart_enabled, sync_autostart};
pub use error::{PlatformError, Result};
pub use hotkey::{HotkeyAction, HotkeyBackendStatus, HotkeyController};
pub use ipc::{IpcCommand, start_ipc_server, try_send_command};
pub use power::{SleepWakeDetector, is_lid_closed, read_power_source, set_lid_closed_hint};
