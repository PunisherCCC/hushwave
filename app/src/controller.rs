//! Engine supervisor.
//!
//! One background thread owns the [`LiveEngine`]. It starts it with the
//! user's microphone and output (Hushwave Mic, else a virtual cable, or the
//! chosen device), watches it, and:
//!
//! * restarts it with back-off (1 s → 30 s) when it fails ("the engine
//!   restarts itself if it fails");
//! * when the microphone is unplugged, waits for it to come back and
//!   reconnects (if auto-reconnect is on); with "Default microphone"
//!   selected it simply moves on to the new default;
//! * retries every few seconds while the driver is missing, so installing
//!   or re-enabling the driver needs no restart of the app;
//! * picks the neural model once per CPU / model-file combination (the
//!   benchmark result is cached in the settings);
//! * enumerates microphones for the UI (only while the window is visible).
//!
//! The thread sleeps on its command channel; while the engine runs it wakes
//! twice a second to check it, otherwise it only wakes for retries.

use crate::config::{ConfigStore, ModelCache};
use crate::status::{
    cable_microphone, is_cable, is_own_output, pick_device, pick_output, Device, EngineState,
    Output,
};
use hushwave_engine::model_select::{
    default_model_dirs, find_models, select_model, ModelChoice, ModelFiles,
};
use hushwave_engine::processor::Controls;
use hushwave_engine::stats::EngineStats;
use hushwave_engine::sysinfo::logical_cpus;
use hushwave_engine::win::com::ComApartment;
use hushwave_engine::win::{
    list_devices, open_virtual_mic, AudioError, Direction, LiveConfig, LiveEngine, OutputTarget,
};
use hushwave_engine::SuppressorKind;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Notifications sent to the UI (from the controller thread).
#[derive(Clone, Debug)]
pub enum Event {
    State(EngineState),
    Devices(Vec<Device>),
    /// Playback devices that can be chosen as output.
    Outputs(Vec<Device>),
    Suppressor(SuppressorKind),
}

/// Requests from the UI.
#[derive(Clone, Debug)]
pub enum Command {
    /// Microphone toggle.
    SetMicrophone(bool),
    /// The input or output device in the settings changed; restart with it.
    SetDevice,
    /// Window shown / hidden: enumerate devices only while visible.
    SetUiVisible(bool),
    /// The test or the guide needs sound even without a virtual microphone.
    SetPreview(bool),
    /// Play the result for the user as well.
    SetListening(bool),
    /// Forget the cached model choice and benchmark again.
    RerunModelSelection,
    /// Crash drill (`HUSHWAVE_CRASH_TEST=controller`): panic in the
    /// supervisor to exercise its recovery.
    CrashTest,
    Shutdown,
}

/// Live numbers for the statistics row.
#[derive(Clone, Default)]
pub struct LiveInfo {
    pub stats: Option<Arc<EngineStats>>,
    /// Audio waiting in the driver's buffer (only while an app uses the mic).
    pub driver_buffer_ms: f32,
    /// An app currently has Hushwave Mic open.
    pub mic_in_use: bool,
}

pub struct Controller {
    tx: Sender<Command>,
    live: Arc<Mutex<LiveInfo>>,
    join: Option<JoinHandle<()>>,
}

