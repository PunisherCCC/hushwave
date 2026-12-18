"""HushNet: training-side reference implementation of the Hushwave model.

Everything here mirrors the Rust inference code exactly (STFT, features,
network); `scripts/parity.py` checks both produce the same output.
"""

__version__ = "1.0.0"
