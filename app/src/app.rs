//! The desktop app: main window, tray icon, hotkey and engine supervisor,
//! wired together on the UI thread.
//!
//! Threads: the UI thread (Slint/winit event loop), the controller thread
//! (owns the audio engine), the engine's own real-time threads and the
//! hotkey thread. The other threads talk to the UI only through
//! `slint::invoke_from_event_loop`.
//!
//! CPU when hidden: the waveform and statistics timers run only while the
//! window is visible (the waveform slows to 2 Hz while minimized), so the
//! UI thread sleeps in the tray.

use crate::apps::{self, Rule};
use crate::autostart;
use crate::config::{self, Config, ConfigStore};
use crate::controller::{Command, Controller, Event};
use crate::crash;
use crate::hotkey::{Hotkey, HotkeyService, Key, Signals};
use crate::icons;
use crate::logging;
use crate::sign::{Show, Sign};
use crate::status::{self, Device, EngineState, Level};
use crate::text::{self, digits, t, Language};
use crate::visual::{level_of, Layout, Scene, Visual};
use hushwave_engine::scope::SCOPE_LEN;
use hushwave_engine::sysinfo::{logical_cpus, resident_memory_bytes, CpuMeter};
use hushwave_engine::win::{name_cable_microphone, Playback, MICROPHONE_NAME};
use hushwave_engine::{recorder, Controls, Strength, SuppressorKind, Tone};
use slint::winit_030::WinitWindowAccessor;
use slint::{
    CloseRequestResponse, ComponentHandle, Image, ModelRc, Rgb8Pixel, Rgba8Pixel,
    SharedPixelBuffer, SharedString, Timer, TimerMode, VecModel,
};
use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, OpenEventW, OpenMutexW, SetEvent, EVENT_MODIFY_STATE,
    SYNCHRONIZATION_SYNCHRONIZE,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY, SW_HIDE};

slint::slint! {
    #[edition = "1.19"]
    export { MainWindow, TrayIcon, S, AppRule } from "ui/app.slint";
}

/// Developer flag: play the processed audio on the default speakers.
const LISTEN_FLAG: &str = "--listen";
/// Ask a running instance to exit (installer, before replacing files).
pub const QUIT_FLAG: &str = "--quit";
/// Save the "start with Windows" setting and exit (installer).
const SET_AUTOSTART_FLAG: &str = "--set-autostart";
const SET_LANGUAGE_FLAG: &str = "--set-language";
/// Rename the cable's microphone and exit (needs administrator rights).
const NAME_CABLE_FLAG: &str = "--name-cable";
/// `--quit` plus removal of the per-user "start with Windows" entry.
pub const UNINSTALL_FLAG: &str = "--uninstall";

const MUTEX_NAME: PCWSTR = w!("Local\\HushwaveApp");
const SHOW_EVENT: PCWSTR = w!("Local\\HushwaveShow");
const QUIT_EVENT: PCWSTR = w!("Local\\HushwaveQuit");

/// How this process was started.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Launch {
    /// Started by the "start with Windows" entry.
    pub autostart: bool,
    /// Started by crash recovery: open in the tray only.
    pub recovered: bool,
    /// Developer: output to the speakers.
    pub listen: bool,
    pub quit: bool,
    pub uninstall: bool,
    /// `--set-autostart on|off`: only save that setting.
    pub set_autostart: Option<bool>,
    /// `--set-language auto|en|fa`: only save that setting.
    pub set_language: Option<Language>,
    /// `--name-cable`: only rename the cable's microphone.
    pub name_cable: bool,
    /// `--watchdog <pid>`: run as the crash watchdog of that process.
    pub watchdog: Option<u32>,
}

impl Launch {
    pub fn parse<I: IntoIterator<Item = String>>(args: I) -> Launch {
        let mut l = Launch::default();
        let mut args = args.into_iter();
        while let Some(a) = args.next() {
            match a.as_str() {
                crash::WATCHDOG_FLAG => l.watchdog = args.next().and_then(|p| p.parse().ok()),
                SET_AUTOSTART_FLAG => {
                    l.set_autostart = args.next().and_then(|v| match v.as_str() {
                        "on" => Some(true),
                        "off" => Some(false),
                        _ => None,
                    })
                }
                SET_LANGUAGE_FLAG => l.set_language = args.next().map(|v| Language::parse(&v)),
                NAME_CABLE_FLAG => l.name_cable = true,
                autostart::AUTOSTART_FLAG => l.autostart = true,
                crash::RECOVERED_FLAG => l.recovered = true,
                LISTEN_FLAG => l.listen = true,
                QUIT_FLAG => l.quit = true,
                UNINSTALL_FLAG => l.uninstall = true,
                _ => {}
            }
        }
        l
    }

    pub fn from_args() -> Launch {
        Launch::parse(std::env::args().skip(1))
    }

    /// Start in the tray without showing the window.
    pub fn starts_hidden(&self, start_minimized: bool) -> bool {
        self.recovered || (self.autostart && start_minimized)
    }
}

/// Where to get a virtual audio cable.
const CABLE_URL: &str = "https://vb-audio.com/Cable/";

/// Points of sound history drawn (0.8 s).
const WAVE_POINTS: usize = 320;
/// 25 pictures per second; 15 on PCs with few CPU threads.
const WAVE_INTERVAL: Duration = Duration::from_millis(40);
const WAVE_INTERVAL_FEW_CPUS: Duration = Duration::from_millis(66);
/// The wave is not drawn finer than this many pixels per logical pixel.
const WAVE_MAX_SCALE: f32 = 1.25;
/// Noise removal (dB) that fills the marks around the dial.
const METER_FULL_DB: f32 = 40.0;
const WAVE_INTERVAL_MINIMIZED: Duration = Duration::from_millis(500);
const STATS_INTERVAL: Duration = Duration::from_millis(500);
/// How often the program in front is looked at, if there are rules.
const APPS_INTERVAL: Duration = Duration::from_millis(1000);
/// Rules that fit on the settings page.
const MAX_RULES: usize = 6;

thread_local! {
    /// The running app, reachable from closures posted by other threads.
    static APP: RefCell<Weak<App>> = const { RefCell::new(Weak::new()) };
}

/// Run `f` with the app on the UI thread (no-op during shutdown).
fn with_app(f: impl FnOnce(&Rc<App>)) {
    if let Some(app) = APP.with(|a| a.borrow().upgrade()) {
        f(&app);
    }
}

/// Post `f` to the UI thread from any thread.
fn post(f: impl FnOnce(&Rc<App>) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || with_app(f));
}

fn image_of(rgba: &icons::Rgba) -> Image {
    let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&rgba.pixels, rgba.size, rgba.size);
    Image::from_rgba8(buf)
}

fn strength_index(s: Strength) -> i32 {
    match s {
        Strength::Light => 0,
        Strength::Balanced => 1,
        Strength::Max => 2,
    }
}

fn strength_of(i: i32) -> Strength {
    match i {
        0 => Strength::Light,
        2 => Strength::Max,
        _ => Strength::Balanced,
    }
}

fn level_index(l: Level) -> i32 {
    match l {
        Level::Ok => 0,
        Level::Idle => 1,
        Level::Warning => 2,
        Level::Error => 3,
    }
}

