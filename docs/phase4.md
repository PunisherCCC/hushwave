# Phase 4: neural model in the engine, echo removal, AGC, gate, modes

Phase 4 replaces the Wiener filter with the HushNet model in the live
engine, adds the rest of the processing chain from the spec, and picks the
full or lite model by CPU speed. The classic filters remain as the fallback (then a Wiener filter, replaced
by [classic-dsp.md](classic-dsp.md))
when no model file is available.

## Processing chain

Per 10 ms frame, 48 kHz mono (`engine/src/processor.rs`):

```
mic ─▶ 80 Hz high-pass ─▶ STFT ─▶ suppressor ─▶ echo removal ─▶ ISTFT ─▶ AGC ─▶ noise gate ─▶ Hushwave Mic
                                   │  (HushNet full / lite,            ▲            ▲
                                   │   or Wiener fallback)             │            │
                                   └──── voice probability ────────────┴────────────┘
```

| Stage | File | What it does |
|---|---|---|
| Suppressor | `engine/src/suppressor.rs` | HushNet works directly on the engine's STFT spectrum (no copy: `as_interleaved_mut`). Returns the model's voice-activity output. A non-finite model output silences the frame and resets the network instead of passing garbage on. Without a model, the classic filters run ([classic-dsp.md](classic-dsp.md)), with a voice probability from their 300 Hz–3.4 kHz SNR. |
| Echo removal | `engine/src/dsp/dereverb.rs` | Late-reverberation suppression (Lebart 2001): late reverb is predicted from the power 50 ms earlier and subtracted with a mode-dependent floor. Since 2026-12-16 the decay and echo level are measured per room instead of assuming T60 = 0.45 s ([classic-dsp.md](classic-dsp.md)). The model is already trained to remove late reverb ([model.md](model.md)). This stage strengthens it and gives the DSP fallback a dereverberator. When off, it glides back to exactly unity. |
| AGC ("Auto volume") | `engine/src/dsp/agc.rs` | Measures the speech level only on frames with voice probability ≥ 0.6, and steers it to −20 dBFS (range −12 to +20 dB, up 8 dB/s, down 30 dB/s). Any boost is scaled by how open the gate is, so noise is never boosted. A peak guard keeps the boost under −1 dBFS. The gain is interpolated per sample. |
| Noise gate | `engine/src/dsp/gate.rs` | Opens at voice probability ≥ 0.5, stays open above 0.25 plus 250 ms of hold. Attack 1 ms, release 80 ms. It is a soft gate: closed means the mode's floor, not mute. |

The chain adds **no latency** beyond the STFT's: 12.5 ms algorithmic, as
before.

### Modes

Modes are post-processing of the same model (`Strength::mode_params`):

| Mode | Model attenuation limit | Gate floor | Echo-removal floor |
|---|---|---|---|
| Light | 12 dB | −6 dB | −6 dB |
| Balanced (default) | 30 dB | −15 dB | −10 dB |
| Max | none | −30 dB | −15 dB |

With the classic fallback, the mode also selects its gain floor, as in
Phase 1.

Mode, echo removal and auto volume can change while audio runs (the atomics
in `Controls`). Every change ramps, so nothing clicks; a test checks this.

## Model files and the lite fallback

`engine/src/model_select.rs`. The engine looks for:

| File | Model |
|---|---|
| `hushnet.hwnn` | full (hidden 256, ~1.5 M parameters) |
| `hushnet-lite.hwnn` | lite (hidden 128, ~0.44 M parameters) |

