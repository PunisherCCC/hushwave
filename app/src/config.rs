//! User settings, stored in `%APPDATA%\Hushwave\config.toml` (portable copy:
//! `data\config.toml` next to the app, see `paths.rs`).
//!
//! Every field has a default, so older or hand-edited files load fine. A
//! file that cannot be parsed is renamed to `config.toml.bad` and the
//! defaults are used. Saving writes a temporary file and renames it over
//! the old one, so a crash never leaves a half-written config.
//!
//! `HUSHWAVE_CONFIG` overrides the file path (development and tests).

use crate::apps::Rule;
use hushwave_engine::{Strength, Tone};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Environment variable that overrides the config file path.
pub const CONFIG_ENV: &str = "HUSHWAVE_CONFIG";
/// Default global hotkeys: noise cancellation, mute.
pub const DEFAULT_HOTKEY: &str = "Ctrl+Alt+H";
pub const DEFAULT_MUTE_KEY: &str = "Ctrl+Alt+K";

/// Cached result of the full / lite model benchmark.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelCache {
    /// "full", "lite" or "dsp".
    pub kind: String,
    /// CPU and model files the choice was made for; a different value
    /// re-runs the benchmark.
    pub fingerprint: String,
}

/// All persistent settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Capture endpoint ID; empty = the default microphone.
    pub input_device: String,
    /// Name of that device, shown while it is unplugged.
    pub input_device_name: String,
    /// Where the cleaned voice goes: a playback endpoint ID; empty = automatic
    /// (Hushwave Mic, or an installed virtual cable).
    pub output_device: String,
    /// Name of that device, shown while it is unplugged.
    pub output_device_name: String,
    /// Microphone card toggle: capture on / off.
    pub microphone: bool,
    /// Power button: noise cancellation on / off.
    pub noise_cancellation: bool,
    /// "light", "balanced" or "max".
    pub strength: String,
    pub echo_removal: bool,
    pub auto_volume: bool,
    /// Remove other people's voices.
    pub background_voices: bool,
    /// Voice tone: "natural", "warm" or "clear".
    pub tone: String,
    /// "auto" (as Windows), "en" or "fa".
    pub language: String,
    pub start_with_windows: bool,
    pub start_minimized: bool,
    /// Global hotkey that toggles noise cancellation, e.g. "Ctrl+Alt+H".
    pub hotkey: String,
    /// Global hotkey that mutes, or lets the user talk while held.
    pub mute_hotkey: String,
    /// Muted unless `mute_hotkey` is held.
    pub hold_to_talk: bool,
    /// Microphone sign at the top of the screen while muted.
    pub show_sign: bool,
    /// Restart capture when the microphone comes back after an unplug.
    pub auto_reconnect: bool,
    /// Show the statistics row.
    pub show_stats: bool,
    /// The first-start guide was finished or skipped.
    pub guide_done: bool,
    /// Log file detail: "error", "warn", "info" (default), "debug", "trace".
    /// `HUSHWAVE_LOG` overrides it.
    pub log_level: String,
    pub model: ModelCache,
    /// Noise reduction per app.
    pub rules: Vec<Rule>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            input_device: String::new(),
            input_device_name: String::new(),
            output_device: String::new(),
            output_device_name: String::new(),
            microphone: true,
            noise_cancellation: true,
            strength: Strength::Balanced.name().into(),
            echo_removal: true,
            auto_volume: true,
            background_voices: false,
            tone: Tone::Natural.name().into(),
            language: "auto".into(),
            start_with_windows: true,
            start_minimized: false,
            hotkey: DEFAULT_HOTKEY.into(),
            mute_hotkey: DEFAULT_MUTE_KEY.into(),
            hold_to_talk: false,
            show_sign: true,
            auto_reconnect: true,
            show_stats: true,
            guide_done: false,
            log_level: "info".into(),
            model: ModelCache::default(),
            rules: Vec::new(),
        }
    }
}

impl Config {
    pub fn strength(&self) -> Strength {
        Strength::parse(&self.strength).unwrap_or_default()
    }

    pub fn tone(&self) -> Tone {
        Tone::parse(&self.tone).unwrap_or_default()
    }

    pub fn set_strength(&mut self, s: Strength) {
        self.strength = s.name().into();
    }

    /// Selected input device, `None` for the default microphone.
    pub fn input_id(&self) -> Option<&str> {
        (!self.input_device.is_empty()).then_some(self.input_device.as_str())
    }

    /// Selected output device, `None` for automatic.
    pub fn output_id(&self) -> Option<&str> {
        (!self.output_device.is_empty()).then_some(self.output_device.as_str())
    }

