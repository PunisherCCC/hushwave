//! Objective quality measurement: mixes clean speech with known noise, runs
//! the processing chain and scores the result against the clean original.
//!
//! Used by `hushwave-bench --quality` to show that a change to the noise
//! suppression helps. Offline only; nothing here runs on an audio thread.
//!
//! | Score | Meaning | Better |
//! |---|---|---|
//! | ESTOI | intelligibility, 0..1 (Jensen & Taal, IEEE TASLP 2016) | higher |
//! | fwSNRseg | frequency-weighted segmental SNR in dB; tracks perceived quality (Hu & Loizou, IEEE TASLP 2008) | higher |
//! | noise removed | level drop in the speech pauses, in dB | higher |
//! | voice change | level change of the voice itself, in dB | near 0 |
//! | echo removed | level drop in the 400 ms after the voice stops, in dB | higher |

use crate::consts::SAMPLE_RATE;
use crate::dsp::biquad::HighPass;
use crate::dsp::complex::Complex;
use crate::dsp::fft::RealFft;
use crate::dsp::resampler::resample_offline;
use core::f64::consts::PI;

/// Samples per 10 ms level frame.
const LEVEL_FRAME: usize = SAMPLE_RATE as usize / 100;
/// Start of every file that is not scored: the filters are still learning.
pub const SETTLE_SECONDS: f32 = 1.5;
/// Frames this far below the loudest speech frame are not speech.
const ACTIVE_BELOW_PEAK_DB: f32 = 35.0;
/// Frames this far below it are pauses.
const PAUSE_BELOW_PEAK_DB: f32 = 55.0;
/// Distance a pause frame keeps from any non-pause frame: the gate's hold
/// and release after a word are not "noise left over".
const PAUSE_GUARD_FRAMES: usize = 40;

/// Synthetic noises with the character of common microphone noise.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoiseKind {
    /// Broadband hiss of a cheap microphone.
    Hiss,
    /// Fan or air conditioner: low-frequency rush plus a blade tone.
    Fan,
    /// 50 Hz mains hum with a buzz of overtones, drifting slightly.
    Hum,
    /// Road noise that slowly swells and fades.
    Traffic,
    /// Keyboard typing: short clicks, nothing in between.
    Keyboard,
    /// Fan, hum and typing together.
    Office,
}

impl NoiseKind {
    pub const ALL: [NoiseKind; 6] = [
        NoiseKind::Hiss,
        NoiseKind::Fan,
        NoiseKind::Hum,
        NoiseKind::Traffic,
        NoiseKind::Keyboard,
        NoiseKind::Office,
    ];

    pub fn name(self) -> &'static str {
        match self {
            NoiseKind::Hiss => "hiss",
            NoiseKind::Fan => "fan",
            NoiseKind::Hum => "hum",
            NoiseKind::Traffic => "traffic",
            NoiseKind::Keyboard => "keyboard",
            NoiseKind::Office => "office",
        }
    }

    /// `samples` of this noise at 48 kHz with unit RMS (typing: unit RMS
    /// while a click sounds).
    pub fn generate(self, samples: usize, seed: u32) -> Vec<f32> {
        let mut rng = Rng::new(seed);
        let mut x = match self {
            NoiseKind::Hiss => (0..samples).map(|_| rng.gauss()).collect(),
            NoiseKind::Fan => fan(samples, &mut rng),
            NoiseKind::Hum => hum(samples, &mut rng),
            NoiseKind::Traffic => traffic(samples, &mut rng),
            NoiseKind::Keyboard => keyboard(samples, &mut rng),
            NoiseKind::Office => {
                let parts = [NoiseKind::Fan, NoiseKind::Hum, NoiseKind::Keyboard];
                let gains = [0.8, 0.5, 1.0];
                let mut sum = vec![0.0f32; samples];
                for (i, (p, g)) in parts.iter().zip(gains).enumerate() {
                    let part = p.generate(samples, seed.wrapping_add(i as u32 + 1));
                    for (s, v) in sum.iter_mut().zip(part) {
                        *s += g * v;
                    }
                }
                sum
            }
        };
        normalize_active(&mut x);
        x
    }
}

