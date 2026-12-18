//! COM apartment and handle helpers.

use super::{AudioError, Context};
use windows::Win32::Foundation::{CloseHandle, HANDLE, RPC_E_CHANGED_MODE, WAIT_OBJECT_0};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

/// Joins the calling thread to the multi-threaded COM apartment for its
/// lifetime. Create it before any COM object and drop it after all of them.
pub struct ComApartment {
    owned: bool,
}

impl ComApartment {
    pub fn multithreaded() -> Result<Self, AudioError> {
        // SAFETY: plain COM initialisation for the current thread.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() {
            Ok(Self { owned: true })
        } else if hr == RPC_E_CHANGED_MODE {
            // Already initialised as STA by someone else; COM is usable but
            // this guard must not uninitialise it.
            Ok(Self { owned: false })
        } else {
            Err(windows::core::Error::from(hr)).ctx("CoInitializeEx")
        }
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.owned {
            // SAFETY: balances the successful CoInitializeEx above.
            unsafe { CoUninitialize() };
        }
    }
}

/// Auto-reset Win32 event, closed on drop.
pub struct Event(HANDLE);

// SAFETY: event handles may be used from any thread.
unsafe impl Send for Event {}

impl Event {
    pub fn new() -> Result<Self, AudioError> {
        // SAFETY: creates an unnamed auto-reset event.
        let h = unsafe { CreateEventW(None, false, false, None) }.ctx("CreateEventW")?;
        Ok(Self(h))
    }

    pub fn handle(&self) -> HANDLE {
        self.0
    }

    /// Wait up to `ms` milliseconds. Returns true if signalled.
    #[inline]
    pub fn wait(&self, ms: u32) -> bool {
        // SAFETY: the handle is valid for the lifetime of self.
        unsafe { WaitForSingleObject(self.0, ms) == WAIT_OBJECT_0 }
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: we own the handle.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
