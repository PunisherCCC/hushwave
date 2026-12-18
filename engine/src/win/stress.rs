//! Stress workload for the Hushwave Mic driver, meant to run while Driver
//! Verifier watches `hushwavemic.sys` (`hushwave-driver stress [minutes]`,
//! procedure in `docs/phase6.md`). It reports what it did; the verdict on
//! the driver is Verifier's (a bug check names the fault) plus two checks
//! here: apps never receive non-finite or out-of-range samples, and the
//! microphone is silent once no producer writes.
//!
//! Workload, in rounds of 30 s until the time is up:
//! - Exclusive-mode sweep (first 4 s of a round, shared readers paused):
//!   opens the endpoint in exclusive mode with 36 formats (1–3 channels,
//!   44.1/48/96 kHz, 16/24/32-bit PCM and 32-bit float). Only 48 kHz
//!   mono/stereo 16-bit/float are supported; the rest exercise the driver's
//!   rejection paths. Opened streams run for 100–300 ms.
//! - Two shared-mode readers open, start, stop, restart and close the
//!   endpoint at random intervals (30 ms – 2 s), with and without the
//!   low-latency period.
//! - One producer writes the shared ring in random phases: paced tone,
//!   stalls (underruns), floods (overrun, driver trims), NaN/Inf/denormal/
//!   huge sample bits, odd write sizes, closing and reopening the ring, and
//!   writing arbitrary `write_pos` values into the shared header.

use super::capture::CaptureStream;
use super::com::ComApartment;
use super::device::{list_devices, open_device, Direction};
use super::virtual_mic::open_virtual_mic;
use super::AudioError;
use crate::consts::SAMPLE_RATE;
use crate::dsp::convert::downmix_to_mono;
use crate::ring::Producer;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::core::GUID;
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Media::Audio::{
    IAudioCaptureClient, IAudioClient, AUDCLNT_SHAREMODE_EXCLUSIVE, WAVEFORMATEX,
    WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0,
};
use windows::Win32::Media::KernelStreaming::{KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE};
use windows::Win32::Media::Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
use windows::Win32::System::Com::CLSCTX_ALL;
use windows::Win32::System::Performance::QueryPerformanceCounter;

/// Producer phases, in the order of [`StressReport::producer_phases`].
pub const PRODUCER_PHASES: [&str; 7] = [
    "paced tone",
    "stall",
    "flood",
    "hostile samples",
    "header scribble",
    "close/reopen ring",
    "odd write sizes",
];

const ROUND: Duration = Duration::from_secs(30);
const EXCLUSIVE_WINDOW: Duration = Duration::from_secs(4);
const MAX_NOTES: usize = 24;

/// What [`run`] did.
#[derive(Debug, Default)]
pub struct StressReport {
    pub seconds: u64,
    pub shared_sessions: u64,
    pub shared_open_failures: u64,
    pub restarts_in_session: u64,
    pub exclusive_attempts: u64,
    pub exclusive_opened: u64,
    pub producer_phases: [u64; PRODUCER_PHASES.len()],
    pub samples_written: u64,
    pub frames_captured: u64,
    /// Captured samples that were NaN/Inf or outside [-1, 1] (must be 0).
    pub bad_samples: u64,
    /// Largest |sample| captured in the final silence check (must be 0).
    pub silence_peak: Option<f32>,
    /// Distinct errors seen (expected ones included, e.g. unsupported
    /// formats are counted, not listed).
    pub notes: Vec<String>,
}

impl StressReport {
    pub fn passed(&self) -> bool {
        self.bad_samples == 0
            && self.shared_sessions > 0
            && self.silence_peak.is_some_and(|p| p == 0.0)
    }
}

#[derive(Default)]
struct Shared {
    shared_sessions: AtomicU64,
    shared_open_failures: AtomicU64,
    restarts_in_session: AtomicU64,
    exclusive_attempts: AtomicU64,
    exclusive_opened: AtomicU64,
    phases: [AtomicU64; PRODUCER_PHASES.len()],
    samples_written: AtomicU64,
    frames_captured: AtomicU64,
    bad_samples: AtomicU64,
    /// Shared readers stay closed while this is set (exclusive sweep).
    exclusive_window: AtomicBool,
    notes: Mutex<Vec<String>>,
}