/// Model of the device drop-down: entry 0 is "Default microphone".
#[derive(Default)]
struct DeviceMenu {
    /// Endpoint ID per entry (`None` = default).
    ids: Vec<Option<String>>,
}

impl DeviceMenu {
    /// Build entry labels and the index of the configured device.
    fn build(&mut self, devices: &[Device], cfg: &Config) -> (Vec<SharedString>, i32) {
        let mut labels = Vec::with_capacity(devices.len() + 2);
        self.ids.clear();
        let default = devices
            .iter()
            .find(|d| d.is_default)
            .or_else(|| devices.first());
        labels.push(SharedString::from(match default {
            Some(d) => format!(
                "{} ({})",
                status::short_name(&d.name),
                t("default", "پیش‌فرض")
            ),
            None => t("Default microphone", "میکروفون پیش‌فرض").to_string(),
        }));
        self.ids.push(None);
        for d in devices {
            // Two devices of the same model keep their full names.
            let short = status::short_name(&d.name);
            let same = devices
                .iter()
                .filter(|o| status::short_name(&o.name) == short)
                .count();
            labels.push(if same > 1 { &d.name } else { &short }.into());
            self.ids.push(Some(d.id.clone()));
        }
        let mut index = 0;
        if let Some(id) = cfg.input_id() {
            match self.ids.iter().position(|e| e.as_deref() == Some(id)) {
                Some(i) => index = i,
                None => {
                    // Keep showing an unplugged device so the choice is not lost.
                    let name = if cfg.input_device_name.is_empty() {
                        t("Selected microphone", "میکروفون انتخاب‌شده")
                    } else {
                        cfg.input_device_name.as_str()
                    };
                    labels.push(format!("{name} ({})", t("disconnected", "قطع")).into());
                    self.ids.push(Some(id.to_string()));
                    index = self.ids.len() - 1;
                }
            }
        }
        (labels, index as i32)
    }
}

/// Model of the output drop-down: entry 0 is "Automatic".
#[derive(Default)]
struct OutputMenu {
    /// Endpoint ID per entry (`None` = automatic).
    ids: Vec<Option<String>>,
}

impl OutputMenu {
    /// Build entry labels and the index of the configured device.
    fn build(&mut self, devices: &[Device], cfg: &Config) -> (Vec<SharedString>, i32) {
        let mut labels: Vec<SharedString> = vec![t(
            "Automatic (Hushwave Mic or a virtual cable)",
            "خودکار (Hushwave Mic یا کابل مجازی)",
        )
        .into()];
        self.ids = vec![None];
        for d in devices {
            labels.push(d.name.as_str().into());
            self.ids.push(Some(d.id.clone()));
        }
        let mut index = 0;
        if let Some(id) = cfg.output_id() {
            index = match self.ids.iter().position(|e| e.as_deref() == Some(id)) {
                Some(i) => i,
                None => {
                    labels.push(
                        format!("{} ({})", cfg.output_device_name, t("disconnected", "قطع")).into(),
                    );
                    self.ids.push(Some(id.to_string()));
                    self.ids.len() - 1
                }
            };
        }
        (labels, index as i32)
    }
}

/// Everything needed to draw the wave on the main page.
struct Wave {
    input: Vec<f32>,
    output: Vec<f32>,
    /// Levels, newest first.
    noise: Vec<f32>,
    voice: Vec<f32>,
    visual: Option<Visual>,
    started: Instant,
    /// What is drawn glides towards the real values.
    active: f32,
    meter: f32,
    /// The picture shows the current state and nothing moves.
    settled: bool,
}

impl Wave {
    fn new() -> Self {
        let points = || vec![0.0; WAVE_POINTS.min(SCOPE_LEN)];
        Self {
            input: points(),
            output: points(),
            noise: points(),
            voice: points(),
            visual: None,
            started: Instant::now(),
            active: 0.0,
            meter: 0.0,
            settled: false,
        }
    }

    /// The renderer for a window of `width` x `window` logical pixels with the
    /// wave at `top`, `height` tall; created again when the scale changes.
    fn visual(
        &mut self,
        scale: f32,
        width: f32,
        window: f32,
        top: f32,
        height: f32,
    ) -> &mut Visual {
        let px = |v: f32| (v * scale).round();
        let layout = Layout {
            width: px(width) as usize,
            height: px(height) as usize,
            center: (px(width) / 2.0, px(143.0)),
            dial: 62.0 * scale,
            swing: 124.0 * scale,
            scale,
            top: px(top),
            window_height: px(window),
        };
        if self.visual.as_ref().map(|v| v.layout().width) != Some(layout.width) {
            self.visual = None;
        }
        self.visual.get_or_insert_with(|| Visual::new(layout))
    }
}

struct UiState {
    engine: EngineState,
    mic_in_use: bool,
    devices: Vec<Device>,
    menu: DeviceMenu,
    outputs: Vec<Device>,
    output_menu: OutputMenu,
    visible: bool,
    cpu: CpuMeter,
    wave: Wave,
    hotkey: Option<HotkeyService>,
    sign: Option<Sign>,
    /// Muted by the user (press to mute).
    mute: bool,
    /// The push-to-talk key is held.
    talking: bool,
    /// Program in front that has a rule.
    front: Option<Rule>,
    /// Programs offered for a new rule.
    running: Vec<apps::App>,
    playback: Option<(recorder::Take, Playback)>,
    /// A test recording was started and not yet looked at.
    recorded: bool,
    level: f32,
    suppressor: Option<SuppressorKind>,
}

pub struct App {
    ui: MainWindow,
    tray: TrayIcon,
    store: Arc<ConfigStore>,
    controls: Arc<Controls>,
    controller: RefCell<Option<Controller>>,
    state: RefCell<UiState>,
    wave_timer: Timer,
    stats_timer: Timer,
    apps_timer: Timer,
    tray_on: Image,
    tray_off: Image,
}

fn wave_interval() -> Duration {
    if logical_cpus() <= 4 {
        WAVE_INTERVAL_FEW_CPUS
    } else {
        WAVE_INTERVAL
    }
}

impl App {
    fn send(&self, c: Command) {
        if let Some(ctl) = self.controller.borrow().as_ref() {
            ctl.send(c);
        }
    }

    // ---------------- window ----------------

    fn show_window(self: &Rc<Self>) {
        if let Err(e) = self.ui.show() {
            log::warn!("cannot show the window: {e}");
            return;
        }
        self.ui.window().with_winit_window(|w| {
            w.set_minimized(false);
            w.focus_window();
        });
        let was_visible = std::mem::replace(&mut self.state.borrow_mut().visible, true);
        self.update_preview();
        if !was_visible {
            self.send(Command::SetUiVisible(true));
            self.start_timers();
        }
    }

    fn hide_window(self: &Rc<Self>) {
        self.close_test();
        self.update_preview();
        let _ = self.ui.hide();
        self.state.borrow_mut().visible = false;
        self.wave_timer.stop();
        self.stats_timer.stop();
        // Give the picture's memory back while in the tray.
        let wave = &mut self.state.borrow_mut().wave;
        wave.visual = None;
        wave.settled = false;
        self.ui.set_wave(Image::default());
        self.send(Command::SetUiVisible(false));
    }

