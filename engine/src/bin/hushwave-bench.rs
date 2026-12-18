//! Benchmark: reports CPU, RAM and latency of the processing pipeline on
//! the current machine and checks them against the project targets.
//!
//! ```text
//! hushwave-bench [--seconds N]            offline: processing chain + resamplers
//! hushwave-bench --live [--seconds N]     Windows: real mic → headphones
//! hushwave-bench --live --virtual-mic     Windows: real mic → Hushwave Mic
//! hushwave-bench --talkers [--speech P] [--save DIR]
//! hushwave-bench --quality [--speech P] [--noise P] [--snr 0,5,15] [--save DIR]
//! ```
//!
//! `--quality` scores the noise suppression: clean speech is mixed with known
//! noise, processed, and compared with the clean original (see
//! [`hushwave_engine::quality`]). `P` is a WAV file or a folder of them;
//! without `--speech` a synthetic voice is used. `--save` writes the
//! noisy and processed files for listening; `--no-echo-removal` scores the
//! noise suppression alone. `--talkers` scores the removal of background
//! voices (`--no-background-voices`: the same with the switch off).
//!
//! `--model auto|dsp|<file.hwnn>` picks the suppressor (default `auto`: the
//! same full / lite / DSP selection as the app, which is printed).

use hushwave_engine::consts::{
    ALGORITHMIC_DELAY_MS, FRAME_SECONDS, FRAME_SIZE, HIGHPASS_HZ, SAMPLE_RATE,
};
use hushwave_engine::dsp::biquad::HighPass;
use hushwave_engine::dsp::resampler::resample_offline;
use hushwave_engine::dsp::resampler::Resampler;
use hushwave_engine::model_select::{
    default_model_dirs, find_models, machine_percent, resolve, select_model, ModelChoice,
};
use hushwave_engine::processor::{process_offline_with, Controls, FrameProcessor};
use hushwave_engine::quality::{
    background_talker, mix, others_muted, score, synthetic_talker, synthetic_voice, vary_loudness,
    words_cut, NoiseKind, Room, Scores,
};
use hushwave_engine::sysinfo::{logical_cpus, peak_memory_bytes, resident_memory_bytes};
use hushwave_engine::wav::{self, Audio, WavEncoding};
use hushwave_engine::Strength;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

const TARGET_CPU_PERCENT: f64 = 3.0;
const TARGET_RAM_MB: f64 = 35.0;
const TARGET_LATENCY_MS: f64 = 20.0;

struct Opts {
    seconds: u64,
    live: bool,
    virtual_mic: bool,
    model: ModelChoice,
    quality: bool,
    speech: Option<PathBuf>,
    noise: Option<PathBuf>,
    snrs: Vec<f32>,
    save: Option<PathBuf>,
    echo_removal: bool,
    background_voices: bool,
    talkers: bool,
}

fn parse() -> Result<Opts, String> {
    let mut o = Opts {
        seconds: 20,
        live: false,
        virtual_mic: false,
        model: ModelChoice::Auto,
        quality: false,
        speech: None,
        noise: None,
        snrs: vec![0.0, 5.0, 15.0],
        save: None,
        echo_removal: true,
        background_voices: true,
        talkers: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--seconds" | "-s" => {
                o.seconds = it
                    .next()
                    .and_then(|v| v.parse().ok())
                    .filter(|&v| v > 0)
                    .ok_or("--seconds needs a positive number")?
            }
            "--live" => o.live = true,
            "--virtual-mic" => o.virtual_mic = true,
            "--model" => o.model = ModelChoice::parse(&it.next().ok_or("--model needs a value")?),
            "--quality" => o.quality = true,
            "--talkers" => {
                o.quality = true;
                o.talkers = true;
            }
            "--no-echo-removal" => o.echo_removal = false,
            "--no-background-voices" => o.background_voices = false,
            "--speech" => o.speech = Some(it.next().ok_or("--speech needs a path")?.into()),
            "--noise" => o.noise = Some(it.next().ok_or("--noise needs a path")?.into()),
            "--save" => o.save = Some(it.next().ok_or("--save needs a folder")?.into()),
            "--snr" => {
                o.snrs = it
                    .next()
                    .and_then(|v| v.split(',').map(|s| s.trim().parse().ok()).collect())
                    .ok_or("--snr needs numbers in dB, e.g. 0,5,15")?
            }
            "-h" | "--help" => return Err(String::new()),
            s => return Err(format!("unknown option '{s}'")),
        }
    }
    Ok(o)
}