impl Controller {
    /// `listen` (developer flag): play on the default speakers whatever the
    /// settings say.
    pub fn start(
        store: Arc<ConfigStore>,
        controls: Arc<Controls>,
        listen: bool,
        on_event: impl Fn(Event) + Send + Sync + 'static,
    ) -> std::io::Result<Self> {
        let (tx, rx) = channel();
        let live = Arc::new(Mutex::new(LiveInfo::default()));
        let live2 = live.clone();
        let on_event: Arc<dyn Fn(Event) + Send + Sync> = Arc::new(on_event);
        let join = std::thread::Builder::new()
            .name("hushwave-controller".into())
            .spawn(move || {
                // A panic in the supervisor (a bug) must not leave the app
                // without audio: drop the broken supervisor, which stops its
                // engine, and start a fresh one after a pause.
                let mut ui_visible = false;
                let mut crashes = 0u32;
                loop {
                    let mut s = Supervisor {
                        store: store.clone(),
                        listen,
                        controls: controls.clone(),
                        on_event: on_event.clone(),
                        live: live2.clone(),
                        engine: None,
                        model: None,
                        retry_at: None,
                        backoff: Duration::from_secs(1),
                        ui_visible,
                        preview: false,
                        listening: false,
                        nowhere_since: None,
                        last_devices: None,
                        last_outputs: None,
                        devices_at: None,
                        state: EngineState::Starting,
                        health: None,
                    };
                    let result = catch_unwind(AssertUnwindSafe(|| s.run(&rx)));
                    ui_visible = s.ui_visible;
                    drop(s);
                    let Err(payload) = result else { break };
                    crashes += 1;
                    let pause = Duration::from_secs((1u64 << crashes.min(5)).min(30));
                    log::error!(
                        "engine controller failed ({}); restarting it in {} s",
                        crate::crash::panic_message(payload.as_ref()),
                        pause.as_secs()
                    );
                    on_event(Event::State(EngineState::Error(
                        "Internal error. Restarting the audio engine…".into(),
                    )));
                    let until = Instant::now() + pause;
                    loop {
                        let left = until.saturating_duration_since(Instant::now());
                        if left.is_zero() {
                            break;
                        }
                        match rx.recv_timeout(left) {
                            Ok(Command::Shutdown) | Err(RecvTimeoutError::Disconnected) => return,
                            Ok(Command::SetUiVisible(v)) => ui_visible = v,
                            // Settings are re-read from the config store on restart.
                            Ok(_) | Err(RecvTimeoutError::Timeout) => {}
                        }
                    }
                }
            })?;
        Ok(Self {
            tx,
            live,
            join: Some(join),
        })
    }

    pub fn send(&self, c: Command) {
        let _ = self.tx.send(c);
    }

    pub fn live(&self) -> LiveInfo {
        self.live.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        let _ = self.tx.send(Command::Shutdown);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

/// CPU brand string, used to invalidate the cached model choice.
// `__cpuid` is a safe function on newer toolchains; keep the `unsafe` blocks
// for the minimum supported Rust version.
#[allow(unused_unsafe)]
fn cpu_name() -> String {
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::x86_64::__cpuid;
        // SAFETY: CPUID is available on every x86-64 CPU.
        let max = unsafe { __cpuid(0x8000_0000) }.eax;
        if max >= 0x8000_0004 {
            let mut bytes = Vec::with_capacity(48);
            for leaf in 0x8000_0002u32..=0x8000_0004 {
                // SAFETY: leaf checked against the maximum above.
                let r = unsafe { __cpuid(leaf) };
                for v in [r.eax, r.ebx, r.ecx, r.edx] {
                    bytes.extend_from_slice(&v.to_le_bytes());
                }
            }
            return String::from_utf8_lossy(&bytes)
                .trim_matches(char::from(0))
                .trim()
                .to_string();
        }
    }
    std::env::consts::ARCH.to_string()
}

fn file_tag(p: &Option<std::path::PathBuf>) -> String {
    p.as_deref()
        .and_then(|p: &Path| std::fs::metadata(p).ok())
        .map(|m| {
            let t = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            format!("{}@{t}", m.len())
        })
        .unwrap_or_else(|| "-".into())
}

/// Identifies "this CPU with these model files".
pub fn fingerprint(cpu: &str, threads: usize, files: &ModelFiles) -> String {
    format!(
        "{cpu}|{threads}|full={}|lite={}",
        file_tag(&files.full),
        file_tag(&files.lite)
    )
}

/// Turn a cached kind back into a choice, if the file is still there.
pub fn cached_choice(cache: &ModelCache, files: &ModelFiles) -> Option<ModelChoice> {
    match cache.kind.as_str() {
        "full" => files.full.clone().map(ModelChoice::File),
        "lite" => files.lite.clone().map(ModelChoice::File),
        "dsp" => Some(ModelChoice::Dsp),
        _ => None,
    }
}

fn kind_from_name(name: &str) -> SuppressorKind {
    match name {
        "full" => SuppressorKind::NeuralFull,
        "lite" => SuppressorKind::NeuralLite,
        _ => SuppressorKind::Dsp,
    }
}

fn kind_name(k: SuppressorKind) -> &'static str {
    match k {
        SuppressorKind::NeuralFull => "full",
        SuppressorKind::NeuralLite => "lite",
        SuppressorKind::Dsp => "dsp",
    }
}

