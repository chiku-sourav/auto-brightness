use thiserror::Error;

pub type Result<T> = std::result::Result<T, PlatformError>;

#[derive(Debug, Error)]
pub enum PlatformError {
    #[error("autostart error: {0}")]
    Autostart(String),

    #[error("IPC error: {0}")]
    Ipc(String),

    #[error("hotkey error: {0}")]
    Hotkey(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}
