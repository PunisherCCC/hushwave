//! The installer's window and its flow.
//!
//! Threads: the UI thread draws; one worker thread runs Windows Installer and
//! reports through `slint::invoke_from_event_loop`.

use crate::msi::{self, Installed, Options, Outcome, Status};
use crate::text::{self, persian, t, Language};
use crate::{system, Payload};
use slint::winit_030::{winit, WinitWindowAccessor};
use slint::{
    CloseRequestResponse, ComponentHandle, Image, Rgb8Pixel, Rgba8Pixel, SharedPixelBuffer,
};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

#[allow(dead_code)]
#[path = "../../app/src/icons.rs"]
mod icons;
#[allow(dead_code)]
#[path = "../../app/src/visual.rs"]
mod visual;

use visual::{Layout, Scene, Visual};

slint::slint! {
    #[edition = "1.19"]
    export { SetupWindow, S } from "ui/setup.slint";
}

// Pages of `SetupWindow`.
const WELCOME: i32 = 0;
const WORKING: i32 = 2;
const DONE: i32 = 3;
const FAILED: i32 = 4;
const INSTALLED: i32 = 5;
const ASK_REMOVE: i32 = 6;
const REMOVED: i32 = 7;

const CABLE_URL: &str = "https://vb-audio.com/Cable/";
const FRAME: Duration = Duration::from_millis(33);
/// The wave is not drawn finer than this many pixels per logical pixel.
const WAVE_MAX_SCALE: f32 = 1.25;
/// Points of made-up sound on each side of the wave.
const LEVELS: usize = 96;
/// Share of the remaining way the drawn progress moves per frame.
const EASE: f32 = 0.10;
/// Time the finished wave is shown before the last page appears.
const SETTLE: Duration = Duration::from_millis(500);
const LOG_INSTALL: &str = "Hushwave-setup.log";
const LOG_REMOVE: &str = "Hushwave-uninstall.log";
/// This is the temporary copy of `Uninstall.exe`.
const FROM_TEMP_FLAG: &str = "--from-temp";
const SILENT_FLAG: &str = "--silent";

/// What the window is for.
#[derive(Clone, Copy)]
enum Mode {
    Setup(Payload),
    Uninstall,
}

struct Flow {
    ui: SetupWindow,
    mode: Mode,
    log: RefCell<PathBuf>,
    /// Progress reported by the worker, and progress drawn.
    target: Cell<f32>,
    drawn: Cell<f32>,
    started: Instant,
    animate: bool,
    timer: slint::Timer,
    visual: RefCell<Option<Visual>>,
    /// 1 = in colour, 0 = grey (removing); glides.
    active: Cell<f32>,
    /// Page to show once the drawn progress has caught up.
    next: Cell<Option<i32>>,
    full_since: Cell<Option<Instant>>,
    exit_code: Cell<i32>,
    /// Hushwave as it was installed when the window opened.
    found: RefCell<Option<Installed>>,
}

thread_local! {
    /// The running flow, for messages from the worker thread.
    static FLOW: RefCell<Option<Rc<Flow>>> = const { RefCell::new(None) };
}

/// Run `f` with the flow on the UI thread, from any thread.
fn post(f: impl FnOnce(&Flow) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        let flow = FLOW.with(|x| x.borrow().clone());
        if let Some(flow) = flow {
            f(&flow);
        }
    });
}

fn args_have(flag: &str) -> bool {
    std::env::args().skip(1).any(|a| a == flag)
}

/// Windows loads the driver of this package on this PC.
fn driver_loads(payload: &Payload) -> bool {
    payload.driver_signed || system::test_signing_on()
}

/// `hushwave-setup.exe`. Returns the process exit code.
pub fn setup_main(payload: Payload) -> i32 {
    if args_have(SILENT_FLAG) {
        return install_silently(&payload);
    }
    run(Mode::Setup(payload))
}