fn mb(b: Option<u64>) -> String {
    b.map(|v| format!("{:.1} MB", v as f64 / 1_048_576.0))
        .unwrap_or_else(|| "n/a".into())
}

fn verdict(ok: bool) -> &'static str {
    if ok {
        "PASS"
    } else {
        "FAIL"
    }
}

/// Deterministic noisy "voice": harmonic bursts plus broadband noise.
fn test_signal(samples: usize) -> Vec<f32> {
    let mut s = 0x1234_5678u32;
    (0..samples)
        .map(|i| {
            let t = i as f32 / SAMPLE_RATE as f32;
            let voice = if (t * 1.3).fract() < 0.6 {
                (1..10)
                    .map(|h| (2.0 * core::f32::consts::PI * 140.0 * h as f32 * t).sin() / h as f32)
                    .sum::<f32>()
                    * 0.15
            } else {
                0.0
            };
            s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let noise = ((s >> 8) as f32 / (1u32 << 24) as f32 - 0.5) * 0.05;
            voice + noise
        })
        .collect()
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let i = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[i]
}

/// Print the automatic model selection on this machine.
fn report_selection(cpus: usize) {
    let files = find_models(&default_model_dirs());
    let show = |name: &str, path: &Option<std::path::PathBuf>, load: Option<f32>| match (path, load)
    {
        (Some(p), Some(l)) => println!(
            "  {name:<5} {}: {:.1} us/frame = {:.2}% of one core = {:.3}% of the machine",
            p.display(),
            l * FRAME_SECONDS as f32 * 1e6,
            l * 100.0,
            machine_percent(l, cpus)
        ),
        (Some(p), None) => println!("  {name:<5} {}: not measured", p.display()),
        (None, _) => println!("  {name:<5} not found"),
    };
    let sel = select_model(&files, cpus);
    println!("model selection (lite if full > 5% of the machine):");
    show("full", &files.full, sel.full_core_load);
    show("lite", &files.lite, sel.lite_core_load);
    for n in &sel.notes {
        println!("  note: {n}");
    }
    println!("  -> {}", sel.kind().name());
}