    fn start_timers(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.wave_timer
            .start(TimerMode::Repeated, wave_interval(), move || {
                if let Some(app) = weak.upgrade() {
                    app.draw_waveform();
                }
            });
        let weak = Rc::downgrade(self);
        self.stats_timer
            .start(TimerMode::Repeated, STATS_INTERVAL, move || {
                if let Some(app) = weak.upgrade() {
                    app.update_stats();
                }
            });
        self.update_stats();
        self.draw_waveform();
    }

    // ---------------- live data ----------------

    fn draw_waveform(&self) {
        let minimized = self.ui.window().is_minimized();
        let want = if minimized {
            WAVE_INTERVAL_MINIMIZED
        } else {
            wave_interval()
        };
        if self.wave_timer.interval() != want {
            self.wave_timer.set_interval(want);
        }
        if minimized {
            return;
        }
        self.update_test();
        if self.ui.get_page() == 2 {
            self.update_level();
        }
        if self.ui.get_page() != 0 {
            return;
        }
        let stats = self
            .controller
            .borrow()
            .as_ref()
            .and_then(|c| c.live().stats);
        let on = self.controls.enabled();
        let mut st = self.state.borrow_mut();
        let w = &mut st.wave;
        let mut removed = 0.0;
        match &stats {
            Some(s) => {
                s.scope.snapshot(&mut w.input, &mut w.output);
                if on {
                    removed = (s.attenuation_db.load() / METER_FULL_DB).clamp(0.0, 1.0);
                }
            }
            None => {
                w.input.fill(0.0);
                w.output.fill(0.0);
            }
        }
        let levels = |to: &mut [f32], from: &[f32]| {
            for (t, f) in to.iter_mut().zip(from.iter().rev()) {
                *t = level_of(*f);
            }
        };
        levels(&mut w.noise, &w.input);
        levels(&mut w.voice, &w.output);
        let active = on as u8 as f32;
        let still = stats.is_none()
            && (w.active - active).abs() < 0.01
            && (w.meter - removed).abs() < 0.005;
        // Without sound the picture stands still and costs nothing.
        if still && w.settled {
            return;
        }
        w.settled = still;
        w.active += (active - w.active) * 0.16;
        w.meter += (removed - w.meter) * 0.10;
        if still {
            w.active = active;
        }

        let size = self.ui.window().size();
        let full = self.ui.window().scale_factor().max(0.5);
        let scale = full.min(WAVE_MAX_SCALE);
        let time = w.started.elapsed().as_secs_f32();
        let (noise, voice) = (std::mem::take(&mut w.noise), std::mem::take(&mut w.voice));
        let scene = Scene {
            time,
            active: w.active,
            noise: &noise,
            voice: &voice,
            meter: w.meter,
        };
        let visual = w.visual(
            scale,
            size.width as f32 / full,
            size.height as f32 / full,
            self.ui.get_wave_top(),
            self.ui.get_wave_height(),
        );
        let (width, height) = (visual.layout().width, visual.layout().height);
        let mut picture = SharedPixelBuffer::<Rgb8Pixel>::new(width as u32, height as u32);
        visual.render(&scene, picture.make_mut_slice());
        w.noise = noise;
        w.voice = voice;
        self.ui.set_wave(Image::from_rgb8(picture));
    }

    fn update_stats(&self) {
        let live = self
            .controller
            .borrow()
            .as_ref()
            .map(|c| c.live())
            .unwrap_or_default();
        let dash = || SharedString::from("–");
        match &live.stats {
            Some(s) => {
                let noise = if self.controls.enabled() {
                    s.attenuation_db.load().max(0.0)
                } else {
                    0.0
                };
                self.ui.set_noise_db(digits(&format!("{noise:.0}")).into());
                let latency = s.engine_latency_ms() + live.driver_buffer_ms;
                self.ui
                    .set_latency_ms(digits(&format!("{latency:.0}")).into());
            }
            None => {
                self.ui.set_noise_db(dash());
                self.ui.set_latency_ms(dash());
            }
        }
        let mut st = self.state.borrow_mut();
        if let Some(cpu) = st.cpu.sample_percent() {
            self.ui.set_cpu_percent(digits(&format!("{cpu:.1}")).into());
        }
        if let Some(ram) = resident_memory_bytes() {
            let mb = format!("{:.0}", ram as f64 / (1024.0 * 1024.0));
            self.ui.set_ram_mb(digits(&mb).into());
        }
        if st.mic_in_use != live.mic_in_use {
            st.mic_in_use = live.mic_in_use;
            drop(st);
            self.refresh_status();
        }
    }

    // ---------------- status, tray ----------------

    fn refresh_status(&self) {
        let st = self.state.borrow();
        let on = self.controls.enabled();
        let muted = self.controls.muted();
        let hold = self.store.get().hold_to_talk;
        let (text, level) = status::footer(&st.engine, on, st.mic_in_use, muted && !hold);
        self.ui.set_status_text(text.as_str().into());
        self.ui.set_status_level(level_index(level));

        let healthy = matches!(
            st.engine,
            EngineState::Running { .. } | EngineState::Preview
        );
        let (cable, mic) = match &st.engine {
            EngineState::Running { output, mic } => (output.is_some(), mic.clone()),
            _ => (false, None),
        };
        self.ui.set_needs_cable(matches!(
            st.engine,
            EngineState::DriverMissing | EngineState::Preview
        ));
        self.ui
            .set_can_rename(mic.as_deref().is_some_and(|m| m != MICROPHONE_NAME));
        let name = match mic {
            Some(m) => m,
            None if cable => String::new(),
            None => MICROPHONE_NAME.to_string(),
        };
        self.ui.set_mic_name(name.into());
        self.ui.set_muted(muted);
        self.ui.set_hold_to_talk(hold);
        self.tray.set_mute_on(muted);
        self.tray.set_tray_image(if on && healthy && !muted {
            self.tray_on.clone()
        } else {
            self.tray_off.clone()
        });
        let tip = if healthy || st.engine == EngineState::MicOff {
            let state = if muted {
                t("muted", "بی‌صدا")
            } else if on {
                t("noise cancellation on", "حذف نویز روشن")
            } else {
                t("noise cancellation off", "حذف نویز خاموش")
            };
            format!("Hushwave: {state}")
        } else {
            let mut t = format!("Hushwave: {text}");
            if t.chars().count() > 120 {
                t = t.chars().take(119).collect::<String>() + "…";
            }
            t
        };
        self.tray.set_tip(tip.into());
        self.tray.set_nc_on(on);
        let s = self.store.get().strength();
        self.tray.set_light_on(s == Strength::Light);
        self.tray.set_balanced_on(s == Strength::Balanced);
        self.tray.set_max_on(s == Strength::Max);
    }

    fn on_event(&self, ev: Event) {
        match ev {
            Event::State(s) => {
                self.state.borrow_mut().engine = s;
                self.refresh_status();
            }
            Event::Devices(list) => {
                self.state.borrow_mut().devices = list;
                self.rebuild_device_menu();
            }
            Event::Outputs(list) => {
                self.state.borrow_mut().outputs = list;
                self.rebuild_output_menu();
            }
            Event::Suppressor(kind) => {
                self.state.borrow_mut().suppressor = Some(kind);
                let text = match kind {
                    SuppressorKind::Dsp => t(
                        "Classic filters, no AI: steady noise, mains hum, keyboard clicks.",
                        "فیلترهای کلاسیک، بدون هوش مصنوعی: نویز ثابت، وزوز برق و صدای کیبورد.",
                    ),
                    SuppressorKind::NeuralFull => "HushNet (neural, full size)",
                    SuppressorKind::NeuralLite => "HushNet lite (neural, for slower CPUs)",
                };
                self.ui.set_suppressor_text(text.into());
                self.ui.set_neural(kind != SuppressorKind::Dsp);
            }
        }
    }