impl Shared {
    fn note(&self, text: String) {
        if let Ok(mut n) = self.notes.lock() {
            if n.len() < MAX_NOTES && !n.contains(&text) {
                n.push(text);
            }
        }
    }
}

/// xorshift64*: deterministic enough, no dependencies.
struct Rng(u64);

impl Rng {
    fn seeded(salt: u64) -> Self {
        let mut c = 0i64;
        // SAFETY: valid out-pointer.
        unsafe {
            let _ = QueryPerformanceCounter(&mut c);
        }
        Rng((c as u64 ^ salt.wrapping_mul(0x9E37_79B9_7F4A_7C15)) | 1)
    }
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
    fn range(&mut self, lo: u64, hi: u64) -> u64 {
        lo + self.below(hi - lo + 1)
    }
    fn ms(&mut self, lo: u64, hi: u64) -> Duration {
        Duration::from_millis(self.range(lo, hi))
    }
}

/// Sample bits a hostile producer might write.
fn hostile_sample(rng: &mut Rng) -> f32 {
    const BITS: [u32; 10] = [
        0x7FC0_0000, // NaN
        0xFFC0_0001, // negative NaN with payload
        0x7F80_0000, // +Inf
        0xFF80_0000, // -Inf
        0x0000_0001, // smallest denormal
        0x7F7F_FFFF, // f32::MAX
        0xFF7F_FFFF, // f32::MIN
        0x8000_0000, // -0.0
        0x3F80_0000, // 1.0
        0xBF80_0000, // -1.0
    ];
    if rng.below(4) == 0 {
        f32::from_bits(rng.next() as u32)
    } else {
        f32::from_bits(BITS[rng.below(BITS.len() as u64) as usize])
    }
}

