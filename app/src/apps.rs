//! Settings per app: while a chosen program is in front, its own noise
//! reduction applies; otherwise the normal one.

use hushwave_engine::Strength;
use serde::{Deserialize, Serialize};

/// "While `exe` is in front, use `strength`."
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    /// File name of the program, e.g. "discord.exe".
    pub exe: String,
    /// Name shown to the user.
    pub name: String,
    /// "light", "balanced" or "max".
    pub strength: String,
}

impl Rule {
    pub fn new(app: &App, strength: Strength) -> Self {
        Self {
            exe: app.exe.clone(),
            name: app.name.clone(),
            strength: strength.name().into(),
        }
    }

    pub fn strength(&self) -> Strength {
        Strength::parse(&self.strength).unwrap_or_default()
    }
}

/// A running program with a window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct App {
    pub exe: String,
    pub name: String,
}

/// The rule for the program `exe`.
pub fn rule_for<'a>(rules: &'a [Rule], exe: &str) -> Option<&'a Rule> {
    rules.iter().find(|r| r.exe.eq_ignore_ascii_case(exe))
}

/// "discord.exe" as "Discord".
pub fn display_name(exe: &str) -> String {
    let stem = exe
        .strip_suffix(".exe")
        .or_else(|| exe.strip_suffix(".EXE"))
        .unwrap_or(exe);
    let mut chars = stem.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().chain(chars).collect(),
        None => exe.to_string(),
    }
}

/// Windows' own programs and ourselves: nothing to set up for these.
fn is_system(exe: &str) -> bool {
    const SKIP: [&str; 8] = [
        "hushwave.exe",
        "explorer.exe",
        "applicationframehost.exe",
        "textinputhost.exe",
        "systemsettings.exe",
        "shellexperiencehost.exe",
        "searchhost.exe",
        "startmenuexperiencehost.exe",
    ];
    SKIP.iter().any(|s| s.eq_ignore_ascii_case(exe))
}

#[cfg(windows)]
pub use win::{in_front, running};

#[cfg(windows)]
mod win {
    use super::{display_name, is_system, App};
    use windows::core::{w, HSTRING, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, BOOL, HWND, LPARAM, TRUE};
    use windows::Win32::Storage::FileSystem::{
        GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
    };
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetForegroundWindow, GetWindowTextLengthW, GetWindowThreadProcessId,
        IsWindowVisible,
    };

    /// Path of the program a window belongs to.
    fn path_of(window: HWND) -> Option<String> {
        let mut pid = 0u32;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        // SAFETY: the handle is closed here; `len` is the size of `buf`.
        unsafe {
            GetWindowThreadProcessId(window, Some(&mut pid));
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let r = QueryFullProcessImageNameW(
                process,
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &mut len,
            );
            let _ = CloseHandle(process);
            r.ok()?;
        }
        Some(String::from_utf16_lossy(
            &buf[..(len as usize).min(buf.len())],
        ))
    }

    fn file_name(path: &str) -> String {
        path.rsplit('\\').next().unwrap_or(path).to_string()
    }

    /// The name the maker gave the program ("TeamSpeak 3 Client" for
    /// ts3client_win64.exe), from its version information.
    fn description(path: &str) -> Option<String> {
        let path = HSTRING::from(path);
        // SAFETY: `info` has the size Windows asked for and outlives the
        // pointers into it; their lengths are checked before use.
        unsafe {
            let size = GetFileVersionInfoSizeW(&path, None);
            if size == 0 {
                return None;
            }
            let mut info = vec![0u8; size as usize];
            GetFileVersionInfoW(&path, 0, size, info.as_mut_ptr().cast()).ok()?;
            let mut at = std::ptr::null_mut();
            let mut len = 0u32;
            let table = w!("\\VarFileInfo\\Translation");
            let found = VerQueryValueW(info.as_ptr().cast(), table, &mut at, &mut len);
            if !found.as_bool() || at.is_null() || len < 4 {
                return None;
            }
            let language = at.cast::<[u16; 2]>().read_unaligned();
            let key = HSTRING::from(format!(
                "\\StringFileInfo\\{:04x}{:04x}\\FileDescription",
                language[0], language[1]
            ));
            let found = VerQueryValueW(info.as_ptr().cast(), &key, &mut at, &mut len);
            if !found.as_bool() || at.is_null() || len == 0 {
                return None;
            }
            let text = std::slice::from_raw_parts(at.cast::<u16>(), len as usize);
            let text = String::from_utf16_lossy(text);
            let text = text.split('\0').next().unwrap_or_default().trim();
            (!text.is_empty() && text.chars().count() <= 40).then(|| text.to_string())
        }
    }

    /// The program in front, unless it is Hushwave itself.
    pub fn in_front() -> Option<String> {
        // SAFETY: returns a window handle or null.
        let window = unsafe { GetForegroundWindow() };
        if window.0.is_null() {
            return None;
        }
        path_of(window)
            .map(|p| file_name(&p))
            .filter(|e| !e.eq_ignore_ascii_case("hushwave.exe"))
    }

    unsafe extern "system" fn collect(window: HWND, list: LPARAM) -> BOOL {
        // SAFETY: `list` is the vector `running` passes to EnumWindows, which
        // calls back on the same thread before it returns.
        let list = unsafe { &mut *(list.0 as *mut Vec<App>) };
        // SAFETY: queries on a window handle.
        let shown =
            unsafe { IsWindowVisible(window).as_bool() && GetWindowTextLengthW(window) > 0 };
        if shown {
            if let Some(path) = path_of(window) {
                let exe = file_name(&path);
                let known = list.iter().any(|a| a.exe.eq_ignore_ascii_case(&exe));
                if !known && !is_system(&exe) {
                    let name = description(&path).unwrap_or_else(|| display_name(&exe));
                    list.push(App { exe, name });
                }
            }
        }
        TRUE
    }

    /// Programs that have a window now, by name.
    pub fn running() -> Vec<App> {
        let mut list: Vec<App> = Vec::new();
        // SAFETY: `list` outlives the call, see `collect`.
        let _ = unsafe { EnumWindows(Some(collect), LPARAM(&mut list as *mut _ as isize)) };
        list.sort_by_key(|a| a.name.to_lowercase());
        list
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_match_the_file_name() {
        let app = App {
            exe: "Discord.exe".into(),
            name: "Discord".into(),
        };
        let rules = [Rule::new(&app, Strength::Max)];
        let r = rule_for(&rules, "discord.EXE").expect("found");
        assert_eq!(r.strength(), Strength::Max);
        assert!(rule_for(&rules, "zoom.exe").is_none());
    }

    #[test]
    fn names_for_people() {
        assert_eq!(display_name("discord.exe"), "Discord");
        assert_eq!(display_name("Zoom.exe"), "Zoom");
        assert_eq!(display_name(""), "");
        assert!(is_system("Explorer.EXE") && !is_system("cs2.exe"));
    }
}
