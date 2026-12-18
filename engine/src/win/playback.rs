//! Plays a recording on the default output (microphone test).

use super::com::ComApartment;
use super::render::RenderStream;
use super::AudioError;
use crate::consts::SAMPLE_RATE;
use crate::dsp::convert::upmix_from_mono;
use crate::dsp::resampler::resample_offline;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    done: AtomicBool,
    /// Progress in 1/1000.
    progress: AtomicU32,
}

/// A sound being played. Dropping it stops the sound.
pub struct Playback {
    shared: Arc<Shared>,
    join: Option<JoinHandle<()>>,
}

impl Playback {
    /// Play `samples` (48 kHz mono). `None` if no thread could be started.
    pub fn start(samples: Vec<f32>) -> Option<Self> {
        let shared = Arc::new(Shared::default());
        let shared2 = shared.clone();
        let join = std::thread::Builder::new()
            .name("hushwave-playback".into())
            .spawn(move || {
                if let Err(e) = play(samples, &shared2) {
                    log::warn!("cannot play the recording: {e}");
                }
                shared2.done.store(true, Ordering::Release);
            })
            .ok()?;
        Some(Self {
            shared,
            join: Some(join),
        })
    }

    pub fn is_done(&self) -> bool {
        self.shared.done.load(Ordering::Acquire)
    }

    /// Share played, 0..1.
    pub fn progress(&self) -> f32 {
        self.shared.progress.load(Ordering::Relaxed) as f32 / 1000.0
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

fn play(samples: Vec<f32>, shared: &Shared) -> Result<(), AudioError> {
    let _com = ComApartment::multithreaded()?;
    let stream = RenderStream::open(None, false)?;
    let (layout, rate) = (stream.layout(), stream.sample_rate());
    let sound = if rate == SAMPLE_RATE {
        samples
    } else {
        resample_offline(&samples, SAMPLE_RATE, rate)
    };
    let failed = |error| AudioError::Api {
        context: "playing the recording",
        error,
    };
    let mut at = 0usize;
    stream.start()?;
    while !shared.stop.load(Ordering::Acquire) {
        if !stream.wait(100) {
            continue;
        }
        let queued = stream.padding().map_err(failed)?;
        if at >= sound.len() {
            if queued == 0 {
                break;
            }
            continue;
        }
        let n = (stream.buffer_frames() - queued) as usize;
        let n = n.min(sound.len() - at);
        stream
            .write(n as u32, |bytes| {
                upmix_from_mono(&sound[at..at + n], layout, bytes);
            })
            .map_err(failed)?;
        at += n;
        let heard = at.saturating_sub(queued as usize);
        let share = heard as f32 / sound.len().max(1) as f32;
        shared
            .progress
            .store((share * 1000.0) as u32, Ordering::Relaxed);
    }
    Ok(())
}
