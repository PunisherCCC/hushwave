# Hushwave — notes for Claude Code

Krisp-like AI microphone noise cancellation for Windows. The full original
requirements are in `docs/spec.md` — read it first; it is the source of truth
(tech stack, allowed crates, performance targets, phases, UI spec).

## Status

| Phase | State |
|---|---|
| 1 Engine (WASAPI capture → DSP → headphones), CLI, bench | Done. Builds and all tests pass on Windows; live mic → headphones run on the user's PC (2026-12-16, DGM20 USB mic) |
| 2 Virtual mic driver "Hushwave Mic" + shared ring | Done. **Driver now builds on Windows** (VS 2026 + WDK NuGet, 0 warnings, TestSigned + Production/CAB); ring test passes under MSVC. Not yet installed: this PC has Secure Boot on, so test signing is unavailable |
| 3 Model, training pipeline, Rust inference, parity | Done. Rust↔PyTorch parity 1e-7. Only a smoke model exists (`models/hushnet-smoke-lite.hwnn`, not a real denoiser); real training must run on the user's GPU |
| 4 Neural model in engine, dereverb, AGC, gate, modes, lite auto-select | Done (`docs/phase4.md`). Without `models/hushnet(-lite).hwnn` the engine uses the classic filters |
| Classic DSP suppression (no AI) | Done (`docs/classic-dsp.md`). **User decision 2026-12-16: no AI model**; this is the product's default path. Neural code and training stay, unused |
| 5 Slint UI, tray, settings, hotkey, auto-reconnect | Done (`docs/phase5.md`). `hushwave.exe` built and run here without the driver (window, settings page, hotkey, single instance, close-to-tray verified); tray menu not clicked; live audio run with `--listen` (2026-12-16) |
| 6 WiX installer, crash recovery, logging, Driver Verifier | Done (`docs/phase6.md`). MSI builds (ICE-validated) but was not installed here; Verifier + `hushwave-driver stress` not run (Secure Boot) |
| Release: themed installer + portable version | Done (`docs/release.md`, `tools/build-release.ps1` → `release\Installer`, `release\Portable`). Install, update, removal tested on this PC 2026-12-17, without the driver |
| Features of 0.2.0: microphone test, Persian (RTL), mute / push-to-talk, guide, listening, voice tone, per-app strength | Done (`docs/features.md`), tested live 2026-12-17. VB-CABLE renaming (`win/rename.rs`) never run against a real cable |
| 7 Background voice suppression | Done without a model (`engine/src/dsp/focus.rs`, `docs/classic-dsp.md`): level-based, off by default. No voice enrollment. User tried it live on 2026-12-16 and confirmed it works |