/// `Uninstall.exe`. Returns the process exit code.
pub fn uninstall_main() -> i32 {
    let silent = args_have(SILENT_FLAG);
    if !args_have(FROM_TEMP_FLAG) {
        let args: &[&str] = if silent {
            &[FROM_TEMP_FLAG, SILENT_FLAG]
        } else {
            &[FROM_TEMP_FLAG]
        };
        // Not waiting for the copy: this file has to be free for deletion.
        return system::relaunch_from_temp(args).map_or(1, |_| 0);
    }
    let code = if silent {
        match msi::installed() {
            Some(p) => msi::remove(&p, &system::log_file(LOG_REMOVE), &mut |_| {}).code as i32,
            None => 0,
        }
    } else {
        run(Mode::Uninstall)
    };
    system::delete_self_later();
    code
}

fn default_options(payload: &Payload) -> Options {
    Options {
        folder: system::install_location().unwrap_or_else(system::default_folder),
        desktop_shortcut: true,
        driver: driver_loads(payload),
    }
}

fn install_with(
    payload: &Payload,
    options: &Options,
    log: &Path,
    report: &mut dyn FnMut(Status),
) -> Outcome {
    match system::Package::unpack(payload.msi) {
        Ok(package) => msi::install(&package.path, options, log, report),
        Err(e) => Outcome {
            code: 1603,
            message: Some(format!(
                "{} {e}",
                t(
                    "The files could not be unpacked:",
                    "باز کردن فایل‌ها ممکن نشد:"
                )
            )),
        },
    }
}

fn install_silently(payload: &Payload) -> i32 {
    if payload.msi.is_empty() || !system::windows_supported() {
        return 1603;
    }
    let log = system::log_file(LOG_INSTALL);
    install_with(payload, &default_options(payload), &log, &mut |_| {}).code as i32
}

fn logo() -> Image {
    let rgba = icons::logo(64, icons::ACTIVE);
    let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&rgba.pixels, rgba.size, rgba.size);
    Image::from_rgba8(buf)
}

fn run(mode: Mode) -> i32 {
    let selected = slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into())
        .select();
    if selected.is_err() {
        return 1;
    }
    let Ok(ui) = SetupWindow::new() else {
        return 1;
    };
    let flow = Rc::new(Flow {
        ui,
        mode,
        log: RefCell::new(system::log_file(LOG_INSTALL)),
        target: Cell::new(0.0),
        drawn: Cell::new(0.0),
        started: Instant::now(),
        animate: system::animations_on(),
        timer: slint::Timer::default(),
        visual: RefCell::new(None),
        active: Cell::new(1.0),
        next: Cell::new(None),
        full_since: Cell::new(None),
        exit_code: Cell::new(msi::ERROR_USER_EXIT as i32),
        found: RefCell::new(None),
    });
    flow.prepare();
    flow.connect();
    FLOW.with(|f| *f.borrow_mut() = Some(flow.clone()));
    let weak = Rc::downgrade(&flow);
    flow.timer
        .start(slint::TimerMode::Repeated, FRAME, move || {
            if let Some(f) = weak.upgrade() {
                f.frame();
            }
        });
    flow.draw_wave();
    let result = flow.ui.show().and_then(|_| {
        flow.center();
        slint::run_event_loop()
    });
    flow.timer.stop();
    FLOW.with(|f| f.borrow_mut().take());
    if result.is_err() {
        return 1;
    }
    flow.exit_code.get()
}

impl Flow {
    /// First page and texts.
    fn prepare(&self) {
        let ui = &self.ui;
        let version = env!("CARGO_PKG_VERSION");
        self.set_language(Language::Auto.is_persian());
        ui.set_app_icon(logo());
        ui.set_version(version.into());
        let payload = match &self.mode {
            Mode::Uninstall => {
                ui.set_removing(true);
                ui.set_page(ASK_REMOVE);
                return;
            }
            Mode::Setup(p) => p,
        };
        ui.set_folder(default_options(payload).folder.into());
        if payload.msi.is_empty() {
            self.fail(
                t(
                    "This setup file is incomplete. Download it again.",
                    "این فایل نصب ناقص است. دوباره دانلودش کنید.",
                )
                .into(),
            );
            return;
        }
        if !system::windows_supported() {
            self.fail(
                t(
                    "Hushwave needs Windows 10 version 2004 or later, 64-bit.",
                    "هاش‌ویو به ویندوز ۱۰ نسخه ۲۰۰۴ یا جدیدتر (۶۴ بیتی) نیاز دارد.",
                )
                .into(),
            );
            return;
        }
        let found = msi::installed();
        ui.set_page(if found.is_some() { INSTALLED } else { WELCOME });
        *self.found.borrow_mut() = found;
        self.describe_installed();
    }

