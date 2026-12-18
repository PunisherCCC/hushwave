//! Connection to the "Hushwave Mic" virtual microphone driver.
//!
//! The driver creates a shared section `Global\HushwaveMicRing` holding a
//! [`crate::ring::RingHeader`] followed by 16384 `f32` samples. The engine
//! maps it and becomes the ring's producer; the driver is the consumer and
//! hands the audio to Windows as a capture endpoint.

use super::AudioError;
use crate::consts::SAMPLE_RATE;
use crate::ring::{ring_bytes, Producer, RingHeader, RING_MAGIC, RING_VERSION};
use std::sync::Arc;
use windows::core::w;
use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, HANDLE};
use windows::Win32::System::Memory::{
    MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_READ, FILE_MAP_WRITE,
    MEMORY_MAPPED_VIEW_ADDRESS,
};

/// Ring capacity used by the driver (must match `HUSH_RING_CAPACITY`).
pub const VIRTUAL_MIC_CAPACITY: usize = 16_384;

struct MappedView {
    handle: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
}

// SAFETY: the mapping is process-wide; access goes through the ring's
// atomic protocol.
unsafe impl Send for MappedView {}
unsafe impl Sync for MappedView {}

impl Drop for MappedView {
    fn drop(&mut self) {
        // SAFETY: we own both the view and the handle.
        unsafe {
            let _ = UnmapViewOfFile(self.view);
            let _ = CloseHandle(self.handle);
        }
    }
}

/// Open the driver's ring and return its producer end.
pub fn open_virtual_mic() -> Result<Producer, AudioError> {
    let bytes = ring_bytes(VIRTUAL_MIC_CAPACITY);
    // SAFETY: plain Win32 calls; the returned handle and view are owned by
    // `MappedView` and released in its Drop.
    unsafe {
        let handle = OpenFileMappingW(
            (FILE_MAP_READ | FILE_MAP_WRITE).0,
            false,
            w!("Global\\HushwaveMicRing"),
        )
        .map_err(|e| {
            if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() {
                AudioError::DriverMissing
            } else if e.code() == ERROR_ACCESS_DENIED.to_hresult() {
                AudioError::DriverIncompatible("access to the Hushwave Mic ring was denied".into())
            } else {
                AudioError::Api {
                    context: "OpenFileMappingW(HushwaveMicRing)",
                    error: e,
                }
            }
        })?;
        let view = MapViewOfFile(handle, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, bytes);
        if view.Value.is_null() {
            let error = windows::core::Error::from_win32();
            let _ = CloseHandle(handle);
            return Err(AudioError::Api {
                context: "MapViewOfFile(HushwaveMicRing)",
                error,
            });
        }
        let mapped = Arc::new(MappedView { handle, view });

        let header = &*(view.Value as *const RingHeader);
        if header.magic != RING_MAGIC
            || header.version != RING_VERSION
            || header.capacity as usize != VIRTUAL_MIC_CAPACITY
            || header.sample_rate != SAMPLE_RATE
        {
            return Err(AudioError::DriverIncompatible(format!(
                "ring header magic {:#x}, version {}, capacity {}, rate {}",
                header.magic, header.version, header.capacity, header.sample_rate
            )));
        }
        Producer::from_raw(view.Value as *mut u8, VIRTUAL_MIC_CAPACITY, mapped)
            .map_err(|e| AudioError::DriverIncompatible(e.to_string()))
    }
}