It looks in these folders, in this order: `%HUSHWAVE_MODELS%`, `models\`
next to the executable, the executable's folder, then `..\models` and
`..\..\models`. That way `target\release\*.exe` finds the repository's
`models\` folder. A file whose size class doesn't match its name, or whose
STFT settings differ from the engine's, is rejected with a message.

The `auto` choice (the default) runs a short benchmark (about 50 ms) of the
full model on this CPU, then picks:

1. the **full** model, if it uses ≤ 5 % of the whole machine and ≤ 50 % of
   one core;
2. otherwise the **lite** model, if it fits in 50 % of one core;
3. otherwise the full model, if it fits in 50 % of one core (over the CPU
   target, but still real-time safe);
4. otherwise the **classic DSP** filters, which is also used when no model
   file exists.

Phase 5 will store the result in `config.toml` so the benchmark runs only
on first launch. Until then it runs at every engine start.

> **Only the smoke-test model exists in this repository**
> (`models/hushnet-smoke-lite.hwnn`). It is deliberately not named
> `hushnet-lite.hwnn`, so `auto` ignores it and uses the classic filters.
> Train the real models ([phase3.md](phase3.md)) and copy them as
> `models\hushnet.hwnn` and `models\hushnet-lite.hwnn`. You can force any
> file with `--model <file>`.

## Build

```powershell
tools\build-all.ps1          # tests + release binaries + test-signed driver
```

## Test

```powershell
cargo test --release                  # 99 tests (83 engine, 16 model incl. PyTorch parity)
cargo clippy --release --all-targets  # 0 warnings
driver\test\run.cmd                   # driver ring consumer, MSVC (run.sh on Linux/WSL)
```

New unit tests in Phase 4:

- **Echo removal:** a steady sound is barely touched, a T60 tail loses ≥ 8 dB, the floor holds, and the stage returns to exact identity when off.
- **AGC:** quiet and loud speech reach −20 dBFS, noise never raises the gain, a closed gate removes the boost, the peak guard prevents clipping, and gain changes are smooth.
- **Gate:** floor, a 1 ms attack, hysteresis and hold, and a gradual release.
- **Wiener voice probability:** above 0.9 on voice and below 0.1 on noise.
- **Model selection:** each branch of the rule, file search order, and rejection of a wrong size class or wrong STFT settings.
- **Chain:** noise is removed and never boosted in every mode; stronger modes remove more; toggling features mid-stream doesn't click; the neural chain produces finite, bounded output; bypass delays the input exactly, with the model loaded too.

## Run

Offline, on any WAV:

```powershell
target\release\hushwave-cli.exe noisy.wav clean.wav --mode balanced
target\release\hushwave-cli.exe noisy.wav clean.wav --model models\hushnet.hwnn --no-echo --no-agc
target\release\hushwave-cli.exe noisy.wav clean.wav --model dsp
```

The CLI prints which suppressor ran and why.

Benchmark (shows the model selection on this machine):

```powershell
target\release\hushwave-bench.exe
target\release\hushwave-bench.exe --model models\hushnet.hwnn
target\release\hushwave-bench.exe --live                 # mic -> headphones
target\release\hushwave-bench.exe --live --virtual-mic   # mic -> Hushwave Mic
```

Live (use headphones):

```powershell
target\release\hushwave-monitor.exe                      # mic -> headphones
target\release\hushwave-monitor.exe --virtual-mic        # mic -> Hushwave Mic
```

Keys (each followed by Enter): `o` turns processing on or off, `1`/`2`/`3`
select Light/Balanced/Max, `e` toggles echo removal, `a` toggles auto
volume, and `q` quits. The status line shows the suppressor, voice
probability, AGC and gate gain, noise removed, CPU, RAM and latency.

## Measured on the development PC (12 logical CPUs)

| Check | Result |
|---|---|
| Offline chain, DSP suppressor | 36 µs per frame, 0.06 % of the machine, 8 MB RAM (now 70 µs, see [classic-dsp.md](classic-dsp.md)) |
| Offline chain, smoke lite model | 79 µs per frame, 0.10 % of the machine |
| Synthetic noisy voice, Balanced, DSP | voice −22.8 → −19.9 dBFS (AGC target −20); voice-to-noise 12.5 → 35.4 dB |

The live path (microphone → Hushwave Mic) has not been run yet: the driver
needs test-signing mode, which requires Secure Boot to be off (see
[signing.md](signing.md)).
