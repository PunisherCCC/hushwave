# Phase 1: audio engine (capture → classical DSP → headphones)

Phase 1 delivers the real-time audio engine with a classical noise
suppressor, plus the offline tool and the benchmark. The neural model
(Phase 3–4) and the virtual microphone (Phase 2) plug into the same chain and
ring buffer later.

## Architecture

```
[Mic] ─WASAPI event─▶ CAPTURE THREAD (MMCSS "Pro Audio", FTZ/DAZ)
                        device format → mono f32 → resample to 48 kHz
                        → 480-sample framer → FrameProcessor:
                            80 Hz high-pass → low-delay STFT
                            → Wiener (MCRA-2 noise tracking) → ISTFT
                        → SPSC lock-free ring (repr(C) header)
                                   │
                                   ▼
                      RENDER THREAD (MMCSS "Pro Audio")       ← replaced by the
                        48 kHz → device rate, upmix             virtual mic driver
                        → WASAPI event ─▶ [Headphones]          in Phase 2

MAIN THREAD: reads atomics once per second (stats, process CPU, RAM),
             handles keyboard A/B commands.
```

Real-time rules (enforced by design and review): after start-up the audio
threads never allocate, lock, log, or call the OS except for the WASAPI
buffer calls and the event wait. Settings arrive through atomics
(`Controls`), statistics leave through atomics (`EngineStats`).

### Latency

| Part | Delay |
|---|---|
| Frame collection (10 ms frames, required by the spec) | 10.0 ms |
| STFT synthesis overlap (low-delay asymmetric window) | 2.5 ms |
| Capture alignment wait | 0 ms when mic packets line up with frames (48 kHz, 10 ms period); up to one mic period otherwise. Measured live. |
| Resampler look-ahead (non-48 kHz mics only) | ~0.7 ms |
| **Engine total** | **12.5–13.2 ms typical** |

A standard symmetric 20 ms STFT would have cost 20 ms by itself. The
analysis window still spans 960 samples (same frequency resolution); only
the synthesis window is short. Phase 3 trains the model on this exact framing.

The monitor path to headphones adds the output device buffer and the ring
between the two threads. That is a test convenience and is not part of the
virtual-microphone path, so `hushwave-monitor` reports it separately.

### Files

| File | Purpose |
|---|---|
| `engine/src/consts.rs` | 48 kHz / 480 frame / 960 FFT / 120 overlap |
| `engine/src/dsp/fft.rs` | Mixed-radix FFT (2, 3, 4, 5) and real FFT, written from scratch |
| `engine/src/dsp/biquad.rs` | 80 Hz Butterworth high-pass (DC and rumble removal) |
| `engine/src/dsp/stft.rs` | Low-delay analysis/synthesis windows and the weighted overlap-add |
| `engine/src/dsp/wiener.rs` | MCRA-2 noise estimate, decision-directed Wiener gain, Light/Balanced/Max (since replaced, see [classic-dsp.md](classic-dsp.md)) |
| `engine/src/dsp/resampler.rs` | Polyphase Kaiser-sinc resampler, exact rational stepping (no drift) |
| `engine/src/dsp/convert.rs` | f32 / i16 / i24 / i32 device formats ↔ mono f32 |
| `engine/src/processor.rs` | `FrameProcessor` chain, click-free on/off cross-fade, `Framer` |
| `engine/src/ring.rs` | SPSC lock-free ring; `#[repr(C)]` header reused in Phase 2 shared memory |
| `engine/src/stats.rs` | Atomic statistics |
| `engine/src/rt.rs` | Flush-denormals, panic message helper |
| `engine/src/sysinfo.rs` | Process CPU time and working set |
| `engine/src/wav.rs` | WAV reader/writer |
| `engine/src/logger.rs` | stderr logger for the `log` crate (tools only) |
| `engine/src/win/*.rs` | COM, device enumeration, capture / render streams, MMCSS, `LiveEngine` |
| `engine/src/bin/hushwave-monitor.rs` | Live test app: mic → headphones with stats and A/B keys |
| `engine/src/bin/hushwave-cli.rs` | Offline: `input.wav output.wav --mode balanced` |
| `engine/src/bin/hushwave-bench.rs` | CPU / RAM / latency report against the targets |