struct Supervisor {
    store: Arc<ConfigStore>,
    listen: bool,
    controls: Arc<Controls>,
    on_event: Arc<dyn Fn(Event) + Send + Sync>,
    live: Arc<Mutex<LiveInfo>>,
    engine: Option<LiveEngine>,
    model: Option<ModelChoice>,
    retry_at: Option<Instant>,
    backoff: Duration,
    ui_visible: bool,
    preview: bool,
    listening: bool,
    /// The engine runs without an output; when that was last looked into.
    nowhere_since: Option<Instant>,
    last_devices: Option<Vec<Device>>,
    last_outputs: Option<Vec<Device>>,
    devices_at: Option<Instant>,
    state: EngineState,
    /// Counters at the last health report while the engine runs.
    health: Option<Health>,
}

/// Engine and driver counters, logged as differences once a minute.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Counters {
    capture_glitches: u64,
    overruns: u64,
    underruns: u64,
    trims: u64,
    driver_underruns: u64,
    driver_trims: u64,
    dropped_log_lines: u64,
}

struct Health {
    at: Instant,
    last: Counters,
}

const HEALTH_INTERVAL: Duration = Duration::from_secs(60);

/// One log line describing what changed between two counter snapshots, or
/// `None` if nothing did.
fn health_line(prev: &Counters, now: &Counters, peak_load: f32) -> Option<String> {
    let d = |a: u64, b: u64| b.saturating_sub(a);
    let parts = [
        (
            "capture glitches",
            d(prev.capture_glitches, now.capture_glitches),
        ),
        ("ring overruns", d(prev.overruns, now.overruns)),
        ("render underruns", d(prev.underruns, now.underruns)),
        ("render trims", d(prev.trims, now.trims)),
        (
            "driver underruns",
            d(prev.driver_underruns, now.driver_underruns),
        ),
        ("driver trims", d(prev.driver_trims, now.driver_trims)),
        (
            "log lines dropped",
            d(prev.dropped_log_lines, now.dropped_log_lines),
        ),
    ];
    let changed: Vec<String> = parts
        .iter()
        .filter(|(_, v)| *v > 0)
        .map(|(n, v)| format!("{n} +{v}"))
        .collect();
    if changed.is_empty() {
        return None;
    }
    Some(format!(
        "audio, last minute: {}; peak DSP load {:.1}% of one core",
        changed.join(", "),
        peak_load * 100.0
    ))
}

const CHECK_INTERVAL: Duration = Duration::from_millis(500);
const DEVICE_REFRESH: Duration = Duration::from_secs(3);
const RECONNECT_POLL: Duration = Duration::from_secs(1);
const DRIVER_POLL: Duration = Duration::from_secs(3);
const MAX_BACKOFF: Duration = Duration::from_secs(30);

impl Supervisor {
    fn run(&mut self, rx: &std::sync::mpsc::Receiver<Command>) {
        let _com = match ComApartment::multithreaded() {
            Ok(c) => c,
            Err(e) => {
                self.set_state(EngineState::Error(e.to_string()));
                return;
            }
        };
        self.refresh_devices();
        // Pick (or benchmark) the model up front so the UI can show it even
        // while the engine cannot start.
        self.model_choice();
        if self.store.get().microphone {
            self.try_start();
        } else {
            self.set_state(EngineState::MicOff);
        }
        loop {
            let timeout = self.next_wakeup();
            let cmd = match timeout {
                Some(t) => match rx.recv_timeout(t) {
                    Ok(c) => Some(c),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => Some(Command::Shutdown),
                },
                None => Some(rx.recv().unwrap_or(Command::Shutdown)),
            };
            if let Some(cmd) = cmd {
                if !self.handle(cmd) {
                    break;
                }
            }
            self.tick();
        }
        self.stop_engine();
    }

