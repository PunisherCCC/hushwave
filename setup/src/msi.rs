//! Windows Installer calls: which Hushwave is installed, install and remove
//! with progress.

use crate::progress::{action_name, describe, Progress};
use crate::text::{persian, t};
use std::path::Path;
use windows::core::{w, HSTRING, PCWSTR, PWSTR};
use windows::Win32::System::ApplicationInstallationAndServicing::{
    MsiCloseHandle, MsiConfigureProductExW, MsiEnableLogW, MsiEnumRelatedProductsW,
    MsiGetProductInfoW, MsiGetProductPropertyW, MsiInstallProductW, MsiOpenPackageExW,
    MsiSetExternalUIW, MsiSetInternalUI, INSTALLLEVEL_DEFAULT, INSTALLLOGMODE, INSTALLSTATE_ABSENT,
    INSTALLUILEVEL_NONE, MSIHANDLE,
};

/// Must match `installer/Package.wxs`.
const UPGRADE_CODE: PCWSTR = w!("{7C1E5B2A-4F0D-4B8E-9A63-2D51C0E8B4F7}");

pub const ERROR_SUCCESS: u32 = 0;
pub const ERROR_USER_EXIT: u32 = 1602;
pub const ERROR_ALREADY_RUNNING: u32 = 1618;
pub const ERROR_NEWER_INSTALLED: u32 = 1638;
pub const ERROR_RESTART_STARTED: u32 = 1641;
pub const ERROR_RESTART_NEEDED: u32 = 3010;

// Message classes (the upper byte of the type) the installer sends.
const ERROR: u32 = 0x0100_0000;
const FATAL_EXIT: u32 = 0;
const ACTION_START: u32 = 0x0800_0000;
const ACTION_DATA: u32 = 0x0900_0000;
const PROGRESS: u32 = 0x0A00_0000;
/// All of the above plus "files in use", as a filter for the handler.
const FILTER: u32 = (1 << (FATAL_EXIT >> 24))
    | (1 << (ERROR >> 24))
    | (1 << (ACTION_START >> 24))
    | (1 << (ACTION_DATA >> 24))
    | (1 << (PROGRESS >> 24));
const OK: i32 = 1;

/// The installed Hushwave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installed {
    pub product_code: String,
    pub version: String,
}

/// Find the installed Hushwave, whatever its version.
pub fn installed() -> Option<Installed> {
    let mut code = [0u16; 39];
    // SAFETY: the buffer holds a GUID string with its terminator (39).
    let r = unsafe { MsiEnumRelatedProductsW(UPGRADE_CODE, 0, 0, PWSTR(code.as_mut_ptr())) };
    if r != ERROR_SUCCESS {
        return None;
    }
    let product_code = String::from_utf16_lossy(&code[..38]);
    let mut buf = [0u16; 64];
    let mut len = buf.len() as u32;
    // SAFETY: valid strings; `len` is the size of `buf`.
    let r = unsafe {
        MsiGetProductInfoW(
            &HSTRING::from(&product_code),
            w!("VersionString"),
            PWSTR(buf.as_mut_ptr()),
            Some(&mut len),
        )
    };
    let version = if r == ERROR_SUCCESS {
        String::from_utf16_lossy(&buf[..(len as usize).min(buf.len())])
    } else {
        String::new()
    };
    Some(Installed {
        product_code,
        version,
    })
}

/// Product code of an MSI file.
fn product_code_of(msi: &Path) -> Option<String> {
    let mut handle = MSIHANDLE(0);
    let mut buf = [0u16; 64];
    let mut len = buf.len() as u32;
    // SAFETY: opens the file read-only (1 = ignore the machine's state); the
    // handle is closed below.
    unsafe {
        if MsiOpenPackageExW(&HSTRING::from(msi), 1, &mut handle) != ERROR_SUCCESS {
            return None;
        }
        let r = MsiGetProductPropertyW(
            handle,
            w!("ProductCode"),
            PWSTR(buf.as_mut_ptr()),
            Some(&mut len),
        );
        let _ = MsiCloseHandle(handle);
        (r == ERROR_SUCCESS).then(|| String::from_utf16_lossy(&buf[..(len as usize).min(64)]))
    }
}

/// How the work is going.
#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    /// 0..1.
    pub progress: f32,
    pub text: Option<&'static str>,
}

/// Outcome of an installation or removal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub code: u32,
    /// The installer's own error message, if it gave one.
    pub message: Option<String>,
}

impl Outcome {
    pub fn ok(&self) -> bool {
        matches!(
            self.code,
            ERROR_SUCCESS | ERROR_RESTART_NEEDED | ERROR_RESTART_STARTED
        )
    }
}

struct Session<'a> {
    progress: Progress,
    removing: bool,
    text: Option<&'static str>,
    error: Option<String>,
    report: &'a mut dyn FnMut(Status),
}