    fn rebuild_device_menu(&self) {
        let cfg = self.store.get();
        let mut st = self.state.borrow_mut();
        let st = &mut *st;
        let (labels, index) = st.menu.build(&st.devices, &cfg);
        self.ui.set_devices(ModelRc::new(VecModel::from(labels)));
        self.ui.set_device_index(index);
    }

    fn rebuild_output_menu(&self) {
        let cfg = self.store.get();
        let mut st = self.state.borrow_mut();
        let st = &mut *st;
        let (labels, index) = st.output_menu.build(&st.outputs, &cfg);
        self.ui.set_outputs(ModelRc::new(VecModel::from(labels)));
        self.ui.set_output_index(index);
    }

    // ---------------- actions ----------------

    fn set_active(&self, on: bool, source: &str) {
        log::info!(
            "noise cancellation {} ({source})",
            if on { "on" } else { "off" }
        );
        self.controls.set_enabled(on);
        self.store.update(|c| c.noise_cancellation = on);
        self.ui.set_active(on);
        self.refresh_status();
    }

    fn set_strength(&self, s: Strength) {
        self.store.update(|c| c.set_strength(s));
        self.ui.set_strength(strength_index(s));
        self.apply_strength();
        self.refresh_status();
    }

    /// The rule of the program in front, else the normal setting.
    fn apply_strength(&self) {
        let front = self.state.borrow().front.clone();
        let normal = self.store.get().strength();
        let strength = front.as_ref().map_or(normal, Rule::strength);
        if strength != self.controls.strength() {
            log::info!(
                "noise reduction: {}{}",
                strength.name(),
                front
                    .as_ref()
                    .map(|f| format!(" ({} in front)", f.exe))
                    .unwrap_or_default()
            );
        }
        self.controls.set_strength(strength);
    }

    /// Look at the program in front (only runs while there are rules).
    fn check_front(&self) {
        let front = apps::in_front();
        let rules = self.store.get().rules;
        let rule = front.and_then(|f| apps::rule_for(&rules, &f).cloned());
        if rule == self.state.borrow().front {
            return;
        }
        self.state.borrow_mut().front = rule;
        self.apply_strength();
    }

    fn watch_apps(self: &Rc<Self>) {
        let rules = self.store.get().rules;
        let list: Vec<AppRule> = rules
            .iter()
            .map(|r| AppRule {
                name: r.name.as_str().into(),
                strength: strength_index(r.strength()),
            })
            .collect();
        self.ui.set_rules(ModelRc::new(VecModel::from(list)));
        let names: Vec<String> = rules
            .iter()
            .map(|r| {
                let mode = match r.strength() {
                    Strength::Light => t("Light", "ملایم"),
                    Strength::Balanced => t("Balanced", "متعادل"),
                    Strength::Max => t("Max", "حداکثر"),
                };
                format!("{}: {mode}", r.name)
            })
            .collect();
        let note = match names.len() {
            0 => String::new(),
            n if n > 2 => {
                let n = digits(&n.to_string());
                if text::persian() {
                    format!("{n} برنامه تنظیم خودشان را دارند.")
                } else {
                    format!("{n} apps have their own setting.")
                }
            }
            _ => names.join(t(", ", "، ")),
        };
        self.ui.set_strength_note(note.into());
        if rules.is_empty() {
            self.apps_timer.stop();
        } else if !self.apps_timer.running() {
            let weak = Rc::downgrade(self);
            self.apps_timer
                .start(TimerMode::Repeated, APPS_INTERVAL, move || {
                    if let Some(app) = weak.upgrade() {
                        app.check_front();
                    }
                });
        }
        self.check_front();
        self.apply_strength();
    }

    /// Programs that can get a rule: running, with a window, without one.
    fn refresh_apps(&self) {
        let rules = self.store.get().rules;
        let mut list = apps::running();
        list.retain(|a| apps::rule_for(&rules, &a.exe).is_none());
        if rules.len() >= MAX_RULES {
            list.clear();
        }
        let first = if rules.len() >= MAX_RULES {
            t("The list is full", "فهرست پر است")
        } else if list.is_empty() {
            t("Open the app first", "ابتدا برنامه را باز کنید")
        } else {
            t("Choose a running app", "یک برنامه باز را انتخاب کنید")
        };
        let labels: Vec<SharedString> = std::iter::once(first.into())
            .chain(list.iter().map(|a| a.name.as_str().into()))
            .collect();
        self.state.borrow_mut().running = list;
        self.ui
            .set_running_apps(ModelRc::new(VecModel::from(labels)));
        self.ui.set_running_app(0);
    }

    fn edit_rules(self: &Rc<Self>, f: impl FnOnce(&mut Vec<Rule>)) {
        self.store.update(|c| f(&mut c.rules));
        self.watch_apps();
        self.refresh_apps();
    }

    fn add_rule(self: &Rc<Self>, index: i32) {
        let app = {
            let st = self.state.borrow();
            let Some(a) = usize::try_from(index - 1)
                .ok()
                .and_then(|i| st.running.get(i))
            else {
                return;
            };
            a.clone()
        };
        self.edit_rules(|r| r.push(Rule::new(&app, Strength::Max)));
    }

    // ---------------- mute ----------------

    /// Work out whether other apps may hear the user.
    fn apply_mute(&self) {
        let cfg = self.store.get();
        let (muted, show) = {
            let st = self.state.borrow();
            if cfg.hold_to_talk {
                let show = if st.talking {
                    Show::Talking
                } else {
                    Show::Nothing
                };
                (!st.talking, show)
            } else if st.mute {
                (true, Show::Muted)
            } else {
                (false, Show::Nothing)
            }
        };
        self.controls.set_muted(muted);
        if let Some(sign) = &self.state.borrow().sign {
            sign.show(if cfg.show_sign { show } else { Show::Nothing });
        }
        self.refresh_status();
    }

    fn toggle_mute(&self) {
        if self.store.get().hold_to_talk {
            // The button explains itself: the key decides.
            self.ui.set_tab(1);
            self.show_page(1);
            return;
        }
        let mute = {
            let mut st = self.state.borrow_mut();
            st.mute = !st.mute;
            st.mute
        };
        log::info!("{}", if mute { "muted" } else { "unmuted" });
        self.apply_mute();
    }

    fn mute_key(&self, pressed: bool) {
        if self.store.get().hold_to_talk {
            self.state.borrow_mut().talking = pressed;
            self.apply_mute();
        } else if pressed {
            self.toggle_mute();
        }
    }

    fn set_mute_mode(&self, hold: bool) {
        self.store.update(|c| c.hold_to_talk = hold);
        {
            let mut st = self.state.borrow_mut();
            st.mute = false;
            st.talking = false;
        }
        self.apply_mute();
    }

    fn show_page(&self, page: i32) {
        self.ui.set_page(page);
        self.update_preview();
    }

    // ---------------- microphone test, guide ----------------