fn offline(seconds: u64, model: &ModelChoice) -> bool {
    let cpus = logical_cpus();
    println!("Hushwave benchmark (offline pipeline)");
    println!("logical CPUs: {cpus}");
    if *model == ModelChoice::Auto {
        report_selection(cpus);
    }

    let frames = (seconds as f64 / FRAME_SECONDS) as usize;
    let signal = test_signal(FRAME_SIZE * 500);
    let controls = Controls::new(true, Strength::Balanced);
    let resolved = match resolve(model, Strength::Balanced) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: {e}");
            return false;
        }
    };
    println!("suppressor: {}", resolved.suppressor.kind().name());
    let mut proc = FrameProcessor::with_suppressor(controls, None, resolved.suppressor);
    // Typical capture and render conversions (44.1 kHz devices).
    let mut up = Resampler::new(44_100, SAMPLE_RATE, 1024);
    let mut down = Resampler::new(SAMPLE_RATE, 44_100, 1024);
    let mut frame = vec![0.0f32; FRAME_SIZE];
    let mut rs_in = vec![0.0f32; 441];
    let mut rs_out = vec![0.0f32; 1024];
    let mut rs_back = vec![0.0f32; 1024];

    // Warm-up.
    for f in 0..200 {
        let o = (f % 500) * FRAME_SIZE;
        frame.copy_from_slice(&signal[o..o + FRAME_SIZE]);
        proc.process(&mut frame);
    }

    let mut times = Vec::with_capacity(frames);
    let mut rs_total = 0.0f64;
    let wall = Instant::now();
    for f in 0..frames {
        let o = (f % 500) * FRAME_SIZE;
        frame.copy_from_slice(&signal[o..o + FRAME_SIZE]);
        rs_in.copy_from_slice(&signal[o..o + 441]);

        let t = Instant::now();
        proc.process(&mut frame);
        times.push(t.elapsed().as_secs_f64());

        let t = Instant::now();
        let n = up.process(&rs_in, &mut rs_out);
        down.process(&rs_out[..n], &mut rs_back);
        rs_total += t.elapsed().as_secs_f64();
    }
    let wall = wall.elapsed().as_secs_f64();
    times.sort_by(|a, b| a.total_cmp(b));
    let mean = times.iter().sum::<f64>() / times.len().max(1) as f64;
    let core_pct = mean / FRAME_SECONDS * 100.0;
    let rs_pct = rs_total / frames.max(1) as f64 / FRAME_SECONDS * 100.0;
    let total_core_pct = core_pct + rs_pct;
    let machine_pct = total_core_pct / cpus as f64;

    println!();
    println!("processed {frames} frames ({seconds} s of audio) in {wall:.2} s");
    println!(
        "processing chain per 10 ms frame (high-pass, STFT, suppressor, echo removal, AGC, gate):"
    );
    println!(
        "  mean {:.1} us   p99 {:.1} us   max {:.1} us",
        mean * 1e6,
        percentile(&times, 0.99) * 1e6,
        times.last().copied().unwrap_or(0.0) * 1e6
    );
    println!("  = {core_pct:.2}% of one core");
    println!("resamplers (44.1k->48k + 48k->44.1k): {rs_pct:.2}% of one core");
    println!();

    let rss = resident_memory_bytes();
    let peak = peak_memory_bytes();
    let rss_mb = rss.map(|b| b as f64 / 1_048_576.0);
    let lat_budget = ALGORITHMIC_DELAY_MS as f64;

    println!("RESULTS");
    println!("  CPU      {machine_pct:.3}% of the whole machine ({total_core_pct:.2}% of one core)   target <= {TARGET_CPU_PERCENT}%   {}",
        verdict(machine_pct <= TARGET_CPU_PERCENT));
    println!("  RAM      {} resident, {} peak (whole benchmark process)   target <= {TARGET_RAM_MB} MB   {}",
        mb(rss), mb(peak), rss_mb.map(|m| verdict(m <= TARGET_RAM_MB)).unwrap_or("n/a"));
    println!("  Latency  {lat_budget:.1} ms algorithmic (10 ms frame + 2.5 ms overlap)   target <= {TARGET_LATENCY_MS} ms   {}",
        verdict(lat_budget <= TARGET_LATENCY_MS));
    println!("           plus 0 ms capture wait when mic packets line up with 10 ms frames (48 kHz, 10 ms period),");
    println!("           up to one mic period otherwise. Run --live on Windows to measure it.");
    println!(
        "  Worst frame {:.1}% of its 10 ms budget",
        times.last().copied().unwrap_or(0.0) / FRAME_SECONDS * 100.0
    );

    machine_pct <= TARGET_CPU_PERCENT && rss_mb.map(|m| m <= TARGET_RAM_MB).unwrap_or(true)
}