    /// Texts about an installed Hushwave, in the current language.
    fn describe_installed(&self) {
        let version = env!("CARGO_PKG_VERSION");
        let (label, text) = match &*self.found.borrow() {
            None => (t("Install", "نصب"), String::new()),
            Some(i) if i.version == version => (
                t("Reinstall", "نصب دوباره"),
                if persian() {
                    format!("نسخه {version} نصب است. اگر چیزی خراب شده، دوباره نصبش کنید.")
                } else {
                    format!("You have version {version}. Reinstall it if something is broken.")
                },
            ),
            Some(i) => {
                let old = &i.version;
                (
                    t("Update", "به‌روزرسانی"),
                    if persian() {
                        format!(
                            "نسخه {old} نصب است. این نسخه {version} است. تنظیمات شما حفظ می‌شود."
                        )
                    } else {
                        format!(
                            "You have version {old}. This is version {version}. Your settings are kept."
                        )
                    },
                )
            }
        };
        self.ui.set_install_label(label.into());
        self.ui.set_installed_text(text.into());
    }

    fn set_language(&self, fa: bool) {
        text::set_persian(fa);
        self.ui.global::<S>().set_fa(fa);
        self.describe_installed();
    }

    fn connect(self: &Rc<Self>) {
        macro_rules! on {
            ($setter:ident, $f:expr) => {{
                let weak = Rc::downgrade(self);
                self.ui.$setter(move || {
                    if let Some(flow) = weak.upgrade() {
                        let f: fn(&Flow) = $f;
                        f(&flow);
                    }
                });
            }};
        }
        fn quit(_: &Flow) {
            let _ = slint::quit_event_loop();
        }
        on!(on_install, Flow::install);
        on!(on_uninstall, Flow::uninstall);
        on!(on_pick_folder, Flow::pick_folder);
        on!(on_open_app, Flow::open_app);
        on!(on_get_cable, |_| system::open_as_user(CABLE_URL.as_ref()));
        on!(on_open_log, |f| system::open_as_user(
            f.log.borrow().as_os_str()
        ));
        on!(on_leave, quit);
        on!(on_switch_language, |f| f.set_language(!persian()));
        on!(on_start_drag, |f| {
            f.ui.window().with_winit_window(|w| {
                let _ = w.drag_window();
            });
        });
        // Alt+F4 must not abandon a running installation.
        let weak = Rc::downgrade(self);
        self.ui.window().on_close_requested(move || {
            if weak.upgrade().is_some_and(|f| f.ui.get_page() == WORKING) {
                return CloseRequestResponse::KeepWindowShown;
            }
            let _ = slint::quit_event_loop();
            CloseRequestResponse::HideWindow
        });
    }

    fn center(&self) {
        self.ui.window().with_winit_window(|w| {
            let Some(m) = w.current_monitor().or_else(|| w.primary_monitor()) else {
                return;
            };
            let (screen, size, at) = (m.size(), w.outer_size(), m.position());
            let x = at.x + (screen.width.saturating_sub(size.width) / 2) as i32;
            let y = at.y + (screen.height.saturating_sub(size.height) / 2) as i32;
            w.set_outer_position(winit::dpi::PhysicalPosition::new(x, y));
            w.focus_window();
        });
    }

    // ---------------- drawing ----------------

    fn frame(&self) {
        let target = self.target.get();
        let drawn = self.drawn.get();
        let mut now = target;
        if self.animate && (target - drawn).abs() > 0.004 {
            now = drawn + (target - drawn) * EASE;
        }
        self.drawn.set(now);
        self.ui.set_progress(now);
        if self.animate || now != drawn {
            self.draw_wave();
        }
        let Some(next) = self.next.get() else { return };
        if now < target {
            return;
        }
        // Let the finished wave settle, then show the result.
        let since = self.full_since.get().unwrap_or_else(Instant::now);
        self.full_since.set(Some(since));
        self.ui.set_finished(true);
        if since.elapsed() >= SETTLE {
            self.next.set(None);
            self.full_since.set(None);
            self.ui.set_page(next);
        }
    }

