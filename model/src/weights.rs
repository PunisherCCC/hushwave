//! `.hwnn` weight file: compact binary format with a version header.
//!
//! All values little-endian.
//!
//! ```text
//! magic           4 bytes   "HWNN"
//! format_version  u32       1
//! -- model config --
//! arch            u32       1 = HushNet v1
//! sample_rate     u32       48000
//! fft_size        u32       960
//! hop             u32       480
//! nb_erb          u32       32
//! nb_df           u32       96
//! df_order        u32       5
//! conv_ch         u32       32 (lite: 16)
//! hidden          u32       256 (lite: 128)
//! norm_alpha      f32       running-normalisation decay
//! feat_scale      f32       spectrum scale applied before features
//! erb_widths      u32[nb_erb]   bins per ERB band (sum = fft_size/2 + 1)
//! erb_mean_init   f32[nb_erb]   initial running mean of ERB features (dB)
//! unit_norm_init  f32[nb_df]    initial running mean of |X| for DF features
//! -- tensors --
//! count           u32
//! repeated: name_len u32, name utf-8, ndim u32, dims u32[ndim], data f32[prod(dims)]
//! -- trailer --
//! crc32           u32       CRC-32 (IEEE) of every preceding byte
//! ```
//!
//! `training/hushnet/export.py` writes this format.

use std::collections::HashMap;
use std::fmt;

pub const MAGIC: &[u8; 4] = b"HWNN";
pub const FORMAT_VERSION: u32 = 1;
pub const ARCH_HUSHNET_V1: u32 = 1;

/// Architecture and feature parameters stored in the file.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelConfig {
    pub arch: u32,
    pub sample_rate: u32,
    pub fft_size: usize,
    pub hop: usize,
    pub nb_erb: usize,
    pub nb_df: usize,
    pub df_order: usize,
    pub conv_ch: usize,
    pub hidden: usize,
    pub norm_alpha: f32,
    pub feat_scale: f32,
    pub erb_widths: Vec<usize>,
    pub erb_mean_init: Vec<f32>,
    pub unit_norm_init: Vec<f32>,
}

impl ModelConfig {
    pub fn num_bins(&self) -> usize {
        self.fft_size / 2 + 1
    }
}

/// A named tensor.
#[derive(Clone, Debug, PartialEq)]
pub struct Tensor {
    pub dims: Vec<usize>,
    pub data: Vec<f32>,
}

/// Parsed weight file.
#[derive(Clone, Debug)]
pub struct Weights {
    pub config: ModelConfig,
    tensors: HashMap<String, Tensor>,
}

/// Errors while reading a weight file.
#[derive(Debug, Clone, PartialEq)]
pub enum WeightsError {
    Io(String),
    BadMagic,
    UnsupportedVersion(u32),
    UnsupportedArch(u32),
    Truncated,
    Checksum {
        stored: u32,
        computed: u32,
    },
    Invalid(String),
    MissingTensor(String),
    ShapeMismatch {
        name: String,
        expected: Vec<usize>,
        found: Vec<usize>,
    },
}

impl fmt::Display for WeightsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WeightsError::Io(e) => write!(f, "cannot read model file: {e}"),
            WeightsError::BadMagic => write!(f, "not a Hushwave model file"),
            WeightsError::UnsupportedVersion(v) => {
                write!(f, "model file format version {v} is not supported")
            }
            WeightsError::UnsupportedArch(a) => {
                write!(f, "model architecture {a} is not supported")
            }
            WeightsError::Truncated => write!(f, "model file is truncated"),
            WeightsError::Checksum { stored, computed } => {
                write!(
                    f,
                    "model file is corrupted (crc {stored:08x}, expected {computed:08x})"
                )
            }
            WeightsError::Invalid(m) => write!(f, "invalid model file: {m}"),
            WeightsError::MissingTensor(n) => write!(f, "model file lacks tensor '{n}'"),
            WeightsError::ShapeMismatch {
                name,
                expected,
                found,
            } => {
                write!(
                    f,
                    "tensor '{name}' has shape {found:?}, expected {expected:?}"
                )
            }
        }
    }
}

impl std::error::Error for WeightsError {}