    fn next_wakeup(&self) -> Option<Duration> {
        let mut t: Option<Duration> = None;
        let mut take = |d: Duration| t = Some(t.map_or(d, |c| c.min(d)));
        if self.engine.is_some() {
            take(CHECK_INTERVAL);
        }
        if let Some(at) = self.retry_at {
            take(at.saturating_duration_since(Instant::now()));
        }
        if self.ui_visible {
            let due = self
                .devices_at
                .map(|a| (a + DEVICE_REFRESH).saturating_duration_since(Instant::now()))
                .unwrap_or(Duration::ZERO);
            take(due);
        }
        t
    }

    /// Returns false on shutdown.
    fn handle(&mut self, cmd: Command) -> bool {
        match cmd {
            Command::SetMicrophone(on) => {
                if on {
                    self.backoff = Duration::from_secs(1);
                    self.try_start();
                } else {
                    self.stop_engine();
                    self.retry_at = None;
                    self.set_state(EngineState::MicOff);
                }
            }
            Command::SetDevice => {
                if self.store.get().microphone {
                    self.stop_engine();
                    self.backoff = Duration::from_secs(1);
                    self.try_start();
                }
            }
            Command::SetPreview(on) => {
                self.preview = on;
                self.preview_changed();
            }
            Command::SetListening(on) => {
                self.listening = on;
                self.preview_changed();
                self.apply_listening();
            }
            Command::SetUiVisible(v) => {
                self.ui_visible = v;
                if v {
                    self.refresh_devices();
                }
            }
            Command::RerunModelSelection => {
                self.store.update(|c| c.model = ModelCache::default());
                self.model = None;
                if self.engine.is_some() {
                    self.stop_engine();
                    self.try_start();
                } else {
                    self.model_choice();
                }
            }
            Command::CrashTest => panic!("crash drill: controller panic"),
            Command::Shutdown => return false,
        }
        true
    }

    fn tick(&mut self) {
        let now = Instant::now();
        if let Some(engine) = &self.engine {
            if engine.is_running() {
                let vm = engine.virtual_mic_status();
                if let Ok(mut l) = self.live.lock() {
                    l.mic_in_use = vm.is_some_and(|v| v.consumer_active);
                    l.driver_buffer_ms = vm
                        .filter(|v| v.consumer_active)
                        .map(|v| v.fill as f32 * 1000.0 / 48_000.0)
                        .unwrap_or(0.0);
                }
                let st = engine.stats();
                let counters = Counters {
                    capture_glitches: EngineStats::get(&st.capture_glitches),
                    overruns: EngineStats::get(&st.overruns),
                    underruns: EngineStats::get(&st.underruns),
                    trims: EngineStats::get(&st.latency_trims),
                    driver_underruns: vm.map(|v| v.consumer_underruns).unwrap_or(0),
                    driver_trims: vm.map(|v| v.consumer_trims).unwrap_or(0),
                    dropped_log_lines: crate::logging::dropped_lines(),
                };
                match &mut self.health {
                    None => {
                        st.take_peak_load();
                        self.health = Some(Health {
                            at: now,
                            last: counters,
                        });
                    }
                    Some(h) if now >= h.at + HEALTH_INTERVAL => {
                        let peak = st.take_peak_load();
                        match health_line(&h.last, &counters, peak) {
                            Some(line) => log::info!("{line}"),
                            None => log::debug!(
                                "audio, last minute: no glitches; peak DSP load {:.1}% of one core",
                                peak * 100.0
                            ),
                        }
                        *h = Health {
                            at: now,
                            last: counters,
                        };
                    }
                    Some(_) => {}
                }
            } else {
                let failure = engine.failure();
                self.stop_engine();
                self.on_failure(failure);
            }
        }
        if self.ui_visible && self.devices_at.map_or(true, |a| now >= a + DEVICE_REFRESH) {
            self.refresh_devices();
            // The cable's microphone may have a new name.
            if let EngineState::Running {
                output: Some(o),
                mic: Some(_),
            } = &self.state
            {
                let output = Some(o.clone());
                let mic = self.microphone_of(output.as_deref());
                self.set_state(EngineState::Running { output, mic });
            }
        }
        // Without an output: has a virtual microphone appeared?
        if self.nowhere_since.is_some_and(|at| now >= at + DRIVER_POLL) {
            self.nowhere_since = Some(now);
            if !matches!(self.output_target(), Some(OutputTarget::Nothing)) {
                self.stop_engine();
                self.try_start();
            }
        }
        if self.retry_at.is_some_and(|at| now >= at) {
            self.retry_at = None;
            if self.store.get().microphone {
                self.try_start();
            }
        }
    }

