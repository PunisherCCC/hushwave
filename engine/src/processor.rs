//! The processing chain and helpers to feed it.
//!
//! Per 10 ms frame at 48 kHz mono (spec order):
//! 1. 80 Hz high-pass (DC / rumble removal)
//! 2. Low-delay STFT analysis
//! 3. Noise suppression: HushNet (full or lite) or, without a model, the
//!    classic filters (mains hum, clicks, OM-LSA). Returns the frame's voice-activity probability.
//! 4. Echo removal: late-reverberation suppression (toggle)
//! 5. Background voices: other people's voices are turned down and count as
//!    noise from here on (toggle, off by default)
//! 6. Synthesis
//! 7. Voice tone (equalizer)
//! 8. Automatic gain control (toggle), boost tied to the gate
//! 9. Soft noise gate driven by the voice-activity probability
//!
//! The strength mode sets the model's attenuation limit and the gate and
//! echo-removal floors (see [`crate::suppressor`]). Nothing in the chain
//! adds delay beyond the STFT's.
//!
//! Turning the processor off cross-fades (150 ms) to the unprocessed input,
//! delayed by the same amount, so toggling never clicks and the latency
//! seen by the receiving app never jumps.

use crate::consts::{FRAME_SECONDS, FRAME_SIZE, HIGHPASS_HZ, NUM_BINS, SAMPLE_RATE};
use crate::dsp::agc::Agc;
use crate::dsp::biquad::HighPass;
use crate::dsp::complex::Complex;
use crate::dsp::dereverb::Dereverb;
use crate::dsp::focus::VoiceFocus;
use crate::dsp::gate::NoiseGate;
use crate::dsp::stft::Stft;
use crate::dsp::strength::Strength;
use crate::dsp::tone::{Tone, ToneControl};
use crate::recorder::Recorder;
use crate::stats::{rms_dbfs, EngineStats};
use crate::suppressor::{Suppressor, SuppressorKind};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;

/// Cross-fade time when enabling / disabling processing.
const TOGGLE_FADE_SECONDS: f32 = 0.150;
/// Frames below this voice probability count as noise for the
/// "noise removed" statistic.
const NOISE_FRAME_THRESHOLD: f32 = 0.3;
/// Smoothing of the noise power estimates behind that statistic.
const NOISE_STAT_ALPHA: f32 = 0.95;

/// Settings the control thread can change while audio runs.
pub struct Controls {
    enabled: AtomicBool,
    strength: AtomicU8,
    echo_removal: AtomicBool,
    auto_volume: AtomicBool,
    background_voices: AtomicBool,
    muted: AtomicBool,
    listening: AtomicBool,
    tone: AtomicU8,
    recorder: Recorder,
}

impl Controls {
    /// Echo removal and auto volume start enabled (the spec's defaults).
    pub fn new(enabled: bool, strength: Strength) -> Arc<Self> {
        Arc::new(Self {
            enabled: AtomicBool::new(enabled),
            strength: AtomicU8::new(strength as u8),
            echo_removal: AtomicBool::new(true),
            auto_volume: AtomicBool::new(true),
            background_voices: AtomicBool::new(false),
            muted: AtomicBool::new(false),
            listening: AtomicBool::new(false),
            tone: AtomicU8::new(Tone::Natural as u8),
            recorder: Recorder::default(),
        })
    }

    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::Relaxed);
    }

    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    pub fn set_strength(&self, s: Strength) {
        self.strength.store(s as u8, Ordering::Relaxed);
    }

    pub fn strength(&self) -> Strength {
        Strength::from_u8(self.strength.load(Ordering::Relaxed))
    }

    pub fn set_echo_removal(&self, on: bool) {
        self.echo_removal.store(on, Ordering::Relaxed);
    }

    pub fn echo_removal(&self) -> bool {
        self.echo_removal.load(Ordering::Relaxed)
    }

    pub fn set_auto_volume(&self, on: bool) {
        self.auto_volume.store(on, Ordering::Relaxed);
    }

    pub fn auto_volume(&self) -> bool {
        self.auto_volume.load(Ordering::Relaxed)
    }

    /// Remove other people's voices.
    pub fn set_background_voices(&self, on: bool) {
        self.background_voices.store(on, Ordering::Relaxed);
    }

    pub fn background_voices(&self) -> bool {
        self.background_voices.load(Ordering::Relaxed)
    }

    /// Other apps hear silence.
    pub fn set_muted(&self, on: bool) {
        self.muted.store(on, Ordering::Relaxed);
    }

    pub fn muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }

    /// The user hears the result too (see `LiveEngine::set_listening`).
    pub fn set_listening(&self, on: bool) {
        self.listening.store(on, Ordering::Relaxed);
    }

    pub fn listening(&self) -> bool {
        self.listening.load(Ordering::Relaxed)
    }

    pub fn set_tone(&self, tone: Tone) {
        self.tone.store(tone as u8, Ordering::Relaxed);
    }

    pub fn tone(&self) -> Tone {
        Tone::from_u8(self.tone.load(Ordering::Relaxed))
    }

    /// Before/after recording of the microphone test.
    pub fn recorder(&self) -> &Recorder {
        &self.recorder
    }
}