## Build (Windows 10/11 x64)

1. Install **Visual Studio 2022 Build Tools** with the *Desktop development
   with C++* workload (MSVC linker and Windows SDK).
2. Install Rust from <https://rustup.rs> (default `stable-x86_64-pc-windows-msvc`).
3. In a terminal in the `hushwave` folder:

```powershell
cargo build --release
```

Binaries are written to `target\release\`. Dependencies are `windows` and
`log` only.

## Test

### 1. Unit tests

```powershell
cargo test --release
```

Expected: `44 passed`. Among other things these check the FFT against a naive
DFT, that the STFT reconstructs its input exactly (with a 120-sample stream
delay), the high-pass at -3 dB at 80 Hz, resampler SNR > 70 dB and alias
rejection > 70 dB, that the ring buffer stays ordered under 2 million
concurrent samples, that Wiener gives > +5 dB SNR and ~20 dB attenuation in
pauses, and that the on/off toggle is click-free.

### 2. Benchmark

```powershell
target\release\hushwave-bench.exe            # offline: DSP + resamplers
target\release\hushwave-bench.exe --live     # 20 s with your default mic and output
```

The offline run on a 2-core cloud VM reported 0.46% of the machine
(0.93% of one core) and 3.8 MB RAM. Your desktop CPU should be lower.
`--live` measures the whole process (capture + DSP + playback), RAM, the
measured engine latency, and glitches. It exits with code 0 if all targets
are met.

### 3. Live listening test (use headphones)

```powershell
target\release\hushwave-monitor.exe --list
target\release\hushwave-monitor.exe --input 0 --output 1 --mode balanced
```

`--input` and `--output` accept an index from `--list` or part of the device
name (`--input "usb"`). While it runs, type a key and press Enter:

| Key | Action |
|---|---|
| `o` | Toggle processing (150 ms cross-fade, same latency on and off) |
| `1` / `2` / `3` | Light / Balanced / Max |
| `q` | Quit |

The status line, once per second, shows: attenuation, voice probability,
input/output level, DSP load, process CPU, RAM, engine latency (and the
extra monitor buffering), and under/overrun/trim/glitch counters.

Checks:
- A fan or air conditioner fades within ~1 s in Balanced and is almost
  gone in Max. Your voice stays intelligible.
- Toggling with `o` does not click.
- `under` and `glitch` stay at 0 during normal use.
- Unplug the mic: the tool reports "… was disconnected. Reconnect it or pick
  another device." and exits. Automatic reconnection is Phase 5.
- `--no-low-latency` turns off the IAudioClient3 small-period request, for
  comparison.

### 4. Offline quality test

```powershell
target\release\hushwave-cli.exe noisy.wav clean.wav --mode balanced
target\release\hushwave-cli.exe noisy.wav ref.wav --off      # same path, unprocessed
```

The tool accepts any sample rate and channel count. Output is 48 kHz mono
16-bit (`--float` for 32-bit float, `--keep-rate` to keep the input rate) and
is time-aligned with the input, so the two files can be compared directly in
Audacity.

## Known limits of the Phase 1 suppressor

These are expected. The neural model in Phase 4 addresses them.

- The Wiener filter handles **stationary** noise well (fans, hum, hiss, AC).
  Keyboard clicks, dogs, and other voices pass through mostly unchanged.
- When the noise level jumps, the estimator takes roughly 1–5 s to adapt.
- In **Max** mode some "musical" artefacts appear on loud noise.
- The headphone monitor runs two separate device clocks. Over long sessions
  it occasionally drops 10–20 ms to stay in sync (`trim` counter). The
  virtual mic in Phase 2 uses a single clock domain.