/// Rooms for testing echo removal: size, reverberation and how far the
/// speaker sits from the microphone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Room {
    /// Small furnished bedroom, microphone close by.
    Bedroom,
    /// Typical office room, laptop microphone.
    Office,
    /// Bare room with hard walls.
    Bare,
    /// Large hall, microphone further away.
    Hall,
}

/// Part of a room's response that belongs to the voice: the direct sound and
/// the first 50 ms of reflections. The rest is heard as echo.
const EARLY_SECONDS: f32 = 0.050;

impl Room {
    pub const ALL: [Room; 4] = [Room::Bedroom, Room::Office, Room::Bare, Room::Hall];

    pub fn name(self) -> &'static str {
        match self {
            Room::Bedroom => "bedroom",
            Room::Office => "office room",
            Room::Bare => "bare room",
            Room::Hall => "hall",
        }
    }

    /// Size in metres, reverberation time below / above 1.5 kHz in seconds,
    /// distance to the microphone in metres.
    fn geometry(self) -> ([f32; 3], f32, f32, f32) {
        match self {
            Room::Bedroom => ([3.6, 3.1, 2.5], 0.30, 0.22, 0.35),
            Room::Office => ([5.2, 4.1, 2.7], 0.50, 0.38, 0.6),
            Room::Bare => ([6.1, 4.7, 2.9], 0.90, 0.65, 0.8),
            Room::Hall => ([11.0, 8.2, 4.1], 1.30, 0.80, 1.3),
        }
    }

    /// Impulse response from the image-source method (Allen & Berkley, JASA
    /// 1979), starting at the direct sound, which has level 1.
    fn impulse_response(self, distance: f32) -> Vec<f32> {
        const SOUND: f32 = 343.0;
        let (size, low, high, _) = self.geometry();
        let mic = [0.43 * size[0], 0.37 * size[1], 0.29 * size[2] + 0.3];
        let side = distance / 3f32.sqrt();
        let src = [mic[0] + side, mic[1] + side, mic[2] + side];
        let volume = size[0] * size[1] * size[2];
        let surface = 2.0 * (size[0] * size[1] + size[1] * size[2] + size[0] * size[2]);
        // Eyring: wall reflection factor that gives the reverberation time.
        let ln_beta = |t60: f32| -0.161 * volume / (surface * t60) / 2.0;
        let response = |t60: f32| {
            let len = (t60 * SAMPLE_RATE as f32) as usize;
            let reach = len as f32 / SAMPLE_RATE as f32 * SOUND + distance;
            let mut h = vec![0.0f32; len];
            let count = |i: usize| (reach / (2.0 * size[i])).ceil() as i32;
            let offset = |i: usize, n: i32, flip: i32| {
                2.0 * n as f32 * size[i] + (1 - 2 * flip) as f32 * src[i] - mic[i]
            };
            for (nx, fx) in (-count(0)..=count(0)).flat_map(|n| [(n, 0), (n, 1)]) {
                let x = offset(0, nx, fx);
                for (ny, fy) in (-count(1)..=count(1)).flat_map(|n| [(n, 0), (n, 1)]) {
                    let y = offset(1, ny, fy);
                    if x * x + y * y > reach * reach {
                        continue;
                    }
                    for (nz, fz) in (-count(2)..=count(2)).flat_map(|n| [(n, 0), (n, 1)]) {
                        let z = offset(2, nz, fz);
                        let d = (x * x + y * y + z * z).sqrt();
                        let at = ((d - distance) / SOUND * SAMPLE_RATE as f32).round() as usize;
                        if at < len {
                            let hits =
                                (2 * nx - fx).abs() + (2 * ny - fy).abs() + (2 * nz - fz).abs();
                            h[at] += distance / d * (ln_beta(t60) * hits as f32).exp();
                        }
                    }
                }
            }
            h
        };
        // Hard materials reflect low sounds longer than high ones.
        let (low, high) = (response(low), response(high));
        let a = pole(1500.0);
        let (mut l, mut h) = (0.0f32, 0.0f32);
        let mut out: Vec<f32> = (0..low.len())
            .map(|i| {
                let hi = high.get(i).copied().unwrap_or(0.0);
                l += a * (low[i] - l);
                h += a * (hi - h);
                l + hi - h
            })
            .collect();
        // All reflections are positive here, which piles up sub-bass no real
        // room has (Allen & Berkley filter it out as well).
        HighPass::new(100.0, SAMPLE_RATE as f32).process(&mut out);
        out
    }

    /// `voice` as the microphone hears it in this room, and the same without
    /// the echo (direct sound and early reflections only).
    pub fn apply(self, voice: &[f32]) -> (Vec<f32>, Vec<f32>) {
        let full = self.impulse_response(self.geometry().3);
        let cut = (EARLY_SECONDS * SAMPLE_RATE as f32) as usize;
        let fade = SAMPLE_RATE as usize / 200;
        let mut early = full[..cut.min(full.len())].to_vec();
        let n = early.len();
        for (i, v) in early[n - fade..].iter_mut().enumerate() {
            *v *= 1.0 - i as f32 / fade as f32;
        }
        (convolve(voice, &full), convolve(voice, &early))
    }
}

