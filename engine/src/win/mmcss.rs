//! Multimedia Class Scheduler registration for real-time audio threads.

use windows::core::w;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW,
};

/// While alive, the current thread runs in the MMCSS "Pro Audio" class.
pub struct MmcssGuard(Option<HANDLE>);

impl MmcssGuard {
    /// Register the calling thread. Failure is not fatal (the thread simply
    /// keeps normal priority), so this never errors.
    pub fn pro_audio() -> Self {
        let mut index = 0u32;
        // SAFETY: valid task name and out-pointer.
        match unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut index) } {
            Ok(h) => Self(Some(h)),
            Err(_) => Self(None),
        }
    }

    pub fn is_active(&self) -> bool {
        self.0.is_some()
    }
}

impl Drop for MmcssGuard {
    fn drop(&mut self) {
        if let Some(h) = self.0 {
            // SAFETY: handle returned by AvSetMmThreadCharacteristicsW on
            // this same thread.
            unsafe {
                let _ = AvRevertMmThreadCharacteristics(h);
            }
        }
    }
}
