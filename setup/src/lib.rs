//! Hushwave's installer and uninstaller.
//!
//! The work is done by Windows Installer with the MSI built from
//! `installer/`: it copies, upgrades, rolls back and removes. This crate is
//! the window around it. `hushwave-setup.exe` carries the MSI inside;
//! `hushwave-uninstall.exe` is installed as `Uninstall.exe`.
//!
//! * [`progress`]: turns Windows Installer's messages into a percentage.
//! * `msi`, `system`: Windows calls.
//! * `ui`: the window and its flow. The wave on top is the app's
//!   (`app/src/visual.rs`): its noise calms down as the work proceeds.

#[cfg(windows)]
pub mod msi;
pub mod progress;
#[cfg(windows)]
pub mod system;
#[allow(dead_code)]
#[path = "../../app/src/text.rs"]
pub mod text;
#[cfg(windows)]
pub mod ui;

/// The package inside `hushwave-setup.exe`.
#[derive(Clone, Copy)]
pub struct Payload {
    pub msi: &'static [u8],
    /// Microsoft signed the driver: Windows loads it on every PC.
    pub driver_signed: bool,
}