    /// The test and the guide need sound even without a virtual microphone.
    fn update_preview(&self) {
        let visible = self.state.borrow().visible;
        let on = visible && (self.ui.get_testing() || self.ui.get_page() == 2);
        self.send(Command::SetPreview(on));
    }

    fn open_test(&self) {
        self.ui.set_page(0);
        self.ui.set_test_state(0);
        self.ui.set_playing(0);
        self.ui.set_testing(true);
        self.state.borrow_mut().recorded = false;
        self.update_preview();
    }

    fn close_test(&self) {
        if !self.ui.get_testing() {
            return;
        }
        self.controls.recorder().stop();
        self.state.borrow_mut().playback = None;
        self.ui.set_testing(false);
        self.update_preview();
    }

    fn record(&self) {
        self.state.borrow_mut().playback = None;
        self.ui.set_playing(0);
        self.controls.recorder().start();
        self.state.borrow_mut().recorded = true;
        self.ui.set_test_state(1);
    }

    fn play(&self, which: i32) {
        use recorder::Take;
        let take = if which == 1 {
            Take::Before
        } else {
            Take::After
        };
        let old = self.state.borrow_mut().playback.take();
        // Pressing the one that plays stops it.
        if old.is_some_and(|(t, p)| t == take && !p.is_done()) {
            self.ui.set_playing(0);
            return;
        }
        let sound = self.controls.recorder().samples(take);
        self.state.borrow_mut().playback = Playback::start(sound).map(|p| (take, p));
        self.ui.set_play_progress(0.0);
        self.ui.set_playing(which);
    }

    /// Called with every picture while the window is open.
    fn update_test(&self) {
        if !self.ui.get_testing() {
            return;
        }
        let rec = self.controls.recorder();
        if self.ui.get_test_state() == 1 {
            let seconds = rec.seconds();
            let total = recorder::SECONDS as f32;
            self.ui.set_test_progress(seconds / total);
            let left = digits(&format!("{:.0}", (total - seconds).ceil().max(0.0)));
            let waiting = seconds == 0.0;
            self.ui.set_test_time(
                if waiting {
                    t("Starting the microphone…", "در حال آماده‌سازی میکروفون…").to_string()
                } else if text::persian() {
                    format!("صحبت کنید… {left} ثانیه مانده")
                } else {
                    format!("Talk now… {left} s left")
                }
                .into(),
            );
            if !rec.is_recording() {
                self.ui.set_test_state(if seconds > 0.3 { 2 } else { 0 });
            }
        }
        let mut st = self.state.borrow_mut();
        if let Some((_, p)) = &st.playback {
            self.ui.set_play_progress(p.progress());
            if p.is_done() {
                st.playback = None;
                self.ui.set_playing(0);
            }
        }
    }

    /// Level bar of the guide.
    fn update_level(&self) {
        let live = self.controller.borrow().as_ref().map(|c| c.live());
        let db = live
            .and_then(|l| l.stats)
            .map_or(-100.0, |s| s.input_dbfs.load());
        let want = ((db + 75.0) / 50.0).clamp(0.0, 1.0);
        let mut st = self.state.borrow_mut();
        st.level += (want - st.level) * if want > st.level { 0.5 } else { 0.12 };
        self.ui.set_mic_level(st.level);
    }

    fn close_guide(&self) {
        self.store.update(|c| c.guide_done = true);
        self.show_page(0);
    }

    /// Windows asks for administrator rights; then a second Hushwave renames
    /// the cable's microphone.
    fn rename_cable(&self) {
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let exe = HSTRING::from(exe.as_path());
        let flag = HSTRING::from(NAME_CABLE_FLAG);
        // SAFETY: valid strings; starts a program.
        let r = unsafe { ShellExecuteW(None, w!("runas"), &exe, &flag, None, SW_HIDE) };
        log::info!("renaming the cable's microphone: started ({:?})", r.0);
    }

    // ---------------- language, tone ----------------

    fn set_language(self: &Rc<Self>, l: Language) {
        self.store.update(|c| c.language = l.name().into());
        self.apply_language();
    }

    /// Put every text that Rust makes in the current language.
    fn apply_language(self: &Rc<Self>) {
        let language = Language::parse(&self.store.get().language);
        let fa = language.is_persian();
        text::set_persian(fa);
        self.ui.global::<S>().set_fa(fa);
        self.tray.set_fa(fa);
        self.ui.set_language(match language {
            Language::Auto => 0,
            Language::English => 1,
            Language::Persian => 2,
        });
        self.ui.set_hotkey_message("".into());
        self.ui.set_mute_key_message("".into());
        self.rebuild_device_menu();
        self.rebuild_output_menu();
        self.refresh_apps();
        self.watch_apps();
        self.refresh_status();
        let kind = self.state.borrow().suppressor;
        if let Some(kind) = kind {
            self.on_event(Event::Suppressor(kind));
        }
        self.update_stats();
    }

    fn set_tone(&self, tone: Tone) {
        self.controls.set_tone(tone);
        self.store.update(|c| c.tone = tone.name().into());
    }

    fn pick_device(&self, index: i32) {
        let entry = {
            let st = self.state.borrow();
            let Some(id) = st.menu.ids.get(index.max(0) as usize).cloned() else {
                return;
            };
            let name = id
                .as_deref()
                .and_then(|id| st.devices.iter().find(|d| d.id == id))
                .map(|d| d.name.clone());
            (id, name)
        };
        let (id, name) = entry;
        let before = self.store.get().input_device;
        self.store.update(|c| {
            c.input_device = id.clone().unwrap_or_default();
            if let Some(n) = name {
                c.input_device_name = n;
            } else if id.is_none() {
                c.input_device_name.clear();
            }
        });
        if before != id.clone().unwrap_or_default() {
            self.send(Command::SetDevice);
            self.rebuild_device_menu();
        }
    }

    fn pick_output(&self, index: i32) {
        let (id, name) = {
            let st = self.state.borrow();
            let Some(id) = st.output_menu.ids.get(index.max(0) as usize).cloned() else {
                return;
            };
            let name = id
                .as_deref()
                .and_then(|id| st.outputs.iter().find(|d| d.id == id))
                .map(|d| d.name.clone());
            (id.unwrap_or_default(), name)
        };
        if self.store.get().output_device == id {
            return;
        }
        self.store.update(|c| {
            if id.is_empty() {
                c.output_device_name.clear();
            } else if let Some(n) = name {
                c.output_device_name = n;
            }
            c.output_device = id;
        });
        self.send(Command::SetDevice);
        self.rebuild_output_menu();
    }

    fn apply_hotkey(&self, key: Key, text: &str) {
        let (message, error) = match self.change_hotkey(key, text.trim()) {
            Ok(m) => (m, false),
            Err(e) => (e, true),
        };
        match key {
            Key::Toggle => {
                self.ui.set_hotkey_error(error);
                self.ui.set_hotkey_message(message.into());
            }
            Key::Mute => {
                self.ui.set_mute_key_error(error);
                self.ui.set_mute_key_message(message.into());
            }
        }
    }

