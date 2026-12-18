//! Installation of the "Hushwave Mic" virtual microphone driver.
//!
//! The device is root-enumerated (`ROOT\HushwaveMic`), so installing it means
//! creating the device node and then binding the driver package to it, the
//! same way `devcon install` does. Everything here needs administrator
//! rights and runs only from the installer / setup tool, never from the
//! audio threads.

use super::virtual_mic::open_virtual_mic;
use crate::ring::RingStatus;
use std::fmt;
use std::path::{Path, PathBuf};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_DevNode_Status, DiUninstallDevice, SetupDiCallClassInstaller,
    SetupDiCreateDeviceInfoList, SetupDiCreateDeviceInfoW, SetupDiDestroyDeviceInfoList,
    SetupDiEnumDeviceInfo, SetupDiGetClassDevsW, SetupDiGetDeviceRegistryPropertyW,
    SetupDiSetDeviceRegistryPropertyW, SetupUninstallOEMInfW, UpdateDriverForPlugAndPlayDevicesW,
    CM_DEVNODE_STATUS_FLAGS, CM_PROB, CR_SUCCESS, DICD_GENERATE_ID, DIF_REGISTERDEVICE,
    DIGCF_PRESENT, DN_HAS_PROBLEM, DN_STARTED, GUID_DEVCLASS_MEDIA, HDEVINFO, INSTALLFLAG_FORCE,
    SPDRP_HARDWAREID, SP_DEVINFO_DATA, SUOI_FORCEDELETE,
};
use windows::Win32::Foundation::{BOOL, ERROR_ACCESS_DENIED, ERROR_NO_MORE_ITEMS, HWND};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW, HKEY, HKEY_LOCAL_MACHINE,
    KEY_WRITE, REG_BINARY, REG_OPTION_NON_VOLATILE, REG_SZ,
};

/// Hardware ID of the virtual device (matches the INF).
pub const HARDWARE_ID: &str = "ROOT\\HushwaveMic";

/// MediaCategories key holding the endpoint display name. The GUID is
/// `MICARRAY1_CUSTOM_NAME` in `driver/Source/Filters/micarray1toptable.h`.
const NAME_KEY: PCWSTR = w!(
    "SYSTEM\\CurrentControlSet\\Control\\MediaCategories\\{0FB0CC7E-9E1A-4346-AC01-0B07329DBF50}"
);
const ENDPOINT_NAME: &str = "Hushwave Mic";

/// Error from a driver installation step.
#[derive(Debug)]
pub struct InstallError {
    pub step: &'static str,
    pub error: windows::core::Error,
}

impl fmt::Display for InstallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.error.code() == ERROR_ACCESS_DENIED.to_hresult() {
            write!(
                f,
                "{}: access denied. Run this from an administrator terminal.",
                self.step
            )
        } else {
            write!(f, "{}: {}", self.step, self.error)
        }
    }
}

impl std::error::Error for InstallError {}

fn err(step: &'static str) -> impl FnOnce(windows::core::Error) -> InstallError {
    move |error| InstallError { step, error }
}

fn last_error(step: &'static str) -> InstallError {
    InstallError {
        step,
        error: windows::core::Error::from_win32(),
    }
}

/// Device-information set, destroyed on drop.
struct DevInfoSet(HDEVINFO);

impl Drop for DevInfoSet {
    fn drop(&mut self) {
        // SAFETY: we own the set.
        unsafe {
            let _ = SetupDiDestroyDeviceInfoList(self.0);
        }
    }
}

/// Encode a list of strings as a REG_MULTI_SZ byte buffer.
fn multi_sz(items: &[&str]) -> Vec<u8> {
    let mut wide: Vec<u16> = Vec::new();
    for s in items {
        wide.extend(s.encode_utf16());
        wide.push(0);
    }
    wide.push(0);
    wide.iter().flat_map(|c| c.to_le_bytes()).collect()
}

/// Decode a REG_MULTI_SZ byte buffer.
fn parse_multi_sz(bytes: &[u8]) -> Vec<String> {
    let wide: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    wide.split(|&c| c == 0)
        .filter(|s| !s.is_empty())
        .map(String::from_utf16_lossy)
        .collect()
}

fn hardware_ids(set: HDEVINFO, data: &SP_DEVINFO_DATA) -> Vec<String> {
    let mut buf = vec![0u8; 2048];
    let mut needed = 0u32;
    // SAFETY: buffer and sizes are valid.
    let ok = unsafe {
        SetupDiGetDeviceRegistryPropertyW(
            set,
            data,
            SPDRP_HARDWAREID,
            None,
            Some(&mut buf),
            Some(&mut needed),
        )
    };
    if ok.is_err() {
        return Vec::new();
    }
    buf.truncate((needed as usize).min(buf.len()));
    parse_multi_sz(&buf)
}

