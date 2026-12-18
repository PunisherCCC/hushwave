//! Helpers for real-time threads.

/// Enable flush-to-zero and denormals-are-zero for the calling thread so
/// that decaying filter states never hit the slow denormal path.
pub fn enable_flush_denormals() {
    #[cfg(target_arch = "x86_64")]
    {
        #[allow(deprecated)]
        // SAFETY: only sets the FTZ (bit 15) and DAZ (bit 6) flags of MXCSR
        // for this thread; every x86-64 CPU supports both.
        unsafe {
            use core::arch::x86_64::{_mm_getcsr, _mm_setcsr};
            _mm_setcsr(_mm_getcsr() | 0x8040);
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: sets the FZ bit (24) of FPCR for this thread only.
        unsafe {
            let mut fpcr: u64;
            core::arch::asm!("mrs {}, fpcr", out(reg) fpcr);
            fpcr |= 1 << 24;
            core::arch::asm!("msr fpcr, {}", in(reg) fpcr);
        }
    }
}

/// Extract a readable message from a panic payload.
pub fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_string()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn denormals_flush_after_enable() {
        std::thread::spawn(|| {
            super::enable_flush_denormals();
            let tiny = core::hint::black_box(f32::MIN_POSITIVE);
            let r = core::hint::black_box(tiny * 0.5);
            #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
            assert_eq!(r, 0.0);
            let _ = r;
        })
        .join()
        .expect("thread");
    }

    #[test]
    fn panic_messages() {
        let r = std::panic::catch_unwind(|| panic!("boom {}", 1));
        let e = r.expect_err("panicked");
        assert_eq!(super::panic_message(e.as_ref()), "boom 1");
    }
}