    /// Returns the message for the user.
    fn change_hotkey(&self, key: Key, text: &str) -> Result<String, String> {
        let hk = if text.is_empty() {
            None
        } else {
            Some(Hotkey::parse(text)?)
        };
        let st = self.state.borrow();
        let service = st.hotkey.as_ref().ok_or_else(|| {
            t(
                "Hotkeys are unavailable.",
                "کلیدهای میانبر در دسترس نیستند.",
            )
            .to_string()
        })?;
        let cfg = self.store.get();
        let old = match key {
            Key::Toggle => &cfg.hotkey,
            Key::Mute => &cfg.mute_hotkey,
        };
        if let Err(e) = service.set(key, hk) {
            // Put the previous hotkey back.
            let _ = service.set(key, Hotkey::parse(old).ok());
            return Err(e);
        }
        let shown = hk.map(|h| h.display()).unwrap_or_default();
        match key {
            Key::Toggle => {
                self.store.update(|c| c.hotkey = shown.clone());
                self.ui.set_hotkey_text(shown.as_str().into());
            }
            Key::Mute => {
                self.store.update(|c| c.mute_hotkey = shown.clone());
                self.ui.set_mute_key_text(shown.as_str().into());
            }
        }
        Ok(match hk {
            Some(_) if text::persian() => format!("ذخیره شد. {shown} در همه برنامه‌ها کار می‌کند."),
            Some(_) => format!("Saved. {shown} works in any app."),
            None => t("Hotkey turned off.", "کلید میانبر خاموش شد.").to_string(),
        })
    }

    fn set_start_with_windows(&self, on: bool) {
        match autostart::sync(on) {
            Ok(()) => self.store.update(|c| c.start_with_windows = on),
            Err(e) => {
                log::warn!("{e}");
                self.ui.set_start_with_windows(!on);
            }
        }
    }
}

/// Wire the window's and the tray's callbacks to the app.
fn connect(app: &Rc<App>) {
    let ui = &app.ui;
    let weak = Rc::downgrade(app);
    let on = move |f: fn(&Rc<App>)| {
        let weak = weak.clone();
        move || {
            if let Some(a) = weak.upgrade() {
                f(&a);
            }
        }
    };
    let weak = Rc::downgrade(app);
    macro_rules! with {
        (|$a:ident $(, $arg:ident : $t:ty)*| $body:expr) => {{
            let weak = weak.clone();
            move |$($arg: $t),*| {
                if let Some($a) = weak.upgrade() {
                    $body;
                }
            }
        }};
    }

    ui.on_toggle_active(on(|a| a.set_active(!a.controls.enabled(), "window")));
    ui.on_set_strength(with!(|a, i: i32| a.set_strength(strength_of(i))));
    ui.on_set_mic(with!(|a, v: bool| {
        a.store.update(|c| c.microphone = v);
        a.send(Command::SetMicrophone(v));
    }));
    ui.on_set_background_voices(with!(|a, v: bool| {
        a.controls.set_background_voices(v);
        a.store.update(|c| c.background_voices = v);
    }));
    ui.on_set_echo_removal(with!(|a, v: bool| {
        a.controls.set_echo_removal(v);
        a.store.update(|c| c.echo_removal = v);
    }));
    ui.on_set_auto_volume(with!(|a, v: bool| {
        a.controls.set_auto_volume(v);
        a.store.update(|c| c.auto_volume = v);
    }));
    ui.on_pick_device(with!(|a, i: i32| a.pick_device(i)));
    ui.on_pick_output(with!(|a, i: i32| a.pick_output(i)));
    ui.on_get_cable(|| {
        // Opens the maker's page in the browser; the user decides there.
        if let Err(e) = std::process::Command::new("explorer.exe")
            .arg(CABLE_URL)
            .spawn()
        {
            log::warn!("cannot open {CABLE_URL}: {e}");
        }
    });
    ui.on_close_to_tray(on(|a| a.hide_window()));
    ui.on_start_drag(on(|a| {
        a.ui.window().with_winit_window(|w| {
            let _ = w.drag_window();
        });
    }));
    ui.on_stats_toggled(with!(|a, v: bool| a.store.update(|c| c.show_stats = v)));
    ui.on_set_start_with_windows(with!(|a, v: bool| a.set_start_with_windows(v)));
    ui.on_set_start_minimized(with!(|a, v: bool| a
        .store
        .update(|c| c.start_minimized = v)));
    ui.on_set_auto_reconnect(with!(|a, v: bool| a.store.update(|c| c.auto_reconnect = v)));
    ui.on_apply_hotkey(with!(|a, t: SharedString| a.apply_hotkey(Key::Toggle, &t)));
    ui.on_apply_mute_key(with!(|a, t: SharedString| a.apply_hotkey(Key::Mute, &t)));
    ui.on_set_mute_mode(with!(|a, i: i32| a.set_mute_mode(i == 1)));
    ui.on_set_show_sign(with!(|a, v: bool| {
        a.store.update(|c| c.show_sign = v);
        a.apply_mute();
    }));
    ui.on_toggle_mute(on(|a| a.toggle_mute()));
    ui.on_open_test(on(|a| a.open_test()));
    ui.on_close_test(on(|a| a.close_test()));
    ui.on_record(on(|a| a.record()));
    ui.on_stop_recording(on(|a| a.controls.recorder().stop()));
    ui.on_play(with!(|a, i: i32| a.play(i)));
    ui.on_set_listening(with!(|a, v: bool| a.send(Command::SetListening(v))));
    ui.on_open_guide(on(|a| {
        a.ui.set_step(0);
        a.show_page(2);
    }));
    ui.on_close_guide(on(|a| a.close_guide()));
    ui.on_rename_cable(on(|a| a.rename_cable()));
    ui.on_set_tone(with!(
        |a, i: i32| a.set_tone(Tone::from_u8(i.clamp(0, 2) as u8))
    ));
    ui.on_set_language(with!(|a, i: i32| a.set_language(match i {
        1 => Language::English,
        2 => Language::Persian,
        _ => Language::Auto,
    })));
    ui.on_refresh_apps(on(|a| a.refresh_apps()));
    ui.on_add_rule(with!(|a, i: i32| a.add_rule(i)));
    ui.on_remove_rule(with!(|a, i: i32| a.edit_rules(|r| {
        if (i as usize) < r.len() {
            r.remove(i as usize);
        }
    })));
    ui.on_set_rule(with!(|a, i: i32, s: i32| a.edit_rules(|r| {
        if let Some(r) = r.get_mut(i as usize) {
            r.strength = strength_of(s).name().into();
        }
    })));
    ui.on_open_logs(|| {
        if let Some(d) = logging::dir() {
            if let Err(e) = std::process::Command::new("explorer.exe").arg(d).spawn() {
                log::warn!("cannot open the log folder: {e}");
            }
        }
    });
    ui.on_recheck_model(on(|a| {
        a.ui.set_suppressor_text(t("Checking…", "در حال بررسی…").into());
        a.send(Command::RerunModelSelection);
    }));
    {
        let weak = weak.clone();
        ui.window().on_close_requested(move || {
            if let Some(a) = weak.upgrade() {
                a.hide_window();
            }
            CloseRequestResponse::HideWindow
        });
    }

    let tray = &app.tray;
    tray.on_toggle_active(on(|a| a.set_active(!a.controls.enabled(), "tray")));
    tray.on_set_strength(with!(|a, i: i32| a.set_strength(strength_of(i))));
    tray.on_toggle_mute(on(|a| a.toggle_mute()));
    tray.on_open(on(|a| a.show_window()));
    tray.on_quit(|| {
        let _ = slint::quit_event_loop();
    });
}

