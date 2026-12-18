//! `hushwave-setup.exe [--silent]`: install, update, repair or remove
//! Hushwave. `--silent` installs without a window and exits with Windows
//! Installer's code (0 = done, 3010 = restart needed).
#![windows_subsystem = "windows"]

#[cfg(windows)]
fn main() {
    let payload = hushwave_setup::Payload {
        msi: include_bytes!(env!("HUSHWAVE_MSI_FILE")),
        driver_signed: env!("HUSHWAVE_DRIVER_SIGNER").eq_ignore_ascii_case("microsoft"),
    };
    std::process::exit(hushwave_setup::ui::setup_main(payload));
}

#[cfg(not(windows))]
fn main() {}