unsafe extern "system" fn on_message(
    context: *mut core::ffi::c_void,
    kind: u32,
    message: PCWSTR,
) -> i32 {
    // SAFETY: `context` is the `Session` that `with_session` keeps alive while
    // the handler is set; Windows Installer calls on the same thread.
    let Some(s) = (unsafe { context.cast::<Session>().as_mut() }) else {
        return 0;
    };
    if message.is_null() {
        return 0;
    }
    // SAFETY: a terminated string owned by the installer during the call.
    let text = unsafe { message.to_string() }.unwrap_or_default();
    match kind & 0xFF00_0000 {
        PROGRESS => s.progress.message(&text),
        ACTION_DATA => s.progress.item(),
        ACTION_START => {
            if let Some(t) = action_name(&text).and_then(|a| describe(a, s.removing)) {
                s.text = Some(t);
            }
        }
        ERROR | FATAL_EXIT => {
            if s.error.is_none() && !text.trim().is_empty() {
                s.error = Some(text.trim().to_string());
            }
            return 0;
        }
        _ => return 0,
    }
    if s.progress.undoing() {
        s.text = describe("Rollback", s.removing);
    }
    (s.report)(Status {
        progress: s.progress.value(),
        text: s.text,
    });
    OK
}

/// Run `work` with our message handler instead of the installer's own window,
/// logging to `log`.
fn with_session(
    log: &Path,
    removing: bool,
    report: &mut dyn FnMut(Status),
    work: impl FnOnce() -> u32,
) -> Outcome {
    let mut session = Session {
        progress: Progress::new(),
        removing,
        text: None,
        error: None,
        report,
    };
    let context: *mut Session = &mut session;
    // SAFETY: the handler only runs during `work` and is removed before
    // `session` goes away. Log mode: everything but the verbose extras.
    let code = unsafe {
        let _ = MsiSetInternalUI(INSTALLUILEVEL_NONE, None);
        let _ = MsiEnableLogW(INSTALLLOGMODE(0x1FFF), &HSTRING::from(log), 0);
        let old = MsiSetExternalUIW(Some(on_message), FILTER, Some(context.cast()));
        let code = work();
        let _ = MsiSetExternalUIW(old, 0, None);
        code
    };
    Outcome {
        code,
        message: session.error,
    }
}

/// Choices for an installation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    pub folder: String,
    pub desktop_shortcut: bool,
    pub driver: bool,
}

impl Options {
    /// Properties for the MSI's command line.
    fn properties(&self, same_product: bool) -> String {
        let folder = self.folder.trim().trim_end_matches('\\').replace('"', "");
        let mut p = format!(
            "INSTALLFOLDER=\"{folder}\\\" HW_DRIVER={} HW_DESKTOP={} REBOOT=ReallySuppress",
            self.driver as u8,
            if self.desktop_shortcut { "1" } else { "\"\"" },
        );
        if same_product {
            p.push_str(" REINSTALL=ALL REINSTALLMODE=amus");
        }
        p
    }
}

/// Install, update or repair with the package `msi`.
pub fn install(
    msi: &Path,
    options: &Options,
    log: &Path,
    report: &mut dyn FnMut(Status),
) -> Outcome {
    let same = installed().is_some_and(|i| product_code_of(msi) == Some(i.product_code));
    let properties = HSTRING::from(options.properties(same));
    with_session(log, false, report, || {
        // SAFETY: valid strings.
        unsafe { MsiInstallProductW(&HSTRING::from(msi), &properties) }
    })
}

/// Remove the installed Hushwave.
pub fn remove(product: &Installed, log: &Path, report: &mut dyn FnMut(Status)) -> Outcome {
    let code = HSTRING::from(&product.product_code);
    with_session(log, true, report, || {
        // SAFETY: valid strings.
        unsafe {
            MsiConfigureProductExW(
                &code,
                INSTALLLEVEL_DEFAULT,
                INSTALLSTATE_ABSENT,
                w!("REBOOT=ReallySuppress"),
            )
        }
    })
}

/// What went wrong, in words for the user.
pub fn explain(outcome: &Outcome) -> String {
    match outcome.code {
        ERROR_USER_EXIT => t("It was cancelled.", "لغو شد.").into(),
        ERROR_ALREADY_RUNNING => t(
            "Another installation is running. Wait until it has finished, then try again.",
            "نصب دیگری در حال انجام است. صبر کنید تمام شود و دوباره امتحان کنید.",
        )
        .into(),
        ERROR_NEWER_INSTALLED => t(
            "A newer version of Hushwave is already installed.",
            "نسخه جدیدتری از هاش‌ویو نصب است.",
        )
        .into(),
        code => match &outcome.message {
            Some(m) => format!("{m} ({} {code})", t("code", "کد")),
            None if persian() => format!("خطای {code} از Windows Installer."),
            None => format!("Windows Installer reported error {code}."),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn properties_are_quoted() {
        let o = Options {
            folder: r"C:\Program Files\Hushwave\".into(),
            desktop_shortcut: true,
            driver: false,
        };
        let p = o.properties(false);
        assert!(p.starts_with(r#"INSTALLFOLDER="C:\Program Files\Hushwave\" HW_DRIVER=0"#));
        assert!(p.contains("HW_DESKTOP=1") && !p.contains("REINSTALL"));
        let quiet = Options {
            folder: "C:\\x\" EVIL=1 \"".into(),
            desktop_shortcut: false,
            driver: true,
        };
        let p = quiet.properties(true);
        assert_eq!(p.matches('"').count(), 4, "{p}");
        assert!(p.contains("HW_DESKTOP=\"\"") && p.contains("REINSTALL=ALL"));
    }

    #[test]
    fn outcomes() {
        let o = |code| Outcome {
            code,
            message: None,
        };
        assert!(o(0).ok() && o(3010).ok() && !o(1603).ok());
        assert!(explain(&o(1618)).contains("Another installation"));
        assert!(explain(&o(1603)).contains("1603"));
    }
}