/// Fixed-length delay line used for the dry (bypass) path.
struct DelayLine {
    buf: Vec<f32>,
    idx: usize,
}

impl DelayLine {
    fn new(len: usize) -> Self {
        Self {
            buf: vec![0.0; len.max(1)],
            idx: 0,
        }
    }

    fn reset(&mut self) {
        self.buf.fill(0.0);
        self.idx = 0;
    }

    #[inline]
    fn process(&mut self, input: &[f32], out: &mut [f32]) {
        for (&x, o) in input.iter().zip(out.iter_mut()) {
            *o = self.buf[self.idx];
            self.buf[self.idx] = x;
            self.idx += 1;
            if self.idx == self.buf.len() {
                self.idx = 0;
            }
        }
    }
}

fn spectrum_power(s: &[Complex]) -> f32 {
    s.iter().map(|c| c.norm_sqr()).sum()
}

/// Processes one 480-sample frame at a time.
pub struct FrameProcessor {
    controls: Arc<Controls>,
    stats: Option<Arc<EngineStats>>,
    highpass: HighPass,
    stft: Stft,
    suppressor: Suppressor,
    dereverb: Dereverb,
    focus: VoiceFocus,
    tone: ToneControl,
    agc: Agc,
    gate: NoiseGate,
    strength: Strength,
    dry_delay: DelayLine,
    /// Power per bin before noise suppression.
    input_power: Vec<f32>,
    dry: Vec<f32>,
    wet: Vec<f32>,
    /// 1 = heard, 0 = muted; moves within one frame.
    sound: f32,
    mix: f32,
    mix_step: f32,
    speech: f32,
    noise_in: f32,
    noise_out: f32,
    attenuation_db: f32,
}

impl FrameProcessor {
    /// Delay of the output stream relative to the input stream in samples
    /// (independent of the on/off state). The real-time latency adds one
    /// frame of collection on top, see [`crate::consts::ALGORITHMIC_DELAY_SAMPLES`].
    pub const DELAY: usize = Stft::DELAY;

    /// Chain with the classic DSP suppressor.
    pub fn new(controls: Arc<Controls>, stats: Option<Arc<EngineStats>>) -> Self {
        let s = Suppressor::dsp(controls.strength());
        Self::with_suppressor(controls, stats, s)
    }

