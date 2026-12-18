//! Process resource usage (CPU time, memory) for the benchmark and the
//! monitor. Never called from real-time threads.

use std::time::{Duration, Instant};

/// Number of logical processors.
pub fn logical_cpus() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
}

/// Total CPU time (user + kernel) consumed by this process so far.
pub fn process_cpu_time() -> Option<Duration> {
    imp::process_cpu_time()
}

/// Resident memory of this process in bytes (working set on Windows).
pub fn resident_memory_bytes() -> Option<u64> {
    imp::resident_memory_bytes()
}

/// Peak resident memory of this process in bytes.
pub fn peak_memory_bytes() -> Option<u64> {
    imp::peak_memory_bytes()
}

/// Measures process CPU usage between successive calls.
pub struct CpuMeter {
    last_wall: Instant,
    last_cpu: Option<Duration>,
    cpus: usize,
}

impl CpuMeter {
    pub fn new() -> Self {
        Self {
            last_wall: Instant::now(),
            last_cpu: process_cpu_time(),
            cpus: logical_cpus(),
        }
    }

    /// CPU usage since the previous call, as a percentage of the whole
    /// machine (all logical processors = 100%).
    pub fn sample_percent(&mut self) -> Option<f32> {
        let now = Instant::now();
        let cpu = process_cpu_time()?;
        let wall = now.duration_since(self.last_wall).as_secs_f64();
        let used = cpu.checked_sub(self.last_cpu?)?.as_secs_f64();
        self.last_wall = now;
        self.last_cpu = Some(cpu);
        if wall <= 0.0 {
            return None;
        }
        Some((used / wall / self.cpus as f64 * 100.0) as f32)
    }
}

impl Default for CpuMeter {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(windows)]
mod imp {
    use std::time::Duration;
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

    fn ft(f: FILETIME) -> u64 {
        ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64
    }

    pub fn process_cpu_time() -> Option<Duration> {
        let (mut c, mut e, mut k, mut u) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        // SAFETY: valid out-pointers; the pseudo handle needs no closing.
        unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u).ok()? };
        Some(Duration::from_nanos((ft(k) + ft(u)) * 100))
    }

    fn counters() -> Option<PROCESS_MEMORY_COUNTERS> {
        let mut pmc = PROCESS_MEMORY_COUNTERS {
            cb: core::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            ..Default::default()
        };
        // SAFETY: pmc is a correctly sized out-structure.
        unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc, pmc.cb).ok()? };
        Some(pmc)
    }

    pub fn resident_memory_bytes() -> Option<u64> {
        counters().map(|c| c.WorkingSetSize as u64)
    }

    pub fn peak_memory_bytes() -> Option<u64> {
        counters().map(|c| c.PeakWorkingSetSize as u64)
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::time::Duration;

    pub fn process_cpu_time() -> Option<Duration> {
        // /proc/self/stat fields 14 (utime) and 15 (stime), in clock ticks.
        let s = std::fs::read_to_string("/proc/self/stat").ok()?;
        let rest = &s[s.rfind(')')? + 2..];
        let f: Vec<&str> = rest.split_whitespace().collect();
        let ut: u64 = f.get(11)?.parse().ok()?;
        let st: u64 = f.get(12)?.parse().ok()?;
        // USER_HZ is 100 on every mainstream Linux configuration.
        Some(Duration::from_millis((ut + st) * 10))
    }

    fn status_kb(key: &str) -> Option<u64> {
        let s = std::fs::read_to_string("/proc/self/status").ok()?;
        let line = s.lines().find(|l| l.starts_with(key))?;
        line.split_whitespace().nth(1)?.parse().ok()
    }

    pub fn resident_memory_bytes() -> Option<u64> {
        status_kb("VmRSS:").map(|k| k * 1024)
    }

    pub fn peak_memory_bytes() -> Option<u64> {
        status_kb("VmHWM:").map(|k| k * 1024)
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod imp {
    use std::time::Duration;
    pub fn process_cpu_time() -> Option<Duration> {
        None
    }
    pub fn resident_memory_bytes() -> Option<u64> {
        None
    }
    pub fn peak_memory_bytes() -> Option<u64> {
        None
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn reports_something_on_supported_platforms() {
        #[cfg(any(windows, target_os = "linux"))]
        {
            assert!(super::resident_memory_bytes().unwrap_or(0) > 0);
            assert!(super::process_cpu_time().is_some());
        }
        assert!(super::logical_cpus() >= 1);
    }
}
