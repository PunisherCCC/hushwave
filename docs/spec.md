# Project: Hushwave — AI microphone noise cancellation for Windows

## Goal
Build a lightweight desktop app, similar to Krisp, that removes background noise from the user's
microphone in real time and exposes the clean audio as a virtual microphone named "Hushwave Mic".
Any app (Zoom, Discord, Teams, OBS, games) can select it. Microphone only: there is NO speaker /
incoming-audio processing anywhere in this project.

The user must install nothing except our single installer. No VB-Cable, no third-party apps,
no runtimes (no .NET, no Python, no Electron, no WebView).

## Target platform
- Windows 10 (1903+) and Windows 11, x64 first. ARM64 later.
- Design the audio engine so macOS / Linux ports are possible later, but do not build them now.

## Tech stack (mandatory)
| Part | Technology |
|---|---|
| Audio engine and model inference | Rust (stable) |
| UI | Rust + Slint with the software renderer (zero GPU usage) |
| Virtual microphone driver | C++ (WDK, kernel-mode virtual audio device based on the SysVAD / Simple Audio Sample pattern) |
| Engine ↔ driver communication | Lock-free shared-memory ring buffer between user mode and the driver |
| Model training (NOT shipped) | Python + PyTorch |
| Installer | WiX (MSI) that installs the app and the driver together |

Allowed Rust crates: `windows` (WASAPI, COM), `slint`, `serde`/`toml` for config, `log`.
Do NOT use ONNX Runtime, tract, candle, or any ML runtime: write the neural network inference
yourself in Rust (matrix ops, GRU, conv, activations) with SIMD (AVX2 + SSE fallback,
runtime-detected).

## Performance targets (hard requirements)
- CPU: ≤ 3% total on a 4-core / 8-thread CPU (e.g. Intel Core i5 8th gen) while active
- RAM: ≤ 35 MB total for the whole app
- GPU: 0% (inference on CPU only, software-rendered UI)
- End-to-end latency: ≤ 20 ms
- Zero audio dropouts: no allocations, locks, logging, or syscalls inside the real-time audio thread
- App idle with the window closed (tray only): ~0% CPU

## Audio pipeline
1. Capture the selected physical microphone via WASAPI (shared mode, event-driven).
2. Convert to 48 kHz mono f32 (write our own high-quality resampler and channel downmix).
3. Process in 10 ms frames (480 samples).
4. Processing chain, in order:
   a. DC removal / high-pass filter (80 Hz)
   b. Neural noise suppression (main model)
   c. Dereverberation (removes room echo; same model, trained for it)
   d. Automatic gain control (keeps voice at a steady level, never boosts noise)
   e. Soft noise gate driven by the model's voice-activity output
5. Write the result into the shared ring buffer → the driver presents it as "Hushwave Mic".
6. If the engine stops or crashes, the virtual mic outputs silence (never garbage or loud noise).

## Neural network model
- Architecture inspired by DeepFilterNet (ERB-band gains + deep filtering on low frequencies)
  and RNNoise (GRU-based, very small). Target 1–2M parameters, ≤ 8 MB weights.
- Outputs per frame: spectral gains/filter + voice activity probability.
- Three strength modes: Light (removes steady hum and fans), Balanced (default, keeps the voice
  natural), Max (removes almost everything). Implement them as different gain floors / post-
  processing of the same model, not three separate models.
- "Lite" fallback mode with a smaller model for weak CPUs (auto-selected if a benchmark at
  first launch shows the main model would exceed 5% CPU).

### Training pipeline (Python, separate folder `training/`)
- Datasets (all free): LibriTTS, VCTK, Microsoft DNS Challenge (clean speech + noise),
  DEMAND, MUSAN, FSD50K, plus room impulse responses for reverb.
- On-the-fly mixing: random SNR −5…+30 dB, random reverb, random gain, random EQ,
  keyboard / mouse click augmentation.
- Loss: multi-resolution STFT loss + spectral convergence; validate with PESQ, STOI, DNSMOS.
- Export: a custom compact binary weight format with a version header, plus a Python script
  that verifies the Rust inference matches PyTorch output (max error < 1e-4).
- Must train on a single consumer GPU (RTX 3060 12 GB) in under ~7 days.