/// Single-instance guard. `Ok(Some(signals))`: we are the only instance
/// and own the "show window" / "quit" events; `Ok(None)`: another instance
/// runs (it was asked to show itself unless this is an autostart launch)
/// and this process should exit. A `--recovered` launch waits up to 15 s for
/// the crashed instance to disappear.
fn single_instance(launch: &Launch) -> Result<Option<Signals>, String> {
    let deadline = Instant::now() + Duration::from_secs(if launch.recovered { 15 } else { 0 });
    // SAFETY: plain Win32 object creation; the first instance keeps its
    // mutex handle open for the life of the process on purpose.
    unsafe {
        loop {
            let mutex =
                CreateMutexW(None, false, MUTEX_NAME).map_err(|e| format!("CreateMutexW: {e}"))?;
            if GetLastError() != ERROR_ALREADY_EXISTS {
                break;
            }
            let _ = CloseHandle(mutex);
            if Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(250));
                continue;
            }
            if !launch.autostart && !launch.recovered {
                if let Ok(ev) = OpenEventW(EVENT_MODIFY_STATE, false, SHOW_EVENT) {
                    let _ = AllowSetForegroundWindow(ASFW_ANY);
                    let _ = SetEvent(ev);
                    let _ = CloseHandle(ev);
                }
            }
            return Ok(None);
        }
        let show = CreateEventW(None, false, false, SHOW_EVENT)
            .map_err(|e| format!("CreateEventW: {e}"))?;
        let quit = CreateEventW(None, false, false, QUIT_EVENT)
            .map_err(|e| format!("CreateEventW: {e}"))?;
        Ok(Some(Signals { show, quit }))
    }
}

fn instance_running() -> bool {
    mutex_exists(MUTEX_NAME) || mutex_exists(crash::WATCHDOG_MUTEX)
}

fn mutex_exists(name: PCWSTR) -> bool {
    // SAFETY: opens (and immediately closes) a named mutex handle.
    unsafe {
        match OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, name) {
            Ok(h) => {
                let _ = CloseHandle(h);
                true
            }
            Err(_) => false,
        }
    }
}

/// `--quit` / `--uninstall`: ask the running instance (of this user
/// session) to exit and wait until it has, so its files can be replaced.
/// Returns the process exit code.
pub fn quit_command(uninstall: bool) -> i32 {
    let mut code = 0;
    if instance_running() {
        // SAFETY: opens, signals and closes a named event.
        unsafe {
            if let Ok(ev) = OpenEventW(EVENT_MODIFY_STATE, false, QUIT_EVENT) {
                let _ = SetEvent(ev);
                let _ = CloseHandle(ev);
            }
        }
        let deadline = Instant::now() + Duration::from_secs(15);
        while instance_running() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
        if instance_running() {
            eprintln!("hushwave: the running instance did not exit within 15 s");
            code = 1;
        }
    }
    if uninstall {
        if let Err(e) = autostart::remove() {
            eprintln!("hushwave: {e}");
            code = 1;
        }
    }
    code
}

/// `--set-autostart` / `--set-language`: save the settings and update the Run
/// entry. Returns the process exit code.
pub fn settings_command(launch: &Launch) -> i32 {
    ConfigStore::open(config::default_path()).update(|c| {
        if let Some(on) = launch.set_autostart {
            c.start_with_windows = on;
        }
        if let Some(l) = launch.set_language {
            c.language = l.name().into();
        }
    });
    match launch.set_autostart.map(autostart::sync) {
        Some(Err(e)) => {
            eprintln!("hushwave: {e}");
            1
        }
        _ => 0,
    }
}

/// `--name-cable`. Returns the process exit code.
pub fn name_cable_command() -> i32 {
    match name_cable_microphone() {
        Ok(true) => 0,
        Ok(false) => 2,
        Err(e) => {
            eprintln!("hushwave: {e}");
            1
        }
    }
}

