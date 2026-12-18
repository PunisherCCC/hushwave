//! Live engine: microphone → processing → playback device.
//!
//! Two real-time threads connected by a lock-free ring buffer:
//!
//! * **capture** (MMCSS "Pro Audio"): reads WASAPI packets, converts to mono,
//!   resamples to 48 kHz, cuts 10 ms frames, runs the processing chain and
//!   pushes the result into the ring.
//! * **render** (MMCSS "Pro Audio"): pulls from the ring, resamples to the
//!   output device rate and writes WASAPI buffers. It keeps the buffered
//!   amount bounded (trimming when the two device clocks drift apart) and
//!   plays silence whenever no processed audio is available, so a stalled or
//!   failed capture thread can never produce garbage.
//!
//! With [`OutputTarget::VirtualMic`] there is no render thread: the capture
//! thread writes into the shared ring of the "Hushwave Mic" driver, which
//! presents it to Windows as a microphone. If the engine stops, the driver
//! runs dry and delivers silence.

use super::capture::CaptureStream;
use super::com::ComApartment;
use super::mmcss::MmcssGuard;
use super::render::RenderStream;
use super::virtual_mic::open_virtual_mic;
use super::{is_device_lost, AudioError};
use crate::consts::{FRAME_SECONDS, FRAME_SIZE, SAMPLE_RATE};
use crate::dsp::convert::{downmix_to_mono, upmix_from_mono, SampleFormat};
use crate::dsp::resampler::Resampler;
use crate::model_select::{resolve, ModelChoice};
use crate::processor::{Controls, FrameProcessor, Framer};
use crate::ring::{ring_pair, Consumer, Producer, RingMonitor, RingStatus};
use crate::rt::{enable_flush_denormals, panic_message};
use crate::stats::EngineStats;
use crate::suppressor::{Suppressor, SuppressorKind};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Ring between capture and render: 8192 samples (~170 ms) of head-room.
const RING_CAPACITY: usize = 8192;
/// Event wait timeout; bounds how long `stop` takes.
const WAIT_MS: u32 = 100;
/// Extra safety margin kept in the ring, in 48 kHz samples (1 ms).
const RING_MARGIN: usize = 48;

/// Where the processed audio goes.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum OutputTarget {
    /// The "Hushwave Mic" virtual microphone (the product path).
    #[default]
    VirtualMic,
    /// A playback device (a virtual cable, or for listening). `None` = default
    /// output.
    Device(Option<String>),
    /// Nowhere: for the microphone test and for listening to oneself while no
    /// virtual microphone is available.
    Nothing,
}

/// Which devices to use.
#[derive(Clone, Debug, Default)]
pub struct LiveConfig {
    /// Capture endpoint ID; `None` = default microphone.
    pub input_id: Option<String>,
    /// Destination of the processed audio.
    pub output: OutputTarget,
    /// Request the smallest engine period the drivers support.
    pub low_latency: bool,
    /// Noise suppressor: auto-selected model, a given file, or DSP.
    pub model: ModelChoice,
}

/// Description of an opened stream.
#[derive(Clone, Debug)]
pub struct StreamInfo {
    pub device_name: String,
    pub sample_rate: u32,
    pub channels: usize,
    pub format: SampleFormat,
    /// Device period in milliseconds.
    pub period_ms: f32,
    /// Endpoint buffer in milliseconds.
    pub buffer_ms: f32,
    /// True if a low-latency period is in use.
    pub low_latency: bool,
}

/// The thread that plays the result for the user as well ("listen to
/// yourself"), next to the normal output.
struct Listener {
    stop: Arc<AtomicBool>,
    join: JoinHandle<()>,
}

/// Running engine. Dropping it stops all its threads.
pub struct LiveEngine {
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
    stats: Arc<EngineStats>,
    controls: Arc<Controls>,
    failure: Arc<Mutex<Option<AudioError>>>,
    capture_info: StreamInfo,
    render_info: Option<StreamInfo>,
    virtual_mic: Option<RingMonitor>,
    /// Reading end of the listening ring while nobody listens.
    listen_ring: Arc<Mutex<Option<Consumer>>>,
    listener: Option<Listener>,
    suppressor: SuppressorKind,
    model_path: Option<PathBuf>,
    model_notes: Vec<String>,
}

type Ready = Option<SyncSender<Result<StreamInfo, AudioError>>>;

