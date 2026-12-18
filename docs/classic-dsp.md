# Classic noise suppression (no AI)

Hushwave's default since 2026-12-16: no neural model, no training, no GPU.
It runs whenever no model file is installed (`--model dsp` forces it in the
command-line tools). The neural path still exists and takes over if
`models\hushnet.hwnn` or `models\hushnet-lite.hwnn` is present.

```
80 Hz high-pass → hum remover → click reducer ─┐
                                 (detects)     │
                  STFT → click reducer → OM-LSA filter → echo removal → … gate
```

| Stage | File | Method |
|---|---|---|
| Hum remover | `engine/src/dsp/hum.rs` | Folds the input onto one mains cycle (50 or 60 Hz, found automatically), keeps the overtones that stay constant, up to 3 kHz, and subtracts their waveform. Learns in pauses; during speech only the phase is followed. |
| Click reducer | `engine/src/dsp/clicks.rs` | Finds bursts that start within 1 ms and die away at once, and limits them to the sound level just before the click. Click frames cannot open the noise gate. |
| Noise filter | `engine/src/dsp/omlsa.rs` | OM-LSA gain (Cohen & Berdugo 2001), noise estimate driven by speech presence (Gerkmann & Hendriks 2012), cepstral smoothing against musical noise (Breithaupt et al. 2008). |
| Glue | `engine/src/suppressor.rs` (`ClassicSuppressor`) | |

None of the stages adds delay: the engine stays at 12.5 ms.

| Mode | Noise filter floor | Click reduction up to |
|---|---|---|
| Light | −10 dB | 10 dB |
| Balanced | −20 dB | 20 dB |
| Max | −35 dB | 30 dB |

The noise gate adds its own reduction in pauses.

## Measured

`hushwave-bench --quality` on four clean recordings made with the Windows
text-to-speech voices David and Zira, mixed with six synthetic noises at 0, 5
and 15 dB SNR; Balanced mode, echo removal on, auto volume off. "Old" is the
Wiener filter used until phase 6.

| Noise | ESTOI in → old → **new** | fwSNRseg in → old → **new** | Noise removed in pauses, old → **new** |
|---|---|---|---|
| Hiss | 0.76 → 0.70 → **0.82** | 7.4 → 6.1 → **11.0** | 37 → **37** dB |
| Fan | 0.60 → 0.59 → **0.65** | 3.6 → 5.0 → **7.5** | 23 → **33** dB |
| Mains hum | 0.71 → 0.65 → **0.97** | 12.2 → 6.0 → **20.7** | 38 → **52** dB |
| Traffic | 0.66 → 0.63 → **0.69** | 5.5 → 5.3 → **8.3** | 13 → **18** dB |
| Keyboard | 0.89 → 0.80 → **0.91** | 27.6 → 7.7 → **22.3** | 8 → **25** dB |
| Office (fan + hum + typing) | 0.61 → 0.60 → **0.66** | 4.2 → 5.0 → **7.6** | 20 → **27** dB |
| **Average** | 0.71 → 0.66 → **0.79** | 10.1 → 5.8 → **12.9** | 23 → **32** dB |
| Clean voice, no noise | 1.00 → 0.89 → **0.99** | 35.0 → 10.6 → **25.6** | |

ESTOI is intelligibility (0..1), fwSNRseg is a quality measure in dB; both
are explained in `engine/src/quality.rs`.

## Echo removal

`engine/src/dsp/dereverb.rs` runs after the noise suppression, with or without
a model. It measures the room while the user talks, in five frequency bands:
how fast sound dies away, and how loud the echo is compared with the voice. A
dry room measures about −30 dB and is left alone; a hall about −10 dB. It
learns a room within a few seconds of speech and follows a move to another
one. The measurement ignores noise suppression beyond 20 dB, so every mode
sees the same room. Until 2026-12-16 it assumed a reverberation time of 0.45 s
everywhere ("old" below).

Simulated rooms (image-source method; reverberation time and distance to the
microphone in brackets), same voices, hiss 35 dB below the voice, Balanced.
The target is the voice with its first 50 ms of reflections.