/// Other people talking in the same room: `voice` from `distance` metres
/// away, with the room's echo.
pub fn background_talker(voice: &[f32], room: Room, distance: f32) -> Vec<f32> {
    convolve(voice, &room.impulse_response(distance))
}

/// Give every phrase its own loudness, up to `range_db` quieter: people do not
/// talk as evenly as a speech synthesizer.
pub fn vary_loudness(voice: &mut [f32], range_db: f32, seed: u32) {
    let mut rng = Rng::new(seed);
    let peak = voice.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    let (mut gain, mut quiet) = (1.0f32, usize::MAX);
    for frame in voice.chunks_mut(LEVEL_FRAME) {
        if frame.iter().all(|v| v.abs() < peak * 0.003) {
            quiet = quiet.saturating_add(1);
        } else {
            if quiet > 15 {
                gain = 10f32.powf(-rng.range(0.0, range_db) / 20.0);
            }
            quiet = 0;
        }
        frame.iter_mut().for_each(|v| *v *= gain);
    }
}

/// Share (0..1) of the time between the user's words in which what is left is
/// at least 12 dB quieter than `heard`.
pub fn others_muted(clean: &[f32], heard: &[f32], output: &[f32]) -> f32 {
    let levels: Vec<f32> = clean.chunks(LEVEL_FRAME).map(|f| db(power(f))).collect();
    let peak = levels.iter().fold(-200.0f32, |m, &v| m.max(v));
    let loud = heard.chunks(LEVEL_FRAME).map(|f| db(power(f)));
    let loud: Vec<f32> = loud.collect();
    let top = loud
        .iter()
        .zip(&levels)
        .filter(|(_, &l)| l < peak - PAUSE_BELOW_PEAK_DB)
        .fold(-200.0f32, |m, (&h, _)| m.max(h));
    let (mut muted, mut n) = (0usize, 0usize);
    for (f, y) in output.chunks(LEVEL_FRAME).enumerate() {
        let lo = f.saturating_sub(PAUSE_GUARD_FRAMES);
        let quiet = |l: &f32| *l < peak - PAUSE_BELOW_PEAK_DB;
        if f < levels.len() && levels[lo..=f].iter().all(quiet) && loud[f] > top - 20.0 {
            n += 1;
            muted += (db(power(y)) < loud[f] - 12.0) as usize;
        }
    }
    muted as f32 / n.max(1) as f32
}

/// Share (0..1) of the voice's frames that came out more than 6 dB too
/// quiet: words cut off. Only frames within 25 dB of the loudest count.
pub fn words_cut(clean: &[f32], output: &[f32]) -> f32 {
    let levels: Vec<f32> = clean.chunks(LEVEL_FRAME).map(|f| db(power(f))).collect();
    let peak = levels.iter().fold(-200.0f32, |m, &v| m.max(v));
    let (mut cut, mut n) = (0usize, 0usize);
    for (y, l) in output.chunks(LEVEL_FRAME).zip(levels) {
        if l > peak - 25.0 {
            n += 1;
            cut += (db(power(y)) < l - 6.0) as usize;
        }
    }
    cut as f32 / n.max(1) as f32
}