#[cfg(windows)]
fn live(seconds: u64, virtual_mic: bool, model: ModelChoice) -> bool {
    use hushwave_engine::sysinfo::CpuMeter;
    use hushwave_engine::win::{LiveConfig, LiveEngine, OutputTarget};
    use std::time::Duration;

    let output = if virtual_mic {
        OutputTarget::VirtualMic
    } else {
        OutputTarget::Device(None)
    };
    println!(
        "Hushwave benchmark (live: default microphone -> {}) for {seconds} s",
        if virtual_mic {
            "Hushwave Mic"
        } else {
            "default output"
        }
    );
    let controls = Controls::new(true, Strength::Balanced);
    let config = LiveConfig {
        input_id: None,
        output,
        low_latency: true,
        model,
    };
    let engine = match LiveEngine::start(config, controls) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("error: {e}");
            return false;
        }
    };
    println!("suppressor: {}", engine.suppressor_kind().name());
    for n in engine.model_notes() {
        println!("  note: {n}");
    }
    let ci = engine.capture_info().clone();
    println!(
        "mic:    {} ({} Hz, {} ch, period {:.2} ms{})",
        ci.device_name,
        ci.sample_rate,
        ci.channels,
        ci.period_ms,
        if ci.low_latency { ", low-latency" } else { "" }
    );
    match engine.render_info() {
        Some(ri) => println!(
            "output: {} ({} Hz, {} ch, period {:.2} ms{})",
            ri.device_name,
            ri.sample_rate,
            ri.channels,
            ri.period_ms,
            if ri.low_latency { ", low-latency" } else { "" }
        ),
        None => println!(
            "output: Hushwave Mic (have an app use it during the test to measure the driver side)"
        ),
    }

    std::thread::sleep(Duration::from_secs(2)); // settle
    let mut meter = CpuMeter::new();
    let s = engine.stats().clone();
    let _ = s.take_peak_load();
    let mut ring_ms_sum = 0.0f64;
    let mut queued_ms_sum = 0.0f64;
    let mut engine_ms_sum = 0.0f64;
    for _ in 0..seconds * 10 {
        std::thread::sleep(Duration::from_millis(100));
        match engine.virtual_mic_status() {
            Some(vm) => ring_ms_sum += vm.fill as f64 * 1000.0 / SAMPLE_RATE as f64,
            None => {
                ring_ms_sum += s.ring_fill.load(std::sync::atomic::Ordering::Relaxed) as f64
                    * 1000.0
                    / SAMPLE_RATE as f64;
                queued_ms_sum += s.render_queued_ms.load() as f64;
            }
        }
        engine_ms_sum += s.engine_latency_ms() as f64;
        if !engine.is_running() {
            eprintln!(
                "error: {}",
                engine
                    .failure()
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| "engine stopped".into())
            );
            return false;
        }
    }
    let cpu = meter.sample_percent().unwrap_or(f32::NAN) as f64;
    let rss = resident_memory_bytes();
    let n = (seconds * 10) as f64;
    let engine_lat = engine_ms_sum / (seconds * 10) as f64;
    let monitor_lat = engine_lat + ring_ms_sum / n + queued_ms_sum / n;
    let rss_mb = rss.map(|b| b as f64 / 1_048_576.0);

    println!();
    println!("RESULTS");
    println!("  CPU      {cpu:.2}% of the whole machine (process, incl. capture + playback)   target <= {TARGET_CPU_PERCENT}%   {}",
        verdict(cpu <= TARGET_CPU_PERCENT));
    println!(
        "  DSP      {:.2}% of one core on average, peak frame {:.1}%",
        s.dsp_load.load() * 100.0,
        s.take_peak_load() * 100.0
    );
    println!(
        "  RAM      {}   target <= {TARGET_RAM_MB} MB   {}",
        mb(rss),
        rss_mb.map(|m| verdict(m <= TARGET_RAM_MB)).unwrap_or("n/a")
    );
    println!("  Latency  engine (algorithm + capture wait + resampler): {engine_lat:.1} ms   target <= {TARGET_LATENCY_MS} ms   {}",
        verdict(engine_lat <= TARGET_LATENCY_MS));
    match engine.virtual_mic_status() {
        Some(vm) => {
            println!("           + Hushwave Mic driver buffer ~{:.1} ms = {:.1} ms to the app's capture buffer",
                monitor_lat - engine_lat, monitor_lat);
            println!("  Hushwave Mic  {}  underruns {}  trims {}",
                if vm.consumer_active { "in use" } else { "idle (no app had it open)" }, vm.consumer_underruns, vm.consumer_trims);
        }
        None => println!("           monitoring to headphones adds ~{:.1} ms of buffering (not part of the virtual mic path)",
            monitor_lat - engine_lat),
    }
    println!(
        "  Glitches capture {}  underruns {}  overruns {}",
        s.capture_glitches
            .load(std::sync::atomic::Ordering::Relaxed),
        s.underruns.load(std::sync::atomic::Ordering::Relaxed),
        s.overruns.load(std::sync::atomic::Ordering::Relaxed)
    );
    cpu <= TARGET_CPU_PERCENT && engine_lat <= TARGET_LATENCY_MS
}

#[cfg(not(windows))]
fn live(_seconds: u64, _virtual_mic: bool, _model: ModelChoice) -> bool {
    eprintln!("error: --live needs Windows (WASAPI)");
    false
}

/// The WAV file `path`, or every WAV file in the folder `path`, as named
/// 48 kHz mono signals.
fn load_wavs(path: &Path) -> Result<Vec<(String, Vec<f32>)>, String> {
    let err = |p: &Path, e: &dyn std::fmt::Display| format!("{}: {e}", p.display());
    let files = if path.is_dir() {
        let mut v: Vec<PathBuf> = std::fs::read_dir(path)
            .map_err(|e| err(path, &e))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("wav")))
            .collect();
        v.sort();
        v
    } else {
        vec![path.to_path_buf()]
    };
    if files.is_empty() {
        return Err(format!("{}: no WAV files", path.display()));
    }
    files
        .iter()
        .map(|p| {
            let a = wav::read(p).map_err(|e| err(p, &e))?;
            let mono = a.to_mono();
            let x = if a.sample_rate == SAMPLE_RATE {
                mono
            } else {
                resample_offline(&mono, a.sample_rate, SAMPLE_RATE)
            };
            let name = p.file_stem().map(|s| s.to_string_lossy().into_owned());
            Ok((name.unwrap_or_default(), x))
        })
        .collect()
}