/// Run `f` for each present MEDIA-class device whose hardware ID is ours.
fn for_each_device(mut f: impl FnMut(HDEVINFO, &SP_DEVINFO_DATA)) -> Result<usize, InstallError> {
    // SAFETY: standard SetupAPI enumeration; the set is destroyed by DevInfoSet.
    let set = unsafe {
        SetupDiGetClassDevsW(
            Some(&GUID_DEVCLASS_MEDIA),
            PCWSTR::null(),
            HWND::default(),
            DIGCF_PRESENT,
        )
    }
    .map_err(err("enumerate media devices"))?;
    let set = DevInfoSet(set);
    let mut count = 0;
    for index in 0.. {
        let mut data = SP_DEVINFO_DATA {
            cbSize: core::mem::size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        // SAFETY: valid set and out-structure.
        if let Err(e) = unsafe { SetupDiEnumDeviceInfo(set.0, index, &mut data) } {
            if e.code() == ERROR_NO_MORE_ITEMS.to_hresult() {
                break;
            }
            return Err(InstallError {
                step: "enumerate media devices",
                error: e,
            });
        }
        if hardware_ids(set.0, &data)
            .iter()
            .any(|id| id.eq_ignore_ascii_case(HARDWARE_ID))
        {
            count += 1;
            f(set.0, &data);
        }
    }
    Ok(count)
}

/// Number of Hushwave Mic device nodes present.
pub fn device_count() -> Result<usize, InstallError> {
    for_each_device(|_, _| {})
}

/// Driver state of the first Hushwave Mic device node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceState {
    NotInstalled,
    Running,
    /// Present but not started; carries the Device Manager problem code.
    Problem(u32),
}

pub fn device_state() -> Result<DeviceState, InstallError> {
    let mut state = DeviceState::NotInstalled;
    for_each_device(|_, data| {
        if state != DeviceState::NotInstalled {
            return;
        }
        let mut status = CM_DEVNODE_STATUS_FLAGS(0);
        let mut problem = CM_PROB(0);
        // SAFETY: valid devinst and out-pointers.
        let cr = unsafe { CM_Get_DevNode_Status(&mut status, &mut problem, data.DevInst, 0) };
        state = if cr != CR_SUCCESS {
            DeviceState::Problem(u32::MAX)
        } else if status.0 & DN_HAS_PROBLEM.0 != 0 {
            DeviceState::Problem(problem.0)
        } else if status.0 & DN_STARTED.0 != 0 {
            DeviceState::Running
        } else {
            DeviceState::Problem(0)
        };
    })?;
    Ok(state)
}

/// Write the endpoint display name ("Hushwave Mic").
fn register_endpoint_name() -> Result<(), InstallError> {
    let mut key = HKEY::default();
    // SAFETY: valid key path and out-pointer; the key is closed below.
    unsafe {
        RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            NAME_KEY,
            0,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut key,
            None,
        )
        .ok()
        .map_err(err("create MediaCategories key"))?;
        let name: Vec<u8> = ENDPOINT_NAME
            .encode_utf16()
            .chain(std::iter::once(0))
            .flat_map(|c| c.to_le_bytes())
            .collect();
        let r1 = RegSetValueExW(key, w!("Name"), 0, REG_SZ, Some(&name)).ok();
        let r2 = RegSetValueExW(key, w!("Display"), 0, REG_BINARY, Some(&[0u8, 0, 0, 0])).ok();
        let _ = RegCloseKey(key);
        r1.map_err(err("set endpoint name"))?;
        r2.map_err(err("set endpoint name"))?;
    }
    Ok(())
}