/// First `x.len()` samples of the convolution of `x` and `h`.
fn convolve(x: &[f32], h: &[f32]) -> Vec<f32> {
    let len = (2 * h.len()).next_power_of_two();
    let block = len - h.len();
    let mut out = vec![0.0f32; x.len() + len];
    if let Ok(mut fft) = RealFft::new(len) {
        let mut buf = vec![0.0f32; len];
        buf[..h.len()].copy_from_slice(h);
        let mut hs = vec![Complex::ZERO; len / 2 + 1];
        let mut xs = hs.clone();
        fft.forward(&buf, &mut hs);
        for (i, part) in x.chunks(block).enumerate() {
            buf.fill(0.0);
            buf[..part.len()].copy_from_slice(part);
            fft.forward(&buf, &mut xs);
            for (a, b) in xs.iter_mut().zip(&hs) {
                *a *= *b;
            }
            fft.inverse(&xs, &mut buf);
            for (o, v) in out[i * block..].iter_mut().zip(&buf) {
                *o += v;
            }
        }
    }
    out.truncate(x.len());
    out
}

/// Small deterministic random generator (xorshift32).
struct Rng(u32);

impl Rng {
    fn new(seed: u32) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9) | 1)
    }

    /// Uniform in `[0, 1)`.
    fn uniform(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        (self.0 >> 8) as f32 / (1u32 << 24) as f32
    }

    fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.uniform()
    }

    /// Approximately Gaussian, unit variance (sum of 12 uniforms).
    fn gauss(&mut self) -> f32 {
        (0..12).map(|_| self.uniform()).sum::<f32>() - 6.0
    }
}

/// One-pole low-pass coefficient for `cutoff` Hz.
fn pole(cutoff: f32) -> f32 {
    1.0 - (-2.0 * core::f32::consts::PI * cutoff / SAMPLE_RATE as f32).exp()
}

fn fan(samples: usize, rng: &mut Rng) -> Vec<f32> {
    let (a, b) = (pole(250.0), pole(2500.0));
    let (mut low, mut mid) = (0.0f32, 0.0f32);
    (0..samples)
        .map(|i| {
            let w = rng.gauss();
            low += a * (w - low);
            mid += b * (w - mid);
            let t = i as f64 / SAMPLE_RATE as f64;
            let blade = (2.0 * PI * 187.0 * t).sin() as f32;
            let wobble = 1.0 + 0.15 * (2.0 * PI * 1.7 * t).sin() as f32;
            (low * 6.0 + mid + 0.02 * w + 0.25 * blade) * wobble
        })
        .collect()
}

fn hum(samples: usize, rng: &mut Rng) -> Vec<f32> {
    // Rectifier buzz: odd and even overtones, falling by about 4 dB/octave.
    let parts: Vec<(f64, f32)> = (1..=40)
        .map(|h| {
            let odd = if h % 2 == 1 { 0.6 } else { 1.0 };
            let amp = odd * (h as f32).powf(-0.7);
            (rng.uniform() as f64 * 2.0 * PI, amp)
        })
        .collect();
    let mut phase = 0.0f64;
    (0..samples)
        .map(|i| {
            let t = i as f64 / SAMPLE_RATE as f64;
            let f = 50.02 + 0.015 * (2.0 * PI * 0.05 * t).sin();
            phase += 2.0 * PI * f / SAMPLE_RATE as f64;
            parts
                .iter()
                .enumerate()
                .map(|(i, (p0, amp))| amp * ((i + 1) as f64 * phase + p0).sin() as f32)
                .sum::<f32>()
                + 0.03 * rng.gauss()
        })
        .collect()
}

fn traffic(samples: usize, rng: &mut Rng) -> Vec<f32> {
    let (a, b) = (pole(120.0), pole(900.0));
    let (mut low, mut mid) = (0.0f32, 0.0f32);
    (0..samples)
        .map(|i| {
            let w = rng.gauss();
            low += a * (w - low);
            mid += b * (w - mid);
            let t = i as f64 / SAMPLE_RATE as f64;
            let swell = 0.6 + 0.4 * (2.0 * PI * 0.23 * t).sin() as f32;
            (low * 5.0 + mid * 2.0) * swell
        })
        .collect()
}