impl LiveEngine {
    /// Open the devices and start streaming. Returns once every thread is
    /// running, or with the first setup error.
    pub fn start(config: LiveConfig, controls: Arc<Controls>) -> Result<Self, AudioError> {
        let stats = Arc::new(EngineStats::new());
        let stop = Arc::new(AtomicBool::new(false));
        let failure = Arc::new(Mutex::new(None));

        // Destination ring: the driver's shared ring, or a private one
        // drained by a render thread.
        let (producer, consumer, virtual_mic, skip_when_idle) = match &config.output {
            OutputTarget::VirtualMic => {
                let p = open_virtual_mic()?;
                let m = p.monitor();
                (Some(p), None, Some(m), true)
            }
            OutputTarget::Device(_) => {
                let (p, c) = ring_pair(RING_CAPACITY, SAMPLE_RATE)
                    .map_err(|e| AudioError::ThreadPanic(format!("ring allocation: {e}")))?;
                (Some(p), Some(c), None, false)
            }
            OutputTarget::Nothing => (None, None, None, false),
        };
        let (listen_producer, listen_consumer) = ring_pair(RING_CAPACITY, SAMPLE_RATE)
            .map_err(|e| AudioError::ThreadPanic(format!("ring allocation: {e}")))?;

        // Load (and for `Auto`, benchmark) the model here, off the audio
        // threads. Done after opening the destination, so a missing driver
        // fails fast without touching the model file.
        let resolved = resolve(&config.model, controls.strength())
            .map_err(|e| AudioError::Model(e.to_string()))?;
        let suppressor_kind = resolved.suppressor.kind();
        let (model_path, model_notes) = (resolved.path, resolved.notes);
        let suppressor = resolved.suppressor;

        let mut threads = Vec::new();
        let (cap_tx, cap_rx) = sync_channel(1);
        {
            let (cfg, controls, stats, stop2, failure) = (
                config.clone(),
                controls.clone(),
                stats.clone(),
                stop.clone(),
                failure.clone(),
            );
            threads.push(spawn(
                "hushwave-capture",
                stop.clone(),
                failure,
                Some(cap_tx),
                move |ready| {
                    capture_main(
                        &cfg,
                        controls,
                        suppressor,
                        stats,
                        &stop2,
                        Outputs {
                            main: producer,
                            skip_when_idle,
                            listen: listen_producer,
                        },
                        ready,
                    )
                },
            )?);
        }
        let mut ren_rx = None;
        if let (Some(consumer), OutputTarget::Device(output_id)) = (consumer, &config.output) {
            let (ren_tx, rx) = sync_channel(1);
            ren_rx = Some(rx);
            let mut consumer = consumer;
            let (output_id, low_latency, stats, stop2, failure) = (
                output_id.clone(),
                config.low_latency,
                stats.clone(),
                stop.clone(),
                failure.clone(),
            );
            match spawn(
                "hushwave-render",
                stop.clone(),
                failure,
                Some(ren_tx),
                move |ready| {
                    render_main(
                        output_id.as_deref(),
                        low_latency,
                        stats,
                        &stop2,
                        &mut consumer,
                        ready,
                    )
                },
            ) {
                Ok(t) => threads.push(t),
                Err(e) => {
                    stop.store(true, Ordering::Relaxed);
                    for t in threads.drain(..) {
                        let _ = t.join();
                    }
                    return Err(e);
                }
            }
        }

        let wait = |rx: std::sync::mpsc::Receiver<Result<StreamInfo, AudioError>>| {
            rx.recv_timeout(Duration::from_secs(10))
                .unwrap_or_else(|_| {
                    Err(AudioError::ThreadPanic(
                        "audio thread did not start in time".into(),
                    ))
                })
        };
        let cap = wait(cap_rx);
        let ren = ren_rx.map(wait).transpose();
        match (cap, ren) {
            (Ok(capture_info), Ok(render_info)) => {
                stats.capture_period_ms.store(capture_info.period_ms);
                if let Some(r) = &render_info {
                    stats.render_period_ms.store(r.period_ms);
                }
                Ok(Self {
                    stop,
                    threads,
                    stats,
                    controls,
                    failure,
                    capture_info,
                    render_info,
                    virtual_mic,
                    listen_ring: Arc::new(Mutex::new(Some(listen_consumer))),
                    listener: None,
                    suppressor: suppressor_kind,
                    model_path,
                    model_notes,
                })
            }
            (Err(e), _) | (_, Err(e)) => {
                stop.store(true, Ordering::Relaxed);
                for t in threads.drain(..) {
                    let _ = t.join();
                }
                Err(e)
            }
        }
    }