/// Voice level above the microphone hiss in the simulated rooms.
const ROOM_SNR_DB: f32 = 35.0;

/// Run `work` on every job, using all CPU cores; results keep their order.
fn parallel<J: Sync, R: Send>(
    jobs: &[J],
    work: impl Fn(&J) -> Result<R, String> + Sync,
) -> Result<Vec<R>, String> {
    let size = jobs.len().div_ceil(logical_cpus().max(1)).max(1);
    std::thread::scope(|scope| {
        let threads: Vec<_> = jobs
            .chunks(size)
            .map(|part| scope.spawn(|| part.iter().map(&work).collect::<Result<Vec<R>, _>>()))
            .collect();
        let mut all = Vec::with_capacity(jobs.len());
        for t in threads {
            all.extend(t.join().map_err(|_| "a scoring thread failed")??);
        }
        Ok(all)
    })
}

/// Score the removal of background voices: the user speaks, pauses for 8 s
/// and speaks again while somebody else talks in the room all the time. The
/// second part is scored, when the user's level is known.
fn talkers(o: &Opts, voices: &[(String, Vec<f32>)]) -> Result<(), String> {
    let others: Vec<Vec<f32>> = if voices.len() > 1 {
        // The next-but-one file: with two files per person, another person.
        let step = if voices.len() > 2 { 2 } else { 1 };
        (0..voices.len())
            .map(|i| voices[(i + step) % voices.len()].1.clone())
            .collect()
    } else {
        vec![synthetic_talker(20.0, 5, 1.5)]
    };
    let gap = vec![0.0f32; 8 * SAMPLE_RATE as usize];
    println!("Background voice removal");
    println!("switch {}", if o.background_voices { "on" } else { "off" });
    println!();
    println!("others                 mode       ESTOI  fwSNRseg  others removed  muted  voice change  words cut");
    let scenes = [
        ("none", Room::Office, 1.0, 60.0),
        ("10 dB quieter, 1.5 m", Room::Office, 1.5, 10.0),
        ("15 dB quieter, 2 m", Room::Office, 2.0, 15.0),
        ("20 dB quieter, 2.5 m", Room::Office, 2.5, 20.0),
        ("15 dB, bare room 3 m", Room::Bare, 3.0, 15.0),
        ("25 dB quieter, 2.5 m", Room::Office, 2.5, 25.0),
    ];
    let pairs: Vec<_> = voices.iter().zip(&others).collect();
    for (name, room, distance, quieter) in scenes {
        for mode in [Strength::Light, Strength::Balanced, Strength::Max] {
            let rows = parallel(&pairs, |((voice_name, voice), other)| {
                let mut user = voice.clone();
                user.extend(&gap);
                let from = user.len() - gap.len();
                user.extend(voice);
                user.extend(&gap[..gap.len() / 2]);
                vary_loudness(&mut user, 8.0, 3);
                let hiss = NoiseKind::Hiss.generate(user.len(), 2);
                let mut other = other.to_vec();
                vary_loudness(&mut other, 8.0, 4);
                // Speech starts after a pause: skip it, the talker never rests.
                let other =
                    background_talker(&other[SAMPLE_RATE as usize * 3 / 2..], room, distance);
                let heard = mix(&mix(&user, &other, quieter), &hiss, 40.0);
                let controls = Controls::new(true, mode);
                controls.set_auto_volume(false);
                controls.set_background_voices(o.background_voices);
                let r = resolve(&o.model, mode).map_err(|e| e.to_string())?;
                let mut proc = FrameProcessor::with_suppressor(controls, None, r.suppressor);
                let out = process_offline_with(&mut proc, &heard);
                HighPass::new(HIGHPASS_HZ, SAMPLE_RATE as f32).process(&mut user);
                if let Some(dir) = &o.save {
                    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
                    let stem = name.replace([' ', ','], "-");
                    for (kind, x) in [("in", &heard), (mode.name(), &out)] {
                        let audio = Audio {
                            sample_rate: SAMPLE_RATE,
                            channels: 1,
                            samples: x[from..].to_vec(),
                        };
                        let path = dir.join(format!("{voice_name}-{stem}-{kind}.wav"));
                        wav::write(&path, &audio, WavEncoding::Pcm16).map_err(|e| e.to_string())?;
                    }
                }
                let s = score(&user[from..], &heard[from..], &out[from..]);
                let muted = others_muted(&user[from..], &heard[from..], &out[from..]);
                Ok((s, words_cut(&user[from..], &out[from..]), muted))
            })?;
            let s = Scores::mean(&rows.iter().map(|r| r.0).collect::<Vec<_>>());
            let muted = rows.iter().map(|r| r.2).sum::<f32>() / rows.len() as f32;
            let cut = rows.iter().map(|r| r.1).sum::<f32>() / rows.len() as f32;
            println!(
                "{:<22} {:<9} {:>6.3} {:>9.2} {:>15.1} {:>5.0}% {:>13.1} {:>9.1}%",
                if mode == Strength::Light { name } else { "" },
                mode.name(),
                s.estoi,
                s.fwsegsnr_db,
                s.noise_removed_db,
                muted * 100.0,
                s.voice_change_db,
                cut * 100.0
            );
        }
    }
    Ok(())
}