fn keyboard(samples: usize, rng: &mut Rng) -> Vec<f32> {
    let mut x = vec![0.0f32; samples];
    let sr = SAMPLE_RATE as f32;
    let mut at = rng.range(0.05, 0.2) * sr;
    while (at as usize) < samples {
        let loud = rng.range(0.5, 1.0);
        // Key down, then the quieter key release.
        let down = at as usize;
        let up = down + (rng.range(0.06, 0.11) * sr) as usize;
        for (start, gain) in [(down, loud), (up, loud * 0.45)] {
            let tones: Vec<(f32, f32, f32)> = (0..4)
                .map(|_| {
                    (
                        rng.range(1200.0, 7000.0),
                        rng.range(0.3, 1.0),
                        rng.range(0.0, core::f32::consts::TAU),
                    )
                })
                .collect();
            let decay = rng.range(0.002, 0.006) * sr;
            let thud = rng.range(120.0, 260.0);
            for (i, s) in x.iter_mut().skip(start).take(2400).enumerate() {
                let t = i as f32 / sr;
                let attack = (i as f32 / 12.0).min(1.0);
                let ring: f32 = tones
                    .iter()
                    .map(|(f, a, p)| a * (2.0 * core::f32::consts::PI * f * t + p).sin())
                    .sum();
                let body = 0.5 * (2.0 * core::f32::consts::PI * thud * t).sin();
                *s += gain
                    * attack
                    * ((ring + 1.2 * rng.gauss()) * (-(i as f32) / decay).exp()
                        + body * (-(i as f32) / (0.012 * sr)).exp());
            }
        }
        at += rng.range(0.11, 0.38) * sr;
    }
    x
}

fn power(x: &[f32]) -> f64 {
    x.iter().map(|&v| v as f64 * v as f64).sum::<f64>() / x.len().max(1) as f64
}

fn db(p: f64) -> f32 {
    (10.0 * (p + 1e-20).log10()) as f32
}

/// RMS over the frames within 20 dB of the loudest one: the level of the
/// sound itself, whatever share of the time it is silent.
fn active_rms(x: &[f32]) -> f32 {
    let p: Vec<f64> = x.chunks(LEVEL_FRAME).map(power).collect();
    let peak = p.iter().fold(0.0f64, |m, &v| m.max(v));
    let (sum, n) = p
        .iter()
        .filter(|&&v| v > peak * 0.01)
        .fold((0.0, 0usize), |(s, n), &v| (s + v, n + 1));
    (sum / n.max(1) as f64).sqrt() as f32
}

fn normalize_active(x: &mut [f32]) {
    let g = 1.0 / active_rms(x).max(1e-9);
    for v in x.iter_mut() {
        *v *= g;
    }
}

/// Add `noise` (repeated as needed) to `clean` so that the active speech
/// level is `snr_db` above the active noise level.
pub fn mix(clean: &[f32], noise: &[f32], snr_db: f32) -> Vec<f32> {
    if noise.is_empty() {
        return clean.to_vec();
    }
    let g = active_rms(clean) / active_rms(noise).max(1e-9) * 10f32.powf(-snr_db / 20.0);
    clean
        .iter()
        .zip(noise.iter().cycle())
        .map(|(c, n)| c + g * n)
        .collect()
}

/// A synthetic voice for measurements without recordings: gliding harmonics
/// shaped by changing formants, fricatives, stop bursts and pauses.
pub fn synthetic_voice(seconds: f32) -> Vec<f32> {
    synthetic_talker(seconds, 77, 1.0)
}

