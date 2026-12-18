# Phase 2: "Hushwave Mic" virtual microphone

Phase 2 adds a kernel-mode virtual capture device, "Hushwave Mic", that any
app can choose as its microphone. The engine feeds it through a lock-free
shared-memory ring.

## Architecture

```
 USER MODE                                         KERNEL MODE
 ─────────                                         ───────────
 [Real mic] ─WASAPI─▶ engine capture thread
                      (resample → frames → DSP)
                                │ Producer::write (release store of write_pos)
                                ▼
            ┌──────────────── section "Global\HushwaveMicRing" ────────────────┐
            │ RingHeader (192 B): magic, version, capacity=16384, rate=48000,  │
            │   write_pos (engine) │ read_pos, underruns, trims, active (driver)│
            │ f32 samples[16384]  (~341 ms)                                     │
            └───────────────────────────────────────────────────────────────────┘
                                ▲ HushRingSource::Generate (DISPATCH_LEVEL)
                                │ jitter buffer, f32 → 16-bit / float, mono → stereo
                      hushwavemic.sys (PortCls WaveRT, capture-only)
                                │
            Windows audio engine ─▶ Discord / Zoom / Teams / OBS / games
```

- **Who creates the ring.** The driver creates the section in
  `\BaseNamedObjects` when it loads, with an ACL that lets any user-mode
  process map it for reading and writing. A normal, unprivileged engine
  process can open it as `Global\HushwaveMicRing`; creating a global object
  from user mode would need admin rights. The driver maps the section into
  system space and locks it with an MDL, so its capture path (a timer DPC at
  `DISPATCH_LEVEL`) never touches pageable memory.
- **Protocol.** A single producer and a single consumer, with 64-bit
  monotonically increasing positions on separate cache lines. The layout is
  checked on both sides: by `engine/src/ring.rs` (`header_layout_is_stable`)
  and by `driver/test/test_hushring.cpp`.
- **Jitter buffer (driver side).** The driver starts playing once 720
  samples are queued (one 10 ms frame plus a 5 ms margin). If the ring runs
  dry it outputs silence and waits for 720 samples again. If more than
  1440 samples (30 ms) pile up, it skips back to 720 so latency can't creep
  up as the two clocks drift.
- **Failure behaviour.** If the engine stops, crashes or is never started,
  the ring runs dry and the microphone delivers digital silence, never
  garbage. If the driver can't create the ring, it still loads and delivers
  silence. Samples are converted with integer-only arithmetic on their
  IEEE-754 bit patterns (no FPU use in the kernel), and NaN or Inf become 0.
- **Idle.** The driver sets `active = 1` while an app has the mic open. While
  nobody is listening, the engine stops queueing audio. When an app opens the
  mic, the driver resets to "now" so it never plays stale audio.
- **Formats.** 48 kHz only, in 32-bit float or 16-bit PCM, mono or stereo
  (stereo duplicates the mono signal). The default is stereo float.

### Driver source

The driver is derived from Microsoft's *Simple Audio Sample* (MS-PL, see
`driver/LICENSE-MS-PL.txt`), keeping its proven PortCls/WaveRT structure.
Changes:

| File | Change |
|---|---|
| `Source/Utilities/hushring.h/.cpp` | **New**: section creation, MDL locking, `HushRingSource` (jitter buffer, format conversion, partial frames) |
| `Source/Main/minwavertstream.*` | Sine generator replaced by `HushRingSource`; ring opened and closed with the stream |
| `Source/Main/adapter.cpp` | No speaker endpoint; ring created in `DriverEntry` and released in `DriverUnload` |
| `Source/Filters/micarraywavtable.h` | Formats: float32 and PCM16, mono and stereo, 48 kHz |
| `Source/Main/minwavert.cpp` | Real data-range intersection over the supported formats |
| `Source/Filters/micarray1toptable.h`, `Inc/endpoints.h` | Own GUIDs; plain microphone node type |
| `Source/Main/HushwaveMic.inx` | Root-enumerated `ROOT\HushwaveMic`, capture-only, Windows 10 2004+ |
| `Source/Main/HushwaveMic.rc`, `Main.vcxproj` | `hushwavemic.sys`, KMDF 1.31 |

**Minimum Windows version: 10 version 2004 (build 19041)**, not 1903. The
driver uses `ExAllocatePool2` and KMDF 1.31, both introduced in 2004.
Versions 1903 and 1909 have been out of support since 2020 and 2022.

The endpoint name "Hushwave Mic" is set under
`HKLM\SYSTEM\CurrentControlSet\Control\MediaCategories\{0FB0CC7E-…}`. The
installer (`hushwave-driver install`) writes this key rather than the INF,
so the INF stays free of HKLM writes for InfVerif and attestation.

### New engine pieces

