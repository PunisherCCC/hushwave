//! "Start with Windows": a value in the per-user Run key
//! (`HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Hushwave`) that
//! launches this executable with `--autostart`. A portable copy uses its own
//! value, so it never touches the entry of an installed Hushwave.

/// Command-line flag the Run entry passes.
pub const AUTOSTART_FLAG: &str = "--autostart";

/// The command line stored in the Run key for `exe`.
pub fn command_line(exe: &std::path::Path) -> String {
    format!("\"{}\" {AUTOSTART_FLAG}", exe.display())
}

#[cfg(windows)]
mod imp {
    use windows::core::{w, HSTRING, PCWSTR};
    use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegQueryValueExW, RegSetValueExW, HKEY,
        HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
    };

    const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");

    /// Name of our value.
    fn value() -> PCWSTR {
        if crate::paths::portable().is_some() {
            w!("Hushwave Portable")
        } else {
            w!("Hushwave")
        }
    }

    struct Key(HKEY);
    impl Drop for Key {
        fn drop(&mut self) {
            // SAFETY: we own the key handle.
            let _ = unsafe { RegCloseKey(self.0) };
        }
    }

    fn open() -> Result<Key, String> {
        let mut key = HKEY::default();
        // SAFETY: opens (or creates) a per-user key; the handle is closed by `Key`.
        let r = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                0,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE | KEY_QUERY_VALUE,
                None,
                &mut key,
                None,
            )
        };
        if r.is_err() {
            return Err(format!(
                "cannot open the Run key: {}",
                r.to_hresult().message()
            ));
        }
        Ok(Key(key))
    }

    /// The command currently registered, if any.
    pub fn current() -> Option<String> {
        let key = open().ok()?;
        let mut buf = vec![0u16; 2048];
        let mut bytes = (buf.len() * 2) as u32;
        // SAFETY: `buf` is valid for `bytes` bytes.
        let r = unsafe {
            RegQueryValueExW(
                key.0,
                value(),
                None,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut bytes),
            )
        };
        if r.is_err() {
            return None;
        }
        let len = (bytes as usize / 2).min(buf.len());
        let s = String::from_utf16_lossy(&buf[..len]);
        Some(s.trim_end_matches('\0').to_string())
    }

    /// Register (`Some(command)`) or remove (`None`) the Run entry.
    pub fn set(command: Option<&str>) -> Result<(), String> {
        let key = open()?;
        match command {
            Some(cmd) => {
                let wide: Vec<u16> = HSTRING::from(cmd)
                    .as_wide()
                    .iter()
                    .copied()
                    .chain([0])
                    .collect();
                // SAFETY: REG_SZ data is a NUL-terminated UTF-16 string.
                let bytes = unsafe {
                    std::slice::from_raw_parts(wide.as_ptr().cast::<u8>(), wide.len() * 2)
                };
                // SAFETY: valid key and data buffer.
                let r = unsafe { RegSetValueExW(key.0, value(), 0, REG_SZ, Some(bytes)) };
                if r.is_err() {
                    return Err(format!(
                        "cannot write the Run entry: {}",
                        r.to_hresult().message()
                    ));
                }
            }
            None => {
                // SAFETY: valid key.
                let r = unsafe { RegDeleteValueW(key.0, value()) };
                if r.is_err() && r != ERROR_FILE_NOT_FOUND {
                    return Err(format!(
                        "cannot remove the Run entry: {}",
                        r.to_hresult().message()
                    ));
                }
            }
        }
        Ok(())
    }
}

/// Make the Run entry match `enabled` for the running executable. Only
/// writes when something differs.
#[cfg(windows)]
pub fn sync(enabled: bool) -> Result<(), String> {
    let want = if enabled {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        Some(command_line(&exe))
    } else {
        None
    };
    if imp::current() == want {
        return Ok(());
    }
    imp::set(want.as_deref())
}

/// Remove the Run entry (uninstall).
#[cfg(windows)]
pub fn remove() -> Result<(), String> {
    if imp::current().is_none() {
        return Ok(());
    }
    imp::set(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_line_is_quoted() {
        let c = command_line(std::path::Path::new(
            r"C:\Program Files\Hushwave\hushwave.exe",
        ));
        assert_eq!(c, r#""C:\Program Files\Hushwave\hushwave.exe" --autostart"#);
    }
}