/// Like [`synthetic_voice`], another person: other words (`seed`) and another
/// `pitch` (factor).
pub fn synthetic_talker(seconds: f32, seed: u32, pitch: f32) -> Vec<f32> {
    let n = (seconds * SAMPLE_RATE as f32) as usize;
    let sr = SAMPLE_RATE as f32;
    let mut rng = Rng::new(seed);
    let mut out = vec![0.0f32; n];
    let vowels = [
        [730.0f32, 1090.0, 2440.0],
        [270.0, 2290.0, 3010.0],
        [300.0, 870.0, 2240.0],
        [530.0, 1840.0, 2480.0],
        [570.0, 840.0, 2410.0],
    ];
    let mut at = (SETTLE_SECONDS * sr) as usize;
    let mut phase = 0.0f32;
    let mut syllable = 0usize;
    while at < n {
        // Consonant: alternately a fricative and a stop burst.
        let fricative = syllable % 2 == 0;
        let cons = ((if fricative { 0.08 } else { 0.012 }) * sr) as usize;
        let mut prev = 0.0f32;
        for (i, s) in out.iter_mut().skip(at).take(cons).enumerate() {
            let w = rng.gauss();
            let e = (core::f32::consts::PI * i as f32 / cons as f32).sin();
            *s += 0.02 * (w - prev) * e;
            prev = w;
        }
        at += cons;
        // Vowel with a pitch glide and three formants.
        let formants = vowels[syllable % vowels.len()];
        let len = (rng.range(0.12, 0.24) * sr) as usize;
        let f0 = pitch * rng.range(105.0, 190.0);
        for (i, s) in out.iter_mut().skip(at).take(len).enumerate() {
            let x = i as f32 / len as f32;
            let f = f0 * (1.0 + 0.12 * (core::f32::consts::PI * x).sin());
            phase = (phase + f / sr).fract();
            let env = (x * 8.0).min(1.0) * ((1.0 - x) * 5.0).min(1.0);
            let v: f32 = (1..=28)
                .map(|h| {
                    let fh = h as f32 * f;
                    let a: f32 = formants
                        .iter()
                        .zip([1.0f32, 0.5, 0.25])
                        .map(|(c, g)| g / (1.0 + ((fh - c) / 110.0).powi(2)))
                        .sum();
                    a * (2.0 * core::f32::consts::PI * h as f32 * phase).sin()
                })
                .sum();
            *s += 0.09 * env * v;
        }
        at += len;
        syllable += 1;
        at += (if syllable % 5 == 0 { 0.8 } else { 0.03 } * sr) as usize;
    }
    out
}

/// Scores of one processed signal against its clean original.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Scores {
    pub estoi: f32,
    pub fwsegsnr_db: f32,
    pub noise_removed_db: f32,
    pub voice_change_db: f32,
    pub echo_removed_db: f32,
}

impl Scores {
    /// Mean of several results.
    pub fn mean(all: &[Scores]) -> Scores {
        let n = all.len().max(1) as f32;
        let avg = |f: fn(&Scores) -> f32| all.iter().map(f).sum::<f32>() / n;
        Scores {
            estoi: avg(|s| s.estoi),
            fwsegsnr_db: avg(|s| s.fwsegsnr_db),
            noise_removed_db: avg(|s| s.noise_removed_db),
            voice_change_db: avg(|s| s.voice_change_db),
            echo_removed_db: avg(|s| s.echo_removed_db),
        }
    }
}

/// Score `output` against `clean`; `noisy` is the unprocessed mixture. All
/// three are 48 kHz mono and time-aligned. The first
/// [`SETTLE_SECONDS`] are ignored.
pub fn score(clean: &[f32], noisy: &[f32], output: &[f32]) -> Scores {
    let n = clean.len().min(noisy.len()).min(output.len());
    let skip = ((SETTLE_SECONDS * SAMPLE_RATE as f32) as usize).min(n);
    let (clean, noisy, output) = (&clean[skip..n], &noisy[skip..n], &output[skip..n]);

    let levels: Vec<f32> = clean.chunks(LEVEL_FRAME).map(|f| db(power(f))).collect();
    let peak = levels.iter().fold(-200.0f32, |m, &v| m.max(v));
    let quiet: Vec<bool> = levels
        .iter()
        .map(|&l| l < peak - PAUSE_BELOW_PEAK_DB)
        .collect();
    let (mut p_in, mut p_out) = (0.0f64, 0.0f64);
    let (mut t_in, mut t_out) = (0.0f64, 0.0f64);
    let mut since_voice = usize::MAX;
    let (mut cross, mut own) = (0.0f64, 0.0f64);
    for (f, ((c, x), y)) in clean
        .chunks(LEVEL_FRAME)
        .zip(noisy.chunks(LEVEL_FRAME))
        .zip(output.chunks(LEVEL_FRAME))
        .enumerate()
    {
        let lo = f.saturating_sub(PAUSE_GUARD_FRAMES);
        let hi = (f + 5).min(quiet.len());
        if quiet[lo..hi].iter().all(|&q| q) {
            p_in += power(x);
            p_out += power(y);
        }
        if levels[f] > peak - ACTIVE_BELOW_PEAK_DB {
            since_voice = 0;
            for (&a, &b) in c.iter().zip(y) {
                cross += a as f64 * b as f64;
                own += a as f64 * a as f64;
            }
        } else {
            since_voice = since_voice.saturating_add(1);
            if since_voice <= PAUSE_GUARD_FRAMES {
                t_in += power(x);
                t_out += power(y);
            }
        }
    }
    Scores {
        estoi: estoi(clean, output),
        fwsegsnr_db: fwsegsnr(clean, output),
        noise_removed_db: if p_in > 0.0 {
            db(p_in) - db(p_out)
        } else {
            0.0
        },
        voice_change_db: if own > 0.0 {
            db((cross / own).max(0.0).powi(2))
        } else {
            0.0
        },
        echo_removed_db: if t_in > 0.0 {
            db(t_in) - db(t_out)
        } else {
            0.0
        },
    }
}

