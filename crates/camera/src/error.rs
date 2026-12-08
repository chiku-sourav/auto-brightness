use thiserror::Error;

pub type Result<T> = std::result::Result<T, CameraError>;

#[derive(Debug, Error)]
pub enum CameraError {
    #[error("no usable capture webcam found")]
    NoCamerasFound,

    #[error("webcam '{0}' is currently busy in another application")]
    DeviceBusy(String),

    #[error("camera permission denied for '{0}'")]
    PermissionDenied(String),

    #[error("camera device '{0}' not found")]
    DeviceNotFound(String),

    #[error("camera decode failure: {0}")]
    Decode(String),

    #[error("camera I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("camera backend error: {0}")]
    Backend(String),
}
