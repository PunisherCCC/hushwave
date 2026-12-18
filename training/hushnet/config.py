"""Model and feature configuration (stored in the .hwnn header)."""

from __future__ import annotations

import math
from dataclasses import dataclass, field

SAMPLE_RATE = 48_000
FFT_SIZE = 960          # 20 ms analysis window
HOP = 480               # 10 ms frames
SYNTH_OVERLAP = 120     # 2.5 ms synthesis cross-fade (low-delay STFT)
NUM_BINS = FFT_SIZE // 2 + 1


def freq2erb(f: float) -> float:
    return 9.265 * math.log1p(f / (24.7 * 9.265))


def erb2freq(e: float) -> float:
    return 24.7 * 9.265 * (math.exp(e / 9.265) - 1.0)


def erb_widths(sr: int = SAMPLE_RATE, fft_size: int = FFT_SIZE, nb_bands: int = 32, min_bins: int = 2) -> list[int]:
    """Number of FFT bins per ERB band (DeepFilterNet's layout).

    Bands are equally spaced on the ERB-rate scale; every band has at least
    `min_bins` bins; the widths sum to fft_size // 2 + 1.
    """
    nyq = sr // 2
    bin_hz = sr / fft_size
    lo, hi = freq2erb(0.0), freq2erb(nyq)
    step = (hi - lo) / nb_bands
    widths: list[int] = []
    prev = 0
    over = 0
    for i in range(1, nb_bands + 1):
        f = erb2freq(lo + i * step)
        fb = int(round(f / bin_hz))
        n = fb - prev - over
        if n < min_bins:
            over = min_bins - n
            n = min_bins
        else:
            over = 0
        widths.append(n)
        prev = fb
    total = fft_size // 2 + 1
    widths[-1] += total - sum(widths)
    if widths[-1] < 1 or any(w < 1 for w in widths):
        raise ValueError("invalid ERB layout")
    return widths


def linspace(a: float, b: float, n: int) -> list[float]:
    if n == 1:
        return [a]
    return [a + (b - a) * i / (n - 1) for i in range(n)]


@dataclass
class ModelConfig:
    """Architecture + feature constants. Defaults: the full model."""

    nb_erb: int = 32
    nb_df: int = 96            # deep filter on bins 0..95 (0 - 4.75 kHz)
    df_order: int = 5          # current + 4 past frames
    conv_ch: int = 32
    hidden: int = 256
    norm_tau: float = 1.0      # seconds, running normalisation
    feat_scale: float = 1.0 / FFT_SIZE
    sample_rate: int = SAMPLE_RATE
    fft_size: int = FFT_SIZE
    hop: int = HOP
    arch: int = 1
    erb_widths: list[int] = field(default_factory=list)
    erb_mean_init: list[float] = field(default_factory=list)
    unit_norm_init: list[float] = field(default_factory=list)

    def __post_init__(self) -> None:
        if not self.erb_widths:
            self.erb_widths = erb_widths(self.sample_rate, self.fft_size, self.nb_erb)
        if not self.erb_mean_init:
            self.erb_mean_init = linspace(-60.0, -90.0, self.nb_erb)
        if not self.unit_norm_init:
            self.unit_norm_init = linspace(0.001, 0.0001, self.nb_df)

    @property
    def norm_alpha(self) -> float:
        # Stored as float32 in the file; round here so Python uses the
        # exact same value as Rust.
        import struct

        a = math.exp(-self.hop / self.sample_rate / self.norm_tau)
        return struct.unpack("<f", struct.pack("<f", a))[0]

    @property
    def num_bins(self) -> int:
        return self.fft_size // 2 + 1

    @staticmethod
    def full() -> "ModelConfig":
        return ModelConfig()

    @staticmethod
    def lite() -> "ModelConfig":
        return ModelConfig(conv_ch=16, hidden=128)

    @staticmethod
    def by_name(name: str) -> "ModelConfig":
        return {"full": ModelConfig.full, "lite": ModelConfig.lite}[name]()