/// Write for `dur` at 48 kHz, `fill` producing each block of `block()` samples.
fn paced(
    p: &mut Producer,
    dur: Duration,
    sh: &Shared,
    mut block: impl FnMut() -> usize,
    mut fill: impl FnMut(&mut [f32]),
) {
    let start = Instant::now();
    let mut written = 0usize;
    let mut buf = vec![0.0f32; 2048];
    while start.elapsed() < dur {
        let due = (start.elapsed().as_secs_f64() * SAMPLE_RATE as f64) as usize;
        while written < due {
            let n = block().clamp(1, buf.len());
            fill(&mut buf[..n]);
            sh.samples_written
                .fetch_add(p.write(&buf[..n]) as u64, Ordering::Relaxed);
            written += n;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn producer(deadline: Instant, sh: &Shared) {
    let mut rng = Rng::seeded(1);
    let mut ring: Option<Producer> = None;
    let mut phase_t = 0.0f64;
    while Instant::now() < deadline {
        let Some(p) = ring.as_mut() else {
            match open_virtual_mic() {
                Ok(p) => ring = Some(p),
                Err(e) => {
                    sh.note(format!("opening the ring: {e}"));
                    std::thread::sleep(Duration::from_millis(200));
                }
            }
            continue;
        };
        let phase = rng.below(PRODUCER_PHASES.len() as u64) as usize;
        sh.phases[phase].fetch_add(1, Ordering::Relaxed);
        let mut tone = |b: &mut [f32]| {
            for s in b {
                *s = (0.3 * (phase_t * 2.0 * std::f64::consts::PI * 440.0).sin()) as f32;
                phase_t += 1.0 / SAMPLE_RATE as f64;
            }
        };
        match phase {
            0 => {
                let d = rng.ms(300, 3000);
                paced(p, d, sh, || 480, &mut tone);
            }
            1 => std::thread::sleep(rng.ms(20, 800)),
            2 => {
                let until = Instant::now() + rng.ms(100, 600);
                let mut buf = [0.0f32; 1024];
                while Instant::now() < until {
                    tone(&mut buf);
                    let n = p.write(&buf);
                    sh.samples_written.fetch_add(n as u64, Ordering::Relaxed);
                    if n == 0 {
                        std::thread::yield_now();
                    }
                }
            }
            3 => {
                let d = rng.ms(200, 1500);
                let mut r2 = Rng::seeded(rng.next());
                paced(
                    p,
                    d,
                    sh,
                    || 480,
                    |b| b.iter_mut().for_each(|s| *s = hostile_sample(&mut r2)),
                );
            }
            4 => {
                let w = p.stress_write_pos();
                let cap = p.capacity() as u64;
                let values = [
                    0,
                    u64::MAX,
                    1 << 63,
                    (1 << 63) - 1,
                    w.wrapping_sub(1),
                    w.wrapping_sub(cap * 3),
                    w.wrapping_add(cap * 1000 + 7),
                    rng.next(),
                ];
                for _ in 0..rng.range(1, 6) {
                    p.stress_set_write_pos(values[rng.below(values.len() as u64) as usize]);
                    std::thread::sleep(rng.ms(1, 40));
                }
                p.stress_resync();
                let d = rng.ms(100, 500);
                paced(p, d, sh, || 480, &mut tone);
            }
            5 => {
                ring = None;
                std::thread::sleep(rng.ms(0, 300));
            }
            _ => {
                let d = rng.ms(300, 2000);
                let mut r2 = Rng::seeded(rng.next());
                paced(p, d, sh, || r2.range(1, 1500) as usize, &mut tone);
            }
        }
    }
    if let Some(p) = ring.as_mut() {
        // Leave an empty, consistent ring behind.
        p.stress_resync();
    }
}

/// Read packets until `until`; count frames and bad samples.
fn read_for(stream: &CaptureStream, until: Instant, sh: &Shared, mono: &mut [f32]) -> bool {
    let layout = stream.layout();
    while Instant::now() < until {
        if !stream.wait(50) {
            continue;
        }
        let mut bad = 0u64;
        let mut frames = 0u64;
        let r = stream.drain(|pk| {
            let n = pk.frames.min(mono.len());
            frames += pk.frames as u64;
            if let Some(b) = pk.data {
                let got = downmix_to_mono(b, layout, n, mono);
                bad += mono[..got]
                    .iter()
                    .filter(|s| !s.is_finite() || s.abs() > 1.0001)
                    .count() as u64;
            }
        });
        sh.frames_captured.fetch_add(frames, Ordering::Relaxed);
        sh.bad_samples.fetch_add(bad, Ordering::Relaxed);
        if let Err(e) = r {
            sh.note(format!("reading Hushwave Mic: {e}"));
            return false;
        }
    }
    true
}

fn shared_reader(id: &str, salt: u64, deadline: Instant, sh: &Shared) {
    let _com = match ComApartment::multithreaded() {
        Ok(c) => c,
        Err(e) => return sh.note(format!("COM: {e}")),
    };
    let mut rng = Rng::seeded(salt);
    let mut mono = vec![0.0f32; 1 << 16];
    while Instant::now() < deadline {
        if sh.exclusive_window.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(20));
            continue;
        }
        let stream = match CaptureStream::open(Some(id), rng.below(2) == 0) {
            Ok(s) => s,
            Err(e) => {
                sh.shared_open_failures.fetch_add(1, Ordering::Relaxed);
                sh.note(format!("shared open: {e}"));
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
        };
        sh.shared_sessions.fetch_add(1, Ordering::Relaxed);
        if let Err(e) = stream.start() {
            sh.note(format!("shared start: {e}"));
            continue;
        }
        let end = (Instant::now() + rng.ms(30, 2000)).min(deadline);
        while Instant::now() < end && !sh.exclusive_window.load(Ordering::Relaxed) {
            let slice = (Instant::now() + rng.ms(10, 400)).min(end);
            if !read_for(&stream, slice, sh, &mut mono) {
                break;
            }
            if rng.below(4) == 0 {
                stream.stop();
                std::thread::sleep(rng.ms(0, 50));
                if let Err(e) = stream.start() {
                    sh.note(format!("shared restart: {e}"));
                    break;
                }
                sh.restarts_in_session.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

fn wave_format(channels: u16, rate: u32, bits: u16, float: bool) -> WAVEFORMATEXTENSIBLE {
    let block = channels * bits / 8;
    WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
            nChannels: channels,
            nSamplesPerSec: rate,
            nAvgBytesPerSec: rate * block as u32,
            nBlockAlign: block,
            wBitsPerSample: bits,
            cbSize: (core::mem::size_of::<WAVEFORMATEXTENSIBLE>()
                - core::mem::size_of::<WAVEFORMATEX>()) as u16,
        },
        Samples: WAVEFORMATEXTENSIBLE_0 {
            wValidBitsPerSample: bits,
        },
        dwChannelMask: match channels {
            1 => 0x4, // front centre
            2 => 0x3, // front left | right
            _ => 0x7, // + centre
        },
        SubFormat: if float {
            KSDATAFORMAT_SUBTYPE_IEEE_FLOAT
        } else {
            KSDATAFORMAT_SUBTYPE_PCM
        },
    }
}

/// One exclusive-mode open with `fmt`. Ok(true) if the stream ran.
fn exclusive_once(
    id: &str,
    fmt: &WAVEFORMATEXTENSIBLE,
    run: Duration,
) -> windows::core::Result<bool> {
    let (dev, _) = open_device(Direction::Capture, Some(id))
        .map_err(|e| windows::core::Error::new(E_FAIL, e.to_string()))?;
    // SAFETY: COM calls on valid interfaces; `fmt` outlives the calls.
    unsafe {
        let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
        let pfmt = fmt as *const WAVEFORMATEXTENSIBLE as *const WAVEFORMATEX;
        if client
            .IsFormatSupported(AUDCLNT_SHAREMODE_EXCLUSIVE, pfmt, None)
            .is_err()
        {
            return Ok(false);
        }
        let (mut def, mut min) = (0i64, 0i64);
        client.GetDevicePeriod(Some(&mut def), Some(&mut min))?;
        let period = def.max(min).max(30_000);
        // Polling mode: buffer of several periods.
        client.Initialize(
            AUDCLNT_SHAREMODE_EXCLUSIVE,
            0,
            period * 4,
            0,
            pfmt,
            Some(&GUID::zeroed()),
        )?;
        let capture: IAudioCaptureClient = client.GetService()?;
        client.Start()?;
        let until = Instant::now() + run;
        while Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
            loop {
                let next = capture.GetNextPacketSize()?;
                if next == 0 {
                    break;
                }
                let mut data: *mut u8 = core::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                capture.ReleaseBuffer(frames)?;
            }
        }
        client.Stop()?;
        client.Reset()?;
    }
    Ok(true)
}

fn exclusive_sweep(id: &str, rng: &mut Rng, sh: &Shared) {
    for channels in 1..=3u16 {
        for rate in [44_100u32, 48_000, 96_000] {
            for (bits, float) in [(16u16, false), (24, false), (32, false), (32, true)] {
                sh.exclusive_attempts.fetch_add(1, Ordering::Relaxed);
                let fmt = wave_format(channels, rate, bits, float);
                match exclusive_once(id, &fmt, rng.ms(100, 300)) {
                    Ok(true) => {
                        sh.exclusive_opened.fetch_add(1, Ordering::Relaxed);
                    }
                    Ok(false) => {}
                    Err(e) => sh.note(format!(
                        "exclusive {channels} ch {rate} Hz {bits}-bit{}: {}",
                        if float { " float" } else { "" },
                        e.message()
                    )),
                }
            }
        }
    }
}

/// After the producer stopped: the endpoint must deliver exact silence.
fn silence_peak(id: &str, sh: &Shared) -> Option<f32> {
    let stream = CaptureStream::open(Some(id), false).ok()?;
    stream.start().ok()?;
    let layout = stream.layout();
    let mut mono = vec![0.0f32; 1 << 16];
    let start = Instant::now();
    let mut peak = 0.0f32;
    // The driver drains what is buffered (≤ 30 ms), then outputs zeros.
    while start.elapsed() < Duration::from_millis(1500) {
        if !stream.wait(50) {
            continue;
        }
        let counting = start.elapsed() > Duration::from_millis(500);
        let r = stream.drain(|pk| {
            if let (Some(b), true) = (pk.data, counting) {
                let n = downmix_to_mono(b, layout, pk.frames.min(mono.len()), &mut mono);
                for s in &mono[..n] {
                    peak = peak.max(if s.is_finite() {
                        s.abs()
                    } else {
                        f32::INFINITY
                    });
                }
            }
        });
        if let Err(e) = r {
            sh.note(format!("silence check: {e}"));
            return None;
        }
    }
    Some(peak)
}

/// Run the stress workload for `duration`. The Hushwave app must not be
/// running (it would be a second producer). `progress` gets a line every
/// round.
pub fn run(duration: Duration, mut progress: impl FnMut(&str)) -> Result<StressReport, AudioError> {
    let _com = ComApartment::multithreaded()?;
    // Fail early with the usual messages if the driver is missing.
    drop(open_virtual_mic()?);
    let endpoint = list_devices(Direction::Capture)?
        .into_iter()
        .find(|d| d.name.to_lowercase().contains("hushwave"))
        .ok_or_else(|| {
            AudioError::NoDevice("The \"Hushwave Mic\" endpoint was not found in Windows.".into())
        })?;
    let id = endpoint.id.as_str();
    let sh = Shared::default();
    let start = Instant::now();
    let deadline = start + duration;

    std::thread::scope(|s| {
        let sh = &sh;
        s.spawn(move || producer(deadline, sh));
        s.spawn(move || shared_reader(id, 2, deadline, sh));
        s.spawn(move || shared_reader(id, 3, deadline, sh));
        let mut rng = Rng::seeded(4);
        let mut round = 0u32;
        while Instant::now() < deadline {
            round += 1;
            let round_end = (Instant::now() + ROUND).min(deadline);
            sh.exclusive_window.store(true, Ordering::Relaxed);
            // Let the shared readers close their streams.
            std::thread::sleep(Duration::from_millis(500));
            let sweep_end = Instant::now() + EXCLUSIVE_WINDOW;
            exclusive_sweep(id, &mut rng, sh);
            while Instant::now() < sweep_end.min(round_end) {
                std::thread::sleep(Duration::from_millis(50));
            }
            sh.exclusive_window.store(false, Ordering::Relaxed);
            while Instant::now() < round_end {
                std::thread::sleep(Duration::from_millis(100));
            }
            progress(&format!(
                "round {round}: {} s, {} shared sessions, {} exclusive opens, {:.1} M samples written, {} bad samples",
                start.elapsed().as_secs(),
                sh.shared_sessions.load(Ordering::Relaxed),
                sh.exclusive_opened.load(Ordering::Relaxed),
                sh.samples_written.load(Ordering::Relaxed) as f64 / 1e6,
                sh.bad_samples.load(Ordering::Relaxed)
            ));
        }
    });

    let silence = silence_peak(id, &sh);
    let mut phases = [0u64; PRODUCER_PHASES.len()];
    for (d, s) in phases.iter_mut().zip(&sh.phases) {
        *d = s.load(Ordering::Relaxed);
    }
    let notes = sh.notes.lock().map(|n| n.clone()).unwrap_or_default();
    Ok(StressReport {
        seconds: start.elapsed().as_secs(),
        shared_sessions: sh.shared_sessions.load(Ordering::Relaxed),
        shared_open_failures: sh.shared_open_failures.load(Ordering::Relaxed),
        restarts_in_session: sh.restarts_in_session.load(Ordering::Relaxed),
        exclusive_attempts: sh.exclusive_attempts.load(Ordering::Relaxed),
        exclusive_opened: sh.exclusive_opened.load(Ordering::Relaxed),
        producer_phases: phases,
        samples_written: sh.samples_written.load(Ordering::Relaxed),
        frames_captured: sh.frames_captured.load(Ordering::Relaxed),
        bad_samples: sh.bad_samples.load(Ordering::Relaxed),
        silence_peak: silence,
        notes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wave_formats_are_consistent() {
        let f = wave_format(2, 48_000, 16, false);
        assert_eq!({ f.Format.nBlockAlign }, 4);
        assert_eq!({ f.Format.nAvgBytesPerSec }, 192_000);
        assert_eq!({ f.Format.cbSize }, 22);
        let f = wave_format(1, 44_100, 32, true);
        assert_eq!({ f.Format.nBlockAlign }, 4);
        let sub = f.SubFormat;
        assert_eq!(sub, KSDATAFORMAT_SUBTYPE_IEEE_FLOAT);
        let f = wave_format(3, 96_000, 24, false);
        assert_eq!({ f.Format.nBlockAlign }, 9);
        assert_eq!({ f.dwChannelMask }, 0x7);
    }

    #[test]
    fn rng_ranges() {
        let mut r = Rng::seeded(7);
        for _ in 0..1000 {
            let v = r.range(3, 9);
            assert!((3..=9).contains(&v));
        }
        assert!((0..1000)
            .map(|_| hostile_sample(&mut r))
            .any(|s| s.is_nan()));
    }
}
