//! Hushwave desktop app (Windows): window, tray icon, settings, global
//! hotkey and a supervised noise-cancellation engine.
//!
//! Usage: `hushwave [--autostart] [--recovered] [--listen] | --quit | --uninstall`
//!
//! - `--autostart`: passed by the "start with Windows" entry; with "start
//!   minimized to tray" on, such a launch stays in the tray.
//! - `--recovered`: started by crash recovery; opens in the tray.
//! - `--watchdog <pid>`: internal; restarts the app if that process crashes.
//! - `--listen` (developer): play the processed microphone on the default
//!   speakers instead of Hushwave Mic.
//! - `--quit`: ask the running instance to exit and wait for it (installer).
//! - `--set-autostart on|off`: save the "start with Windows" setting and exit
//!   (installer).
//! - `--set-language auto|en|fa`: save the language and exit (installer; may be
//!   combined with `--set-autostart`).
//! - `--name-cable`: call the virtual cable's microphone "Hushwave Mic" and exit
//!   (the app starts itself this way with administrator rights).
//! - `--uninstall`: `--quit`, then remove the "start with Windows" entry.

// Release builds are GUI apps without a console window.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod apps;
mod autostart;
mod config;
mod crash;
mod hotkey;
mod icons;
mod paths;
mod sign;
mod status;
mod text;
mod visual;

#[cfg(windows)]
mod app;
#[cfg(windows)]
mod controller;
#[cfg(windows)]
mod logging;

#[cfg(windows)]
fn main() {
    let launch = app::Launch::from_args();
    if let Some(pid) = launch.watchdog {
        std::process::exit(crash::run_watchdog(pid));
    }
    if launch.quit || launch.uninstall {
        std::process::exit(app::quit_command(launch.uninstall));
    }
    if launch.set_autostart.is_some() || launch.set_language.is_some() {
        std::process::exit(app::settings_command(&launch));
    }
    if launch.name_cable {
        std::process::exit(app::name_cable_command());
    }
    let code = match std::panic::catch_unwind(|| app::run(&launch)) {
        Ok(Ok(())) => 0,
        Ok(Err(e)) => {
            log::error!("{e}");
            eprintln!("hushwave: {e}");
            1
        }
        // Panic before the UI thread armed its own restart (see crash.rs).
        Err(_) => crash::fatal_restart(),
    };
    logging::flush();
    std::process::exit(code);
}

#[cfg(not(windows))]
fn main() {
    eprintln!("hushwave: the desktop app runs on Windows only");
    std::process::exit(1);
}
