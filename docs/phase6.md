# Phase 6: installer, crash recovery, logging, Driver Verifier

> Users now get the MSI inside a themed setup program, and there is a portable
> version: see [release.md](release.md).

Phase 6 makes Hushwave shippable: one MSI installs the app and the
"Hushwave Mic" driver together, the app writes a log file, recovers from its
own crashes, and the driver has a stress workload for Driver Verifier.

## Architecture

```
                 Hushwave-<ver>-x64.msi  (WiX v5, per machine)
                 ├─ Program Files\Hushwave\hushwave.exe, hushwave-driver.exe,
                 │  driver\hushwavemic.inf/.sys/.cat, models\, THIRD-PARTY-NOTICES.txt
                 ├─ Start menu shortcut, Add/Remove Programs entry with icon
                 └─ custom actions:  quit running app → copy files →
                    hushwave-driver install (LocalSystem, rollback = uninstall)
                    uninstall: quit app + remove autostart → driver uninstall → files

 hushwave.exe ───────────────────────────────────────────────────────────────
  main ─ panic before UI ─────────────► crash::fatal_restart
  app::run
   ├─ logging::init ── bounded queue (1024 lines, try_send) ─► "hushwave-log" thread
   │                                                         └► hushwave.log (1 MiB × 3)
   ├─ crash::install_panic_hook ── panic text + backtrace, written synchronously;
   │                               UI thread panic → record + relaunch --recovered + exit
   ├─ crash::install_native_handler ── unhandled SEH → crash.log (no allocation)
   ├─ crash::SessionMarker ── session.lock left behind = previous run died
   ├─ crash::spawn_watchdog ──► hushwave.exe --watchdog <pid>
   │                             waits on the process; crash exit code → relaunch --recovered
   ├─ controller thread (catch_unwind loop) ── supervisor panic → engine dropped
   │      (virtual mic goes silent), restart after 2–30 s backoff
   │      logs: state changes, devices/formats, model choice, 60 s health report
   └─ HotkeyService ── waits on Show + Quit events (Quit = installer's --quit)

 crash loop guard: crashes.txt keeps restart times; > 3 in 10 min → no restart
```

The audio thread never logs: it only updates atomic counters
(`EngineStats`), which the controller turns into a log line once a minute
when something changed.

## Files

| File | What |
|---|---|
| `app/src/logging.rs` | New. File logger: level filter, bounded queue, writer thread, size rotation (`hushwave.log`, `.1`, `.2`), synchronous `write_now` for crashes, flush on exit |
| `app/src/crash.rs` | New. Panic hook, native exception filter, session marker, crash history + loop guard, relaunch, watchdog process, crash drills |
| `app/src/main.rs` | `--watchdog`, `--quit`, `--uninstall`; catch_unwind around the app |
| `app/src/app.rs` | Logging/crash setup, `Launch` flags (`--recovered`, `--quit`, `--uninstall`), quit event, "Open logs" |
| `app/src/controller.rs` | Supervisor restart on panic, state/format/health logging |
| `app/src/hotkey.rs` | Also waits on the installer's quit event |
| `app/src/config.rs`, `autostart.rs` | `log_level` setting; `autostart::remove` for uninstall |
| `app/ui/app.slint` | Log folder line and "Open logs" button (Settings → Noise model) |
| `app/build.rs` | New. Embeds the app icon (drawn by `icons.rs`) and version info into `hushwave.exe` |
| `engine/src/win/stress.rs` | New. Driver stress workload (`hushwave-driver stress`) |
| `engine/src/ring.rs` | Stress hooks: write arbitrary `write_pos`, resync |
| `engine/src/bin/hushwave-driver.rs` | `stress [minutes]`; `install` exits 4 if Windows refuses the driver signature |
| `driver/Source/Utilities/hushring.cpp` | Samples clamped to ±1.0 (finite values above 1 were passed through), wrap-safe position arithmetic |
| `driver/Directory.Build.targets` | DriverVer stamped with the UTC date (Inf2Cat rejected local-date stamps between local and UTC midnight east of UTC) |
| `driver/test/test_hushring.cpp`, `run.cmd` | Hostile-ring fuzz test (200 k random operations); optional AddressSanitizer pass |
| `installer/Hushwave.wixproj`, `Package.wxs`, `HushwaveUI.wxs` | New. WiX v5 SDK project, package, UI without licence page |
| `tools/build-installer.ps1` | New. Stages files, writes notices, builds the MSI |
| `tools/third-party-notices.ps1` | New. Licence texts of every linked crate (from `cargo tree`) + MS-PL |
| `tools/build-all.ps1` | `-Installer` switch |
| `tools/driver-verifier.ps1` | `-Query` also shows live counters |