    fn draw_wave(&self) {
        let t = if self.animate {
            self.started.elapsed().as_secs_f32()
        } else {
            0.8
        };
        let p = self.drawn.get();
        let removing = self.ui.get_removing();
        let active = if removing { 0.0 } else { 1.0 };
        let active = if self.animate {
            self.active.get() + (active - self.active.get()) * 0.16
        } else {
            active
        };
        self.active.set(active);
        // Installing: the noise dies away and the voice stays. Removing:
        // everything does.
        let (noise, voice) = if removing {
            (0.75 * (1.0 - p), 0.75 * (1.0 - p))
        } else {
            (0.82 * (1.0 - p), 0.66 + 0.16 * p)
        };
        let sound = |height: f32, speed: f32| -> [f32; LEVELS] {
            std::array::from_fn(|i| {
                let x = i as f32 * 0.11 - t * speed;
                height * (0.78 + 0.22 * x.sin() * (x * 0.37 + 1.0).cos())
            })
        };
        let (noise, voice) = (sound(noise, 1.6), sound(voice, 0.9));

        let size = self.ui.window().size();
        let full = self.ui.window().scale_factor().max(0.5);
        let scale = full.min(WAVE_MAX_SCALE);
        let px = |v: f32| (v * scale).round();
        let layout = Layout {
            width: px(size.width as f32 / full) as usize,
            height: px(self.ui.get_wave_height()) as usize,
            center: (px(size.width as f32 / full) / 2.0, px(150.0)),
            dial: 60.0 * scale,
            swing: 112.0 * scale,
            scale,
            top: 0.0,
            window_height: px(size.height as f32 / full),
        };
        if layout.width == 0 || layout.height == 0 {
            return;
        }
        let mut visual = self.visual.borrow_mut();
        if visual.as_ref().map(|v| v.layout().width) != Some(layout.width) {
            *visual = None;
        }
        let visual = visual.get_or_insert_with(|| Visual::new(layout));
        let (width, height) = (layout.width as u32, layout.height as u32);
        let mut picture = SharedPixelBuffer::<Rgb8Pixel>::new(width, height);
        let scene = Scene {
            time: t,
            active,
            noise: &noise,
            voice: &voice,
            meter: p,
        };
        visual.render(&scene, picture.make_mut_slice());
        self.ui.set_wave(Image::from_rgb8(picture));
    }

    // ---------------- actions ----------------

    fn begin(&self, removing: bool, status: &str) {
        self.target.set(0.0);
        self.drawn.set(0.0);
        self.next.set(None);
        self.ui.set_finished(false);
        self.ui.set_removing(removing);
        self.ui.set_progress(0.0);
        self.ui.set_status(status.into());
        self.ui.set_page(WORKING);
    }

    fn fail(&self, text: String) {
        self.target.set(0.0);
        self.ui.set_error_text(text.into());
        self.ui.set_page(FAILED);
    }

    fn report(&self, s: Status) {
        self.target.set(s.progress.max(self.target.get()));
        if let Some(t) = s.text {
            self.ui.set_status(t.into());
        }
    }

    fn install(&self) {
        let Mode::Setup(payload) = self.mode else {
            return;
        };
        if payload.msi.is_empty() || !system::windows_supported() {
            return;
        }
        let first = msi::installed().is_none();
        let options = Options {
            folder: self.ui.get_folder().to_string(),
            desktop_shortcut: self.ui.get_desktop_shortcut(),
            driver: driver_loads(&payload),
        };
        let autostart = self.ui.get_start_with_windows();
        self.begin(false, t("Getting ready", "آماده‌سازی"));
        let log = system::log_file(LOG_INSTALL);
        *self.log.borrow_mut() = log.clone();
        spawn_worker(move || {
            let outcome = install_with(&payload, &options, &log, &mut |s| {
                post(move |f| f.report(s));
            });
            if outcome.ok() && first {
                let app = Path::new(&options.folder).join("hushwave.exe");
                let fa = persian();
                // Saved only if it differs from what the app would choose.
                let language = (fa != Language::Auto.is_persian()).then_some(if fa {
                    Language::Persian
                } else {
                    Language::English
                });
                system::save_settings(&app, autostart, language);
            }
            let cable = outcome.ok() && !options.driver && system::has_cable();
            post(move |f| f.installed(&outcome, options.driver, cable));
        });
    }

