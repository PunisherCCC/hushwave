//! Global hotkeys: parsing ("Ctrl+Alt+H") and, on Windows, registration.
//!
//! Registration runs on a small dedicated thread with its own message
//! queue (`RegisterHotKey` with no window posts `WM_HOTKEY` to the thread
//! that registered it). For push-to-talk the thread also notices when the key
//! is let go: it looks at the key every few milliseconds, but only while it
//! is held. The same thread also waits on two named events: the
//! one a second launch of the app signals to bring the window forward, and
//! the one `hushwave.exe --quit` (used by the installer) signals.

use crate::text::{persian, t};

/// Modifier bits (same values as Win32 `MOD_*`).
pub const MOD_ALT: u32 = 0x0001;
pub const MOD_CONTROL: u32 = 0x0002;
pub const MOD_SHIFT: u32 = 0x0004;
pub const MOD_WIN: u32 = 0x0008;

/// A parsed hotkey: Win32 modifier bits and virtual-key code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hotkey {
    pub modifiers: u32,
    pub vk: u32,
}

/// What a hotkey does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    /// Noise cancellation on / off.
    Toggle,
    /// Mute, or talk while held.
    Mute,
}

impl Key {
    pub const ALL: [Key; 2] = [Key::Toggle, Key::Mute];
}

fn key_code(name: &str) -> Option<u32> {
    let upper = name.to_ascii_uppercase();
    let b = upper.as_bytes();
    if b.len() == 1 && (b[0].is_ascii_uppercase() || b[0].is_ascii_digit()) {
        return Some(b[0] as u32); // 'A'..'Z' and '0'..'9' are their own VK codes
    }
    if let Some(n) = upper.strip_prefix('F').and_then(|n| n.parse::<u32>().ok()) {
        if (1..=24).contains(&n) {
            return Some(0x70 + n - 1); // VK_F1..VK_F24
        }
    }
    Some(match upper.as_str() {
        "SPACE" => 0x20,
        "PAGEUP" | "PGUP" => 0x21,
        "PAGEDOWN" | "PGDN" => 0x22,
        "END" => 0x23,
        "HOME" => 0x24,
        "LEFT" => 0x25,
        "UP" => 0x26,
        "RIGHT" => 0x27,
        "DOWN" => 0x28,
        "INSERT" | "INS" => 0x2D,
        "DELETE" | "DEL" => 0x2E,
        "PAUSE" => 0x13,
        _ => return None,
    })
}

fn how_to_write() -> String {
    t("Write it like Ctrl+Alt+H.", "آن را مثل Ctrl+Alt+H بنویسید.").into()
}

fn unknown(key: &str) -> String {
    if persian() {
        format!("کلید «{key}» شناخته نشد.")
    } else {
        format!("\"{key}\" is not a known key.")
    }
}

impl Hotkey {
    /// Parse "Ctrl+Alt+H", "ctrl + shift + f9", "Win+Alt+Space", ...
    /// Letters, digits and navigation keys need Ctrl, Alt or Win so that a
    /// plain keystroke is never stolen from other apps; F1-F24 and Pause may
    /// stand alone.
    pub fn parse(text: &str) -> Result<Hotkey, String> {
        let parts: Vec<&str> = text.split('+').map(str::trim).collect();
        if parts.iter().any(|p| p.is_empty()) {
            return Err(how_to_write());
        }
        let (key, mods) = parts.split_last().ok_or_else(how_to_write)?;
        let mut modifiers = 0;
        for m in mods {
            let bit = match m.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => MOD_CONTROL,
                "alt" => MOD_ALT,
                "shift" => MOD_SHIFT,
                "win" | "windows" | "super" => MOD_WIN,
                other => return Err(unknown(other)),
            };
            if modifiers & bit != 0 {
                return Err(how_to_write());
            }
            modifiers |= bit;
        }
        let vk = key_code(key).ok_or_else(|| unknown(key))?;
        let standalone = (0x70..=0x87).contains(&vk) || vk == 0x13;
        if !standalone && modifiers & (MOD_CONTROL | MOD_ALT | MOD_WIN) == 0 {
            return Err(t(
                "Add Ctrl, Alt or Win.",
                "Ctrl، Alt یا Win را هم اضافه کنید.",
            )
            .into());
        }
        Ok(Hotkey { modifiers, vk })
    }

    /// Canonical text, e.g. "Ctrl+Alt+H".
    pub fn display(&self) -> String {
        let mut s = String::new();
        for (bit, name) in [
            (MOD_CONTROL, "Ctrl"),
            (MOD_ALT, "Alt"),
            (MOD_SHIFT, "Shift"),
            (MOD_WIN, "Win"),
        ] {
            if self.modifiers & bit != 0 {
                s.push_str(name);
                s.push('+');
            }
        }
        let key = match self.vk {
            0x30..=0x39 | 0x41..=0x5A => char::from(self.vk as u8).to_string(),
            0x70..=0x87 => format!("F{}", self.vk - 0x70 + 1),
            0x20 => "Space".into(),
            0x21 => "PageUp".into(),
            0x22 => "PageDown".into(),
            0x23 => "End".into(),
            0x24 => "Home".into(),
            0x25 => "Left".into(),
            0x26 => "Up".into(),
            0x27 => "Right".into(),
            0x28 => "Down".into(),
            0x2D => "Insert".into(),
            0x2E => "Delete".into(),
            0x13 => "Pause".into(),
            v => format!("VK{v:#x}"),
        };
        s.push_str(&key);
        s
    }
}