## Behaviour

### Logging

- File: `%LOCALAPPDATA%\Hushwave\logs\hushwave.log`, rotated at 1 MiB, two
  old files kept (≤ 3 MiB). Override the folder with `HUSHWAVE_LOG_DIR`.
- Level: `log_level` in `config.toml` (`error`, `warn`, `info` default,
  `debug`, `trace`), or `HUSHWAVE_LOG` for one run.
- Lines are queued (1024) and written by a background thread; a full queue
  drops lines and counts them (reported in the health line). Panics and
  crash records bypass the queue.
- What is logged: start (version, pid, flags, paths), engine state changes,
  capture/playback device and format, model choice and benchmark, toggles
  and their source (button, hotkey, tray), device changes, errors, and
  once a minute while running, only if something happened:
  `audio, last minute: capture glitches +2, driver underruns +1; peak DSP load 1.2% of one core`.
- Settings → Noise model → "Open logs" opens the folder.

### Crash recovery

| Failure | What happens |
|---|---|
| Panic in the engine controller | Logged; the engine is dropped (Hushwave Mic outputs silence), the controller restarts after 2, 4, 8 … 30 s; the window shows "Internal error. Restarting the audio engine…" meanwhile |
| Panic on the UI thread | Logged with backtrace; the app starts a new instance (`--recovered`, opens in the tray) and exits |
| Access violation, stack overflow, abort | `crash.log` gets the exception code and address; the watchdog process sees the crash exit code and starts a new instance |
| More than 3 crashes in 10 minutes | No further restart; logged |
| Power loss / kill | `session.lock` remains; the next start logs "the previous session did not exit cleanly" |

A normal quit, "End task" in Task Manager and the installer's quit are
not crashes and do not restart the app. The audio thread is never the one
recovering: if the app dies, the driver's ring empties and Hushwave Mic
delivers silence (Phase 2 design).

Windows Error Reporting's own restart (`RegisterApplicationRestart`) was
tried first; on current Windows it only offers a restart through a dialog
that is hidden by default, so Hushwave uses its own watchdog.

### Installer

- Per-machine MSI, `Program Files\Hushwave`, Start menu shortcut, entry in
  Settings → Apps with the app icon. Needs Windows 10 2004 (build 19041)
  or later, x64.
- UI: Welcome → Install → Finish with "Launch Hushwave" (launches as the
  user, not elevated). No licence page (add one when there is a EULA).
- Install runs `hushwave-driver install` as LocalSystem; its output goes to
  the MSI log. If Windows refuses the driver's signature (Device Manager
  code 52) the install fails and rolls back.
- Upgrade (same UpgradeCode `7C1E5B2A-…`, higher version): the running app
  is asked to quit, the old version is removed without removing the driver
  or the autostart entry, the new files are copied and the driver is
  updated in place.
- Uninstall: the app quits, its "start with Windows" entry is removed, the
  driver device and its driver-store package are removed, then the files.
  Settings and logs in the user's profile stay (small, and the user's).
