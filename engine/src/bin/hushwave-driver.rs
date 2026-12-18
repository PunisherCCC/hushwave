//! Installs, removes and inspects the "Hushwave Mic" virtual microphone
//! driver. Run from an administrator terminal.
//!
//! ```text
//! hushwave-driver status
//! hushwave-driver install [path\to\hushwavemic.inf]
//! hushwave-driver uninstall
//! hushwave-driver selftest
//! hushwave-driver stress [minutes]
//! ```
//!
//! `selftest` plays a test signal through "Hushwave Mic" and reads it back
//! like an app would (no microphone needed; stop the Hushwave engine first).
//! `stress` hammers the driver for Driver Verifier runs (default 10
//! minutes; see docs/phase6.md).
//!
//! Without a path, `install` looks for `hushwavemic.inf` next to the
//! executable and in `driver\` next to it.
//! It exits with code 4 when the driver installed but Windows refuses its
//! signature (Device Manager code 52), so an installer can roll back.

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    tool::main()
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("hushwave-driver manages a Windows driver and only runs on Windows.");
    std::process::ExitCode::FAILURE
}

#[cfg(windows)]
mod tool {
    use hushwave_engine::consts::SAMPLE_RATE;
    use hushwave_engine::win::driver_install::{
        device_state, install, ring_status, uninstall, DeviceState,
    };
    use std::path::PathBuf;
    use std::process::ExitCode;
    use std::time::Duration;

    const USAGE: &str =
        "usage: hushwave-driver status | install [path\\to\\hushwavemic.inf] | uninstall | selftest | stress [minutes]";

    fn selftest() -> ExitCode {
        println!(
            "Self-test: writing a test signal into Hushwave Mic and recording it back (~11 s) ..."
        );
        let r = match hushwave_engine::win::selftest::run() {
            Ok(r) => r,
            Err(e) => {
                eprintln!("error: {e}");
                return ExitCode::FAILURE;
            }
        };
        println!("Endpoint: {}", r.endpoint_name);
        println!(
            "Tone:     {} windows, {} bad, worst SNR {:.1} dB, {:.1} Hz, amplitude {:.3}   {}",
            r.tone.windows,
            r.tone.bad_windows,
            r.tone.min_snr_db,
            r.tone.measured_hz,
            r.tone.amplitude,
            if r.tone.passed() { "PASS" } else { "FAIL" }
        );
        if r.latencies_ms.is_empty() {
            println!("Latency:  no bursts detected   FAIL");
        } else {
            let mut l = r.latencies_ms.clone();
            l.sort_by(|a, b| a.total_cmp(b));
            let mean = l.iter().sum::<f64>() / l.len() as f64;
            println!(
                "Latency:  driver + Windows audio engine: mean {:.1} ms, min {:.1}, max {:.1} ({} of {} bursts)",
                mean,
                l[0],
                l[l.len() - 1],
                l.len(),
                r.bursts_sent
            );
        }
        println!(
            "Driver:   underruns +{}, trims +{}, ring full {}",
            r.ring_after
                .consumer_underruns
                .saturating_sub(r.ring_before.consumer_underruns),
            r.ring_after
                .consumer_trims
                .saturating_sub(r.ring_before.consumer_trims),
            r.ring_full
        );
        if r.passed() {
            println!("RESULT: PASS");
            ExitCode::SUCCESS
        } else {
            println!("RESULT: FAIL");
            ExitCode::FAILURE
        }
    }

    fn find_inf(arg: Option<String>) -> Option<PathBuf> {
        if let Some(a) = arg {
            return Some(PathBuf::from(a));
        }
        let dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
        [
            dir.join("hushwavemic.inf"),
            dir.join("driver").join("hushwavemic.inf"),
        ]
        .into_iter()
        .find(|p| p.is_file())
    }

    fn status() -> ExitCode {
        match device_state() {
            Ok(DeviceState::NotInstalled) => {
                println!("Hushwave Mic driver: not installed");
                return ExitCode::from(3);
            }
            Ok(DeviceState::Running) => println!("Hushwave Mic driver: installed and running"),
            Ok(DeviceState::Problem(code)) => {
                println!("Hushwave Mic driver: installed but not running (Device Manager problem code {code})");
                if code == 52 {
                    println!("  code 52 = signature not trusted: enable test signing or use the attestation-signed build");
                }
            }
            Err(e) => {
                eprintln!("error: {e}");
                return ExitCode::FAILURE;
            }
        }
        match ring_status() {
            Some(s) => println!(
                "Shared ring: connected | {} | buffered {:.1} ms | driver underruns {} | trims {}",
                if s.consumer_active {
                    "an app is using Hushwave Mic"
                } else {
                    "no app is using Hushwave Mic"
                },
                s.fill as f64 * 1000.0 / SAMPLE_RATE as f64,
                s.consumer_underruns,
                s.consumer_trims
            ),
            None => println!("Shared ring: not available"),
        }
        ExitCode::SUCCESS
    }

