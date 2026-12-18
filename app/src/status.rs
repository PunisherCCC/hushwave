//! Engine state as the UI shows it, and the input-device rules.

use crate::text::{persian, t};

/// How the engine is doing, for the footer and the tray.
#[derive(Clone, Debug, PartialEq)]
pub enum EngineState {
    /// The microphone toggle is off.
    MicOff,
    Starting,
    /// Audio is flowing into Hushwave Mic (`None`) or the named playback
    /// device.
    Running {
        output: Option<String>,
        /// The microphone other apps have to choose, if there is one.
        mic: Option<String>,
    },
    /// Running for the microphone test, the guide or listening only: there is
    /// nowhere else to send the sound.
    Preview,
    /// The selected microphone is unplugged; waiting for it.
    Disconnected {
        device: String,
    },
    /// No microphone at all.
    NoMicrophone,
    /// Neither Hushwave Mic nor a virtual cable is available.
    DriverMissing,
    /// The playback device chosen as output is unplugged.
    OutputMissing {
        device: String,
    },
    /// Anything else; retried automatically.
    Error(String),
}

/// A capture device the user can pick.
#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

/// A device name without what Windows adds: "Microphone (2- USB Mic)" is
/// "USB Mic".
pub fn short_name(name: &str) -> String {
    let Some((kind, rest)) = name.split_once(" (") else {
        return name.to_string();
    };
    let inner = rest.strip_suffix(')').unwrap_or(rest);
    // "2- " numbers a device that was plugged in at another port before.
    let inner = match inner.split_once("- ") {
        Some((n, r)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => r,
        _ => inner,
    };
    if inner.is_empty() || !kind.starts_with("Microphone") && !kind.starts_with("Head") {
        return name.to_string();
    }
    inner.to_string()
}

/// True for our own virtual microphone, which must never be the input.
pub fn is_hushwave_mic(name: &str) -> bool {
    name.to_ascii_lowercase().contains("hushwave")
}

pub use hushwave_engine::devices::is_cable;

/// A microphone that only carries our own output: never an input.
pub fn is_own_output(name: &str) -> bool {
    is_hushwave_mic(name) || is_cable(name)
}

/// The microphone to pick in other apps when we play into a cable: its other
/// end in the list of microphones, without the maker's name.
pub fn cable_microphone(microphones: &[String]) -> Option<String> {
    let name = microphones.iter().find(|m| is_cable(m))?;
    Some(name.split(" (").next().unwrap_or(name).to_string())
}

/// Where to send the cleaned voice.
#[derive(Clone, Debug, PartialEq)]
pub enum Output {
    HushwaveMic,
    Device(Device),
    /// The chosen device is gone.
    Missing,
}

/// The chosen playback device, or for "automatic" Hushwave Mic if its driver
/// runs and otherwise a virtual cable.
pub fn pick_output(devices: &[Device], wanted: Option<&str>, driver: bool) -> Output {
    match wanted {
        Some(id) => match devices.iter().find(|d| d.id == id) {
            Some(d) => Output::Device(d.clone()),
            None => Output::Missing,
        },
        None if driver => Output::HushwaveMic,
        None => match devices.iter().find(|d| is_cable(&d.name)) {
            Some(d) => Output::Device(d.clone()),
            None => Output::HushwaveMic,
        },
    }
}

/// Which device to capture from: the chosen one if present, otherwise (for
/// "default") the Windows default unless that is Hushwave Mic itself, then
/// the first other microphone.
pub fn pick_device<'a>(devices: &'a [Device], wanted: Option<&str>) -> Option<&'a Device> {
    let real = || devices.iter().filter(|d| !is_own_output(&d.name));
    match wanted {
        Some(id) => real().find(|d| d.id == id),
        None => real().find(|d| d.is_default).or_else(|| real().next()),
    }
}

/// Colour of the footer's status dot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    /// Teal: working.
    Ok,
    /// Gray: deliberately off / starting.
    Idle,
    /// Amber: waiting for something the user can fix.
    Warning,
    /// Red: an error.
    Error,
}