- Models: `models\hushnet.hwnn` and `hushnet-lite.hwnn` are included if they
  exist when the MSI is built; otherwise the app uses the DSP suppressor.
  The smoke model is never shipped.

## Build

```powershell
tools\build-all.ps1 -Installer             # tests, app, tools, test-signed driver, MSI
tools\build-installer.ps1                  # only the MSI (rebuilds the Rust code)
```

Output: `target\installer\Hushwave-0.2.0-x64.msi` (~18 MB without models).
The first MSI build restores WiX v5 from NuGet (needs the .NET SDK 6 or
later on the build PC: `winget install Microsoft.DotNet.SDK.8`). Windows
Installer ICE validation runs on every build; warnings are errors.

Production MSI, once Microsoft has attestation-signed the driver
(`docs\signing.md`):

```powershell
tools\build-all.ps1 -DriverMode Production   # unsigned CAB to submit
tools\build-installer.ps1 -DriverMode Production -DriverDir C:\path\to\signed\package
signtool sign /fd sha256 /tr http://timestamp.digicert.com /td sha256 /a target\installer\Hushwave-0.2.0-x64.msi
```

The script refuses a Production driver whose catalog is not signed by
"Microsoft Windows Hardware Compatibility Publisher".

## Run

```powershell
msiexec /i target\installer\Hushwave-0.2.0-x64.msi            # with UI
msiexec /i target\installer\Hushwave-0.2.0-x64.msi /qn /l*v install.log   # silent
msiexec /x target\installer\Hushwave-0.2.0-x64.msi            # uninstall
```

The test-signed MSI only installs on a PC prepared with
`tools\enable-test-signing.ps1` (Secure Boot off, restart). Use a spare PC
or a VM (Hyper-V generation 2 with Secure Boot off works).

App command line (all optional):

| Flag | |
|---|---|
| `--listen` | developer: play the cleaned microphone on the speakers |
| `--quit` | ask a running Hushwave (and its watchdog) to exit; waits ≤ 15 s |
| `--uninstall` | `--quit` and remove the "start with Windows" entry |
| `--autostart`, `--recovered`, `--watchdog <pid>` | internal |

## Test

Automated:

```powershell
cargo test --release                       # 205 tests: engine 123, app 50, setup 16, model 12, parity 4
cargo clippy --release --all-targets       # 0 warnings
driver\test\run.cmd                        # ring consumer incl. hostile-ring fuzz (+ ASan if installed)
```

New tests: log line format, timestamp, rotation (by count and by size),
level parsing; crash history and restart limit, session marker, panic
payloads, crash exit codes, drill parsing; launch flags; controller health
line; ring resync after a scribbled `write_pos`; stress formats and RNG.

### Crash drills (no driver needed)

`HUSHWAVE_CRASH_TEST=<kind>[:<seconds>]` makes the app crash on purpose
after the given time (default 5 s). Use a scratch config and log folder:

```powershell
$env:HUSHWAVE_CONFIG = "$env:TEMP\hw-test\config.toml"   # file with: start_with_windows = false
$env:HUSHWAVE_LOG_DIR = "$env:TEMP\hw-test\logs"
$env:HUSHWAVE_CRASH_TEST = 'controller:3'; target\release\hushwave.exe
```

| Drill | Expected (checked on the development PC) |
|---|---|
| `controller:3` | same process keeps running; log: `engine controller failed (crash drill: controller panic); restarting it in 2 s`, then the engine state again |
| `ui:3` | `[PANIC] thread 'main' …`, `started a new instance`, new pid with `restarted after a crash`; the drill repeats in every new instance, so after 3 restarts: `crashed 3 times within 10 minutes; not restarting` |
| `native:4` | `crash.log`: `[CRASH] unhandled exception 0xE0485744 at 0x…`; log: `Hushwave (pid …) crashed with exception 0xE0485744`, `watchdog started a new instance`, `the previous session did not exit cleanly`; stops after 3 |

