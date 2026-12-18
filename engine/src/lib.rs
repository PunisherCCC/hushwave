//! Hushwave audio engine.
//!
//! Portable core (all platforms): DSP blocks, the processing chain with the
//! HushNet model (or the classic DSP suppression), model selection, the lock-free
//! ring buffer, WAV I/O and statistics. Windows-only: WASAPI
//! capture and render streams and the live engine that wires them together.
//!
//! Real-time rule: code reachable from the audio threads never allocates,
//! locks, logs, or makes system calls other than the audio API itself.

#![forbid(unsafe_op_in_unsafe_fn)]

pub mod consts;
pub mod devices;
pub mod dsp;
pub mod logger;
pub mod model_select;
pub mod processor;
pub mod quality;
pub mod recorder;
pub mod ring;
pub mod rt;
pub mod scope;
pub mod selftest;
pub mod stats;
pub mod suppressor;
pub mod sysinfo;
pub mod wav;

#[cfg(windows)]
pub mod win;

pub use dsp::strength::Strength;
pub use dsp::tone::Tone;
pub use processor::{Controls, FrameProcessor, Framer};
pub use suppressor::{NeuralModel, Suppressor, SuppressorKind};
