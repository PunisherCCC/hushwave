//! End-to-end test of the virtual microphone, with no real microphone:
//! a test signal is written into the driver's ring exactly as the engine
//! would, and read back from the "Hushwave Mic" endpoint through WASAPI like
//! any app (Discord, Zoom, ...) would.
//!
//! 1. A 997 Hz tone checks that the audio arrives intact: no dropouts,
//!    clicks or skipped chunks.
//! 2. Short bursts every 500 ms measure the latency added by the driver and
//!    the Windows audio engine, using the capture packets' timestamps.

use super::capture::CaptureStream;
use super::com::ComApartment;
use super::device::{list_devices, Direction};
use super::virtual_mic::open_virtual_mic;
use super::AudioError;
use crate::consts::{FRAME_SIZE, SAMPLE_RATE};
use crate::dsp::convert::downmix_to_mono;
use crate::ring::RingStatus;
use crate::selftest::{analyze_tone, find_onsets, first_signal, ToneReport};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

const TONE_HZ: f64 = 997.0;
const TONE_AMP: f64 = 0.5;
const TONE_SECONDS: usize = 5;
const PULSE_SECONDS: usize = 4;
/// Burst spacing (500 ms) and length (1 ms).
const PULSE_EVERY: usize = 24_000;
const PULSE_LEN: usize = 48;

/// Outcome of [`run`].
#[derive(Debug)]
pub struct SelfTestReport {
    pub endpoint_name: String,
    pub tone: ToneReport,
    /// Latency of each detected burst, ring write to app capture, in ms.
    pub latencies_ms: Vec<f64>,
    pub bursts_sent: usize,
    /// Driver counters before and after the test.
    pub ring_before: RingStatus,
    pub ring_after: RingStatus,
    /// Samples the ring could not take (should be 0).
    pub ring_full: u64,
}

impl SelfTestReport {
    pub fn passed(&self) -> bool {
        self.tone.passed() && self.latencies_ms.len() + 1 >= self.bursts_sent && self.ring_full == 0
    }
}

fn qpc_100ns() -> u64 {
    let mut c = 0i64;
    let mut f = 0i64;
    // SAFETY: valid out-pointers; these calls cannot fail on Windows XP+.
    unsafe {
        let _ = QueryPerformanceCounter(&mut c);
        let _ = QueryPerformanceFrequency(&mut f);
    }
    if f <= 0 {
        return 0;
    }
    ((c as i128 * 10_000_000) / f as i128) as u64
}

/// Sample `i` of the test signal and whether a burst starts there.
fn test_sample(i: usize) -> (f32, bool) {
    let tone_len = TONE_SECONDS * SAMPLE_RATE as usize;
    if i < tone_len {
        let t = i as f64 / SAMPLE_RATE as f64;
        (
            (TONE_AMP * (2.0 * core::f64::consts::PI * TONE_HZ * t).sin()) as f32,
            false,
        )
    } else {
        let k = (i - tone_len) % PULSE_EVERY;
        // Leave 250 ms of silence between tone and the first burst.
        let j = i - tone_len;
        if j >= PULSE_EVERY / 2 && k < PULSE_LEN {
            (0.9, k == 0)
        } else {
            (0.0, false)
        }
    }
}