Then `Remove-Item Env:\HUSHWAVE_CRASH_TEST` and check
`target\release\hushwave.exe --quit` closes a running app and its watchdog
(both processes gone, exit code 0, log ends with `Hushwave exiting`).

### Installer checklist (test PC or VM with test signing on)

1. `msiexec /i Hushwave-0.2.0-x64.msi /l*v install.log`: Welcome → Install
   → UAC → Finish with "Launch Hushwave" ticked → the app opens.
2. `install.log` contains `Installing Hushwave Mic from C:\Program Files\Hushwave\driver\hushwavemic.inf`
   and `Hushwave Mic driver: installed and running`. Sound settings list
   "Hushwave Mic"; the app's footer is teal.
3. Start menu → Hushwave works; Settings → Apps shows Hushwave with its icon.
4. Build a second MSI with a higher version in `Cargo.toml`, install it
   while the app runs: the app quits, the upgrade finishes, Hushwave Mic
   keeps working, the old entry is gone from Apps.
5. Uninstall from Settings → Apps: the app quits; Hushwave Mic disappears;
   `pnputil /enum-drivers | findstr /i hushwave` finds nothing;
   `HKCU\…\Run\Hushwave` is gone; `C:\Program Files\Hushwave` is gone.
6. On a PC without test signing: the install fails at `InstallDriver` and
   rolls back; nothing stays installed. The log shows why: Windows refused
   the unsigned package, or `Windows does not trust the driver's signature
   (problem code 52)`.

### Driver Verifier

On the test PC with the driver installed, in an administrator PowerShell:

```powershell
tools\driver-verifier.ps1          # standard checks for hushwavemic.sys; restart
verifier /querysettings            # after the restart: hushwavemic.sys listed
"C:\Program Files\Hushwave\hushwave.exe" --quit
& "C:\Program Files\Hushwave\hushwave-driver.exe" stress 30
tools\driver-verifier.ps1 -Query   # counters; no bug check = pass
tools\driver-verifier.ps1 -Off     # restart
```

`stress` runs rounds of 30 s: an exclusive-mode sweep over 36 formats
(supported and unsupported), two shared-mode readers opening, restarting
and closing the endpoint at random, and a producer cycling through paced
audio, stalls, floods, NaN/Inf/huge sample bits, odd write sizes, closing
and reopening the ring and writing arbitrary positions into the shared
header. It prints `PASS` if apps never received a non-finite or out-of-range
sample and the microphone is exactly silent after the producer stops.
While it runs, also disable and enable "Hushwave Mic" in Device Manager and
change its format under Sound → Hushwave Mic → Properties → Advanced.
Any driver bug stops Windows with a blue screen naming the check
(`C:\Windows\MEMORY.DMP`; open with WinDbg, `!analyze -v`).

## Not done here

- **The MSI was not installed on this PC**, and Driver Verifier was not run:
  Secure Boot is on, so the test-signed driver cannot load. The MSI was
  built with ICE validation, its tables were inspected (files, directories,
  custom-action order and conditions, launch condition), and an
  administrative image (`msiexec /a`, extracts only) was compared byte for
  byte with the staged files.
- `hushwave-driver stress` compiles and fails cleanly without the driver; its
  audio paths have not run against the real endpoint.
- The AddressSanitizer pass of `driver\test\run.cmd` needs the
  "C++ AddressSanitizer" Visual Studio component (now in
  `tools\hushwave.vsconfig`; re-run `tools\setup-dev.ps1`).
- Licensing, to decide before distribution: Slint is used under its
  royalty-free licence, which asks for attribution (the `AboutSlint` widget
  in the app or a "Made with Slint" badge on the download page); the driver
  is derived from Microsoft's MS-PL sample. `THIRD-PARTY-NOTICES.txt` in the
  MSI carries all licence texts. Hushwave's own licence/EULA is not set.
