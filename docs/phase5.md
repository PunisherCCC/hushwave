# Phase 5: desktop app (Slint UI, tray, settings, hotkey, auto-reconnect)

> **New look since 2026-12-17 ("Ember").** 960 x 628 window, wine-dark surfaces
> and one orange accent, chosen by the user (`design/hushwave-new-theme-3.png`);
> it replaces the spec's 560 px teal design described below. Theme and controls:
> `app/ui/controls.slint`. The wave is an image drawn by `app/src/visual.rs`
> from the live levels: microphone on the left, cleaned voice on the right, and
> the marks around the power button show the noise removed (full at 40 dB).
> Measured on an i5-12400F at 100 % scaling with sound running: 1.3 % of the
> CPU and 34 MB with the window open, 27 MB in the tray. Without sound the
> picture is not redrawn. High-resolution screens need a few MB more (the wave
> is drawn at no more than 125 %). PCs with four or fewer CPU threads get 15
> instead of 25 pictures per second.

> **Since 0.2.0:** microphone test, guide, mute key, per-app settings, Persian
> and settings in tabs, see [features.md](features.md).

`app/` builds `hushwave.exe`, the program users run. It owns the audio
engine, shows the window from the spec, sits in the notification area, and
keeps "Hushwave Mic" fed without user intervention.

| Main window | Settings |
|---|---|
| ![Main window](images/phase5-main.png) | ![Settings](images/phase5-settings.png) |

(Captured on this PC without the driver, hence the red footer and the flat
waveform. The settings capture predates the fix that shows the model name
while the engine cannot start.)

## Architecture

```
UI thread (Slint + winit, software renderer)
 ├─ MainWindow  (app/ui/app.slint)      header, power button, waveform, stats,
 │                                       microphone card, noise reduction,
 │                                       chips, footer, settings page
 ├─ TrayIcon    (Slint SystemTrayIcon)  teal / gray icon, menu
 └─ timers: waveform ≤30 fps, stats 2 Hz (only while the window is visible)

hushwave-controller thread (app/src/controller.rs)
 └─ owns LiveEngine: start, watch, restart with back-off, reconnect,
    device list, model choice (benchmark cached in config.toml)

hushwave-hotkey thread (app/src/hotkey.rs)
 └─ RegisterHotKey + the "show window" event of a second launch

engine real-time threads (Phase 1/4, unchanged)
 └─ write a lock-free waveform tap (engine/src/scope.rs) for the UI
```

Other threads reach the UI only through `slint::invoke_from_event_loop`.
The real-time audio threads still never allocate, lock or log: the
waveform tap is four relaxed atomic stores per channel per 10 ms frame.

| Module | Job |
|---|---|
| `app/src/app.rs` | Wires window, tray, controller and hotkey; single instance; startup and shutdown |
| `app/src/controller.rs` | Engine supervisor: restart on failure (1 s → 30 s back-off), reconnect after unplug, driver retry every 3 s, model choice |
| `app/src/config.rs` | `%APPDATA%\Hushwave\config.toml` (serde/toml), atomic save, bad file moved to `config.toml.bad` |
| `app/src/status.rs` | Engine state → footer text and dot colour; input-device rules (never captures from Hushwave Mic itself) |
| `app/src/hotkey.rs` | Hotkey parsing ("Ctrl+Alt+H") and registration thread |
| `app/src/autostart.rs` | "Start with Windows": `HKCU\…\Run\Hushwave` = `"<exe>" --autostart` |
| `app/src/icons.rs` | Logo / tray icon drawn in code (teal active, gray off) |
| `app/src/waveform.rs` | Scope samples → Slint `Path` commands |
| `engine/src/scope.rs` | Lock-free waveform history (512 signed peaks, 4 per frame) |

## Behaviour

- **Power button / tray "Noise cancellation" / hotkey** toggle noise
  cancellation (the engine keeps running, with the 15 ms crossfade from
  Phase 1). Each toggle is logged with its source.
- **Microphone toggle** starts or stops capture. Off: Hushwave Mic is silent.
- **Device drop-down**: "Default microphone (name)" follows the Windows
  default; a specific device is remembered by its endpoint ID. An unplugged
  device stays in the list as "name (disconnected)".
- **Auto-reconnect** (on by default): when the microphone disappears the
  footer says "<name> disconnected. Reconnect it or pick another." and the
  controller checks every second; capture resumes by itself when it comes
  back. With "Default microphone" selected it moves to the new default.
- **Engine failures** restart automatically: 1, 2, 4 … 30 s back-off. A model
  file that fails to load falls back to the DSP suppressor.
- **Driver missing**: footer turns red ("driver is not installed"); retried
  every 3 s, so installing the driver needs no app restart.
- **Model choice**: on the first start on a machine (and whenever the CPU or
  the model files change) the full / lite benchmark from Phase 4 runs once on
  the controller thread; the result is stored in `config.toml` under
  `[model]`. Settings → "Check again" re-runs it.
- **Close (×) / Alt+F4** hide the window to the tray; the app keeps running.
  Tray left-click or "Open Hushwave" brings it back; "Quit" stops the engine
  and exits.