Windows build notes (fixed in the scripts, don't regress):
- `driver/build.ps1` must use the 64-bit MSBuild (`Bin\amd64`): the WDK
  NuGet's InfVerif/ApiValidator tasks have no x86 tools.
- `driver/Directory.Build.targets` adds the WDK NuGet's host tool folder
  (x64/arm64) to ExecutablePath; the package's props only add x86, where
  stampinf.exe doesn't exist.
- `tools/setup-dev.ps1` modifies an existing VS 2022/2026 install (VS
  Installer refuses while VS/MSBuild processes run; the script verifies the
  `WindowsKernelModeDriver10.0` toolset afterwards).
- `driver/Directory.Build.targets` stamps DriverVer with the UTC date:
  stampinf uses the local date, Inf2Cat rejects dates after UTC today.
- Windows PowerShell 5.1 turns redirected native stderr into errors under
  `Stop`; scripts run native tools via `Invoke-Native` / exit codes.

## Layout

- `engine/` Rust: `dsp/` (own FFT, low-delay STFT, `hum.rs`, `clicks.rs`,
  `omlsa.rs`, resampler, biquad,
  `dereverb.rs`, `agc.rs`, `gate.rs`), `suppressor.rs` (HushNet / `ClassicSuppressor` + mode
  table), `model_select.rs` (model files, CPU benchmark, full/lite/DSP rule),
  `processor.rs` (frame chain, on/off crossfade), `ring.rs` (SPSC ring, repr(C)
  header shared with the driver), `win/` (WASAPI capture/render, `LiveEngine`,
  `virtual_mic.rs`, `driver_install.rs`, `selftest.rs`), `scope.rs` (lock-free
  waveform tap for the UI). Bins: `hushwave-cli`, `hushwave-bench`,
  `hushwave-monitor`, `hushwave-driver`.
- `app/` Rust desktop app `hushwave.exe`: `ui/app.slint` (window + tray, loaded by
  `slint!` in `app.rs`), `app.rs` (UI glue, single instance, launch flags),
  `controller.rs` (engine supervisor thread, restarts itself on panic),
  `config.rs`, `status.rs`, `hotkey.rs`, `autostart.rs`, `icons.rs`,
  `visual.rs` (glowing wave, also used by `setup`), `logging.rs` (file log, writer thread, rotation),
  `crash.rs` (panic hook, SEH filter, watchdog process, crash-loop guard,
  `HUSHWAVE_CRASH_TEST` drills). `build.rs` embeds icon + version info.
  `text.rs` (English/Persian, also used by `setup`), `apps.rs` (per-app rules),
  `sign.rs` (mute sign on the screen).
- `installer/` WiX v5 SDK project (`dotnet build`, via `tools/build-installer.ps1`):
  `Package.wxs` (files, custom actions), `HushwaveUI.wxs` (no licence page).
- `setup/` Rust installer window: `msi.rs` (Windows Installer calls),
  `progress.rs`, `system.rs`, `ui.rs` + `ui/setup.slint`;
  bins `hushwave-setup` (embeds the MSI via `HUSHWAVE_MSI`) and
  `hushwave-uninstall` (installed as `Uninstall.exe`). Controls shared in
  `app/ui/controls.slint`, resources in `app/winres.rs`.
- `model/` Rust inference: `simd.rs` (AVX2+FMA/SSE2/scalar runtime dispatch),
  `layers.rs`, `features.rs`, `weights.rs` (.hwnn format), `net.rs` (`HushNet::process`).
- `driver/` C++ PortCls WaveRT driver derived from Microsoft's Simple Audio Sample
  (MS-PL). Our code: `Source/Utilities/hushring.{h,cpp}`; edits in
  `minwavertstream.*`, `adapter.cpp`, `micarraywavtable.h`, `minwavert.cpp`, INX.
  `driver/test/run.sh` unit-tests the ring consumer in user mode.
- `training/` Python: `hushnet/` package, `scripts/` (download, prepare, train,
  evaluate, export, parity, smoke_train), `tests/`. Persian model: speech from
  Common Voice Persian (`commonvoice.py`, user downloads it; per-speaker cap,
  speaker-level val split) filtered by `cleanliness.py` (level, clipping,
  >4.5 kHz band, DNSMOS BAK/SIG; cached scores); FSD50K limited to
  commercial-use licences via FSD50K.metadata. `tests/test_persian_data.py`
  needs only numpy + soundfile.
- `tools/` PowerShell: setup, build, signing, install, verifier, training setup.
- `docs/` phase guides, `model.md`, `signing.md`, `spec.md`.

## Key design decisions (don't undo without reason)

- Low-delay asymmetric STFT: 960 window, 480 hop, 120 synthesis overlap →
  12.5 ms algorithmic latency (standard STFT would be 20 ms). Python
  `training/hushnet/stft.py` must stay bit-identical to `engine/src/dsp/stft.rs`.
- Ring layout (192-byte header) is shared by `engine/src/ring.rs` and
  `driver/Source/Utilities/hushring.h`; both have layout tests — change both together.
- Driver creates `\BaseNamedObjects\HushwaveMicRing`; engine opens `Global\HushwaveMicRing`.
  Driver jitter buffer: prime 720 samples, trim above 1440. Driver output is silence when the ring is empty.
- Kernel code uses no floating point (integer IEEE-754 conversion).
- Min Windows: 10 version 2004 (ExAllocatePool2, KMDF 1.31) — deviation from spec's 1903, documented.
- Endpoint name "Hushwave Mic" is written to MediaCategories by `hushwave-driver install`, not the INF.
- Model .hwnn header carries ERB widths and normalisation constants so Rust and
  Python never recompute them. Any change to features/model must keep
  `training/scripts/parity.py` passing (< 1e-4).
- Modes = post-processing of one model: attenuation limit
  (`HushNet::set_attenuation_limit_db`) + gate floor + echo-removal floor
  (`Strength::mode_params`).
- Engine depends on `hushwave-model` (path crate). Model loading/benchmark
  happens in `LiveEngine::start` on the control thread; the capture thread
  only receives a ready `Suppressor`.
- Classic filter constants are tuned with `hushwave-bench --quality`
  (`engine/src/quality.rs`); re-run it before and after any change there, and
  listen for musical noise, which its scores do not show.
- Echo removal (`dereverb.rs`) measures the room (decay + echo level per
  band); its measurement clamps suppression at -20 dB so modes agree.
- Background voices (`focus.rs`) go by loudness only. Tried and rejected by
  measurement: voice timbre, per-bin subtraction during speech, shorter holds.
  Measure changes with `hushwave-bench --talkers`; its tests guard against
  muting the user.
- AGC boost is scaled by the gate's open amount: noise is never boosted.
- Real models are `hushnet.hwnn` / `hushnet-lite.hwnn`; the smoke model is
  named differently on purpose so `auto` never picks it.
- Look: "Ember" theme chosen by the user 2026-12-17
  (`design/hushwave-new-theme-3.png`), overrides the spec's teal 560 px design.
  The software renderer cannot blur, so glow is done in `visual.rs`; keep a
  frame under 4 ms and RAM under 35 MB (both measured at 100 % scaling).
- App: Slint 1.19, software renderer, `#[edition = "1.19"]`, features
  `system-tray` (built-in `SystemTrayIcon`) and `unstable-winit-030` (window
  drag / focus). Only the controller thread touches `LiveEngine`; other
  threads reach the UI via `invoke_from_event_loop`. UI timers run only while
  the window is visible (hidden = 0% CPU).
- Model benchmark result is cached in `config.toml` `[model]` with a
  CPU + model-file fingerprint; it re-runs when either changes.
- `LiveEngine::start` opens the destination (virtual mic) before loading the
  model, so a missing driver fails fast.
- The app never captures from a device whose name contains "Hushwave".
- Logging: never from real-time threads; the app queues lines (bounded,
  `try_send`) to a writer thread. Panics/crash records bypass the queue.
- Crash restart is our watchdog (`hushwave.exe --watchdog <pid>`), not
  `RegisterApplicationRestart` (Windows only offers that via a hidden
  dialog). Exit code ≥ 0x80000000 = crash; 0/1/2 never restart. Max 3
  restarts per 10 min (`crashes.txt`).
- `hushwave.exe --quit` / `--uninstall` are the installer's way to stop the
  app (named event `Local\HushwaveQuit`); `--quit` also waits for the
  watchdog (`Local\HushwaveWatchdog`) so files are not in use.
- MSI: per-machine, fixed UpgradeCode `7C1E5B2A-4F0D-4B8E-9A63-2D51C0E8B4F7`;
  driver install/uninstall via `hushwave-driver.exe` in deferred
  no-impersonate `WixQuietExec`; driver uninstall skipped during major
  upgrade. `hushwave-driver install` exits 4 on problem code 52 so the MSI
  rolls back. WiX v5 on purpose (v6 needs an OSMF EULA acceptance).
- Setup passes `HW_DRIVER=0` unless the driver is Microsoft-signed or Windows
  is in test mode; the MSI alone defaults to 1. Our own entry in the list of
  apps (`ARPSYSTEMCOMPONENT` hides the MSI's) points to `Uninstall.exe`.
- Output "automatic" = Hushwave Mic, else a virtual cable by name
  (`engine/src/devices.rs`); cables are never inputs.
- Portable = `portable.txt` beside the exe (`app/src/paths.rs`); it uses its own
  Run value. Model files are searched only beside the exe (and in the repo for
  builds under `target\`).
- Driver test signing uses our own certificate, created by `driver/build.ps1`
  when its key is missing (the WDK's lost its key once).
- Reading HKCU / AppData from Claude's shell can show a private copy; check
  through WMI before calling a leftover real.
- The driver clamps ring samples to ±1.0 and uses wrap-safe position
  arithmetic; the user-mode fuzz test in `driver/test` must keep passing.

Test the app without the driver: `HUSHWAVE_CONFIG=<scratch>\config.toml`
(set `start_with_windows = false` there, or the run writes the HKCU Run key)
and `hushwave.exe --listen` to hear the output on the speakers.

- Language: every text is written twice in place (`S.t(en, fa)` in .slint,
  `t(en, fa)` in Rust). Rows use `Row` (reverses in Persian), absolute
  positions `S.at`. Sources contain Persian: never write them as ASCII.
- Microphone test and guide run the engine without an output
  (`OutputTarget::Nothing`, `EngineState::Preview`).
- `Controls::strength` can differ from the config: a per-app rule wins while
  its program is in front (`App::apply_strength`).
- Mute key default is Ctrl+Alt+K; Ctrl+Alt+M was taken on the user's PC.
- `cargo clippy` / `cargo test` do not rebuild `hushwave.exe`; run
  `cargo build --release` before trying the app.

## Rules from the spec

- Allowed Rust crates only: `windows`, `slint`, `serde`/`toml`, `log`. No ML runtimes.
- Real-time threads: no allocation, locks, logging or syscalls (besides the audio API).
- No placeholders/TODOs in delivered code. No panics in release paths.
- After each phase: tell the user exactly how to build, run and test.

## Verify

```
cargo test --release                 # 205 tests incl. Rust-vs-PyTorch parity
cargo clippy --release --all-targets # keep at 0 warnings
driver\test\run.cmd                  # ring consumer, MSVC (run.sh on Linux/WSL)
cd training && python -m unittest discover -s tests
```

## Latency note

Engine 12.5 ms + driver buffer ~10 ms + Windows/app ≈ 25–30 ms end-to-end,
above the spec's 20 ms. Planned improvement: lock the driver position clock to
the engine write rate so the driver buffer can sit near 5 ms.