    fn installed(&self, outcome: &Outcome, driver: bool, cable: bool) {
        self.exit_code.set(outcome.code as i32);
        if !outcome.ok() {
            self.fail(msi::explain(outcome));
            return;
        }
        let text = if driver {
            t(
                "In Zoom, Discord or Teams, choose \"Hushwave Mic\" as your microphone.",
                "در زوم، دیسکورد یا تیمز، «Hushwave Mic» را به‌عنوان میکروفون انتخاب کنید.",
            )
        } else if cable {
            t(
                "Hushwave will use your virtual cable. Open it to see which microphone to choose \
                 in Zoom or Discord.",
                "هاش‌ویو از کابل مجازی شما استفاده می‌کند. آن را باز کنید تا ببینید در زوم یا \
                 دیسکورد کدام میکروفون را انتخاب کنید.",
            )
        } else {
            t(
                "One step is left for Zoom and Discord: install VB-CABLE, a free virtual \
                 microphone. Hushwave then uses it by itself. (Hushwave's own microphone needs a \
                 signature from Microsoft first.)",
                "برای زوم و دیسکورد یک قدم مانده: VB-CABLE را نصب کنید که یک میکروفون مجازی رایگان \
                 است. هاش‌ویو خودش از آن استفاده می‌کند. (میکروفون خود هاش‌ویو اول به امضای \
                 مایکروسافت نیاز دارد.)",
            )
        };
        self.ui.set_done_text(text.into());
        self.ui.set_offer_cable(!driver && !cable);
        self.target.set(1.0);
        self.next.set(Some(DONE));
    }

    fn uninstall(&self) {
        self.begin(true, t("Closing Hushwave", "بستن هاش‌ویو"));
        let log = system::log_file(LOG_REMOVE);
        *self.log.borrow_mut() = log.clone();
        spawn_worker(move || {
            let outcome = match msi::installed() {
                Some(product) => run_removal(&product, &log),
                // Removed in the meantime.
                None => Outcome {
                    code: msi::ERROR_SUCCESS,
                    message: None,
                },
            };
            post(move |f| f.removed(&outcome));
        });
    }

    fn removed(&self, outcome: &Outcome) {
        self.exit_code.set(outcome.code as i32);
        if !outcome.ok() {
            self.fail(msi::explain(outcome));
            return;
        }
        let text = if outcome.code == msi::ERROR_SUCCESS {
            t(
                "Your settings are still in your user folder.",
                "تنظیمات شما هنوز در پوشه کاربری‌تان هست.",
            )
        } else {
            t(
                "Restart Windows to finish.",
                "برای پایان کار، ویندوز را دوباره راه‌اندازی کنید.",
            )
        };
        self.ui.set_done_text(text.into());
        self.target.set(1.0);
        self.next.set(Some(REMOVED));
    }

    fn pick_folder(&self) {
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let owner = self
            .ui
            .window()
            .with_winit_window(|w| match w.window_handle().ok()?.as_raw() {
                RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
                _ => None,
            })
            .flatten();
        if let Some(folder) = system::pick_folder(owner, &self.ui.get_folder()) {
            self.ui.set_folder(folder.into());
        }
    }

    fn open_app(&self) {
        let app = Path::new(self.ui.get_folder().as_str()).join("hushwave.exe");
        system::open_as_user(app.as_os_str());
        let _ = slint::quit_event_loop();
    }
}

fn run_removal(product: &Installed, log: &Path) -> Outcome {
    msi::remove(product, log, &mut |s| post(move |f| f.report(s)))
}

/// Windows Installer blocks, so it gets its own thread. Failing to start one
/// is reported like a failed installation.
fn spawn_worker(work: impl FnOnce() + Send + 'static) {
    let started = std::thread::Builder::new()
        .name("installer".into())
        .spawn(work);
    if let Err(e) = started {
        post(move |f| {
            f.fail(format!(
                "{} {e}",
                t("The work could not start:", "شروع کار ممکن نشد:")
            ))
        });
    }
}
