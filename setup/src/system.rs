//! Small Windows helpers for the installer.

use crate::text::Language;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{BOOL, HWND};
use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_DELAY_UNTIL_REBOOT};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
use windows::Win32::System::Registry::{
    RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6464KEY,
};
use windows::Win32::UI::Shell::{
    FileOpenDialog, IFileOpenDialog, IShellItem, SHCreateItemFromParsingName, FOS_FORCEFILESYSTEM,
    FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const FILE_SHARE_READ: u32 = 1;
/// Windows 10 version 2004.
const MIN_BUILD: u32 = 19041;

fn registry_string(key: PCWSTR, value: PCWSTR) -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut bytes = std::mem::size_of_val(&buf) as u32;
    // SAFETY: `bytes` is the size of `buf`; the type is restricted to REG_SZ.
    let r = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key,
            value,
            RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    if r.is_err() {
        return None;
    }
    let len = (bytes as usize / 2).min(buf.len());
    Some(
        String::from_utf16_lossy(&buf[..len])
            .trim_end_matches('\0')
            .to_string(),
    )
}

/// Windows is new enough.
pub fn windows_supported() -> bool {
    registry_string(
        w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"),
        w!("CurrentBuildNumber"),
    )
    .and_then(|b| b.parse::<u32>().ok())
    // Unknown counts as fine: the MSI checks again.
    .map_or(true, |build| build >= MIN_BUILD)
}

/// Windows was started in test mode and loads test-signed drivers.
pub fn test_signing_on() -> bool {
    registry_string(
        w!("SYSTEM\\CurrentControlSet\\Control"),
        w!("SystemStartOptions"),
    )
    .is_some_and(|o| {
        o.split_whitespace()
            .any(|w| w.eq_ignore_ascii_case("TESTSIGNING"))
    })
}

/// Folder of the installed Hushwave.
pub fn install_location() -> Option<String> {
    registry_string(
        w!("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Hushwave"),
        w!("InstallLocation"),
    )
    .filter(|s| !s.is_empty())
}

pub fn default_folder() -> String {
    let base = std::env::var_os("ProgramW6432")
        .or_else(|| std::env::var_os("ProgramFiles"))
        .unwrap_or_else(|| OsString::from(r"C:\Program Files"));
    PathBuf::from(base).join("Hushwave").display().to_string()
}

/// A virtual audio cable is installed.
pub fn has_cable() -> bool {
    use hushwave_engine::win::{com::ComApartment, list_devices, Direction};
    let Ok(_com) = ComApartment::multithreaded() else {
        return false;
    };
    list_devices(Direction::Render).is_ok_and(|list| {
        list.iter()
            .any(|d| hushwave_engine::devices::is_cable(&d.name))
    })
}

/// The user wants window animations (Settings > Accessibility > Visual
/// effects).
pub fn animations_on() -> bool {
    let mut on = BOOL(1);
    // SAFETY: the parameter is a BOOL for this query.
    let r = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&mut on as *mut BOOL).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    r.is_err() || on.as_bool()
}

/// A new folder for this run's files under `Windows\Temp`, where programs
/// without administrator rights cannot change what an administrator put.
fn work_folder() -> std::io::Result<PathBuf> {
    let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| OsString::from(r"C:\Windows"));
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    let dir = PathBuf::from(windows)
        .join("Temp")
        .join(format!("Hushwave-{}-{nanos:x}", std::process::id()));
    // Fails if it exists already, so nobody can have prepared it.
    std::fs::create_dir(&dir)?;
    Ok(dir)
}

/// The unpacked MSI. While this exists nobody can replace the file; it is
/// deleted afterwards.
pub struct Package {
    dir: PathBuf,
    pub path: PathBuf,
    lock: Option<File>,
}

