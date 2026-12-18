//! Windows audio back-end (WASAPI, shared mode, event driven).

pub mod capture;
pub mod com;
pub mod device;
pub mod driver_install;
pub mod engine;
pub mod mmcss;
mod playback;
mod rename;
pub mod render;
pub mod selftest;
pub mod stream;
pub mod stress;
pub mod virtual_mic;

pub use device::{list_devices, DeviceInfo, Direction};
pub use engine::{LiveConfig, LiveEngine, OutputTarget};
pub use playback::Playback;
pub use rename::{cable_microphones, name_cable_microphone, MICROPHONE_NAME};
pub use virtual_mic::open_virtual_mic;

use std::fmt;

/// Errors raised by the Windows audio back-end.
#[derive(Debug, Clone)]
pub enum AudioError {
    /// A Windows API call failed.
    Api {
        context: &'static str,
        error: windows::core::Error,
    },
    /// The device was unplugged or disabled while in use.
    DeviceLost { device: String },
    /// No device matched the request.
    NoDevice(String),
    /// The device's shared-mode format is not supported.
    UnsupportedFormat(String),
    /// A worker thread panicked (bug); its stream outputs silence.
    ThreadPanic(String),
    /// The Hushwave Mic driver is not installed or not running.
    DriverMissing,
    /// The driver's shared ring does not match this engine version.
    DriverIncompatible(String),
    /// The requested noise-suppression model cannot be used.
    Model(String),
}

impl fmt::Display for AudioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AudioError::Api { context, error } => write!(f, "{context} failed: {error}"),
            AudioError::DeviceLost { device } => {
                write!(
                    f,
                    "\"{device}\" was disconnected. Reconnect it or pick another device."
                )
            }
            AudioError::NoDevice(m) => write!(f, "{m}"),
            AudioError::UnsupportedFormat(m) => write!(f, "unsupported device format: {m}"),
            AudioError::ThreadPanic(m) => write!(f, "internal error in audio thread: {m}"),
            AudioError::DriverMissing => write!(
                f,
                "\"Hushwave Mic\" is not available: the virtual microphone driver is not installed or is disabled."
            ),
            AudioError::DriverIncompatible(m) => {
                write!(f, "the Hushwave Mic driver does not match this version of Hushwave ({m}); reinstall Hushwave")
            }
            AudioError::Model(m) => write!(f, "noise-suppression model: {m}"),
        }
    }
}

impl std::error::Error for AudioError {}

/// Attach a context string to a `windows` result.
pub(crate) trait Context<T> {
    fn ctx(self, context: &'static str) -> Result<T, AudioError>;
}

impl<T> Context<T> for windows::core::Result<T> {
    fn ctx(self, context: &'static str) -> Result<T, AudioError> {
        self.map_err(|error| AudioError::Api { context, error })
    }
}

/// True if `e` means the endpoint went away.
pub(crate) fn is_device_lost(e: &windows::core::Error) -> bool {
    use windows::Win32::Media::Audio::{
        AUDCLNT_E_DEVICE_INVALIDATED, AUDCLNT_E_SERVICE_NOT_RUNNING,
    };
    let c = e.code();
    c == AUDCLNT_E_DEVICE_INVALIDATED || c == AUDCLNT_E_SERVICE_NOT_RUNNING
}