| Room | ESTOI in → old → **new** | fwSNRseg in → old → **new** | Echo removed after words, old → **new** |
|---|---|---|---|
| Bedroom (0.3 s, 35 cm) | 0.94 → 0.94 → **0.94** | 20.1 → 15.1 → **18.3** | 13 → **10** dB |
| Office (0.5 s, 60 cm) | 0.85 → 0.88 → **0.88** | 15.2 → 14.5 → **15.4** | 9 → **8** dB |
| Bare room (0.9 s, 80 cm) | 0.67 → 0.71 → **0.72** | 9.0 → 11.4 → **11.4** | 6 → **7** dB |
| Hall (1.3 s, 1.3 m) | 0.61 → 0.65 → **0.67** | 7.5 → 10.3 → **10.4** | 6 → **8** dB |
| Clean voice, no room | 1.00 → 0.97 → **0.99** | 35.0 → 15.9 → **25.6** | |

## Background voices

`engine/src/dsp/focus.rs`, the "Background voices" switch in the app (off by
default: it expects one person per microphone). It learns how loud the user's
voice reaches the microphone and turns down voices that stay well below that
level; the noise gate and auto volume then treat them as noise. There is no
model, so it judges closeness, not identity. Reduction: 12 dB (Light), 20 dB
(Balanced), 30 dB (Max), plus the gate.

Measured with `hushwave-bench --talkers`: the user speaks, is silent for 8 s
and speaks again while somebody else talks in the room without a break. Every
phrase of both has its own loudness (8 dB range). Balanced.

| The other person | Time muted between the user's words | User's voice frames cut (switch off → on) |
|---|---|---|
| 10 dB quieter, 1.5 m away | 21 % | 1.3 → 1.7 % |
| 15 dB quieter, 2 m | 88 % | 1 → 2.6 % |
| 15 dB quieter, 3 m, bare room | 94 % | 1 → 2.9 % |
| 20 dB quieter, 2.5 m | 95 % | 1 → 2.1 % |
| 25 dB quieter, 2.5 m | 99 % | 1 → 2.0 % |

With synthetic voices not used for tuning: 10 %, 90 %, 93 %, 96 %, 100 %.

Behaviour to know:

- The user has to speak for a second or two first; until then everything
  passes.
- The closer the microphone, the better. Somebody as loud as the user at the
  microphone (next to them, or a loud TV nearby) is not removed.
- While the user talks, other voices stay audible underneath.
- After moving away from the microphone or lowering its volume a lot, the
  voice can be muted at first. Switching "Background voices" off and on finds
  it at once; otherwise it takes some minutes of speech.

Cost: about 70 µs per 10 ms frame for the whole chain on an i5-12400F (36 µs with
the old filter), 0.09 % of the machine, 8 MB RAM.

Limits:

- The test noises are synthetic and the constants were tuned on them and on
  the same four recordings. A synthetic voice that was not used for tuning
  improves too (Balanced ESTOI 0.64 → 0.75). A live try on a real microphone
  (2026-12-16) was confirmed by ear only; real rooms, keyboards and
  microphones have not been measured. Use `--speech` and `--noise` with own
  recordings to do that.
- Music and barking are not removed, and other people's voices only as
  described under Background voices.
- A key pressed while speaking is only lowered to the level of the voice.
- Initial p/t/k sounds after a pause can be slightly softened.
- In a room with hardly any echo, echo removal still changes the voice
  slightly, and more warble is left on the remaining noise than without it.

## Test

```powershell
cargo test --release -p hushwave-engine
target\release\hushwave-bench.exe --talkers
target\release\hushwave-bench.exe --quality --model dsp
target\release\hushwave-bench.exe --quality --model dsp --speech C:\my\clean-voice.wav --noise C:\my\noises --save C:\my\listen
target\release\hushwave-cli.exe --model dsp noisy.wav clean.wav
```

`--quality` options: `--speech` / `--noise` (WAV file or folder),
`--snr 0,5,15`, `--save <folder>` (writes every mixture and result),
`--no-echo-removal`.