    /// Chain with a given suppressor (e.g. [`Suppressor::neural`]).
    pub fn with_suppressor(
        controls: Arc<Controls>,
        stats: Option<Arc<EngineStats>>,
        mut suppressor: Suppressor,
    ) -> Self {
        let strength = controls.strength();
        let p = strength.mode_params();
        suppressor.set_strength(strength);
        let mix = if controls.enabled() { 1.0 } else { 0.0 };
        let tone = ToneControl::new(controls.tone(), FRAME_SIZE);
        let sound = if controls.muted() { 0.0 } else { 1.0 };
        if let Some(s) = &stats {
            s.suppressor
                .store(suppressor.kind() as u32, Ordering::Relaxed);
        }
        Self {
            controls,
            stats,
            highpass: HighPass::new(HIGHPASS_HZ, SAMPLE_RATE as f32),
            stft: Stft::new(),
            suppressor,
            dereverb: Dereverb::new(p.dereverb_floor_db),
            focus: VoiceFocus::new(p.focus_floor_db),
            tone,
            sound,
            agc: Agc::new(FRAME_SECONDS as f32),
            gate: NoiseGate::new(SAMPLE_RATE as f32, FRAME_SECONDS as f32, p.gate_floor_db),
            strength,
            dry_delay: DelayLine::new(Stft::DELAY),
            input_power: vec![0.0; NUM_BINS],
            dry: vec![0.0; FRAME_SIZE],
            wet: vec![0.0; FRAME_SIZE],
            mix,
            mix_step: 1.0 / (TOGGLE_FADE_SECONDS * SAMPLE_RATE as f32),
            speech: 0.0,
            noise_in: 0.0,
            noise_out: 0.0,
            attenuation_db: 0.0,
        }
    }

    /// Clear all signal state (keeps settings).
    pub fn reset(&mut self) {
        self.highpass.reset();
        self.stft.reset();
        self.suppressor.reset();
        self.dereverb.reset();
        self.focus.reset();
        self.tone.reset();
        self.agc.reset();
        self.gate.reset();
        self.dry_delay.reset();
        self.mix = if self.controls.enabled() { 1.0 } else { 0.0 };
        self.speech = 0.0;
        self.noise_in = 0.0;
        self.noise_out = 0.0;
        self.attenuation_db = 0.0;
    }

    /// Which suppressor runs.
    pub fn suppressor_kind(&self) -> SuppressorKind {
        self.suppressor.kind()
    }

    /// How much quieter the noise is at the output than at the input, in dB
    /// (measured on frames without voice; AGC excluded).
    pub fn attenuation_db(&self) -> f32 {
        self.attenuation_db * self.mix
    }

    /// Voice-activity probability of the last frame.
    pub fn speech_probability(&self) -> f32 {
        self.speech
    }

    /// Current auto-volume gain in dB.
    pub fn agc_gain_db(&self) -> f32 {
        self.agc.applied_db()
    }

    /// Current noise-gate gain in dB.
    pub fn gate_gain_db(&self) -> f32 {
        self.gate.gain_db()
    }