/// CRC-32 (IEEE 802.3, reflected, init/xorout 0xFFFFFFFF).
pub fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (i, t) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
        *t = c;
    }
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc = table[((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

struct Reader<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], WeightsError> {
        let end = self.pos.checked_add(n).ok_or(WeightsError::Truncated)?;
        let s = self.b.get(self.pos..end).ok_or(WeightsError::Truncated)?;
        self.pos = end;
        Ok(s)
    }
    fn u32(&mut self) -> Result<u32, WeightsError> {
        let s = self.take(4)?;
        Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }
    fn usize(&mut self, max: usize, what: &str) -> Result<usize, WeightsError> {
        let v = self.u32()? as usize;
        if v > max {
            return Err(WeightsError::Invalid(format!(
                "{what} = {v} is out of range"
            )));
        }
        Ok(v)
    }
    fn f32(&mut self) -> Result<f32, WeightsError> {
        Ok(f32::from_bits(self.u32()?))
    }
    fn f32s(&mut self, n: usize) -> Result<Vec<f32>, WeightsError> {
        let s = self.take(n.checked_mul(4).ok_or(WeightsError::Truncated)?)?;
        Ok(s.chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect())
    }
}

impl Weights {
    /// Parse a weight file from memory.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, WeightsError> {
        if bytes.len() < 12 {
            return Err(WeightsError::Truncated);
        }
        if &bytes[..4] != MAGIC {
            return Err(WeightsError::BadMagic);
        }
        let body = &bytes[..bytes.len() - 4];
        let t = &bytes[bytes.len() - 4..];
        let stored = u32::from_le_bytes([t[0], t[1], t[2], t[3]]);
        let computed = crc32(body);
        if stored != computed {
            return Err(WeightsError::Checksum { stored, computed });
        }

        let mut r = Reader { b: body, pos: 4 };
        let version = r.u32()?;
        if version != FORMAT_VERSION {
            return Err(WeightsError::UnsupportedVersion(version));
        }
        let arch = r.u32()?;
        if arch != ARCH_HUSHNET_V1 {
            return Err(WeightsError::UnsupportedArch(arch));
        }
        let sample_rate = r.u32()?;
        let fft_size = r.usize(1 << 16, "fft_size")?;
        let hop = r.usize(1 << 16, "hop")?;
        let nb_erb = r.usize(1024, "nb_erb")?;
        let nb_df = r.usize(4096, "nb_df")?;
        let df_order = r.usize(64, "df_order")?;
        let conv_ch = r.usize(1024, "conv_ch")?;
        let hidden = r.usize(4096, "hidden")?;
        let norm_alpha = r.f32()?;
        let feat_scale = r.f32()?;
        let mut erb_widths = Vec::with_capacity(nb_erb);
        for _ in 0..nb_erb {
            erb_widths.push(r.usize(1 << 16, "erb width")?);
        }
        let erb_mean_init = r.f32s(nb_erb)?;
        let unit_norm_init = r.f32s(nb_df)?;
        let config = ModelConfig {
            arch,
            sample_rate,
            fft_size,
            hop,
            nb_erb,
            nb_df,
            df_order,
            conv_ch,
            hidden,
            norm_alpha,
            feat_scale,
            erb_widths,
            erb_mean_init,
            unit_norm_init,
        };
        validate(&config)?;

        let count = r.usize(4096, "tensor count")?;
        let mut tensors = HashMap::with_capacity(count);
        for _ in 0..count {
            let n = r.usize(256, "tensor name length")?;
            let name = std::str::from_utf8(r.take(n)?)
                .map_err(|_| WeightsError::Invalid("tensor name is not UTF-8".into()))?
                .to_string();
            let ndim = r.usize(8, "tensor rank")?;
            let mut dims = Vec::with_capacity(ndim);
            let mut total = 1usize;
            for _ in 0..ndim {
                let d = r.usize(1 << 24, "tensor dimension")?;
                total = total.checked_mul(d).ok_or(WeightsError::Truncated)?;
                dims.push(d);
            }
            if total > 64 << 20 {
                return Err(WeightsError::Invalid(format!(
                    "tensor '{name}' is too large"
                )));
            }
            let data = r.f32s(total)?;
            if data.iter().any(|v| !v.is_finite()) {
                return Err(WeightsError::Invalid(format!(
                    "tensor '{name}' contains NaN or Inf"
                )));
            }
            tensors.insert(name, Tensor { dims, data });
        }
        if r.pos != body.len() {
            return Err(WeightsError::Invalid("trailing data".into()));
        }
        Ok(Self { config, tensors })
    }

    /// Read a weight file from disk.
    pub fn from_file(path: &std::path::Path) -> Result<Self, WeightsError> {
        let bytes = std::fs::read(path)
            .map_err(|e| WeightsError::Io(format!("{}: {e}", path.display())))?;
        Self::from_bytes(&bytes)
    }

    /// Remove and return a tensor, checking its shape.
    pub fn take(&mut self, name: &str, dims: &[usize]) -> Result<Vec<f32>, WeightsError> {
        let t = self
            .tensors
            .remove(name)
            .ok_or_else(|| WeightsError::MissingTensor(name.to_string()))?;
        if t.dims != dims {
            return Err(WeightsError::ShapeMismatch {
                name: name.to_string(),
                expected: dims.to_vec(),
                found: t.dims,
            });
        }
        Ok(t.data)
    }

    /// Names of tensors not consumed yet.
    pub fn remaining(&self) -> Vec<String> {
        let mut v: Vec<String> = self.tensors.keys().cloned().collect();
        v.sort();
        v
    }

    /// Serialise (used by tests and tools; the training side has its own
    /// writer in Python).
    pub fn to_bytes(config: &ModelConfig, tensors: &[(&str, &Tensor)]) -> Vec<u8> {
        let mut b = Vec::new();
        let u = |b: &mut Vec<u8>, v: u32| b.extend_from_slice(&v.to_le_bytes());
        b.extend_from_slice(MAGIC);
        u(&mut b, FORMAT_VERSION);
        u(&mut b, config.arch);
        u(&mut b, config.sample_rate);
        for v in [
            config.fft_size,
            config.hop,
            config.nb_erb,
            config.nb_df,
            config.df_order,
            config.conv_ch,
            config.hidden,
        ] {
            u(&mut b, v as u32);
        }
        b.extend_from_slice(&config.norm_alpha.to_le_bytes());
        b.extend_from_slice(&config.feat_scale.to_le_bytes());
        for &w in &config.erb_widths {
            u(&mut b, w as u32);
        }
        for v in config.erb_mean_init.iter().chain(&config.unit_norm_init) {
            b.extend_from_slice(&v.to_le_bytes());
        }
        u(&mut b, tensors.len() as u32);
        for (name, t) in tensors {
            u(&mut b, name.len() as u32);
            b.extend_from_slice(name.as_bytes());
            u(&mut b, t.dims.len() as u32);
            for &d in &t.dims {
                u(&mut b, d as u32);
            }
            for v in &t.data {
                b.extend_from_slice(&v.to_le_bytes());
            }
        }
        let crc = crc32(&b);
        u(&mut b, crc);
        b
    }
}