    /// Start or stop an engine that has no output.
    fn preview_changed(&mut self) {
        let wanted = self.preview || self.listening;
        if wanted && self.engine.is_none() && self.state == EngineState::DriverMissing {
            self.try_start();
        } else if !wanted && self.nowhere_since.is_some() {
            self.stop_engine();
            self.on_failure(Some(AudioError::DriverMissing));
        }
    }

    /// Hearing oneself makes no sense while the output already is a playback
    /// device.
    fn apply_listening(&mut self) {
        let on = self.listening
            && !matches!(
                &self.state,
                EngineState::Running {
                    output: Some(_),
                    mic: None
                }
            );
        if let Some(e) = &mut self.engine {
            e.set_listening(on);
        }
    }

    fn set_state(&mut self, s: EngineState) {
        if s != self.state {
            match &s {
                EngineState::Error(e) => log::warn!("engine state: error: {e}"),
                EngineState::Disconnected { device } => {
                    log::warn!("engine state: \"{device}\" disconnected")
                }
                other => log::info!("engine state: {other:?}"),
            }
            self.state = s.clone();
            (self.on_event)(Event::State(s));
        }
    }

    fn refresh_devices(&mut self) -> Vec<Device> {
        self.devices_at = Some(Instant::now());
        self.refresh_outputs();
        let list: Vec<Device> = match list_devices(Direction::Capture) {
            Ok(l) => l
                .into_iter()
                .map(|d| Device {
                    id: d.id,
                    name: d.name,
                    is_default: d.is_default,
                })
                .filter(|d| !is_own_output(&d.name))
                .collect(),
            Err(e) => {
                log::warn!("cannot list microphones: {e}");
                return self.last_devices.clone().unwrap_or_default();
            }
        };
        if self.last_devices.as_ref() != Some(&list) {
            self.last_devices = Some(list.clone());
            (self.on_event)(Event::Devices(list.clone()));
        }
        list
    }

    fn refresh_outputs(&mut self) -> Vec<Device> {
        let list: Vec<Device> = match list_devices(Direction::Render) {
            Ok(l) => l
                .into_iter()
                .map(|d| Device {
                    id: d.id,
                    name: d.name,
                    is_default: d.is_default,
                })
                .collect(),
            Err(e) => {
                log::warn!("cannot list playback devices: {e}");
                return self.last_outputs.clone().unwrap_or_default();
            }
        };
        if self.last_outputs.as_ref() != Some(&list) {
            self.last_outputs = Some(list.clone());
            (self.on_event)(Event::Outputs(list.clone()));
        }
        list
    }

    /// Where to play, from the settings and what is available. `None`: the
    /// chosen device is missing.
    fn output_target(&mut self) -> Option<OutputTarget> {
        if self.listen {
            return Some(OutputTarget::Device(None));
        }
        let cfg = self.store.get();
        let outputs = self.refresh_outputs();
        let driver = cfg.output_id().is_none() && open_virtual_mic().is_ok();
        match pick_output(&outputs, cfg.output_id(), driver) {
            Output::HushwaveMic if !driver && (self.preview || self.listening) => {
                Some(OutputTarget::Nothing)
            }
            Output::HushwaveMic => Some(OutputTarget::VirtualMic),
            Output::Device(d) => Some(OutputTarget::Device(Some(d.id))),
            Output::Missing => None,
        }
    }

