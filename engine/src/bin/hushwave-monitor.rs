//! Test app: microphone → noise suppression → headphones (or Hushwave Mic),
//! with live statistics and A/B switching.
//!
//! ```text
//! hushwave-monitor --list
//! hushwave-monitor [--input <n|name>] [--output <n|name> | --virtual-mic]
//!                  [--mode light|balanced|max] [--off] [--no-low-latency]
//!                  [--model auto|dsp|<file.hwnn>]
//! ```
//!
//! By default the processed audio plays on headphones. With `--virtual-mic`
//! it goes to the "Hushwave Mic" virtual microphone instead (driver
//! required); select "Hushwave Mic" in Discord, Zoom, etc.
//!
//! While running, type a key and press Enter:
//! `o` toggle processing, `1`/`2`/`3` light/balanced/max, `e` echo removal,
//! `a` auto volume, `b` background voice removal, `q` quit.
//!
//! Use headphones: speakers would feed the output back into the microphone.

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    app::main()
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("hushwave-monitor needs Windows (WASAPI). Use hushwave-cli for offline tests.");
    std::process::ExitCode::FAILURE
}

#[cfg(windows)]
mod app {
    use hushwave_engine::consts::SAMPLE_RATE;
    use hushwave_engine::model_select::ModelChoice;
    use hushwave_engine::processor::Controls;
    use hushwave_engine::stats::EngineStats;
    use hushwave_engine::sysinfo::{resident_memory_bytes, CpuMeter};
    use hushwave_engine::win::com::ComApartment;
    use hushwave_engine::win::{
        list_devices, DeviceInfo, Direction, LiveConfig, LiveEngine, OutputTarget,
    };
    use hushwave_engine::Strength;
    use std::io::{BufRead, Write};
    use std::process::ExitCode;
    use std::sync::atomic::Ordering;
    use std::sync::mpsc::{channel, RecvTimeoutError};
    use std::time::Duration;

    const USAGE: &str =
        "usage: hushwave-monitor [--list] [--input <n|name>] [--output <n|name> | --virtual-mic] \
                         [--mode light|balanced|max] [--off] [--no-low-latency] \
                         [--model auto|dsp|<file.hwnn>]";

    struct Args {
        list: bool,
        input: Option<String>,
        output: Option<String>,
        virtual_mic: bool,
        strength: Strength,
        enabled: bool,
        low_latency: bool,
        model: ModelChoice,
    }

    fn parse() -> Result<Args, String> {
        let mut a = Args {
            list: false,
            input: None,
            output: None,
            virtual_mic: false,
            strength: Strength::Balanced,
            enabled: true,
            low_latency: true,
            model: ModelChoice::Auto,
        };
        let mut it = std::env::args().skip(1);
        while let Some(x) = it.next() {
            match x.as_str() {
                "--list" | "-l" => a.list = true,
                "--input" | "-i" => a.input = Some(it.next().ok_or("--input needs a value")?),
                "--output" | "-o" => a.output = Some(it.next().ok_or("--output needs a value")?),
                "--mode" | "-m" => {
                    let v = it.next().ok_or("--mode needs a value")?;
                    a.strength =
                        Strength::parse(&v).ok_or_else(|| format!("unknown mode '{v}'"))?;
                }
                "--virtual-mic" | "-v" => a.virtual_mic = true,
                "--off" => a.enabled = false,
                "--no-low-latency" => a.low_latency = false,
                "--model" => {
                    a.model = ModelChoice::parse(&it.next().ok_or("--model needs a value")?)
                }
                "-h" | "--help" => return Err(String::new()),
                s => return Err(format!("unknown option '{s}'")),
            }
        }
        if a.virtual_mic && a.output.is_some() {
            return Err("use either --output or --virtual-mic".into());
        }
        Ok(a)
    }

    fn print_devices(title: &str, devs: &[DeviceInfo]) {
        println!("{title}:");
        if devs.is_empty() {
            println!("  (none)");
        }
        for (i, d) in devs.iter().enumerate() {
            println!(
                "  {i}: {}{}",
                d.name,
                if d.is_default { "  [default]" } else { "" }
            );
        }
    }

