//! Offline quality-testing tool.
//!
//! ```text
//! hushwave-cli input.wav output.wav [--mode light|balanced|max] [--off]
//!              [--model auto|dsp|<file.hwnn>] [--no-echo] [--no-agc] [--background-voices]
//!              [--keep-rate] [--float]
//! ```
//!
//! The input may have any sample rate and channel count. It is mixed to
//! mono, converted to 48 kHz, processed with exactly the same chain as the
//! live engine, and written as 48 kHz mono (or at the input rate with
//! `--keep-rate`). Output is time-aligned with the input.
//!
//! `--model auto` (default) finds `hushnet.hwnn` / `hushnet-lite.hwnn` and
//! picks one by CPU speed, like the app; without a model file the classic
//! filters are used. `--no-echo` / `--no-agc` turn off echo removal / auto
//! volume; `--background-voices` turns other people's voices down.

use hushwave_engine::consts::SAMPLE_RATE;
use hushwave_engine::dsp::resampler::resample_offline;
use hushwave_engine::model_select::{resolve, ModelChoice};
use hushwave_engine::processor::{Controls, FrameProcessor};
use hushwave_engine::wav::{self, Audio, WavEncoding};
use hushwave_engine::{consts::FRAME_SIZE, Strength};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

const USAGE: &str =
    "usage: hushwave-cli <input.wav> <output.wav> [--mode light|balanced|max] [--off] \
                     [--model auto|dsp|<file.hwnn>] [--no-echo] [--no-agc] [--background-voices] [--keep-rate] [--float]";

struct Args {
    input: PathBuf,
    output: PathBuf,
    strength: Strength,
    enabled: bool,
    model: ModelChoice,
    echo_removal: bool,
    auto_volume: bool,
    background_voices: bool,
    keep_rate: bool,
    float: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut positional = Vec::new();
    let mut strength = Strength::Balanced;
    let mut enabled = true;
    let mut model = ModelChoice::Auto;
    let mut echo_removal = true;
    let mut auto_volume = true;
    let mut background_voices = false;
    let mut keep_rate = false;
    let mut float = false;
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--mode" | "-m" => {
                let v = it.next().ok_or("--mode needs a value")?;
                strength = Strength::parse(&v)
                    .ok_or_else(|| format!("unknown mode '{v}' (light, balanced, max)"))?;
            }
            "--off" => enabled = false,
            "--model" => model = ModelChoice::parse(&it.next().ok_or("--model needs a value")?),
            "--no-echo" => echo_removal = false,
            "--no-agc" => auto_volume = false,
            "--background-voices" => background_voices = true,
            "--keep-rate" => keep_rate = true,
            "--float" => float = true,
            "-h" | "--help" => return Err(String::new()),
            s if s.starts_with('-') => return Err(format!("unknown option '{s}'")),
            _ => positional.push(PathBuf::from(a)),
        }
    }
    if positional.len() != 2 {
        return Err("expected an input and an output file".into());
    }
    let output = positional.pop().ok_or("missing output")?;
    let input = positional.pop().ok_or("missing input")?;
    Ok(Args {
        input,
        output,
        strength,
        enabled,
        model,
        echo_removal,
        auto_volume,
        background_voices,
        keep_rate,
        float,
    })
}

fn run(args: Args) -> Result<(), String> {
    let audio = wav::read(&args.input).map_err(|e| format!("{}: {e}", args.input.display()))?;
    let mono = audio.to_mono();
    if mono.is_empty() {
        return Err(format!("{}: file contains no audio", args.input.display()));
    }
    let seconds = mono.len() as f64 / audio.sample_rate as f64;
    let at_48k = if audio.sample_rate == SAMPLE_RATE {
        mono
    } else {
        resample_offline(&mono, audio.sample_rate, SAMPLE_RATE)
    };

    let controls = Controls::new(args.enabled, args.strength);
    controls.set_echo_removal(args.echo_removal);
    controls.set_auto_volume(args.auto_volume);
    controls.set_background_voices(args.background_voices);
    let resolved = resolve(&args.model, args.strength).map_err(|e| e.to_string())?;
    let kind = resolved.suppressor.kind();
    let mut proc = FrameProcessor::with_suppressor(controls, None, resolved.suppressor);
    let delay = FrameProcessor::DELAY;
    let total = at_48k.len() + delay;
    let mut out = Vec::with_capacity(total.div_ceil(FRAME_SIZE) * FRAME_SIZE);
    let mut frame = vec![0.0f32; FRAME_SIZE];
    let mut att_sum = 0.0f64;
    let mut frames = 0usize;
    let t0 = Instant::now();
    let mut start = 0;
    while start < total {
        for (i, s) in frame.iter_mut().enumerate() {
            *s = at_48k.get(start + i).copied().unwrap_or(0.0);
        }
        proc.process(&mut frame);
        out.extend_from_slice(&frame);
        att_sum += proc.attenuation_db() as f64;
        frames += 1;
        start += FRAME_SIZE;
    }
    let elapsed = t0.elapsed().as_secs_f64();
    out.drain(..delay.min(out.len()));
    out.truncate(at_48k.len());

    let (samples, rate) = if args.keep_rate && audio.sample_rate != SAMPLE_RATE {
        (
            resample_offline(&out, SAMPLE_RATE, audio.sample_rate),
            audio.sample_rate,
        )
    } else {
        (out, SAMPLE_RATE)
    };
    let peak = samples.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    let encoding = if args.float {
        WavEncoding::Float32
    } else {
        WavEncoding::Pcm16
    };
    wav::write(
        &args.output,
        &Audio {
            sample_rate: rate,
            channels: 1,
            samples,
        },
        encoding,
    )
    .map_err(|e| format!("{}: {e}", args.output.display()))?;

    println!(
        "input      {} ({} Hz, {} ch, {:.2} s)",
        args.input.display(),
        audio.sample_rate,
        audio.channels,
        seconds
    );
    println!(
        "mode       {}{}",
        args.strength.name(),
        if args.enabled {
            ""
        } else {
            " (processing off: pass-through)"
        }
    );
    println!(
        "suppressor {}{}",
        kind.name(),
        resolved
            .path
            .as_ref()
            .map(|p| format!(" ({})", p.display()))
            .unwrap_or_default()
    );
    for note in &resolved.notes {
        println!("           {note}");
    }
    println!(
        "echo removal {}, auto volume {}, background voice removal {}",
        if args.echo_removal { "on" } else { "off" },
        if args.auto_volume { "on" } else { "off" },
        if args.background_voices { "on" } else { "off" }
    );
    println!(
        "output     {} ({} Hz, mono, {})",
        args.output.display(),
        rate,
        if args.float {
            "32-bit float"
        } else {
            "16-bit PCM"
        }
    );
    println!(
        "avg noise reduction  {:.1} dB",
        att_sum / frames.max(1) as f64
    );
    println!(
        "speed      {:.1}x real time ({:.3} ms per 10 ms frame)",
        seconds / elapsed.max(1e-9),
        elapsed * 1000.0 / frames.max(1) as f64
    );
    if peak >= 1.0 {
        println!("warning    output reached full scale (peak {peak:.2}); 16-bit output is clipped");
    }
    Ok(())
}

fn main() -> ExitCode {
    hushwave_engine::logger::init();
    match parse_args() {
        Err(e) => {
            if !e.is_empty() {
                eprintln!("error: {e}");
            }
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
        Ok(args) => match run(args) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("error: {e}");
                ExitCode::FAILURE
            }
        },
    }
}