## Virtual microphone driver (C++)
- Kernel-mode virtual capture device, visible in Windows Sound settings as "Hushwave Mic".
- Formats: 48 kHz, 16-bit and 32-bit float, mono and stereo (duplicate mono).
- Reads audio from the shared ring buffer written by the engine.
- Must be stable: no BSOD under any input; validate with Driver Verifier.
- Provide two build configurations:
  1. Test-signed (for personal use; document how to enable test-signing mode)
  2. Production (ready for Microsoft attestation signing with an EV certificate)

## UI (Slint, English only)
Dark theme, single compact window (~560 px wide), plus a system tray icon.

Layout, top to bottom:
1. Header: app logo (teal rounded square with a sine-wave icon), name "Hushwave", small
   "AI Pro" badge, icons for stats, settings, and close (close = minimize to tray).
2. Hero row: a large circular power button (teal ring when active, gray when off, label
   "Active" / "Off") next to a live waveform canvas that shows the noisy input as a thin gray
   line and the clean output as a thicker teal line, with a small legend.
3. Stats row, 4 tiles: Noise removed (dB), Latency (ms), CPU (%), RAM (MB) — live values.
4. Microphone card: mic icon, "Microphone" label, on/off toggle, input device dropdown.
5. Noise reduction card: segmented control Light / Balanced / Max with a one-line
   description of the selected mode.
6. Feature chips: "Echo removal", "Auto volume" (toggleable), "Background voices"
   (disabled, labeled as coming soon).
7. Footer status line with a status dot: e.g. "Hushwave Mic" is ready in Zoom, Discord, and
   Teams; or a clear error such as "Microphone disconnected. Reconnect it or pick another."

Colors: window #2C2C2C, cards rgba(255,255,255,0.04) with 0.5 px #444444 borders, primary text
#EFEFEF, secondary text #B3B3B3, accent teal #1D9E75 / #5DCAA5, dark teal #04342C / #0F6E56.
No gradients, shadows, or glow. Sentence case for all labels. Smooth 150 ms toggle animations.
The waveform must update at ≤ 30 fps and stop rendering entirely when the window is hidden.

Tray icon: teal when active, gray when off. Right-click menu: On/Off, strength mode,
Open Hushwave, Quit. Left-click opens the window.

## Settings (stored in %APPDATA%\Hushwave\config.toml)
- Input device, strength mode, echo removal on/off, auto volume on/off
- Start with Windows (on by default), start minimized to tray
- Hotkey to toggle noise cancellation (default Ctrl+Alt+H)
- Auto-reconnect when the microphone is unplugged and plugged back in

## Project structure
hushwave/
  engine/        Rust: WASAPI capture, resampler, DSP chain, ring buffer, real-time thread
  model/         Rust: from-scratch inference (GRU, conv, ERB, deep filter), SIMD kernels
  app/           Rust: Slint UI, tray, settings, hotkey, engine control
  driver/        C++: virtual microphone driver + INF
  training/      Python: data pipeline, model, training, export, parity tests
  installer/     WiX MSI project
  docs/          build guide, signing guide, architecture notes

## Build phases (deliver and test each phase before starting the next)
1. Engine: mic capture → classic DSP noise reduction (spectral Wiener filter) → playback to
   headphones for testing. Measure latency and CPU.
2. Virtual microphone driver + shared ring buffer. "Hushwave Mic" works in Discord / Zoom.
3. Training pipeline + first trained model + Rust inference with parity tests.
4. Replace the DSP filter with the neural model; add dereverberation, AGC, noise gate, modes.
5. Slint UI, tray, settings, hotkey, auto-reconnect.
6. Installer, crash recovery, logging (outside the audio thread), Driver Verifier pass.
7. Later (separate phase): background voice suppression with optional voice enrollment.

## Quality requirements
- Unit tests for every DSP block and every neural network layer.
- A benchmark binary that reports CPU %, RAM, and latency on the current machine.
- An offline CLI tool: `hushwave-cli input.wav output.wav --mode balanced` for quality testing.
- Clear error handling: no panics in release builds; the engine restarts itself if it fails.
- Code comments and docs in English.

## How to work
- Start with phase 1. Before writing code, show me the architecture and the module/file list
  for the phase, then implement it fully.
- Never leave placeholders or TODOs in delivered code.
- After each phase, tell me exactly how to build, run, and test it.