    pub fn stats(&self) -> &Arc<EngineStats> {
        &self.stats
    }

    pub fn controls(&self) -> &Arc<Controls> {
        &self.controls
    }

    pub fn capture_info(&self) -> &StreamInfo {
        &self.capture_info
    }

    /// The playback stream, when output goes to a device.
    pub fn render_info(&self) -> Option<&StreamInfo> {
        self.render_info.as_ref()
    }

    /// The noise suppressor in use.
    pub fn suppressor_kind(&self) -> SuppressorKind {
        self.suppressor
    }

    /// The model file in use, if any.
    pub fn model_path(&self) -> Option<&std::path::Path> {
        self.model_path.as_deref()
    }

    /// How the suppressor was chosen (missing files, CPU benchmark, ...).
    pub fn model_notes(&self) -> &[String] {
        &self.model_notes
    }

    /// State of the "Hushwave Mic" ring, when output goes to the virtual mic.
    pub fn virtual_mic_status(&self) -> Option<RingStatus> {
        self.virtual_mic.as_ref().map(|m| m.status())
    }

    /// Let the user hear the result on the default output as well. Returns
    /// whether they do; a problem there never disturbs the normal output.
    pub fn set_listening(&mut self, on: bool) -> bool {
        if self.listener.as_ref().is_some_and(|l| l.join.is_finished()) {
            self.listener = None;
        }
        if on == self.listener.is_some() {
            return on;
        }
        if !on {
            self.stop_listening();
            return false;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let (ring, stop2) = (self.listen_ring.clone(), stop.clone());
        let spawned = std::thread::Builder::new()
            .name("hushwave-listen".into())
            .spawn(move || {
                let Some(mut consumer) = ring.lock().ok().and_then(|mut r| r.take()) else {
                    return;
                };
                let old = consumer.available();
                consumer.skip(old);
                // Its own counters: the app shows those of the real output.
                let stats = Arc::new(EngineStats::new());
                let result = catch_unwind(AssertUnwindSafe(|| {
                    render_main(None, true, stats, &stop2, &mut consumer, &mut None)
                }));
                if let Ok(Err(e)) = result {
                    log::warn!("listening stopped: {e}");
                }
                if let Ok(mut r) = ring.lock() {
                    *r = Some(consumer);
                }
            });
        match spawned {
            Ok(join) => {
                self.controls.set_listening(true);
                self.listener = Some(Listener { stop, join });
                true
            }
            Err(_) => false,
        }
    }

    fn stop_listening(&mut self) {
        self.controls.set_listening(false);
        if let Some(l) = self.listener.take() {
            l.stop.store(true, Ordering::Relaxed);
            let _ = l.join.join();
        }
    }

    /// The first error that stopped a thread, if any.
    pub fn failure(&self) -> Option<AudioError> {
        self.failure.lock().ok().and_then(|g| g.clone())
    }

    /// True while both threads are alive.
    pub fn is_running(&self) -> bool {
        self.threads.iter().all(|t| !t.is_finished())
    }

    /// Stop all threads and wait for them.
    pub fn stop(&mut self) {
        self.stop_listening();
        self.stop.store(true, Ordering::Relaxed);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

impl Drop for LiveEngine {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Spawn a worker that reports setup through `ready`, records its exit
/// error in `failure`, and turns panics into errors.
fn spawn<F>(
    name: &str,
    stop: Arc<AtomicBool>,
    failure: Arc<Mutex<Option<AudioError>>>,
    ready: Ready,
    body: F,
) -> Result<JoinHandle<()>, AudioError>
where
    F: FnOnce(&mut Ready) -> Result<(), AudioError> + Send + 'static,
{
    std::thread::Builder::new()
        .name(name.to_string())
        .spawn(move || {
            let mut ready = ready;
            let result = match catch_unwind(AssertUnwindSafe(|| body(&mut ready))) {
                Ok(r) => r,
                Err(p) => Err(AudioError::ThreadPanic(panic_message(p.as_ref()))),
            };
            if let Err(e) = result {
                if let Some(tx) = ready.take() {
                    let _ = tx.send(Err(e.clone()));
                }
                if let Ok(mut f) = failure.lock() {
                    if f.is_none() {
                        *f = Some(e);
                    }
                }
                // One failed side stops the other.
                stop.store(true, Ordering::Relaxed);
            }
        })
        .map_err(|e| AudioError::ThreadPanic(format!("could not spawn {name}: {e}")))
}

fn report_ready(ready: &mut Ready, info: StreamInfo) {
    if let Some(tx) = ready.take() {
        let _ = tx.send(Ok(info));
    }
}

/// Where the capture thread puts its result.
struct Outputs {
    main: Option<Producer>,
    /// Write nothing while no app reads the virtual microphone.
    skip_when_idle: bool,
    listen: Producer,
}

fn capture_main(
    cfg: &LiveConfig,
    controls: Arc<Controls>,
    suppressor: Suppressor,
    stats: Arc<EngineStats>,
    stop: &AtomicBool,
    mut outputs: Outputs,
    ready: &mut Ready,
) -> Result<(), AudioError> {
    let _com = ComApartment::multithreaded()?;
    let stream = CaptureStream::open(cfg.input_id.as_deref(), cfg.low_latency)?;
    let layout = stream.layout();
    let rate = stream.sample_rate();
    let max_frames = stream.buffer_frames() as usize;
    let device = stream.device_name().to_string();

    // Everything the loop touches is allocated here.
    let mut mono = vec![0.0f32; max_frames];
    let mut resampler = Resampler::new(rate, SAMPLE_RATE, max_frames);
    let mut resampled = vec![0.0f32; resampler.max_output_for(max_frames)];
    let mut framer = Framer::new();
    let mut processor =
        FrameProcessor::with_suppressor(controls.clone(), Some(stats.clone()), suppressor);
    let mut load_avg = 0.0f32;
    let mut wait_avg: Option<f32> = None;
    stats
        .capture_resampler_ms
        .store(resampler.latency_input_samples() as f32 * 1000.0 / rate as f32);

    report_ready(
        ready,
        StreamInfo {
            device_name: device.clone(),
            sample_rate: rate,
            channels: layout.channels,
            format: layout.format,
            period_ms: stream.period_ms(),
            buffer_ms: max_frames as f32 * 1000.0 / rate as f32,
            low_latency: stream.low_latency(),
        },
    );

    let _mmcss = MmcssGuard::pro_audio();
    enable_flush_denormals();
    stream.start()?;

    while !stop.load(Ordering::Relaxed) {
        if !stream.wait(WAIT_MS) {
            continue;
        }
        let result = stream.drain(|pkt| {
            let n = pkt.frames.min(max_frames);
            if pkt.discontinuity {
                EngineStats::add(&stats.capture_glitches, 1);
            }
            match pkt.data {
                Some(bytes) => {
                    downmix_to_mono(bytes, layout, n, &mut mono);
                }
                None => mono[..n].fill(0.0),
            }
            let produced = resampler.process(&mono[..n], &mut resampled);
            let mut emitted = false;
            framer.push(&resampled[..produced], |frame| {
                emitted = true;
                let t0 = Instant::now();
                processor.process(frame);
                let load = (t0.elapsed().as_secs_f64() / FRAME_SECONDS) as f32;
                load_avg = 0.98 * load_avg + 0.02 * load;
                stats.dsp_load.store(load_avg);
                if load > stats.dsp_load_peak.load() {
                    stats.dsp_load_peak.store(load);
                }
                // With the virtual mic, nothing is queued while no app has
                // "Hushwave Mic" open (the driver resynchronises on open).
                if let Some(main) = &mut outputs.main {
                    if !outputs.skip_when_idle || main.consumer_active() {
                        let written = main.write(frame);
                        if written < frame.len() {
                            EngineStats::add(&stats.overruns, (frame.len() - written) as u64);
                        }
                    }
                }
                if controls.listening() {
                    // Full (nobody reads yet): the rest is dropped.
                    outputs.listen.write(frame);
                }
            });
            if emitted {
                // Samples that arrived after the last completed frame in the
                // same packet: that frame waited this long for delivery.
                let wait = framer.pending() as f32 * 1000.0 / SAMPLE_RATE as f32;
                let avg = match wait_avg {
                    Some(a) => 0.95 * a + 0.05 * wait,
                    None => wait,
                };
                wait_avg = Some(avg);
                stats.capture_wait_ms.store(avg);
            }
        });
        if let Err(e) = result {
            return Err(if is_device_lost(&e) {
                AudioError::DeviceLost { device }
            } else {
                AudioError::Api {
                    context: "reading microphone",
                    error: e,
                }
            });
        }
    }
    Ok(())
}

fn render_main(
    output_id: Option<&str>,
    low_latency: bool,
    stats: Arc<EngineStats>,
    stop: &AtomicBool,
    consumer: &mut Consumer,
    ready: &mut Ready,
) -> Result<(), AudioError> {
    let _com = ComApartment::multithreaded()?;
    let stream = RenderStream::open(output_id, low_latency)?;
    let layout = stream.layout();
    let rate = stream.sample_rate();
    let buffer_frames = stream.buffer_frames();
    let period_frames = stream.period_frames();
    let device = stream.device_name().to_string();

    // Keep about two device periods queued in the endpoint buffer.
    let target_queue = (2 * period_frames).min(buffer_frames);
    let period_48k = (period_frames as u64 * SAMPLE_RATE as u64).div_ceil(rate as u64) as usize;
    // Before starting (and after an underrun) wait until one full frame
    // plus one write's worth is buffered, so bursts of 480 samples from the
    // capture side never leave the render side short.
    let prime_level = FRAME_SIZE + 2 * period_48k + RING_MARGIN;
    // Above this the two device clocks have drifted: drop back to prime.
    let trim_level = prime_level + 2 * FRAME_SIZE;

    let max_in = (buffer_frames as u64 * SAMPLE_RATE as u64 / rate as u64) as usize + 1024;
    let mut resampler = Resampler::new(SAMPLE_RATE, rate, max_in);
    let mut inbuf = vec![0.0f32; max_in];
    let mut outbuf = vec![0.0f32; buffer_frames as usize];
    let mut priming = true;

    // Pre-roll silence so the first period does not glitch.
    stream
        .write_silence(target_queue)
        .map_err(|error| AudioError::Api {
            context: "pre-rolling output",
            error,
        })?;

    report_ready(
        ready,
        StreamInfo {
            device_name: device.clone(),
            sample_rate: rate,
            channels: layout.channels,
            format: layout.format,
            period_ms: stream.period_ms(),
            buffer_ms: buffer_frames as f32 * 1000.0 / rate as f32,
            low_latency: stream.low_latency(),
        },
    );

    let _mmcss = MmcssGuard::pro_audio();
    enable_flush_denormals();
    stream.start()?;

    let map_err = |e: windows::core::Error| {
        if is_device_lost(&e) {
            AudioError::DeviceLost {
                device: device.clone(),
            }
        } else {
            AudioError::Api {
                context: "writing output",
                error: e,
            }
        }
    };

    while !stop.load(Ordering::Relaxed) {
        if !stream.wait(WAIT_MS) {
            continue;
        }
        let padding = stream.padding().map_err(map_err)?;
        let want = target_queue.saturating_sub(padding);
        if want == 0 {
            continue;
        }
        let avail = consumer.available();
        stats.ring_fill.store(avail as u32, Ordering::Relaxed);
        stats
            .render_queued_ms
            .store((padding + want) as f32 * 1000.0 / rate as f32);

        if priming {
            if avail >= prime_level {
                priming = false;
            } else {
                stream.write_silence(want).map_err(map_err)?;
                continue;
            }
        }
        if avail > trim_level {
            let n = consumer.skip(avail - prime_level);
            EngineStats::add(&stats.latency_trims, n as u64);
        }

        let want_us = want as usize;
        let need = resampler.input_needed_for(want_us).min(inbuf.len());
        let got = consumer.read(&mut inbuf[..need]);
        if got < need {
            inbuf[got..need].fill(0.0);
            EngineStats::add(&stats.underruns, 1);
            priming = true;
        }
        let n = resampler.process(&inbuf[..need], &mut outbuf[..want_us]);
        if n < want_us {
            outbuf[n..want_us].fill(0.0);
        }
        stream
            .write(want, |bytes| {
                upmix_from_mono(&outbuf[..want_us], layout, bytes);
            })
            .map_err(map_err)?;
    }
    Ok(())
}