/// Magnitude-squared band powers of every frame: `[frame][band]`.
fn band_powers(
    x: &[f32],
    win: usize,
    fft_len: usize,
    hop: usize,
    bands: &[(usize, usize)],
) -> Vec<Vec<f64>> {
    let Ok(mut fft) = RealFft::new(fft_len) else {
        return Vec::new();
    };
    let window: Vec<f32> = (0..win)
        .map(|i| (0.5 - 0.5 * (2.0 * PI * (i as f64 + 1.0) / (win as f64 + 1.0)).cos()) as f32)
        .collect();
    let mut buf = vec![0.0f32; fft_len];
    let mut spec = vec![Complex::ZERO; fft_len / 2 + 1];
    let mut out = Vec::new();
    let mut start = 0;
    while start + win <= x.len() {
        for ((b, &v), &w) in buf.iter_mut().zip(&x[start..]).zip(&window) {
            *b = v * w;
        }
        fft.forward(&buf, &mut spec);
        out.push(
            bands
                .iter()
                .map(|&(lo, hi)| spec[lo..hi].iter().map(|c| c.norm_sqr() as f64).sum())
                .collect(),
        );
        start += hop;
    }
    out
}

/// Extended short-time objective intelligibility.
fn estoi(clean: &[f32], output: &[f32]) -> f32 {
    const RATE: u32 = 10_000;
    const WIN: usize = 256;
    const FFT: usize = 512;
    const SEGMENT: usize = 30;
    let c = resample_offline(clean, SAMPLE_RATE, RATE);
    let y = resample_offline(output, SAMPLE_RATE, RATE);
    // 15 one-third-octave bands from 150 Hz.
    let bin = RATE as f32 / FFT as f32;
    let bands: Vec<(usize, usize)> = (0..15)
        .map(|j| {
            let centre = 150.0 * 2f32.powf(j as f32 / 3.0);
            let edge = 2f32.powf(1.0 / 6.0);
            (
                (centre / edge / bin).round() as usize,
                (centre * edge / bin).round() as usize,
            )
        })
        .collect();
    let mut c = band_powers(&c, WIN, FFT, WIN / 2, &bands);
    let mut y = band_powers(&y, WIN, FFT, WIN / 2, &bands);
    // Only frames within 40 dB of the loudest clean frame count.
    let level: Vec<f64> = c.iter().map(|f| f.iter().sum()).collect();
    let peak = level.iter().fold(0.0f64, |m, &v| m.max(v));
    let mut keep = level.iter().map(|&l| l > peak * 1e-4);
    c.retain(|_| keep.next().unwrap_or(false));
    let mut keep = level.iter().map(|&l| l > peak * 1e-4);
    y.retain(|_| keep.next().unwrap_or(false));
    let frames = c.len().min(y.len());
    if frames < SEGMENT {
        return 0.0;
    }
    let mut total = 0.0f64;
    let segments = frames - SEGMENT + 1;
    for m in 0..segments {
        let a = normalized_segment(&c[m..m + SEGMENT]);
        let b = normalized_segment(&y[m..m + SEGMENT]);
        total += a.iter().zip(&b).map(|(x, y)| x * y).sum::<f64>() / SEGMENT as f64;
    }
    (total / segments as f64) as f32
}

/// Band amplitudes of a segment with every band, then every frame,
/// normalised to zero mean and unit length.
fn normalized_segment(frames: &[Vec<f64>]) -> Vec<f64> {
    let (t, b) = (frames.len(), frames[0].len());
    let mut m: Vec<f64> = frames.iter().flatten().map(|p| p.sqrt()).collect();
    let mut unit = |index: &dyn Fn(usize) -> usize, len: usize| {
        let mean = (0..len).map(|i| m[index(i)]).sum::<f64>() / len as f64;
        let norm = (0..len)
            .map(|i| (m[index(i)] - mean).powi(2))
            .sum::<f64>()
            .sqrt()
            .max(1e-12);
        for i in 0..len {
            let v = &mut m[index(i)];
            *v = (*v - mean) / norm;
        }
    };
    for j in 0..b {
        unit(&|i| i * b + j, t);
    }
    for i in 0..t {
        unit(&|j| i * b + j, b);
    }
    m
}