    /// Settings of a first start. A portable copy does not register itself to
    /// start with Windows unless asked to.
    pub fn first_start(portable: bool) -> Config {
        Config {
            start_with_windows: !portable,
            ..Config::default()
        }
    }

    /// Parse TOML text; unknown keys are ignored, missing keys get defaults.
    pub fn from_toml(text: &str) -> Result<Config, String> {
        toml::from_str(text).map_err(|e| e.to_string())
    }

    pub fn to_toml(&self) -> String {
        // Serializing plain strings, bools and a nested table cannot fail.
        toml::to_string_pretty(self).unwrap_or_default()
    }
}

/// Location of the settings file.
pub fn default_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os(CONFIG_ENV) {
        return Some(PathBuf::from(p));
    }
    if let Some(data) = crate::paths::portable() {
        return Some(data.join("config.toml"));
    }
    std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("Hushwave").join("config.toml"))
}

/// Load `path`. Missing file: defaults. Broken file: moved aside, defaults.
pub fn load(path: &Path) -> Config {
    match std::fs::read_to_string(path) {
        Ok(text) => match Config::from_toml(&text) {
            Ok(c) => c,
            Err(e) => {
                log::warn!("{}: {e}; using default settings", path.display());
                let _ = std::fs::rename(path, path.with_extension("toml.bad"));
                Config::first_start(crate::paths::portable().is_some())
            }
        },
        Err(_) => Config::first_start(crate::paths::portable().is_some()),
    }
}

/// Write `cfg` to `path` atomically (temporary file + rename).
pub fn save(path: &Path, cfg: &Config) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, cfg.to_toml())?;
    std::fs::rename(&tmp, path)
}

/// Settings shared between the UI and the engine controller. Every update
/// is saved immediately.
pub struct ConfigStore {
    path: Option<PathBuf>,
    data: Mutex<Config>,
}

impl ConfigStore {
    pub fn open(path: Option<PathBuf>) -> Self {
        let data = path.as_deref().map(load).unwrap_or_default();
        Self {
            path,
            data: Mutex::new(data),
        }
    }

    /// A copy of the current settings.
    pub fn get(&self) -> Config {
        self.data.lock().map(|g| g.clone()).unwrap_or_default()
    }

    /// Change the settings and save them if anything changed.
    pub fn update(&self, f: impl FnOnce(&mut Config)) {
        let Ok(mut g) = self.data.lock() else { return };
        let before = g.clone();
        f(&mut g);
        if *g != before {
            if let Some(p) = &self.path {
                if let Err(e) = save(p, &g) {
                    log::warn!("cannot save {}: {e}", p.display());
                }
            }
        }
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_the_spec() {
        let c = Config::default();
        assert!(c.start_with_windows);
        assert!(c.auto_reconnect && c.echo_removal && c.auto_volume);
        assert_eq!(c.hotkey, "Ctrl+Alt+H");
        assert_eq!(c.strength(), Strength::Balanced);
        assert_eq!(c.input_id(), None);
    }

    #[test]
    fn portable_copies_do_not_start_with_windows() {
        assert!(!Config::first_start(true).start_with_windows);
        assert_eq!(Config::first_start(false), Config::default());
    }

    #[test]
    fn round_trip() {
        let mut c = Config {
            input_device: "{0.0.1.00000000}.{abc}".into(),
            output_device: "{0.0.0.00000000}.{cable}".into(),
            echo_removal: false,
            background_voices: true,
            model: ModelCache {
                kind: "lite".into(),
                fingerprint: "cpu|12".into(),
            },
            rules: vec![Rule {
                exe: "discord.exe".into(),
                name: "Discord".into(),
                strength: "max".into(),
            }],
            ..Config::default()
        };
        c.set_strength(Strength::Max);
        let back = Config::from_toml(&c.to_toml()).expect("parses");
        assert_eq!(back, c);
    }

    #[test]
    fn partial_and_unknown_keys() {
        let c = Config::from_toml("strength = \"light\"\nfuture_option = 3\n").expect("parses");
        assert_eq!(c.strength(), Strength::Light);
        assert!(c.microphone);
        let c = Config::from_toml("strength = \"loud\"").expect("parses");
        assert_eq!(c.strength(), Strength::Balanced);
    }

    #[test]
    fn broken_file_is_moved_aside() {
        let dir = std::env::temp_dir().join(format!("hushwave-cfg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let p = dir.join("config.toml");
        std::fs::write(&p, "microphone = [[[").expect("write");
        assert_eq!(load(&p), Config::default());
        assert!(dir.join("config.toml.bad").exists());

        let store = ConfigStore::open(Some(p.clone()));
        store.update(|c| c.start_minimized = true);
        assert!(load(&p).start_minimized);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