/// Create the root device node (if missing) and install the driver package
/// whose INF is at `inf`. Returns true if Windows asks for a reboot.
pub fn install(inf: &Path) -> Result<bool, InstallError> {
    let inf: PathBuf = std::fs::canonicalize(inf).map_err(|e| InstallError {
        step: "locate INF",
        error: windows::core::Error::new(
            windows::core::HRESULT::from_win32(e.raw_os_error().unwrap_or(2) as u32),
            e.to_string(),
        ),
    })?;
    // canonicalize() returns a \\?\ path; SetupAPI prefers the plain form.
    let inf_str = inf
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .to_string();

    register_endpoint_name()?;

    if device_count()? == 0 {
        // SAFETY: SetupAPI calls with valid arguments; the set is destroyed
        // by DevInfoSet.
        unsafe {
            let set = SetupDiCreateDeviceInfoList(Some(&GUID_DEVCLASS_MEDIA), HWND::default())
                .map_err(err("create device information set"))?;
            let set = DevInfoSet(set);
            let mut data = SP_DEVINFO_DATA {
                cbSize: core::mem::size_of::<SP_DEVINFO_DATA>() as u32,
                ..Default::default()
            };
            SetupDiCreateDeviceInfoW(
                set.0,
                w!("MEDIA"),
                &GUID_DEVCLASS_MEDIA,
                PCWSTR::null(),
                HWND::default(),
                DICD_GENERATE_ID,
                Some(&mut data),
            )
            .map_err(err("create device node"))?;
            SetupDiSetDeviceRegistryPropertyW(
                set.0,
                &mut data,
                SPDRP_HARDWAREID,
                Some(&multi_sz(&[HARDWARE_ID])),
            )
            .map_err(err("set hardware ID"))?;
            SetupDiCallClassInstaller(DIF_REGISTERDEVICE, set.0, Some(&data))
                .map_err(err("register device node"))?;
        }
    }

    let mut reboot = BOOL(0);
    // SAFETY: valid strings and out-pointer.
    unsafe {
        UpdateDriverForPlugAndPlayDevicesW(
            HWND::default(),
            &HSTRING::from(HARDWARE_ID),
            &HSTRING::from(inf_str.as_str()),
            INSTALLFLAG_FORCE,
            Some(&mut reboot),
        )
    }
    .map_err(err("install driver package"))?;
    Ok(reboot.as_bool())
}

/// Find installed copies of our INF (`oemNN.inf`) in the driver store index.
fn installed_oem_infs() -> Vec<String> {
    let windir = std::env::var_os("WINDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let Ok(entries) = std::fs::read_dir(windir.join("INF")) else {
        return Vec::new();
    };
    let needle: Vec<u8> = "ROOT\\HushwaveMic".bytes().collect();
    let needle_wide: Vec<u8> = "ROOT\\HushwaveMic"
        .encode_utf16()
        .flat_map(|c| c.to_le_bytes())
        .collect();
    let mut out = Vec::new();
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let lower = name.to_ascii_lowercase();
        if !(lower.starts_with("oem") && lower.ends_with(".inf")) {
            continue;
        }
        if let Ok(bytes) = std::fs::read(e.path()) {
            let hit = bytes
                .windows(needle.len())
                .any(|w| w.eq_ignore_ascii_case(&needle))
                || bytes
                    .windows(needle_wide.len())
                    .any(|w| w == needle_wide.as_slice());
            if hit {
                out.push(name);
            }
        }
    }
    out
}

/// Remove every Hushwave Mic device node, the driver package(s) and the
/// endpoint name. Returns true if Windows asks for a reboot.
pub fn uninstall() -> Result<bool, InstallError> {
    let mut reboot = false;
    let mut first_error: Option<InstallError> = None;
    for_each_device(|set, data| {
        let mut r = BOOL(0);
        // SAFETY: valid set and device data from the enumeration.
        match unsafe { DiUninstallDevice(HWND::default(), set, data, 0, Some(&mut r)) } {
            Ok(()) => reboot |= r.as_bool(),
            Err(e) => {
                if first_error.is_none() {
                    first_error = Some(InstallError {
                        step: "remove device",
                        error: e,
                    });
                }
            }
        }
    })?;
    if let Some(e) = first_error {
        return Err(e);
    }
    for oem in installed_oem_infs() {
        // SAFETY: valid file name.
        let ok =
            unsafe { SetupUninstallOEMInfW(&HSTRING::from(oem.as_str()), SUOI_FORCEDELETE, None) };
        if !ok.as_bool() {
            return Err(last_error("remove driver package"));
        }
    }
    // SAFETY: valid key path. A missing key is fine.
    unsafe {
        let _ = RegDeleteTreeW(HKEY_LOCAL_MACHINE, NAME_KEY);
    }
    Ok(reboot)
}

/// Ring state as seen from user mode, if the driver is running.
pub fn ring_status() -> Option<RingStatus> {
    open_virtual_mic().ok().map(|p| p.monitor().status())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_sz_round_trip() {
        let b = multi_sz(&[HARDWARE_ID, "X"]);
        assert_eq!(
            parse_multi_sz(&b),
            vec![HARDWARE_ID.to_string(), "X".to_string()]
        );
        assert_eq!(&b[b.len() - 4..], &[0, 0, 0, 0]);
    }
}