/// Frequency-weighted segmental SNR over 24 mel-spaced bands up to 8 kHz,
/// on speech frames, each band clipped to -10..35 dB.
fn fwsegsnr(clean: &[f32], output: &[f32]) -> f32 {
    const FFT: usize = 1536; // 32 ms
    const BANDS: usize = 24;
    let mel = |f: f32| 2595.0 * (1.0 + f / 700.0).log10();
    let inv = |m: f32| 700.0 * (10f32.powf(m / 2595.0) - 1.0);
    let bin = SAMPLE_RATE as f32 / FFT as f32;
    let (lo, hi) = (mel(80.0), mel(8000.0));
    let edge = |i: usize| (inv(lo + (hi - lo) * i as f32 / BANDS as f32) / bin).round() as usize;
    let bands: Vec<(usize, usize)> = (0..BANDS)
        .map(|b| (edge(b), edge(b + 1).max(edge(b) + 1)))
        .collect();
    let c = band_powers(clean, FFT, FFT, FFT / 4, &bands);
    let y = band_powers(output, FFT, FFT, FFT / 4, &bands);
    let level: Vec<f64> = c.iter().map(|f| f.iter().sum()).collect();
    let peak = level.iter().fold(0.0f64, |m, &v| m.max(v));
    let active = peak * 10f64.powf(-ACTIVE_BELOW_PEAK_DB as f64 / 10.0);
    let (mut sum, mut n) = (0.0f64, 0usize);
    for ((c, y), &l) in c.iter().zip(&y).zip(&level) {
        if l <= active {
            continue;
        }
        let (mut num, mut den) = (0.0, 0.0);
        for (&pc, &py) in c.iter().zip(y) {
            let w = pc.powf(0.1);
            let err = (pc.sqrt() - py.sqrt()).powi(2);
            let snr = 10.0 * (pc / err.max(1e-20)).max(1e-10).log10();
            num += w * snr.clamp(-10.0, 35.0);
            den += w;
        }
        sum += num / den.max(1e-20);
        n += 1;
    }
    (sum / n.max(1) as f64) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn perfect_output_scores_best() {
        let c = synthetic_voice(6.0);
        let s = score(&c, &c, &c);
        assert!(s.estoi > 0.999, "{s:?}");
        assert!(s.fwsegsnr_db > 34.9, "{s:?}");
        assert!(s.voice_change_db.abs() < 1e-3, "{s:?}");
    }

    #[test]
    fn scores_fall_with_more_noise() {
        let c = synthetic_voice(6.0);
        let noise = NoiseKind::Hiss.generate(c.len(), 3);
        let at = |snr| {
            let x = mix(&c, &noise, snr);
            score(&c, &x, &x)
        };
        let (good, bad) = (at(20.0), at(0.0));
        assert!(good.estoi > bad.estoi + 0.1, "{good:?} {bad:?}");
        assert!(good.fwsegsnr_db > bad.fwsegsnr_db + 3.0, "{good:?} {bad:?}");
        assert!(bad.noise_removed_db.abs() < 1e-3);
    }

    #[test]
    fn level_changes_are_reported() {
        let c = synthetic_voice(6.0);
        let x = mix(&c, &NoiseKind::Fan.generate(c.len(), 3), 10.0);
        let y: Vec<f32> = x.iter().map(|v| v * 0.5).collect();
        let s = score(&c, &x, &y);
        assert!((s.noise_removed_db - 6.02).abs() < 0.05, "{s:?}");
        assert!((s.voice_change_db + 6.02).abs() < 0.3, "{s:?}");
    }

    #[test]
    fn noises_are_finite_and_levelled() {
        for k in NoiseKind::ALL {
            let x = k.generate(SAMPLE_RATE as usize * 2, 5);
            assert!(x.iter().all(|v| v.is_finite()));
            assert!((active_rms(&x) - 1.0).abs() < 0.01, "{}", k.name());
        }
    }
}