| File | Purpose |
|---|---|
| `engine/src/win/virtual_mic.rs` | Opens and validates the driver's ring and returns a `Producer` |
| `engine/src/win/engine.rs` | `OutputTarget::VirtualMic` (default) or `Device`; no render thread for the virtual mic |
| `engine/src/win/driver_install.rs` | Creates the root device node, installs or uninstalls the package, registers the endpoint name, reports status |
| `engine/src/win/selftest.rs`, `engine/src/selftest.rs` | End-to-end test through the real endpoint |
| `engine/src/bin/hushwave-driver.rs` | `status`, `install`, `uninstall`, `selftest` |

## Build

Everything is scripted. Run these in an **administrator PowerShell** in the
`hushwave` folder:

```powershell
Set-ExecutionPolicy -Scope Process Bypass
tools\setup-dev.ps1          # once: VS 2022 + C++ + Spectre libs + SDK + WDK extension, Rust, NuGet
# open a NEW admin PowerShell (PATH changes), cd back to hushwave, then:
tools\build-all.ps1          # Rust tests + build, driver (test-signed) -> driver\out\TestSigned
```

`tools\build-all.ps1 -DriverMode Production` builds the unsigned package
plus `driver\out\Production\hushwavemic.cab` for attestation signing (see
`docs/signing.md`). The WDK headers and libraries come from NuGet
(`driver\packages.config`), so the WDK MSI isn't needed.

## Install (test-signed build)

```powershell
tools\enable-test-signing.ps1   # trusts the build's test certificate, turns on test signing
# restart Windows
tools\install-driver.ps1        # creates ROOT\HushwaveMic and installs the package
```

Windows ignores test-signing mode while **Secure Boot** is on. The script
checks this first; if Secure Boot is on, it must be turned off in the UEFI
setup. The production, attestation-signed driver doesn't need test signing
or a Secure Boot change. While test signing is on, Windows shows "Test Mode"
in the corner of the desktop. `tools\enable-test-signing.ps1 -Disable` turns
it off again.

## Test

```powershell
target\release\hushwave-driver.exe status      # driver running? ring connected?
target\release\hushwave-driver.exe selftest    # end-to-end, no microphone needed
target\release\hushwave-monitor.exe --virtual-mic --mode balanced
```

`selftest` writes a 997 Hz tone and then 1 ms bursts into the ring. It
records them back from the "Hushwave Mic" endpoint through WASAPI, exactly
as an app does. It checks every 100 ms window for dropouts, clicks and
skipped chunks (SNR ≥ 30 dB), and measures the latency from the ring write
to the app's capture timestamp. It exits 0 on PASS.

Then the real check:

1. Start `hushwave-monitor --virtual-mic`.
2. In Discord: *Settings → Voice & Video → Input device → Hushwave Mic →
   Let's check*. In Zoom: *Settings → Audio → Microphone → Hushwave Mic →
   Test mic*. Windows Sound settings also has a level meter under
   *Input → Hushwave Mic*.
3. While an app is using it, the monitor's status line shows
   `Hushwave Mic IN USE`. Underruns and trims should stay at 0.
4. Press `o` and Enter to toggle processing. The fan noise comes and goes in
   the app.
5. Quit the monitor while the app is still listening. The app should
   receive silence, with no buzz or noise.

### Driver Verifier

```powershell
tools\driver-verifier.ps1      # enable for hushwavemic.sys, then restart
# run selftest a few times, open/close Hushwave Mic in apps, switch formats
# under Sound settings > Hushwave Mic > Properties > Advanced, start/stop the
# engine while an app is recording, disable/enable the device in Device Manager
tools\driver-verifier.ps1 -Off # then restart
```

The ring consumer logic is also unit-tested in user mode:
`driver/test/run.sh` (g++ or clang). It covers layout offsets, priming,
odd-sized reads across frame boundaries, 16-bit and float conversion,
NaN/Inf, underrun recovery and trimming.

### Uninstall

```powershell
tools\install-driver.ps1 -Uninstall
```

## Latency budget

| Part | ms |
|---|---|
| Engine: 10 ms frame + 2.5 ms overlap (+ capture wait, 0 for 48 kHz / 10 ms mics) | 12.5 |
| Driver jitter buffer (oscillates 5–15 ms as 10 ms frames arrive) | ~10 |
| Windows audio engine → app | app-dependent (one engine period, typically 10 ms) |

The driver buffer is the price of handing 10 ms frames to a device clock
that isn't synchronised with the microphone's. `selftest` reports the
measured driver-plus-Windows part, and `hushwave-bench --live --virtual-mic`
reports the engine part. Measured end-to-end will likely exceed the 20 ms
target by roughly 5–10 ms. Phase 4 can recover part of it by locking the
driver's position clock to the engine's write rate, so the buffer can sit
nearer 5 ms.