    /// True while the Hushwave app runs (it would be a second ring producer).
    fn app_running() -> bool {
        use windows::core::w;
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
        // SAFETY: opens and closes a named mutex handle.
        unsafe {
            match OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, w!("Local\\HushwaveApp")) {
                Ok(h) => {
                    let _ = CloseHandle(h);
                    true
                }
                Err(_) => false,
            }
        }
    }

    fn stress(minutes: u64) -> ExitCode {
        if app_running() {
            eprintln!("error: quit the Hushwave app first (tray icon > Quit)");
            return ExitCode::FAILURE;
        }
        println!("Stressing Hushwave Mic for {minutes} min. Keep Driver Verifier on; a driver bug stops Windows with a blue screen naming it.");
        let r = match hushwave_engine::win::stress::run(Duration::from_secs(minutes * 60), |l| {
            println!("  {l}")
        }) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("error: {e}");
                return ExitCode::FAILURE;
            }
        };
        println!();
        println!("Ran {} s", r.seconds);
        println!(
            "Shared-mode sessions {} ({} open failures, {} stop/start inside sessions)",
            r.shared_sessions, r.shared_open_failures, r.restarts_in_session
        );
        println!(
            "Exclusive-mode formats tried {}, streams run {}",
            r.exclusive_attempts, r.exclusive_opened
        );
        let phases: Vec<String> = hushwave_engine::win::stress::PRODUCER_PHASES
            .iter()
            .zip(r.producer_phases)
            .map(|(n, c)| format!("{n} {c}"))
            .collect();
        println!("Producer phases: {}", phases.join(", "));
        println!(
            "Samples written {:.1} M, frames captured {:.1} M",
            r.samples_written as f64 / 1e6,
            r.frames_captured as f64 / 1e6
        );
        println!(
            "Bad samples delivered to apps (NaN/Inf/outside +-1): {}",
            r.bad_samples
        );
        match r.silence_peak {
            Some(p) => println!("Silence after the producer stopped: peak {p}"),
            None => println!("Silence after the producer stopped: could not be checked"),
        }
        if !r.notes.is_empty() {
            println!("Errors seen (each once):");
            for n in &r.notes {
                println!("  {n}");
            }
        }
        if r.passed() {
            println!("PASS (the driver survived; check the Verifier counters with tools\\driver-verifier.ps1 -Query)");
            ExitCode::SUCCESS
        } else {
            println!("FAIL");
            ExitCode::FAILURE
        }
    }

    pub fn main() -> ExitCode {
        hushwave_engine::logger::init();
        let mut args = std::env::args().skip(1);
        match args.next().as_deref() {
            Some("status") => status(),
            Some("selftest") => selftest(),
            Some("stress") => {
                let minutes = match args.next().map(|m| m.parse::<u64>()) {
                    None => 10,
                    Some(Ok(m)) if m > 0 => m,
                    _ => {
                        eprintln!("{USAGE}");
                        return ExitCode::from(2);
                    }
                };
                stress(minutes)
            }
            Some("install") => {
                let Some(inf) = find_inf(args.next()) else {
                    eprintln!("error: hushwavemic.inf not found; pass its path");
                    return ExitCode::from(2);
                };
                println!("Installing Hushwave Mic from {} ...", inf.display());
                match install(&inf) {
                    Ok(reboot) => {
                        println!(
                            "Installed.{}",
                            if reboot {
                                " Windows asks for a restart to finish."
                            } else {
                                ""
                            }
                        );
                        let _ = status();
                        // A driver Windows refuses to load is a failed install
                        // (the MSI rolls back instead of leaving a dead device).
                        if let Ok(DeviceState::Problem(52)) = device_state() {
                            eprintln!(
                                "error: Windows does not trust the driver's signature (problem code 52)"
                            );
                            return ExitCode::from(4);
                        }
                        ExitCode::SUCCESS
                    }
                    Err(e) => {
                        eprintln!("error: {e}");
                        ExitCode::FAILURE
                    }
                }
            }
            Some("uninstall") => match uninstall() {
                Ok(reboot) => {
                    println!(
                        "Removed.{}",
                        if reboot {
                            " Windows asks for a restart to finish."
                        } else {
                            ""
                        }
                    );
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("error: {e}");
                    ExitCode::FAILURE
                }
            },
            _ => {
                eprintln!("{USAGE}");
                ExitCode::from(2)
            }
        }
    }
}
