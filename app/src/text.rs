//! Language of the user interface: English or Persian. Shared by the app and
//! the installer.
//!
//! Both texts stand next to each other where they are used: here through
//! [`t`], in the .slint files through `S.t`. Persian is laid out from right to
//! left (`S.fa` in `ui/controls.slint`).

use std::sync::atomic::{AtomicBool, Ordering};

static PERSIAN: AtomicBool = AtomicBool::new(false);

/// The choice in the settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    /// As Windows.
    Auto,
    English,
    Persian,
}

impl Language {
    pub fn parse(s: &str) -> Language {
        match s {
            "en" => Language::English,
            "fa" => Language::Persian,
            _ => Language::Auto,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Language::Auto => "auto",
            Language::English => "en",
            Language::Persian => "fa",
        }
    }

    pub fn is_persian(self) -> bool {
        match self {
            Language::Auto => windows_is_persian(),
            Language::English => false,
            Language::Persian => true,
        }
    }
}

/// Primary language ID of Persian.
const LANG_PERSIAN: u16 = 0x29;

fn windows_is_persian() -> bool {
    #[cfg(windows)]
    {
        // SAFETY: returns the language ID of the user interface.
        let id = unsafe { windows::Win32::Globalization::GetUserDefaultUILanguage() };
        id & 0x3FF == LANG_PERSIAN
    }
    #[cfg(not(windows))]
    {
        let _ = LANG_PERSIAN;
        false
    }
}

/// Switch the language of [`t`] and [`digits`].
pub fn set_persian(on: bool) {
    PERSIAN.store(on, Ordering::Relaxed);
}

pub fn persian() -> bool {
    PERSIAN.load(Ordering::Relaxed)
}

/// The text in the current language.
pub fn t<'a>(english: &'a str, persian_text: &'a str) -> &'a str {
    if persian() {
        persian_text
    } else {
        english
    }
}

/// Numbers with the digits of the current language.
pub fn digits(number: &str) -> String {
    if !persian() {
        return number.to_string();
    }
    to_persian_digits(number)
}

fn to_persian_digits(number: &str) -> String {
    number
        .chars()
        .map(|c| match c {
            '0'..='9' => char::from_u32(0x06F0 + (c as u32 - '0' as u32)).unwrap_or(c),
            '.' => '\u{066B}',
            c => c,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digits_of_both_languages() {
        assert_eq!(to_persian_digits("12.3 %"), "۱۲٫۳ %");
        assert_eq!(digits("27"), "27");
    }

    #[test]
    fn language_names_round_trip() {
        for l in [Language::Auto, Language::English, Language::Persian] {
            assert_eq!(Language::parse(l.name()), l);
        }
        assert!(Language::Persian.is_persian() && !Language::English.is_persian());
    }
}