/// Footer text and dot colour.
pub fn footer(
    state: &EngineState,
    noise_cancellation: bool,
    mic_in_use: bool,
    muted: bool,
) -> (String, Level) {
    match state {
        EngineState::Running { .. } | EngineState::Preview if muted => (
            t(
                "Muted: other apps hear silence.",
                "بی‌صدا: برنامه‌های دیگر چیزی نمی‌شنوند.",
            )
            .into(),
            Level::Warning,
        ),
        EngineState::Running {
            output: Some(o),
            mic: None,
        } => {
            let o = short_name(o);
            (
                if persian() {
                    format!("پخش روی {o}، نه در برنامه‌های دیگر.")
                } else {
                    format!("Playing on {o}, not into other apps.")
                },
                Level::Idle,
            )
        }
        EngineState::Running { mic, output } => {
            let mic = mic.as_deref().unwrap_or("Hushwave Mic");
            let fa = persian();
            if !noise_cancellation {
                let text = if fa {
                    format!("حذف نویز خاموش است. «{mic}» صدای شما را بدون تغییر می‌فرستد.")
                } else {
                    format!(
                        "Noise cancellation is off. \"{mic}\" passes your voice through unchanged."
                    )
                };
                (text, Level::Idle)
            } else if mic_in_use {
                let text = if fa {
                    format!("«{mic}» فعال است و نویز را حذف می‌کند.")
                } else {
                    format!("\"{mic}\" is active and removing noise.")
                };
                (text, Level::Ok)
            } else if output.is_none() {
                let text = if fa {
                    format!("«{mic}» در زوم، دیسکورد و تیمز آماده است.")
                } else {
                    format!("\"{mic}\" is ready in Zoom, Discord, and Teams.")
                };
                (text, Level::Ok)
            } else {
                let text = if fa {
                    format!("آماده. در زوم یا دیسکورد «{mic}» را انتخاب کنید.")
                } else {
                    format!("Ready. Choose \"{mic}\" in Zoom or Discord.")
                };
                (text, Level::Ok)
            }
        }
        EngineState::Starting => (t("Starting…", "در حال شروع…").into(), Level::Idle),
        EngineState::MicOff => (
            t(
                "Microphone is off. Other apps hear silence.",
                "میکروفون خاموش است. برنامه‌های دیگر چیزی نمی‌شنوند.",
            )
            .into(),
            Level::Idle,
        ),
        EngineState::Disconnected { device } => (
            if persian() {
                format!("{device} قطع شد. دوباره وصلش کنید یا یکی دیگر انتخاب کنید.")
            } else {
                format!("{device} disconnected. Reconnect it or pick another.")
            },
            Level::Warning,
        ),
        EngineState::NoMicrophone => (
            t(
                "No microphone found. Plug one in.",
                "میکروفونی پیدا نشد. یکی وصل کنید.",
            )
            .into(),
            Level::Warning,
        ),
        EngineState::DriverMissing | EngineState::Preview => (
            t(
                "Other apps can't hear you yet: see Settings, Sound.",
                "برنامه‌های دیگر هنوز صدای شما را نمی‌شنوند: تنظیمات، بخش صدا.",
            )
            .into(),
            Level::Warning,
        ),
        EngineState::OutputMissing { device } => (
            if persian() {
                format!("{device} وصل نیست. در تنظیمات خروجی دیگری انتخاب کنید.")
            } else {
                format!("{device} is not connected. Pick another output in Settings.")
            },
            Level::Warning,
        ),
        EngineState::Error(e) => (
            if persian() {
                format!("خطای صدا: {e} تلاش دوباره…")
            } else {
                format!("Audio error: {e} Retrying…")
            },
            Level::Error,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(id: &str, name: &str, default: bool) -> Device {
        Device {
            id: id.into(),
            name: name.into(),
            is_default: default,
        }
    }

    #[test]
    fn default_never_resolves_to_hushwave_mic() {
        let list = [
            dev("a", "Hushwave Mic (Hushwave Virtual Audio)", true),
            dev("b", "Microphone (USB Audio)", false),
        ];
        assert_eq!(pick_device(&list, None).map(|d| d.id.as_str()), Some("b"));
        assert_eq!(pick_device(&list, Some("a")), None);
        assert_eq!(pick_device(&list[..1], None), None);
    }

    #[test]
    fn picks_requested_or_default() {
        let list = [dev("a", "Headset", false), dev("b", "Webcam", true)];
        assert_eq!(pick_device(&list, None).map(|d| d.id.as_str()), Some("b"));
        assert_eq!(
            pick_device(&list, Some("a")).map(|d| d.id.as_str()),
            Some("a")
        );
        assert_eq!(pick_device(&list, Some("gone")), None);
    }

    #[test]
    fn footer_messages() {
        let ready = EngineState::Running {
            output: None,
            mic: None,
        };
        let (t, l) = footer(&ready, true, false, false);
        assert_eq!(t, "\"Hushwave Mic\" is ready in Zoom, Discord, and Teams.");
        assert_eq!(l, Level::Ok);
        assert_eq!(footer(&ready, false, true, false).1, Level::Idle);
        assert!(footer(&ready, true, true, true).0.starts_with("Muted"));
        let gone = EngineState::Disconnected {
            device: "USB mic".into(),
        };
        let (t, l) = footer(&gone, true, false, false);
        assert_eq!(t, "USB mic disconnected. Reconnect it or pick another.");
        assert_eq!(l, Level::Warning);
        for state in [EngineState::DriverMissing, EngineState::Preview] {
            assert_eq!(footer(&state, true, false, false).1, Level::Warning);
        }
    }

    #[test]
    fn output_prefers_the_driver_then_a_cable() {
        let list = [
            dev("s", "Speakers (Realtek)", true),
            dev("c", "CABLE Input (VB-Audio Virtual Cable)", false),
        ];
        assert_eq!(pick_output(&list, None, true), Output::HushwaveMic);
        assert_eq!(
            pick_output(&list, None, false),
            Output::Device(list[1].clone())
        );
        assert_eq!(pick_output(&list[..1], None, false), Output::HushwaveMic);
        assert_eq!(
            pick_output(&list, Some("s"), true),
            Output::Device(list[0].clone())
        );
        assert_eq!(pick_output(&list, Some("gone"), true), Output::Missing);
    }

    #[test]
    fn a_cable_is_never_the_microphone() {
        let list = [
            dev("c", "CABLE Output (VB-Audio Virtual Cable)", true),
            dev("b", "Microphone (USB Audio)", false),
        ];
        assert_eq!(pick_device(&list, None).map(|d| d.id.as_str()), Some("b"));
        assert!(!is_cable("Microphone (USB Audio)"));
        assert!(!is_cable(
            "NVIDIA Virtual Audio Device (Wave Extensible) (WDM)"
        ));
    }

    #[test]
    fn short_names() {
        for (full, short) in [
            (
                "Microphone (2- DGM20 USB Microphone)",
                "DGM20 USB Microphone",
            ),
            ("Headphones (H510-PRO Wireless)", "H510-PRO Wireless"),
            (
                "CABLE Output (VB-Audio Virtual Cable)",
                "CABLE Output (VB-Audio Virtual Cable)",
            ),
            ("Webcam", "Webcam"),
            ("Microphone ()", "Microphone ()"),
        ] {
            assert_eq!(short_name(full), short);
        }
    }

    #[test]
    fn footer_names_the_microphone_of_a_cable() {
        let names = |n: &str| vec!["Microphone (USB)".to_string(), n.to_string()];
        let mic = cable_microphone(&names("CABLE Output (VB-Audio Virtual Cable)"));
        assert_eq!(mic.as_deref(), Some("CABLE Output"));
        // After it was renamed.
        let mic = cable_microphone(&names("Hushwave Mic (VB-Audio Virtual Cable)"));
        assert_eq!(mic.as_deref(), Some("Hushwave Mic"));
        assert_eq!(cable_microphone(&names("Webcam")), None);
        let on_cable = EngineState::Running {
            output: Some("CABLE Input (VB-Audio Virtual Cable)".into()),
            mic,
        };
        let (t, l) = footer(&on_cable, true, false, false);
        assert!(t.contains("\"Hushwave Mic\""), "{t}");
        assert_eq!(l, Level::Ok);
        let speakers = EngineState::Running {
            output: Some("Speakers (Realtek)".into()),
            mic: None,
        };
        assert_eq!(footer(&speakers, true, false, false).1, Level::Idle);
    }
}
