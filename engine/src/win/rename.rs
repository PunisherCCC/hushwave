//! Shows the microphone end of a virtual cable as "Hushwave Mic".
//!
//! Until our own driver is signed by Microsoft, the cable's microphone is what
//! users pick in Zoom or Discord. Windows lets an administrator rename any
//! sound device (Sound settings > device > Properties); this does the same.
//! Only the first part of the name changes: Windows still shows the maker in
//! brackets, "Hushwave Mic (VB-Audio Virtual Cable)".

use super::com::ComApartment;
use super::device::{enumerator, list_devices, DeviceInfo, Direction};
use super::{AudioError, Context};
use crate::devices::is_cable;
use windows::core::{HSTRING, PROPVARIANT};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_DeviceDesc;
use windows::Win32::System::Com::STGM_READWRITE;

/// The name other apps show.
pub const MICROPHONE_NAME: &str = "Hushwave Mic";

/// The microphone ends of installed virtual cables.
pub fn cable_microphones() -> Result<Vec<DeviceInfo>, AudioError> {
    let mut list = list_devices(Direction::Capture)?;
    list.retain(|d| is_cable(&d.name));
    Ok(list)
}

/// Give the first cable's microphone our name. Needs administrator rights and
/// initialises COM itself. Returns false if there is no cable.
pub fn name_cable_microphone() -> Result<bool, AudioError> {
    let _com = ComApartment::multithreaded()?;
    let Some(mic) = cable_microphones()?.into_iter().next() else {
        return Ok(false);
    };
    if mic.name.starts_with(MICROPHONE_NAME) {
        return Ok(true);
    }
    set_name(&mic.id, MICROPHONE_NAME)?;
    Ok(true)
}

/// Change the first part of a device's name.
fn set_name(id: &str, name: &str) -> Result<(), AudioError> {
    let devices = enumerator()?;
    // SAFETY: COM calls on valid interfaces; the PROPVARIANT owns its string.
    unsafe {
        let device = devices
            .GetDevice(&HSTRING::from(id))
            .ctx("open the cable's microphone")?;
        let store = device
            .OpenPropertyStore(STGM_READWRITE)
            .ctx("change the microphone's name")?;
        store
            .SetValue(&PKEY_Device_DeviceDesc, &PROPVARIANT::from(name))
            .ctx("change the microphone's name")?;
        store.Commit().ctx("save the microphone's name")
    }
}