    /// Process one frame in place. `frame.len()` must be `FRAME_SIZE`;
    /// other lengths are left untouched.
    pub fn process(&mut self, frame: &mut [f32]) {
        if frame.len() != FRAME_SIZE {
            return;
        }
        let strength = self.controls.strength();
        if strength != self.strength {
            self.strength = strength;
            let p = strength.mode_params();
            self.suppressor.set_strength(strength);
            self.dereverb.set_floor_db(p.dereverb_floor_db);
            self.focus.set_floor_db(p.focus_floor_db);
            self.gate.set_floor_db(p.gate_floor_db);
        }
        let target = if self.controls.enabled() { 1.0 } else { 0.0 };
        let echo_removal = self.controls.echo_removal();
        let auto_volume = self.controls.auto_volume();
        let background_voices = self.controls.background_voices();

        let in_db = rms_dbfs(frame);
        self.dry_delay.process(frame, &mut self.dry);

        self.wet.copy_from_slice(frame);
        self.highpass.process(&mut self.wet);
        self.suppressor.prepare(&mut self.wet);
        self.stft.analyze(&self.wet);
        for (p, x) in self.input_power.iter_mut().zip(self.stft.spectrum()) {
            *p = x.norm_sqr();
        }
        let p_in: f32 = self.input_power.iter().sum();
        self.speech = self.suppressor.process(self.stft.spectrum_mut());
        self.dereverb
            .process(self.stft.spectrum_mut(), &self.input_power, echo_removal);
        self.speech = self
            .focus
            .process(self.stft.spectrum_mut(), self.speech, background_voices);
        let p_out = spectrum_power(self.stft.spectrum());
        self.stft.synthesize(&mut self.wet);
        self.tone.process(&mut self.wet, self.controls.tone());

        self.gate.decide(self.speech);
        // An opening gate lets the boost in at once; a closing one takes it
        // away as it fades.
        let open = if self.gate.is_open() {
            1.0
        } else {
            self.gate.open_amount()
        };
        self.agc
            .process(&mut self.wet, self.speech, open, auto_volume);
        let gate_gain = self.gate.apply(&mut self.wet);

        if self.speech < NOISE_FRAME_THRESHOLD && p_in > 0.0 {
            let a = NOISE_STAT_ALPHA;
            self.noise_in = a * self.noise_in + (1.0 - a) * p_in;
            self.noise_out = a * self.noise_out + (1.0 - a) * p_out * gate_gain * gate_gain;
            self.attenuation_db = if self.noise_out > 0.0 {
                (10.0 * (self.noise_in / self.noise_out).log10()).clamp(0.0, 99.0)
            } else {
                99.0
            };
        }

        if self.mix == target {
            if target == 1.0 {
                frame.copy_from_slice(&self.wet);
            } else {
                frame.copy_from_slice(&self.dry);
            }
        } else {
            for ((o, &d), &w) in frame.iter_mut().zip(&self.dry).zip(&self.wet) {
                if self.mix < target {
                    self.mix = (self.mix + self.mix_step).min(target);
                } else {
                    self.mix = (self.mix - self.mix_step).max(target);
                }
                *o = d + (w - d) * self.mix;
            }
        }

        // The test plays what was recorded, muted or not.
        self.controls.recorder().push(&self.dry, frame);
        let sound = if self.controls.muted() { 0.0 } else { 1.0 };
        if sound != 1.0 || self.sound != 1.0 {
            let step = (sound - self.sound) / FRAME_SIZE as f32;
            for (i, s) in frame.iter_mut().enumerate() {
                *s *= self.sound + step * (i + 1) as f32;
            }
            self.sound = sound;
        }

        if let Some(s) = &self.stats {
            s.attenuation_db.store(self.attenuation_db());
            s.speech_probability.store(self.speech);
            s.agc_gain_db.store(self.agc.applied_db());
            s.gate_gain_db.store(self.gate.gain_db());
            s.input_dbfs.store(in_db);
            s.output_dbfs.store(rms_dbfs(frame));
            // The dry path is the input delayed like the output: aligned.
            s.scope.push_frame(&self.dry, frame);
            EngineStats::add(&s.frames, 1);
        }
    }
}

/// Collects arbitrary-sized blocks into whole frames.
pub struct Framer {
    buf: Vec<f32>,
    fill: usize,
}

impl Framer {
    pub fn new() -> Self {
        Self {
            buf: vec![0.0; FRAME_SIZE],
            fill: 0,
        }
    }

    /// Discard any partial frame.
    pub fn reset(&mut self) {
        self.fill = 0;
    }

    /// Samples currently waiting for a full frame.
    pub fn pending(&self) -> usize {
        self.fill
    }

    /// Append `input`; `on_frame` is called with each completed frame (which
    /// it may modify in place, e.g. to process it before passing it on).
    pub fn push(&mut self, mut input: &[f32], mut on_frame: impl FnMut(&mut [f32])) {
        while !input.is_empty() {
            let n = (FRAME_SIZE - self.fill).min(input.len());
            self.buf[self.fill..self.fill + n].copy_from_slice(&input[..n]);
            self.fill += n;
            input = &input[n..];
            if self.fill == FRAME_SIZE {
                on_frame(&mut self.buf);
                self.fill = 0;
            }
        }
    }
}

impl Default for Framer {
    fn default() -> Self {
        Self::new()
    }
}

/// Process a whole 48 kHz mono signal offline. The output has the same
/// length as the input and is time-aligned with it (the pipeline delay is
/// removed).
pub fn process_offline(input: &[f32], strength: Strength) -> Vec<f32> {
    let mut proc = FrameProcessor::new(Controls::new(true, strength), None);
    process_offline_with(&mut proc, input)
}