    /// Resolve "2" (index) or "usb" (case-insensitive name fragment).
    fn pick(
        spec: &Option<String>,
        devs: &[DeviceInfo],
        what: &str,
    ) -> Result<Option<String>, String> {
        let Some(spec) = spec else { return Ok(None) };
        if let Ok(i) = spec.parse::<usize>() {
            return devs
                .get(i)
                .map(|d| Some(d.id.clone()))
                .ok_or_else(|| format!("no {what} with index {i} (see --list)"));
        }
        let needle = spec.to_lowercase();
        let hits: Vec<&DeviceInfo> = devs
            .iter()
            .filter(|d| d.name.to_lowercase().contains(&needle))
            .collect();
        match hits.len() {
            1 => Ok(Some(hits[0].id.clone())),
            0 => Err(format!("no {what} matches '{spec}' (see --list)")),
            _ => Err(format!(
                "'{spec}' matches several {what}s; use the index from --list"
            )),
        }
    }

    fn status_line(engine: &LiveEngine, s: &EngineStats, cpu: &mut CpuMeter) -> String {
        let c = engine.controls();
        let engine_ms = s.engine_latency_ms();
        let (extra_ms, extra_label, sink) = match engine.virtual_mic_status() {
            Some(vm) => {
                let buf_ms = vm.fill as f32 * 1000.0 / SAMPLE_RATE as f32;
                (
                    buf_ms,
                    "driver buffer",
                    format!(
                        " | Hushwave Mic {} (underruns {}, trims {})",
                        if vm.consumer_active { "IN USE" } else { "idle" },
                        vm.consumer_underruns,
                        vm.consumer_trims
                    ),
                )
            }
            None => {
                let ring_ms =
                    s.ring_fill.load(Ordering::Relaxed) as f32 * 1000.0 / SAMPLE_RATE as f32;
                (
                    ring_ms + s.render_queued_ms.load(),
                    "monitor",
                    String::new(),
                )
            }
        };
        let cpu_pct = cpu
            .sample_percent()
            .map(|v| format!("{v:.2}%"))
            .unwrap_or_else(|| "n/a".into());
        let ram = resident_memory_bytes()
            .map(|b| format!("{:.1} MB", b as f64 / 1_048_576.0))
            .unwrap_or_else(|| "n/a".into());
        format!(
            "[{:<3} {:<8} {}{}{}] noise -{:>4.1} dB | voice {:>3.0}% | agc {:>+5.1} gate {:>5.1} dB | in {:>5.1} / out {:>5.1} dBFS | DSP {:.2}% core (peak {:.1}%) | CPU {} | RAM {} | latency {:.1} ms (+{} {:.1} ms) | under {} over {} trim {} glitch {}{}",
            if c.enabled() { "ON" } else { "OFF" },
            c.strength().name(),
            if c.echo_removal() { "E" } else { "-" },
            if c.auto_volume() { "A" } else { "-" },
            if c.background_voices() { "B" } else { "-" },
            s.attenuation_db.load().max(0.0),
            s.speech_probability.load() * 100.0,
            s.agc_gain_db.load(),
            s.gate_gain_db.load(),
            s.input_dbfs.load(),
            s.output_dbfs.load(),
            s.dsp_load.load() * 100.0,
            s.take_peak_load() * 100.0,
            cpu_pct,
            ram,
            engine_ms,
            extra_label,
            extra_ms,
            EngineStats::get(&s.underruns),
            EngineStats::get(&s.overruns),
            EngineStats::get(&s.latency_trims),
            EngineStats::get(&s.capture_glitches),
            sink,
        )
    }