#[cfg(windows)]
pub use service::{HotkeyService, Signals};

#[cfg(windows)]
mod service {
    use super::{Hotkey, Key};
    use crate::text::persian;
    use std::sync::mpsc::{channel, Sender};
    use std::time::Duration;
    use windows::Win32::Foundation::{CloseHandle, HANDLE, LPARAM, WAIT_OBJECT_0, WPARAM};
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_NOREPEAT,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        MsgWaitForMultipleObjects, PeekMessageW, PostThreadMessageW, MSG, PM_NOREMOVE, PM_REMOVE,
        QS_ALLINPUT, WM_APP, WM_HOTKEY, WM_QUIT,
    };

    /// Hotkey `Key::ALL[i]` has the ID `FIRST_ID + i`.
    const FIRST_ID: i32 = 1;
    /// Thread message: change the hotkey `Key::ALL[i]` (message + i; wparam =
    /// modifiers, lparam = vk).
    const WM_SET_HOTKEY: u32 = WM_APP + 1;
    /// How often a held key is looked at.
    const HELD_POLL_MS: u32 = 15;

    /// Owns the hotkey thread. Dropping it unregisters the hotkeys.
    pub struct HotkeyService {
        thread_id: u32,
        results: std::sync::mpsc::Receiver<Result<(), String>>,
        join: Option<std::thread::JoinHandle<()>>,
    }

    /// Named events the thread waits on besides its message queue.
    pub struct Signals {
        /// "Show the window" (second launch).
        pub show: HANDLE,
        /// "Quit" (installer).
        pub quit: HANDLE,
    }

    struct SendHandle(HANDLE);
    // SAFETY: an event handle may be waited on from any thread.
    unsafe impl Send for SendHandle {}

    fn register(id: i32, hk: Hotkey) -> Result<(), String> {
        // SAFETY: registers for the calling thread's queue (no window).
        unsafe {
            RegisterHotKey(
                None,
                id,
                HOT_KEY_MODIFIERS(hk.modifiers) | MOD_NOREPEAT,
                hk.vk,
            )
        }
        .map_err(|_| {
            let key = hk.display();
            if persian() {
                format!("برنامه دیگری از {key} استفاده می‌کند. کلید دیگری انتخاب کنید.")
            } else {
                format!("Another app already uses {key}. Choose another key.")
            }
        })
    }

    impl HotkeyService {
        /// Start the thread without hotkeys. `on_key` runs when a hotkey is
        /// pressed (`true`) and, for [`Key::Mute`], let go (`false`);
        /// `on_show` / `on_quit` when those events are signalled (all on the
        /// hotkey thread). The thread owns and closes the event handles.
        pub fn start(
            signals: Signals,
            on_key: impl Fn(Key, bool) + Send + 'static,
            on_show: impl Fn() + Send + 'static,
            on_quit: impl Fn() + Send + 'static,
        ) -> Result<Self, String> {
            let (res_tx, res_rx) = channel::<Result<(), String>>();
            let (id_tx, id_rx) = channel::<u32>();
            let events = [SendHandle(signals.show), SendHandle(signals.quit)];
            let join = std::thread::Builder::new()
                .name("hushwave-hotkey".into())
                .spawn(move || run(events, res_tx, id_tx, &on_key, &on_show, &on_quit))
                .map_err(|e| format!("cannot start the hotkey thread: {e}"))?;
            let thread_id = id_rx
                .recv_timeout(Duration::from_secs(5))
                .map_err(|_| "hotkey thread did not start".to_string())?;
            Ok(Self {
                thread_id,
                results: res_rx,
                join: Some(join),
            })
        }

        /// Replace a hotkey (`None` removes it). Waits for the result.
        pub fn set(&self, key: Key, hk: Option<Hotkey>) -> Result<(), String> {
            let (m, vk) = hk.map(|h| (h.modifiers, h.vk)).unwrap_or((0, 0));
            // SAFETY: posting to our own thread's queue.
            unsafe {
                PostThreadMessageW(
                    self.thread_id,
                    WM_SET_HOTKEY + key as u32,
                    WPARAM(m as usize),
                    LPARAM(vk as isize),
                )
            }
            .map_err(|e| format!("hotkey thread unreachable: {e}"))?;
            self.results
                .recv_timeout(Duration::from_secs(5))
                .unwrap_or_else(|_| Err("hotkey thread did not answer".into()))
        }
    }

    impl Drop for HotkeyService {
        fn drop(&mut self) {
            // SAFETY: posting to our own thread's queue.
            let _ = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
            if let Some(j) = self.join.take() {
                let _ = j.join();
            }
        }
    }

    fn run(
        events: [SendHandle; 2],
        results: Sender<Result<(), String>>,
        id: Sender<u32>,
        on_key: &dyn Fn(Key, bool),
        on_show: &dyn Fn(),
        on_quit: &dyn Fn(),
    ) {
        let mut msg = MSG::default();
        // SAFETY: plain Win32 message-queue calls on this thread's own queue.
        unsafe {
            // Create the message queue before anyone posts to it.
            let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
            let _ = id.send(GetCurrentThreadId());
        }
        let mut keys: [Option<Hotkey>; Key::ALL.len()] = [None; Key::ALL.len()];
        let mut held = false;
        let handles = [events[0].0, events[1].0];
        loop {
            let wait = if held { HELD_POLL_MS } else { u32::MAX };
            // SAFETY: waits on our event handles and this thread's queue.
            let r = unsafe { MsgWaitForMultipleObjects(Some(&handles), false, wait, QS_ALLINPUT) };
            if held {
                // SAFETY: reads the state of a key.
                let down = keys[Key::Mute as usize]
                    .is_some_and(|k| unsafe { GetAsyncKeyState(k.vk as i32) } < 0);
                if !down {
                    held = false;
                    on_key(Key::Mute, false);
                }
            }
            if r == WAIT_OBJECT_0 {
                on_show();
                continue;
            }
            if r.0 == WAIT_OBJECT_0.0 + 1 {
                on_quit();
                continue;
            }
            // SAFETY: draining this thread's queue.
            while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                if msg.message == WM_QUIT {
                    for (i, k) in keys.iter().enumerate() {
                        if k.is_some() {
                            // SAFETY: unregisters this thread's hotkey.
                            let _ = unsafe { UnregisterHotKey(None, FIRST_ID + i as i32) };
                        }
                    }
                    for e in &events {
                        // SAFETY: we own the event handles passed to `start`.
                        let _ = unsafe { CloseHandle(e.0) };
                    }
                    return;
                }
                for (i, key) in Key::ALL.into_iter().enumerate() {
                    let id = FIRST_ID + i as i32;
                    if msg.message == WM_HOTKEY && msg.wParam.0 == id as usize {
                        held |= key == Key::Mute;
                        on_key(key, true);
                    }
                    if msg.message == WM_SET_HOTKEY + i as u32 {
                        if keys[i].take().is_some() {
                            // SAFETY: unregisters this thread's hotkey.
                            let _ = unsafe { UnregisterHotKey(None, id) };
                        }
                        let (modifiers, vk) = (msg.wParam.0 as u32, msg.lParam.0 as u32);
                        let r = if vk == 0 {
                            Ok(())
                        } else {
                            let hk = Hotkey { modifiers, vk };
                            register(id, hk).map(|_| keys[i] = Some(hk))
                        };
                        let _ = results.send(r);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_default() {
        let h = Hotkey::parse("Ctrl+Alt+H").expect("parses");
        assert_eq!(
            h,
            Hotkey {
                modifiers: MOD_CONTROL | MOD_ALT,
                vk: 'H' as u32
            }
        );
        assert_eq!(h.display(), "Ctrl+Alt+H");
    }

    #[test]
    fn is_lenient_about_case_and_spaces() {
        let h = Hotkey::parse(" shift + ctrl + f9 ").expect("parses");
        assert_eq!(h.display(), "Ctrl+Shift+F9");
        assert_eq!(
            Hotkey::parse("win+alt+space").expect("parses").display(),
            "Alt+Win+Space"
        );
    }

    #[test]
    fn function_keys_may_stand_alone() {
        assert_eq!(Hotkey::parse("F8").expect("parses").vk, 0x77);
    }

    #[test]
    fn rejects_bad_input() {
        for bad in [
            "",
            "H",
            "Shift+H",
            "Ctrl+",
            "Ctrl+Ctrl+H",
            "Hyper+H",
            "Ctrl+Banana",
            "F25",
        ] {
            assert!(Hotkey::parse(bad).is_err(), "{bad:?} should be rejected");
        }
    }
}