- **Second launch** brings the running window to the front and exits. A
  second `--autostart` launch exits silently.
- **Start with Windows** is on by default and written on every start, so the
  Run entry follows the exe if it moves. "Start minimized to tray" applies to
  those autostart launches; starting Hushwave by hand always shows the window.
- **Hotkey** (default Ctrl+Alt+H): Settings → type e.g. `Ctrl+Shift+F9`,
  press Enter or Save. Letters, digits and navigation keys need Ctrl, Alt or
  Win; F1–F24 may stand alone. An empty field turns the hotkey off. If
  another app owns the combination, the old one is kept and the page says so.
- **Statistics** (header bar icon toggles the row): noise removed (dB, noise
  frames only, 0 while off), latency (engine algorithmic + capture alignment
  + resampler + driver buffer while an app uses the mic), CPU (whole app,
  % of the machine), RAM (working set).

## Settings file

`%APPDATA%\Hushwave\config.toml` (override with `HUSHWAVE_CONFIG`):

```toml
input_device = ""            # endpoint ID, empty = default microphone
input_device_name = ""
microphone = true
noise_cancellation = true
strength = "balanced"        # light | balanced | max
echo_removal = true
auto_volume = true
start_with_windows = true
start_minimized = false
hotkey = "Ctrl+Alt+H"        # empty = no hotkey
auto_reconnect = true
show_stats = true

[model]                      # written by the app: cached benchmark result
kind = "dsp"                 # full | lite | dsp
fingerprint = "<cpu>|<threads>|full=<size@mtime>|lite=<size@mtime>"
```

Missing keys take their defaults; unknown keys are ignored.

## Build

```powershell
cargo build --release -p hushwave-app      # target\release\hushwave.exe
tools\build-all.ps1                        # everything (tests, app, tools, driver)
```

Release builds use the Windows GUI subsystem (no console). Debug builds keep
the console, which shows the log (`HUSHWAVE_LOG=debug` for more).

## Run

```powershell
target\release\hushwave.exe
```

With the driver installed (Phase 2), pick "Hushwave Mic" as the microphone in
Zoom, Discord, Teams or Windows Sound settings.

Without the driver (for example with Secure Boot on) the UI still works and
the footer reports the missing driver. To hear the processing anyway, use the
developer flag that sends the cleaned microphone to the default speakers
(use headphones to avoid feedback):

```powershell
target\debug\hushwave.exe --listen
```

The model is found as in Phase 4 (`HUSHWAVE_MODELS`, `models\` next to the
exe, …).

## Test

Automated (all platforms the code compiles on; the app tests run on Windows):

```powershell
cargo test --release                       # 124 tests: engine 85, app 23, model 12, parity 4
cargo clippy --release --all-targets       # 0 warnings
```

App tests cover: config defaults / round trip / partial files / broken file
recovery, hotkey parsing, Run-key command line, icon rendering, waveform
paths, device selection (never Hushwave Mic, unplugged device kept),
footer messages, model cache and fingerprint, strength mapping. The engine
gained scope tests (signed peaks, wrap-around, zero padding).

Manual checklist:

1. Start `hushwave.exe`: window appears, tray icon teal (gray if the driver
   is missing or the microphone is off).
2. Click the power button, press Ctrl+Alt+H, use the tray menu: all three
   toggle the same state; the tray icon and the "Active"/"Off" label follow.
3. Switch Light / Balanced / Max in the window and in the tray submenu: both
   stay in sync, and the description line changes.
4. Unplug the USB microphone: the footer turns amber with its name; plug it
   back in: capture resumes within ~1 s and the footer is teal again.
5. Pick another microphone in the drop-down: capture restarts on it.
6. Close with ×: the window hides, the tray icon stays; Task Manager shows
   ~0% CPU. Launch `hushwave.exe` again: the existing window comes back.
7. Settings: turn "Start with Windows" off and on and check
   `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Hushwave`; change the
   hotkey and use it; restart the app and confirm every setting persisted.
8. Quit from the tray: the process exits and Hushwave Mic goes silent.

## Measured on the development PC (i5-12400F, 12 threads, Windows 11)

| | Result | Target |
|---|---|---|
| Release exe size | 12.9 MB | |
| Window visible, waveform animating | 0.23% CPU, 24 MB working set (5.4 MB private) | CPU ≤ 3% |
| Hidden in tray | 0.000% CPU over 20 s, 23.8 MB working set | ~0% |
| GPU | software renderer, no GPU device created | 0% |

These runs had no live audio (the driver cannot load here because Secure
Boot is on, and `--listen` was not used). The Phase 1/4 benchmark puts the
engine itself at ~0.06–0.1% CPU and ~8 MB; check the full total with the
driver installed (Task Manager → Details → Memory).

## Not done here

- The live path (driver + app + a real call app) has not been run on this PC,
  and the tray icon menu was not clicked in testing (the window, settings
  page, hotkey, close-to-tray and second-launch paths were).
- The tray uses Slint's built-in `SystemTrayIcon`; it re-creates the icon
  after Explorer restarts.
- Logging to a file, crash recovery and the installer: see [phase 6](phase6.md).
