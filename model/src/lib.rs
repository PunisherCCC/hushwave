//! HushNet neural noise suppression: inference written from scratch.
//!
//! * [`simd`]: matrix-vector kernels (AVX2+FMA / SSE2 / scalar, chosen at
//!   runtime).
//! * [`layers`]: Linear, GRU, causal Conv2d with PyTorch semantics.
//! * [`features`]: ERB and complex input features.
//! * [`weights`]: the `.hwnn` weight file format.
//! * [`net`]: the streaming network ([`HushNet`]).
//!
//! Real-time rule: after construction, [`HushNet::process`] does not
//! allocate, lock or make system calls.

#![forbid(unsafe_op_in_unsafe_fn)]

pub mod features;
pub mod layers;
pub mod net;
pub mod simd;
pub mod weights;

pub use net::{FrameOutput, HushNet};
pub use weights::{ModelConfig, Weights, WeightsError};