/// Run the app until "Quit".
pub fn run(launch: &Launch) -> Result<(), String> {
    let Some(signals) = single_instance(launch)? else {
        return Ok(());
    };

    let store = Arc::new(ConfigStore::open(config::default_path()));
    let cfg = store.get();

    // Logging and crash recovery come first, so everything after is recorded.
    let level = std::env::var("HUSHWAVE_LOG")
        .ok()
        .and_then(|v| logging::parse_level(&v))
        .or_else(|| logging::parse_level(&cfg.log_level))
        .unwrap_or(log::LevelFilter::Info);
    let log_dir = logging::init(logging::default_dir(), level, cfg!(debug_assertions));
    crash::install_panic_hook();
    let marker = log_dir.as_deref().map(|d| {
        crash::install_native_handler(d);
        let (marker, unclean) = crash::SessionMarker::begin(d);
        if unclean {
            log::warn!("the previous session did not exit cleanly");
        }
        marker
    });
    crash::spawn_watchdog();
    log::info!(
        "Hushwave {} starting (pid {}{}{}{})",
        env!("CARGO_PKG_VERSION"),
        std::process::id(),
        if launch.autostart { ", autostart" } else { "" },
        if launch.recovered {
            ", restarted after a crash"
        } else {
            ""
        },
        if launch.listen {
            ", output to speakers"
        } else {
            ""
        },
    );
    log::info!(
        "{}settings: {}; logs: {}",
        if crate::paths::portable().is_some() {
            "portable copy; "
        } else {
            ""
        },
        store
            .path()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "(none)".into()),
        log_dir
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "(none)".into())
    );
    if let Err(e) = autostart::sync(cfg.start_with_windows) {
        log::warn!("{e}");
    }
    let controls = Controls::new(cfg.noise_cancellation, cfg.strength());
    controls.set_echo_removal(cfg.echo_removal);
    controls.set_background_voices(cfg.background_voices);
    controls.set_auto_volume(cfg.auto_volume);
    controls.set_tone(cfg.tone());
    controls.set_muted(cfg.hold_to_talk);

    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into())
        .select()
        .map_err(|e| format!("cannot start the UI: {e}"))?;
    let ui = MainWindow::new().map_err(|e| format!("cannot create the window: {e}"))?;
    let tray = TrayIcon::new().map_err(|e| format!("cannot create the tray icon: {e}"))?;

    let controller = Controller::start(store.clone(), controls.clone(), launch.listen, |ev| {
        post(move |a| a.on_event(ev));
    })
    .map_err(|e| format!("cannot start the engine thread: {e}"))?;

    let app = Rc::new(App {
        ui,
        tray,
        store: store.clone(),
        controls: controls.clone(),
        controller: RefCell::new(Some(controller)),
        state: RefCell::new(UiState {
            engine: EngineState::Starting,
            mic_in_use: false,
            devices: Vec::new(),
            menu: DeviceMenu::default(),
            outputs: Vec::new(),
            output_menu: OutputMenu::default(),
            visible: false,
            cpu: CpuMeter::new(),
            wave: Wave::new(),
            hotkey: None,
            sign: None,
            mute: false,
            talking: false,
            front: None,
            running: Vec::new(),
            playback: None,
            recorded: false,
            level: 0.0,
            suppressor: None,
        }),
        wave_timer: Timer::default(),
        stats_timer: Timer::default(),
        apps_timer: Timer::default(),
        tray_on: image_of(&icons::logo(32, icons::ACTIVE)),
        tray_off: image_of(&icons::logo(32, icons::INACTIVE)),
    });
    APP.with(|a| *a.borrow_mut() = Rc::downgrade(&app));

    // Initial UI state from the settings.
    {
        let ui = &app.ui;
        ui.set_app_icon(image_of(&icons::logo(64, icons::ACTIVE)));
        ui.set_active(cfg.noise_cancellation);
        ui.set_mic_on(cfg.microphone);
        ui.set_strength(strength_index(cfg.strength()));
        ui.set_echo_removal(cfg.echo_removal);
        ui.set_background_voices(cfg.background_voices);
        ui.set_auto_volume(cfg.auto_volume);
        ui.set_show_stats(cfg.show_stats);
        ui.set_start_with_windows(cfg.start_with_windows);
        ui.set_start_minimized(cfg.start_minimized);
        ui.set_auto_reconnect(cfg.auto_reconnect);
        ui.set_hotkey_text(cfg.hotkey.as_str().into());
        ui.set_mute_key_text(cfg.mute_hotkey.as_str().into());
        ui.set_mute_mode(cfg.hold_to_talk as i32);
        ui.set_show_sign(cfg.show_sign);
        ui.set_tone(cfg.tone() as i32);
        ui.set_page(if cfg.guide_done { 0 } else { 2 });
        ui.set_config_path(
            store
                .path()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "not saved (APPDATA is not set)".into())
                .into(),
        );
        ui.set_version(env!("CARGO_PKG_VERSION").into());
        ui.set_log_path(
            log_dir
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "not available (LOCALAPPDATA is not set)".into())
                .into(),
        );
    }
    connect(&app);
    app.state.borrow_mut().sign = Sign::start();
    app.apply_language();
    app.apply_mute();

    // Global hotkeys + "show window" signal from a second launch.
    match HotkeyService::start(
        signals,
        |key, pressed| {
            post(move |a| match key {
                Key::Toggle => a.set_active(!a.controls.enabled(), "hotkey"),
                Key::Mute => a.mute_key(pressed),
            })
        },
        || post(|a| a.show_window()),
        || {
            post(|_| {
                log::info!("quit requested (installer)");
                let _ = slint::quit_event_loop();
            })
        },
    ) {
        Ok(service) => {
            app.state.borrow_mut().hotkey = Some(service);
            for (key, text) in [(Key::Toggle, &cfg.hotkey), (Key::Mute, &cfg.mute_hotkey)] {
                if let Err(e) = app.change_hotkey(key, text.trim()) {
                    log::warn!("hotkey {text}: {e}");
                    app.apply_hotkey(key, text);
                }
            }
        }
        Err(e) => log::warn!("{e}"),
    }

    if !launch.starts_hidden(cfg.start_minimized) {
        app.show_window();
    }
    crash::arm_ui_panic_restart();

    if let Some((drill, secs)) = std::env::var("HUSHWAVE_CRASH_TEST")
        .ok()
        .and_then(|v| crash::parse_drill(&v))
    {
        log::warn!("crash drill armed: {drill:?} in {secs} s");
        Timer::single_shot(Duration::from_secs(secs), move || match drill {
            crash::Drill::UiPanic => panic!("crash drill: UI thread panic"),
            crash::Drill::ControllerPanic => with_app(|a| a.send(Command::CrashTest)),
            crash::Drill::Native => crash::raise_native_exception(),
        });
    }

    let result = slint::run_event_loop_until_quit().map_err(|e| format!("UI event loop: {e}"));

    // Orderly shutdown: hide, stop the hotkey thread, stop the engine.
    app.hide_window();
    app.state.borrow_mut().hotkey = None;
    app.state.borrow_mut().sign = None;
    app.apps_timer.stop();
    app.controller.borrow_mut().take();
    log::info!("Hushwave exiting");
    if let Some(m) = marker {
        m.end();
    }
    logging::flush();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(id: &str, name: &str, default: bool) -> Device {
        Device {
            id: id.into(),
            name: name.into(),
            is_default: default,
        }
    }

    #[test]
    fn device_menu_selects_the_configured_device() {
        let list = [dev("a", "Headset", false), dev("b", "Webcam", true)];
        let mut cfg = Config::default();
        let mut m = DeviceMenu::default();
        let (labels, i) = m.build(&list, &cfg);
        assert_eq!(labels[0], "Webcam (default)");
        assert_eq!(i, 0);
        cfg.input_device = "a".into();
        let (_, i) = m.build(&list, &cfg);
        assert_eq!(i, 1);
        assert_eq!(m.ids[1].as_deref(), Some("a"));
    }

    #[test]
    fn device_menu_keeps_an_unplugged_choice() {
        let list = [dev("b", "Webcam", true)];
        let cfg = Config {
            input_device: "gone".into(),
            input_device_name: "USB mic".into(),
            ..Config::default()
        };
        let mut m = DeviceMenu::default();
        let (labels, i) = m.build(&list, &cfg);
        assert_eq!(labels.len(), 3);
        assert_eq!(labels[2], "USB mic (disconnected)");
        assert_eq!(i, 2);
    }

    #[test]
    fn output_menu_selects_the_configured_device() {
        let list = [dev("s", "Speakers", true), dev("c", "CABLE Input", false)];
        let mut cfg = Config::default();
        let mut m = OutputMenu::default();
        assert_eq!(m.build(&list, &cfg).1, 0);
        cfg.output_device = "c".into();
        assert_eq!(m.build(&list, &cfg).1, 2);
        cfg.output_device = "gone".into();
        cfg.output_device_name = "Old cable".into();
        let (labels, i) = m.build(&list, &cfg);
        assert_eq!((labels[3].as_str(), i), ("Old cable (disconnected)", 3));
    }

    #[test]
    fn launch_flags() {
        let l = Launch::parse(["--autostart".to_string(), "--recovered".into(), "x".into()]);
        assert!(l.autostart && l.recovered && !l.quit && !l.listen);
        assert!(l.starts_hidden(false));
        let l = Launch::parse(["--autostart".to_string()]);
        assert!(l.starts_hidden(true));
        assert!(!l.starts_hidden(false));
        assert!(!Launch::parse(Vec::<String>::new()).starts_hidden(true));
        assert!(Launch::parse(["--uninstall".to_string()]).uninstall);
        let l = Launch::parse(["--watchdog".to_string(), "1234".into()]);
        assert_eq!(l.watchdog, Some(1234));
        assert_eq!(Launch::parse(["--watchdog".to_string()]).watchdog, None);
        let l = Launch::parse(["--set-autostart".to_string(), "off".into()]);
        assert_eq!(l.set_autostart, Some(false));
        let l = Launch::parse(["--set-autostart".to_string(), "maybe".into()]);
        assert_eq!(l.set_autostart, None);
        let l = Launch::parse(["--set-language".to_string(), "fa".into()]);
        assert_eq!(l.set_language, Some(Language::Persian));
        assert!(Launch::parse(["--name-cable".to_string()]).name_cable);
    }

    #[test]
    fn strength_mapping_round_trips() {
        for s in [Strength::Light, Strength::Balanced, Strength::Max] {
            assert_eq!(strength_of(strength_index(s)), s);
        }
    }
}