/// Run the self-test. The engine must not be writing to the ring at the
/// same time (stop the Hushwave app / monitor first).
pub fn run() -> Result<SelfTestReport, AudioError> {
    let _com = ComApartment::multithreaded()?;
    let mut producer = open_virtual_mic()?;
    let monitor = producer.monitor();

    let endpoint = list_devices(Direction::Capture)?
        .into_iter()
        .find(|d| d.name.to_lowercase().contains("hushwave"))
        .ok_or_else(|| {
            AudioError::NoDevice("The \"Hushwave Mic\" endpoint was not found in Windows.".into())
        })?;
    let stream = CaptureStream::open(Some(&endpoint.id), false)?;
    if stream.sample_rate() != SAMPLE_RATE {
        return Err(AudioError::UnsupportedFormat(format!(
            "Hushwave Mic runs at {} Hz, expected {}",
            stream.sample_rate(),
            SAMPLE_RATE
        )));
    }
    let layout = stream.layout();
    let max_frames = stream.buffer_frames() as usize;
    stream.start()?;
    // Give the endpoint a moment so the driver reports Active.
    std::thread::sleep(Duration::from_millis(200));
    let ring_before = monitor.status();

    // Producer: paced by wall clock in 10 ms blocks, like the engine.
    let total = (TONE_SECONDS + PULSE_SECONDS) * SAMPLE_RATE as usize;
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = channel::<u64>(); // QPC (100 ns) at which each burst was written
    let stop2 = stop.clone();
    let writer = std::thread::spawn(move || {
        let start = Instant::now();
        let mut written = 0usize;
        let mut full = 0u64;
        let mut block = vec![0.0f32; FRAME_SIZE];
        while written < total && !stop2.load(Ordering::Relaxed) {
            let due = (start.elapsed().as_secs_f64() * SAMPLE_RATE as f64) as usize;
            while written + FRAME_SIZE <= due.min(total) {
                let mut burst = false;
                for (k, s) in block.iter_mut().enumerate() {
                    let (v, b) = test_sample(written + k);
                    *s = v;
                    burst |= b;
                }
                let n = producer.write(&block);
                full += (FRAME_SIZE - n) as u64;
                if burst {
                    let _ = tx.send(qpc_100ns());
                }
                written += FRAME_SIZE;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        full
    });

    // Consumer: read the endpoint like an app would.
    let mut captured: Vec<f32> = Vec::with_capacity(total + SAMPLE_RATE as usize * 2);
    let mut packet_times: Vec<(usize, u64)> = Vec::new();
    let mut mono = vec![0.0f32; max_frames];
    let deadline = Instant::now() + Duration::from_secs((TONE_SECONDS + PULSE_SECONDS) as u64 + 2);
    let mut read_err = None;
    while Instant::now() < deadline {
        if !stream.wait(100) {
            continue;
        }
        let r = stream.drain(|p| {
            let n = p.frames.min(max_frames);
            match p.data {
                Some(b) => {
                    downmix_to_mono(b, layout, n, &mut mono);
                }
                None => mono[..n].fill(0.0),
            }
            if p.qpc_100ns != 0 {
                packet_times.push((captured.len(), p.qpc_100ns));
            }
            captured.extend_from_slice(&mono[..n]);
        });
        if let Err(e) = r {
            read_err = Some(AudioError::Api {
                context: "reading Hushwave Mic",
                error: e,
            });
            break;
        }
    }
    stop.store(true, Ordering::Relaxed);
    let ring_full = writer.join().unwrap_or(0);
    stream.stop();
    if let Some(e) = read_err {
        return Err(e);
    }
    let ring_after = monitor.status();

    // --- Tone -------------------------------------------------------------
    let tone_len = TONE_SECONDS * SAMPLE_RATE as usize;
    let start = first_signal(&captured, 0.05).unwrap_or(captured.len());
    let tone_region = if start + tone_len <= captured.len() {
        // Skip 100 ms at each end (fade-in of the first block, tone end).
        &captured[start + 4_800..start + tone_len - 4_800]
    } else {
        &captured[0..0]
    };
    let tone = analyze_tone(tone_region, SAMPLE_RATE, TONE_HZ, TONE_AMP);

    // --- Latency ----------------------------------------------------------
    let sent: Vec<u64> = rx.try_iter().collect();
    let search_from = (start + tone_len).min(captured.len());
    let onsets: Vec<usize> = find_onsets(&captured[search_from..], 0.5, PULSE_EVERY / 4)
        .into_iter()
        .map(|i| i + search_from)
        .collect();
    let sample_time = |idx: usize| -> Option<u64> {
        // Timestamp of the packet containing idx, plus the offset inside it.
        let pos = packet_times.partition_point(|&(first, _)| first <= idx);
        let (first, qpc) = *packet_times.get(pos.checked_sub(1)?)?;
        Some(qpc + ((idx - first) as u64 * 10_000_000) / SAMPLE_RATE as u64)
    };
    let latencies_ms = onsets
        .iter()
        .zip(&sent)
        .filter_map(|(&idx, &t_sent)| {
            let t_cap = sample_time(idx)?;
            Some((t_cap as f64 - t_sent as f64) / 10_000.0)
        })
        .collect();

    Ok(SelfTestReport {
        endpoint_name: endpoint.name,
        tone,
        latencies_ms,
        bursts_sent: sent.len(),
        ring_before,
        ring_after,
        ring_full,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_signal_layout() {
        let tone_len = TONE_SECONDS * SAMPLE_RATE as usize;
        assert!(!test_sample(0).1);
        let bursts: Vec<usize> = (tone_len..tone_len + PULSE_SECONDS * 48_000)
            .filter(|&i| test_sample(i).1)
            .collect();
        // The first burst comes 500 ms into the pulse section.
        assert_eq!(bursts.len(), PULSE_SECONDS * 2 - 1);
        // Every burst starts on a 10 ms block boundary.
        assert!(bursts.iter().all(|b| b % FRAME_SIZE == 0));
    }
}