    /// What other apps have to choose when we play into `output`.
    fn microphone_of(&self, output: Option<&str>) -> Option<String> {
        if !output.is_some_and(is_cable) {
            return None;
        }
        let names: Vec<String> = list_devices(Direction::Capture)
            .ok()?
            .into_iter()
            .map(|d| d.name)
            .collect();
        cable_microphone(&names)
    }

    fn model_choice(&mut self) -> ModelChoice {
        if let Some(m) = &self.model {
            return m.clone();
        }
        let files = find_models(&default_model_dirs());
        let threads = logical_cpus();
        let fp = fingerprint(&cpu_name(), threads, &files);
        let cfg = self.store.get();
        let (choice, kind) = match cached_choice(&cfg.model, &files) {
            Some(c) if cfg.model.fingerprint == fp => (c, kind_from_name(&cfg.model.kind)),
            _ => {
                // First launch on this machine (or new model files): benchmark.
                let sel = select_model(&files, threads);
                for n in &sel.notes {
                    log::info!("model selection: {n}");
                }
                let kind = sel.kind();
                let cache = ModelCache {
                    kind: kind_name(kind).into(),
                    fingerprint: fp,
                };
                self.store.update(|c| c.model = cache.clone());
                match cached_choice(&cache, &files) {
                    Some(c) => (c, kind),
                    None => (ModelChoice::Dsp, SuppressorKind::Dsp),
                }
            }
        };
        // Report the plan now; a running engine reports what it really loaded.
        (self.on_event)(Event::Suppressor(kind));
        self.model = Some(choice.clone());
        choice
    }

    fn try_start(&mut self) {
        if self.engine.is_some() {
            return;
        }
        // A retry keeps showing what it is waiting for (driver, microphone)
        // instead of flickering through "Starting".
        if matches!(
            self.state,
            EngineState::MicOff | EngineState::Running { .. } | EngineState::Preview
        ) {
            self.set_state(EngineState::Starting);
        }
        let cfg = self.store.get();
        let devices = self.refresh_devices();
        let device = match pick_device(&devices, cfg.input_id()) {
            Some(d) => d.clone(),
            None => {
                if cfg.input_id().is_some() {
                    let name = if cfg.input_device_name.is_empty() {
                        "The microphone".to_string()
                    } else {
                        cfg.input_device_name.clone()
                    };
                    self.set_state(EngineState::Disconnected { device: name });
                    if cfg.auto_reconnect {
                        self.retry_at = Some(Instant::now() + RECONNECT_POLL);
                    }
                } else {
                    self.set_state(EngineState::NoMicrophone);
                    self.retry_at = Some(Instant::now() + RECONNECT_POLL);
                }
                return;
            }
        };
        let Some(output) = self.output_target() else {
            let device = if cfg.output_device_name.is_empty() {
                "The output device".to_string()
            } else {
                cfg.output_device_name.clone()
            };
            self.set_state(EngineState::OutputMissing { device });
            self.retry_at = Some(Instant::now() + RECONNECT_POLL);
            return;
        };
        let nowhere = output == OutputTarget::Nothing;
        let model = self.model_choice();
        let config = LiveConfig {
            input_id: Some(device.id.clone()),
            output,
            low_latency: true,
            model,
        };
        match LiveEngine::start(config, self.controls.clone()) {
            Ok(engine) => {
                for n in engine.model_notes() {
                    log::info!("{n}");
                }
                let c = engine.capture_info();
                log::info!(
                    "capturing from \"{}\": {} Hz, {} ch, {:?}, period {:.1} ms{}; suppressor {}",
                    c.device_name,
                    c.sample_rate,
                    c.channels,
                    c.format,
                    c.period_ms,
                    if c.low_latency { " (low latency)" } else { "" },
                    engine.suppressor_kind().name()
                );
                if let Some(r) = engine.render_info() {
                    log::info!(
                        "playing to \"{}\": {} Hz, {} ch, period {:.1} ms",
                        r.device_name,
                        r.sample_rate,
                        r.channels,
                        r.period_ms
                    );
                }
                let output = engine.render_info().map(|r| r.device_name.clone());
                (self.on_event)(Event::Suppressor(engine.suppressor_kind()));
                if let Ok(mut l) = self.live.lock() {
                    l.stats = Some(engine.stats().clone());
                }
                self.engine = Some(engine);
                self.backoff = Duration::from_secs(1);
                if nowhere {
                    self.nowhere_since = Some(Instant::now());
                    self.set_state(EngineState::Preview);
                } else {
                    let mic = self.microphone_of(output.as_deref());
                    self.set_state(EngineState::Running { output, mic });
                }
                self.apply_listening();
            }
            Err(e) => self.on_failure(Some(e)),
        }
    }