fn validate(c: &ModelConfig) -> Result<(), WeightsError> {
    let bins = c.num_bins();
    let invalid = |m: &str| Err(WeightsError::Invalid(m.to_string()));
    if c.fft_size == 0 || c.hop == 0 || c.hop > c.fft_size {
        return invalid("bad fft_size / hop");
    }
    if c.erb_widths.iter().sum::<usize>() != bins || c.erb_widths.contains(&0) {
        return invalid("ERB band widths must be non-zero and cover all bins");
    }
    if c.nb_df == 0 || c.nb_df > bins || c.df_order == 0 {
        return invalid("bad deep-filter configuration");
    }
    if c.nb_erb < 4 || c.nb_erb % 4 != 0 || c.nb_df % 2 != 0 {
        return invalid("nb_erb must be a multiple of 4 and nb_df even (strided convs)");
    }
    if c.conv_ch == 0 || c.hidden == 0 {
        return invalid("bad layer sizes");
    }
    if !(0.0..1.0).contains(&c.norm_alpha) || c.feat_scale.is_nan() || c.feat_scale <= 0.0 {
        return invalid("bad normalisation constants");
    }
    if c.unit_norm_init.iter().any(|&v| v.is_nan() || v <= 0.0) {
        return invalid("unit_norm_init must be positive");
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn tiny_config() -> ModelConfig {
        ModelConfig {
            arch: ARCH_HUSHNET_V1,
            sample_rate: 48_000,
            fft_size: 960,
            hop: 480,
            nb_erb: 32,
            nb_df: 96,
            df_order: 5,
            conv_ch: 4,
            hidden: 8,
            norm_alpha: 0.99,
            feat_scale: 1.0 / 960.0,
            erb_widths: {
                let mut w = vec![15usize; 32];
                w[31] = 481 - 15 * 31;
                w
            },
            erb_mean_init: vec![-60.0; 32],
            unit_norm_init: vec![0.001; 96],
        }
    }

    #[test]
    fn crc32_known_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn round_trip_and_corruption() {
        let c = tiny_config();
        let t = Tensor {
            dims: vec![2, 3],
            data: vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0],
        };
        let bytes = Weights::to_bytes(&c, &[("a.weight", &t)]);
        let mut w = Weights::from_bytes(&bytes).expect("parse");
        assert_eq!(w.config, c);
        assert!(matches!(
            w.take("a.weight", &[3, 2]),
            Err(WeightsError::ShapeMismatch { .. })
        ));
        let mut w2 = Weights::from_bytes(&bytes).expect("parse");
        assert_eq!(w2.take("a.weight", &[2, 3]).expect("tensor"), t.data);
        assert!(w2.remaining().is_empty());
        assert!(matches!(
            w.take("missing", &[1]),
            Err(WeightsError::MissingTensor(_))
        ));

        let mut bad = bytes.clone();
        bad[40] ^= 1;
        assert!(matches!(
            Weights::from_bytes(&bad),
            Err(WeightsError::Checksum { .. })
        ));
        assert!(matches!(
            Weights::from_bytes(&bytes[..bytes.len() - 9]),
            Err(WeightsError::Checksum { .. })
        ));
        assert_eq!(
            Weights::from_bytes(b"NOPE00000000").err(),
            Some(WeightsError::BadMagic)
        );
    }

    #[test]
    fn rejects_bad_config() {
        let mut c = tiny_config();
        c.erb_widths[0] += 1;
        let bytes = Weights::to_bytes(&c, &[]);
        assert!(matches!(
            Weights::from_bytes(&bytes),
            Err(WeightsError::Invalid(_))
        ));
    }
}