impl Package {
    pub fn unpack(msi: &[u8]) -> std::io::Result<Self> {
        let dir = work_folder()?;
        let mut package = Self {
            path: dir.join("Hushwave.msi"),
            dir,
            lock: None,
        };
        File::create(&package.path)?.write_all(msi)?;
        // From here on others may read the file but not write or delete it.
        // Check that it is still what we wrote.
        let mut lock = File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&package.path)?;
        let mut back = Vec::with_capacity(msi.len());
        lock.read_to_end(&mut back)?;
        if back != msi {
            return Err(std::io::Error::other("the unpacked package was changed"));
        }
        package.lock = Some(lock);
        Ok(package)
    }
}

impl Drop for Package {
    fn drop(&mut self) {
        self.lock = None;
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Copy this program to a temporary folder and start it there with `args`, so
/// that the original can be deleted.
pub fn relaunch_from_temp(args: &[&str]) -> std::io::Result<()> {
    let dir = work_folder()?;
    let copy = dir.join("Hushwave-Uninstall.exe");
    std::fs::copy(std::env::current_exe()?, &copy)?;
    // Not from the program folder: a current directory cannot be deleted.
    Command::new(&copy).args(args).current_dir(&dir).spawn()?;
    Ok(())
}

/// Delete this program (the temporary copy) and its folder at the next start
/// of Windows; a running program cannot delete itself.
pub fn delete_self_later() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    for f in [Some(exe.as_path()), exe.parent()].into_iter().flatten() {
        // SAFETY: valid string; only schedules the deletion.
        let _ = unsafe {
            MoveFileExW(
                &HSTRING::from(f),
                PCWSTR::null(),
                MOVEFILE_DELAY_UNTIL_REBOOT,
            )
        };
    }
}

/// Log file of Windows Installer.
pub fn log_file(name: &str) -> PathBuf {
    std::env::temp_dir().join(name)
}

/// Save the choices made here in the installed app's settings.
pub fn save_settings(app: &Path, autostart: bool, language: Option<Language>) {
    let mut command = Command::new(app);
    command.args(["--set-autostart", if autostart { "on" } else { "off" }]);
    if let Some(l) = language {
        command.args(["--set-language", l.name()]);
    }
    let _ = command.creation_flags(CREATE_NO_WINDOW).status();
}

/// Open a program, file or web page the way the user would. Going through
/// Explorer drops the installer's administrator rights.
pub fn open_as_user(target: &OsStr) {
    let _ = Command::new("explorer.exe").arg(target).spawn();
}

/// Ask for a folder, starting at `current`. `None` if cancelled.
pub fn pick_folder(owner: Option<isize>, current: &str) -> Option<String> {
    // SAFETY: COM is initialised on the UI thread by the window system; all
    // pointers come from the calls themselves.
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let options = dialog.GetOptions().ok()?;
        dialog
            .SetOptions(options | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)
            .ok()?;
        if let Some(start) = Path::new(current).ancestors().find(|p| p.is_dir()) {
            let item: windows::core::Result<IShellItem> =
                SHCreateItemFromParsingName(&HSTRING::from(start), None);
            if let Ok(item) = item {
                let _ = dialog.SetFolder(&item);
            }
        }
        dialog.Show(HWND(owner.unwrap_or(0) as *mut _)).ok()?;
        let name = dialog
            .GetResult()
            .ok()?
            .GetDisplayName(SIGDN_FILESYSPATH)
            .ok()?;
        let path = name.to_string().ok();
        CoTaskMemFree(Some(name.0.cast()));
        path.map(|p| with_app_folder(&p))
    }
}

/// `...\Hushwave` inside the chosen folder, unless it is one already.
fn with_app_folder(chosen: &str) -> String {
    let p = Path::new(chosen);
    let is_ours = p
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case("Hushwave"));
    if is_ours {
        chosen.to_string()
    } else {
        p.join("Hushwave").display().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chosen_folder_gets_an_app_folder() {
        assert_eq!(with_app_folder(r"D:\Apps"), r"D:\Apps\Hushwave");
        assert_eq!(with_app_folder(r"D:\hushwave"), r"D:\hushwave");
        assert_eq!(with_app_folder(r"D:\"), r"D:\Hushwave");
    }

    #[test]
    fn this_windows_is_supported() {
        assert!(windows_supported());
        assert!(default_folder().ends_with(r"\Hushwave"));
    }
}
