//! `Uninstall.exe [--silent]`: remove Hushwave. It runs from a temporary copy
//! of itself, because its own file is among those to be removed.
#![windows_subsystem = "windows"]

#[cfg(windows)]
fn main() {
    std::process::exit(hushwave_setup::ui::uninstall_main());
}

#[cfg(not(windows))]
fn main() {}