    pub fn main() -> ExitCode {
        hushwave_engine::logger::init();
        let args = match parse() {
            Ok(a) => a,
            Err(e) => {
                if !e.is_empty() {
                    eprintln!("error: {e}");
                }
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
        };

        // Device listing / selection happens on the main thread.
        let (inputs, outputs) = {
            let _com = match ComApartment::multithreaded() {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("error: {e}");
                    return ExitCode::FAILURE;
                }
            };
            match (
                list_devices(Direction::Capture),
                list_devices(Direction::Render),
            ) {
                (Ok(i), Ok(o)) => (i, o),
                (Err(e), _) | (_, Err(e)) => {
                    eprintln!("error: {e}");
                    return ExitCode::FAILURE;
                }
            }
        };
        if args.list {
            print_devices("Microphones", &inputs);
            print_devices("Outputs", &outputs);
            return ExitCode::SUCCESS;
        }
        let (input_id, output_id) = match (
            pick(&args.input, &inputs, "microphone"),
            pick(&args.output, &outputs, "output"),
        ) {
            (Ok(i), Ok(o)) => (i, o),
            (Err(e), _) | (_, Err(e)) => {
                eprintln!("error: {e}");
                return ExitCode::from(2);
            }
        };

        let controls = Controls::new(args.enabled, args.strength);
        let output = if args.virtual_mic {
            OutputTarget::VirtualMic
        } else {
            OutputTarget::Device(output_id)
        };
        let config = LiveConfig {
            input_id,
            output,
            low_latency: args.low_latency,
            model: args.model,
        };
        let engine = match LiveEngine::start(config, controls.clone()) {
            Ok(e) => e,
            Err(e) => {
                eprintln!("error: {e}");
                return ExitCode::FAILURE;
            }
        };

        println!(
            "Suppressor: {}{}",
            engine.suppressor_kind().name(),
            engine
                .model_path()
                .map(|p| format!(" ({})", p.display()))
                .unwrap_or_default()
        );
        for n in engine.model_notes() {
            println!("            {n}");
        }
        let ci = engine.capture_info();
        println!(
            "Microphone: {}  ({} Hz, {} ch, {:?}, period {:.2} ms{})",
            ci.device_name,
            ci.sample_rate,
            ci.channels,
            ci.format,
            ci.period_ms,
            if ci.low_latency {
                ", low-latency mode"
            } else {
                ""
            }
        );
        match engine.render_info() {
            Some(ri) => {
                println!(
                    "Output:     {}  ({} Hz, {} ch, {:?}, period {:.2} ms{})",
                    ri.device_name,
                    ri.sample_rate,
                    ri.channels,
                    ri.format,
                    ri.period_ms,
                    if ri.low_latency { ", low-latency mode" } else { "" }
                );
                println!("Use headphones.");
            }
            None => println!(
                "Output:     \"Hushwave Mic\" virtual microphone. Select it in Discord, Zoom, Teams, ..."
            ),
        }
        println!(
            "Keys + Enter: o = on/off, 1/2/3 = light/balanced/max, e = echo removal, a = auto volume, b = background voices, q = quit"
        );
        println!("Status: [on/off mode E=echo removal A=auto volume B=background voice removal]");

        let (tx, rx) = channel::<String>();
        let _ = std::thread::Builder::new()
            .name("stdin".into())
            .spawn(move || {
                let stdin = std::io::stdin();
                for line in stdin.lock().lines() {
                    let Ok(l) = line else { break };
                    if tx.send(l).is_err() {
                        break;
                    }
                }
            });

        let stats = engine.stats().clone();
        let mut cpu = CpuMeter::new();
        loop {
            match rx.recv_timeout(Duration::from_secs(1)) {
                Ok(cmd) => match cmd.trim() {
                    "o" | "O" => {
                        controls.set_enabled(!controls.enabled());
                        println!(
                            "processing {}",
                            if controls.enabled() { "ON" } else { "OFF" }
                        );
                    }
                    "1" => controls.set_strength(Strength::Light),
                    "2" => controls.set_strength(Strength::Balanced),
                    "3" => controls.set_strength(Strength::Max),
                    "e" | "E" => {
                        controls.set_echo_removal(!controls.echo_removal());
                        println!(
                            "echo removal {}",
                            if controls.echo_removal() { "ON" } else { "OFF" }
                        );
                    }
                    "a" | "A" => {
                        controls.set_auto_volume(!controls.auto_volume());
                        println!(
                            "auto volume {}",
                            if controls.auto_volume() { "ON" } else { "OFF" }
                        );
                    }
                    "b" | "B" => {
                        controls.set_background_voices(!controls.background_voices());
                        println!(
                            "background voice removal {}",
                            if controls.background_voices() {
                                "ON"
                            } else {
                                "OFF"
                            }
                        );
                    }
                    "q" | "Q" => break,
                    "" => {}
                    other => println!("unknown command '{other}' (o, 1, 2, 3, e, a, b, q)"),
                },
                Err(RecvTimeoutError::Timeout) => {
                    if !engine.is_running() {
                        let why = engine
                            .failure()
                            .map(|e| e.to_string())
                            .unwrap_or_else(|| "audio stopped".into());
                        eprintln!("error: {why}");
                        return ExitCode::FAILURE;
                    }
                    println!("{}", status_line(&engine, &stats, &mut cpu));
                    let _ = std::io::stdout().flush();
                }
                // stdin closed (e.g. run without a console): keep running
                // until the engine stops.
                Err(RecvTimeoutError::Disconnected) => {
                    std::thread::sleep(Duration::from_secs(1));
                    if !engine.is_running() {
                        break;
                    }
                    println!("{}", status_line(&engine, &stats, &mut cpu));
                }
            }
        }
        drop(engine);
        println!("stopped");
        ExitCode::SUCCESS
    }
}