/// Score the noise suppression on known mixtures.
fn quality(o: &Opts) -> Result<(), String> {
    let voices = match &o.speech {
        Some(p) => load_wavs(p)?,
        None => vec![("synthetic".to_string(), synthetic_voice(20.0))],
    };
    // The chain's rumble filter is wanted, so the reference has it too.
    let references: Vec<Vec<f32>> = voices
        .iter()
        .map(|(_, clean)| {
            let mut x = clean.clone();
            HighPass::new(HIGHPASS_HZ, SAMPLE_RATE as f32).process(&mut x);
            x
        })
        .collect();
    let longest = voices.iter().map(|v| v.1.len()).max().unwrap_or(0);
    let noises = match &o.noise {
        Some(p) => load_wavs(p)?,
        None => NoiseKind::ALL
            .iter()
            .map(|k| (k.name().to_string(), k.generate(longest, 1)))
            .collect(),
    };
    if let Some(dir) = &o.save {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let save = |name: String, x: &[f32]| match &o.save {
        Some(dir) => {
            let audio = Audio {
                sample_rate: SAMPLE_RATE,
                channels: 1,
                samples: x.to_vec(),
            };
            let path = dir.join(name);
            wav::write(&path, &audio, WavEncoding::Pcm16)
                .map_err(|e| format!("{}: {e}", path.display()))
        }
        None => Ok(()),
    };
    // Auto volume off: a level change is not a quality change.
    let run = |x: &[f32], strength| -> Result<Vec<f32>, String> {
        let controls = Controls::new(true, strength);
        controls.set_auto_volume(false);
        controls.set_echo_removal(o.echo_removal);
        let r = resolve(&o.model, strength).map_err(|e| e.to_string())?;
        let mut proc = FrameProcessor::with_suppressor(controls, None, r.suppressor);
        Ok(process_offline_with(&mut proc, x))
    };
    if o.talkers {
        return talkers(o, &voices);
    }
    let kind = resolve(&o.model, Strength::Balanced)
        .map_err(|e| e.to_string())?
        .suppressor
        .kind();
    println!("Hushwave noise suppression quality");
    println!("suppressor: {}", kind.name());
    println!(
        "{} voice file(s), SNR {:?} dB; auto volume off, echo removal {}",
        voices.len(),
        o.snrs,
        if o.echo_removal { "on" } else { "off" }
    );
    let row = |name: &str, what: &str, s: Scores| {
        println!(
            "{name:<12} {what:<9} {:>6.3} {:>9.2} {:>14.1} {:>13.1}",
            s.estoi, s.fwsegsnr_db, s.noise_removed_db, s.voice_change_db
        )
    };
    println!();
    println!("noise        mode       ESTOI  fwSNRseg  noise removed  voice change");
    let modes = [Strength::Light, Strength::Balanced, Strength::Max];
    let mut totals = vec![Vec::new(); modes.len() + 1];
    for (noise_name, noise) in &noises {
        let mut jobs = Vec::new();
        for ((voice_name, clean), reference) in voices.iter().zip(&references) {
            for &snr in &o.snrs {
                jobs.push((voice_name, clean, reference, snr));
            }
        }
        // One row per mixture: the input, then every mode.
        let rows = parallel(&jobs, |&(voice_name, clean, reference, snr)| {
            let noisy = mix(clean, noise, snr);
            let stem = format!("{voice_name}-{noise_name}-{snr}dB");
            save(format!("{stem}.wav"), &noisy)?;
            let mut scores = vec![score(reference, &noisy, &noisy)];
            for mode in modes {
                let out = run(&noisy, mode)?;
                save(format!("{stem}-{}.wav", mode.name()), &out)?;
                scores.push(score(reference, &noisy, &out));
            }
            Ok(scores)
        })?;
        for (i, total) in totals.iter_mut().enumerate() {
            let column: Vec<Scores> = rows.iter().map(|r| r[i]).collect();
            match i {
                0 => row(noise_name, "(input)", Scores::mean(&column)),
                _ => row("", modes[i - 1].name(), Scores::mean(&column)),
            }
            total.extend(column);
        }
    }
    println!();
    row("ALL", "(input)", Scores::mean(&totals[0]));
    for (mode, list) in modes.iter().zip(&totals[1..]) {
        row("", mode.name(), Scores::mean(list));
    }
    // What the filter does to a clean recording: ideally nothing.
    println!();
    let pairs: Vec<_> = voices.iter().zip(&references).collect();
    for mode in modes {
        let s = parallel(&pairs, |((_, clean), reference)| {
            Ok(score(reference, clean, &run(clean, mode)?))
        })?;
        row("clean voice", mode.name(), Scores::mean(&s));
    }
    // Voices in simulated rooms, with a little microphone hiss.
    println!();
    println!("room         mode       ESTOI  fwSNRseg  echo removed   voice change");
    let row = |name: &str, what: &str, s: Scores| {
        println!(
            "{name:<12} {what:<9} {:>6.3} {:>9.2} {:>13.1} {:>14.1}",
            s.estoi, s.fwsegsnr_db, s.echo_removed_db, s.voice_change_db
        )
    };
    let hiss = NoiseKind::Hiss.generate(longest, 2);
    for room in Room::ALL {
        let rows = parallel(&voices, |(voice_name, clean)| {
            let (heard, mut target) = room.apply(clean);
            HighPass::new(HIGHPASS_HZ, SAMPLE_RATE as f32).process(&mut target);
            let heard = mix(&heard, &hiss, ROOM_SNR_DB);
            let stem = format!("{voice_name}-{}", room.name().replace(' ', "-"));
            save(format!("{stem}.wav"), &heard)?;
            let mut scores = vec![score(&target, &heard, &heard)];
            for mode in modes {
                let out = run(&heard, mode)?;
                save(format!("{stem}-{}.wav", mode.name()), &out)?;
                scores.push(score(&target, &heard, &out));
            }
            Ok(scores)
        })?;
        for i in 0..=modes.len() {
            let mean = Scores::mean(&rows.iter().map(|r| r[i]).collect::<Vec<_>>());
            match i {
                0 => row(room.name(), "(input)", mean),
                _ => row("", modes[i - 1].name(), mean),
            }
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    hushwave_engine::logger::init();
    let opts = match parse() {
        Ok(o) => o,
        Err(e) => {
            if !e.is_empty() {
                eprintln!("error: {e}");
            }
            eprintln!(
                "usage: hushwave-bench [--seconds N] [--model auto|dsp|<file.hwnn>] [--live [--virtual-mic]]\n       hushwave-bench --quality [--speech <wav|folder>] [--noise <wav|folder>] [--snr 0,5,15] [--save <folder>] [--no-echo-removal] [--model ...]\n       hushwave-bench --talkers [--speech <wav|folder>] [--save <folder>] [--no-background-voices]"
            );
            return ExitCode::from(2);
        }
    };
    if opts.quality {
        return match quality(&opts) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("error: {e}");
                ExitCode::FAILURE
            }
        };
    }
    let ok = if opts.live {
        live(opts.seconds, opts.virtual_mic, opts.model)
    } else {
        offline(opts.seconds, &opts.model)
    };
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