    fn stop_engine(&mut self) {
        self.health = None;
        self.nowhere_since = None;
        if let Some(mut e) = self.engine.take() {
            e.stop();
        }
        if let Ok(mut l) = self.live.lock() {
            *l = LiveInfo::default();
        }
    }

    fn on_failure(&mut self, failure: Option<AudioError>) {
        let cfg = self.store.get();
        let now = Instant::now();
        match failure {
            Some(AudioError::DeviceLost { device }) => {
                self.set_state(EngineState::Disconnected { device });
                if cfg.auto_reconnect || cfg.input_id().is_none() {
                    self.retry_at = Some(now + RECONNECT_POLL);
                }
            }
            Some(AudioError::NoDevice(_)) => {
                self.set_state(EngineState::NoMicrophone);
                self.retry_at = Some(now + RECONNECT_POLL);
            }
            Some(AudioError::DriverMissing) => {
                self.set_state(EngineState::DriverMissing);
                self.retry_at = Some(now + DRIVER_POLL);
            }
            Some(AudioError::Model(m)) => {
                // A broken or unreadable model must not take the mic down:
                // fall back to the DSP suppressor and try again right away.
                log::warn!("{m}; using the DSP suppressor");
                self.model = Some(ModelChoice::Dsp);
                self.retry_at = Some(now);
            }
            other => {
                let msg = other
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| "audio stopped unexpectedly".into());
                log::warn!("engine failed: {msg}; retrying in {:?}", self.backoff);
                self.set_state(EngineState::Error(msg));
                self.retry_at = Some(now + self.backoff);
                self.backoff = (self.backoff * 2).min(MAX_BACKOFF);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_needs_the_file() {
        let files = ModelFiles {
            full: None,
            lite: Some("x/hushnet-lite.hwnn".into()),
        };
        let c = |k: &str| ModelCache {
            kind: k.into(),
            fingerprint: String::new(),
        };
        assert_eq!(cached_choice(&c("full"), &files), None);
        assert!(matches!(
            cached_choice(&c("lite"), &files),
            Some(ModelChoice::File(_))
        ));
        assert_eq!(cached_choice(&c("dsp"), &files), Some(ModelChoice::Dsp));
        assert_eq!(cached_choice(&c(""), &files), None);
    }

    #[test]
    fn health_line_reports_only_changes() {
        let a = Counters::default();
        assert_eq!(health_line(&a, &a, 0.01), None);
        let b = Counters {
            capture_glitches: 2,
            driver_underruns: 1,
            ..a
        };
        assert_eq!(
            health_line(&a, &b, 0.0123).as_deref(),
            Some("audio, last minute: capture glitches +2, driver underruns +1; peak DSP load 1.2% of one core")
        );
        // Counters of a restarted engine start again from zero: no underflow.
        assert_eq!(health_line(&b, &a, 0.0), None);
    }

    #[test]
    fn kind_names_round_trip() {
        for k in [
            SuppressorKind::Dsp,
            SuppressorKind::NeuralFull,
            SuppressorKind::NeuralLite,
        ] {
            assert_eq!(kind_from_name(kind_name(k)), k);
        }
    }

    #[test]
    fn fingerprint_changes_with_cpu_and_files() {
        let none = ModelFiles::default();
        let a = fingerprint("CPU A", 8, &none);
        assert_ne!(a, fingerprint("CPU B", 8, &none));
        assert_ne!(a, fingerprint("CPU A", 4, &none));
        assert!(!cpu_name().is_empty());
    }
}