/// Like [`process_offline`], with a configured processor.
pub fn process_offline_with(proc: &mut FrameProcessor, input: &[f32]) -> Vec<f32> {
    let delay = FrameProcessor::DELAY;
    let total = input.len() + delay;
    let frames = total.div_ceil(FRAME_SIZE);
    let mut out = Vec::with_capacity(frames * FRAME_SIZE);
    let mut frame = vec![0.0f32; FRAME_SIZE];
    for f in 0..frames {
        let start = f * FRAME_SIZE;
        for (i, s) in frame.iter_mut().enumerate() {
            *s = input.get(start + i).copied().unwrap_or(0.0);
        }
        proc.process(&mut frame);
        out.extend_from_slice(&frame);
    }
    out.drain(..delay.min(out.len()));
    out.truncate(input.len());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framer_emits_whole_frames() {
        let mut f = Framer::new();
        let mut count = 0;
        let mut seen = Vec::new();
        let data: Vec<f32> = (0..2000).map(|i| i as f32).collect();
        for chunk in data.chunks(137) {
            f.push(chunk, |fr| {
                count += 1;
                seen.extend_from_slice(fr);
            });
        }
        assert_eq!(count, 2000 / FRAME_SIZE);
        assert_eq!(f.pending(), 2000 % FRAME_SIZE);
        assert_eq!(&seen[..], &data[..seen.len()]);
    }

    #[test]
    fn bypass_is_exactly_delayed_input() {
        let controls = Controls::new(false, Strength::Max);
        let mut p = FrameProcessor::new(controls, None);
        let input: Vec<f32> = (0..FRAME_SIZE * 10)
            .map(|i| ((i * 7919) % 1000) as f32 / 1000.0 - 0.5)
            .collect();
        let mut out = input.clone();
        for fr in out.chunks_mut(FRAME_SIZE) {
            p.process(fr);
        }
        let d = FrameProcessor::DELAY;
        for i in d..input.len() {
            assert_eq!(out[i], input[i - d]);
        }
    }

    #[test]
    fn toggle_is_smooth() {
        let controls = Controls::new(true, Strength::Max);
        let mut p = FrameProcessor::new(controls.clone(), None);
        // Loud DC-free noise so wet and dry differ a lot.
        let mut s = 1u32;
        let mut prev_out = 0.0f32;
        let mut max_jump = 0.0f32;
        for f in 0..200 {
            if f == 100 {
                controls.set_enabled(false);
            }
            let mut frame: Vec<f32> = (0..FRAME_SIZE)
                .map(|_| {
                    s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    ((s >> 8) as f32 / (1u32 << 24) as f32 - 0.5) * 0.01
                })
                .collect();
            p.process(&mut frame);
            for &v in &frame {
                max_jump = max_jump.max((v - prev_out).abs());
                prev_out = v;
            }
        }
        // Sample-to-sample changes stay within normal signal range: no click.
        assert!(max_jump < 0.02, "max jump {max_jump}");
    }

    #[test]
    fn offline_output_is_aligned() {
        // With processing off the offline path is an exact identity.
        let input: Vec<f32> = (0..10_000).map(|i| (i as f32 * 0.01).sin()).collect();
        let controls = Controls::new(false, Strength::Balanced);
        let mut p = FrameProcessor::new(controls, None);
        let d = FrameProcessor::DELAY;
        let mut padded = input.clone();
        padded.resize((input.len() + d).div_ceil(FRAME_SIZE) * FRAME_SIZE, 0.0);
        for fr in padded.chunks_mut(FRAME_SIZE) {
            p.process(fr);
        }
        assert_eq!(&padded[d..d + input.len()], &input[..]);
        let out = process_offline(&input, Strength::Balanced);
        assert_eq!(out.len(), input.len());
    }

    fn noise(seed: &mut u32, amp: f32) -> f32 {
        *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        ((*seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5) * 2.0 * amp
    }

    fn level_db(x: &[f32]) -> f32 {
        10.0 * (x.iter().map(|v| v * v).sum::<f32>() / x.len().max(1) as f32 + 1e-20).log10()
    }

    #[test]
    fn noise_is_removed_and_never_boosted() {
        let mut seed = 11u32;
        // 4 s of steady white noise at about -45 dBFS.
        let input: Vec<f32> = (0..FRAME_SIZE * 400)
            .map(|_| noise(&mut seed, 0.01))
            .collect();
        for strength in [Strength::Light, Strength::Balanced, Strength::Max] {
            let mut p = FrameProcessor::new(Controls::new(true, strength), None);
            let out = process_offline_with(&mut p, &input);
            let tail = FRAME_SIZE * 200;
            let reduction = level_db(&input[tail..]) - level_db(&out[tail..]);
            assert!(
                reduction > 6.0,
                "{strength:?}: noise reduced by {reduction} dB"
            );
            assert!(
                p.attenuation_db() > 6.0,
                "{strength:?}: stat {}",
                p.attenuation_db()
            );
            assert!(p.agc_gain_db() <= 0.0, "{strength:?}: AGC boosted noise");
        }
    }

    #[test]
    fn stronger_modes_remove_more_noise() {
        let mut seed = 5u32;
        let input: Vec<f32> = (0..FRAME_SIZE * 300)
            .map(|_| noise(&mut seed, 0.01))
            .collect();
        let out_db = |s: Strength| {
            let out = process_offline(&input, s);
            level_db(&out[FRAME_SIZE * 150..])
        };
        let (l, b, m) = (
            out_db(Strength::Light),
            out_db(Strength::Balanced),
            out_db(Strength::Max),
        );
        assert!(l > b && b > m, "light {l}, balanced {b}, max {m}");
    }

    #[test]
    fn feature_toggles_do_not_click() {
        let controls = Controls::new(true, Strength::Balanced);
        let mut p = FrameProcessor::new(controls.clone(), None);
        let mut seed = 3u32;
        let mut prev = 0.0f32;
        let mut max_jump = 0.0f32;
        for f in 0..400 {
            match f {
                100 => controls.set_echo_removal(false),
                150 => controls.set_auto_volume(false),
                200 => controls.set_strength(Strength::Max),
                250 => controls.set_echo_removal(true),
                280 => controls.set_background_voices(true),
                300 => controls.set_auto_volume(true),
                330 => controls.set_background_voices(false),
                350 => controls.set_strength(Strength::Light),
                _ => {}
            }
            // A quiet 200 Hz "voice" in noise: small sample-to-sample steps.
            let mut frame: Vec<f32> = (0..FRAME_SIZE)
                .map(|i| {
                    let t = (f * FRAME_SIZE + i) as f32 / SAMPLE_RATE as f32;
                    0.02 * (2.0 * core::f32::consts::PI * 200.0 * t).sin() + noise(&mut seed, 0.002)
                })
                .collect();
            p.process(&mut frame);
            for &v in &frame {
                max_jump = max_jump.max((v - prev).abs());
                prev = v;
            }
        }
        assert!(max_jump < 0.05, "max jump {max_jump}");
    }

    #[test]
    fn background_voices_are_muted_and_not_boosted() {
        use crate::quality::{background_talker, mix, synthetic_talker, synthetic_voice, Room};
        let user = synthetic_voice(12.0);
        let other = background_talker(&synthetic_talker(12.0, 5, 1.5), Room::Office, 2.0);
        // The user, then only somebody 18 dB quieter.
        let both = mix(&user, &other, 18.0);
        let other: Vec<f32> = both.iter().zip(&user).map(|(b, u)| b - u).collect();
        let left = |on: bool| {
            let controls = Controls::new(true, Strength::Balanced);
            controls.set_background_voices(on);
            let mut p = FrameProcessor::new(controls, None);
            process_offline_with(&mut p, &user);
            let first = process_offline_with(&mut p, &other);
            let second = process_offline_with(&mut p, &other);
            level_db(&second[..first.len()])
        };
        let (on, off) = (left(true), left(false));
        assert!(on < off - 25.0, "switch on {on} dB, off {off} dB");
        assert!(off > level_db(&other) - 3.0, "voice passes when off");
    }

    #[test]
    fn mute_is_silent_and_does_not_click() {
        let controls = Controls::new(false, Strength::Balanced);
        let mut p = FrameProcessor::new(controls.clone(), None);
        let mut out = Vec::new();
        for f in 0..60 {
            controls.set_muted((20..40).contains(&f));
            let mut frame: Vec<f32> = (0..FRAME_SIZE)
                .map(|i| 0.2 * ((f * FRAME_SIZE + i) as f32 * 0.02).sin())
                .collect();
            p.process(&mut frame);
            out.extend(frame);
        }
        assert!(out[21 * FRAME_SIZE..40 * FRAME_SIZE]
            .iter()
            .all(|v| *v == 0.0));
        assert!(level_db(&out[45 * FRAME_SIZE..]) > -20.0);
        let step = out
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0, f32::max);
        assert!(step < 0.006, "largest step {step}");
    }

    #[test]
    fn microphone_test_records_before_and_after() {
        use crate::recorder::Take;
        let controls = Controls::new(true, Strength::Max);
        let mut p = FrameProcessor::new(controls.clone(), None);
        let mut seed = 4;
        for f in 0..400 {
            if f == 200 {
                // Muting does not spoil the test.
                controls.set_muted(true);
                controls.recorder().start();
            }
            let mut frame: Vec<f32> = (0..FRAME_SIZE).map(|_| noise(&mut seed, 0.02)).collect();
            p.process(&mut frame);
        }
        let (before, after) = (
            controls.recorder().samples(Take::Before),
            controls.recorder().samples(Take::After),
        );
        assert_eq!(before.len(), 200 * FRAME_SIZE);
        assert!(level_db(&before) > -45.0);
        assert!(level_db(&after) < level_db(&before) - 20.0);
    }

    #[test]
    fn typing_does_not_open_the_gate() {
        use crate::quality::NoiseKind;
        let typing = NoiseKind::Keyboard.generate(FRAME_SIZE * 800, 3);
        let mut seed = 21u32;
        let input: Vec<f32> = typing
            .iter()
            .map(|v| v * 0.05 + noise(&mut seed, 0.001))
            .collect();
        let mut p = FrameProcessor::new(Controls::new(true, Strength::Balanced), None);
        let mut open = 0;
        for (f, frame) in input.chunks_exact(FRAME_SIZE).enumerate() {
            let mut frame = frame.to_vec();
            p.process(&mut frame);
            open += (f >= 200 && p.gate_gain_db() > -3.0) as usize;
        }
        assert!(open < 60, "gate open in {open} of 600 frames of typing");
    }

    #[test]
    fn neural_chain_runs_clean() {
        let controls = Controls::new(true, Strength::Balanced);
        let model = crate::suppressor::tests::smoke_model();
        let stats = Arc::new(EngineStats::new());
        let mut p = FrameProcessor::with_suppressor(
            controls.clone(),
            Some(stats.clone()),
            Suppressor::neural(model, Strength::Balanced),
        );
        assert_eq!(p.suppressor_kind(), SuppressorKind::NeuralLite);
        assert_eq!(
            SuppressorKind::from_u32(stats.suppressor.load(Ordering::Relaxed)),
            SuppressorKind::NeuralLite
        );
        let mut seed = 9u32;
        for f in 0..300 {
            if f == 150 {
                controls.set_strength(Strength::Max);
            }
            let mut frame: Vec<f32> = (0..FRAME_SIZE)
                .map(|i| {
                    let t = (f * FRAME_SIZE + i) as f32 / SAMPLE_RATE as f32;
                    0.1 * (2.0 * core::f32::consts::PI * 180.0 * t).sin() + noise(&mut seed, 0.03)
                })
                .collect();
            p.process(&mut frame);
            assert!(frame.iter().all(|v| v.is_finite() && v.abs() <= 1.0));
            let vad = p.speech_probability();
            assert!((0.0..=1.0).contains(&vad));
        }
        assert_eq!(EngineStats::get(&stats.frames), 300);
    }

    #[test]
    fn neural_bypass_is_exactly_delayed_input() {
        let controls = Controls::new(false, Strength::Max);
        let model = crate::suppressor::tests::smoke_model();
        let mut p = FrameProcessor::with_suppressor(
            controls,
            None,
            Suppressor::neural(model, Strength::Max),
        );
        let input: Vec<f32> = (0..FRAME_SIZE * 10)
            .map(|i| ((i * 7919) % 1000) as f32 / 1000.0 - 0.5)
            .collect();
        let mut out = input.clone();
        for fr in out.chunks_mut(FRAME_SIZE) {
            p.process(fr);
        }
        let d = FrameProcessor::DELAY;
        for i in d..input.len() {
            assert_eq!(out[i], input[i - d]);
        }
    }
}
