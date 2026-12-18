//! WAV file reading and writing (RIFF/WAVE).
//!
//! Reads PCM 8/16/24/32-bit, IEEE float 32/64-bit, plain or
//! `WAVE_FORMAT_EXTENSIBLE`, any channel count. Writes 16-bit PCM or 32-bit
//! float.

use std::fmt;
use std::io::{self, Read, Write};
use std::path::Path;

const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;

/// Decoded audio: interleaved samples in `[-1, 1]`.
#[derive(Clone, Debug, PartialEq)]
pub struct Audio {
    pub sample_rate: u32,
    pub channels: u16,
    pub samples: Vec<f32>,
}

impl Audio {
    /// Number of frames (samples per channel).
    pub fn frames(&self) -> usize {
        if self.channels == 0 {
            0
        } else {
            self.samples.len() / self.channels as usize
        }
    }

    /// Average all channels into one.
    pub fn to_mono(&self) -> Vec<f32> {
        let c = self.channels.max(1) as usize;
        self.samples
            .chunks_exact(c)
            .map(|f| f.iter().sum::<f32>() / c as f32)
            .collect()
    }
}

/// Output encoding for [`write`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WavEncoding {
    Pcm16,
    Float32,
}

/// WAV I/O error.
#[derive(Debug)]
pub enum WavError {
    Io(io::Error),
    Format(String),
}

impl fmt::Display for WavError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WavError::Io(e) => write!(f, "{e}"),
            WavError::Format(m) => write!(f, "invalid WAV file: {m}"),
        }
    }
}

impl std::error::Error for WavError {}

impl From<io::Error> for WavError {
    fn from(e: io::Error) -> Self {
        WavError::Io(e)
    }
}

fn u16_at(b: &[u8], o: usize) -> Result<u16, WavError> {
    b.get(o..o + 2)
        .map(|s| u16::from_le_bytes([s[0], s[1]]))
        .ok_or_else(|| WavError::Format("truncated header".into()))
}

fn u32_at(b: &[u8], o: usize) -> Result<u32, WavError> {
    b.get(o..o + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
        .ok_or_else(|| WavError::Format("truncated header".into()))
}

/// Parse a WAV file from memory.
pub fn decode(bytes: &[u8]) -> Result<Audio, WavError> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(WavError::Format("missing RIFF/WAVE signature".into()));
    }
    let mut pos = 12;
    let mut fmt: Option<(u16, u16, u32, u16)> = None; // tag, channels, rate, bits
    let mut data: Option<&[u8]> = None;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32_at(bytes, pos + 4)? as usize;
        let body_start = pos + 8;
        // Tolerate a data chunk whose declared size runs past the end
        // (common with streamed recordings).
        let body_end = body_start.saturating_add(size).min(bytes.len());
        let body = &bytes[body_start..body_end];
        match id {
            b"fmt " => {
                let mut tag = u16_at(body, 0)?;
                let channels = u16_at(body, 2)?;
                let rate = u32_at(body, 4)?;
                let bits = u16_at(body, 14)?;
                if tag == WAVE_FORMAT_EXTENSIBLE {
                    // Sub-format GUID starts at offset 24; its first two
                    // bytes are the real format tag.
                    tag = u16_at(body, 24)?;
                }
                fmt = Some((tag, channels, rate, bits));
            }
            b"data" => data = Some(body),
            _ => {}
        }
        pos = body_start.saturating_add(size).saturating_add(size & 1);
    }
    let (tag, channels, rate, bits) = fmt.ok_or_else(|| WavError::Format("no fmt chunk".into()))?;
    let data = data.ok_or_else(|| WavError::Format("no data chunk".into()))?;
    if channels == 0 || rate == 0 {
        return Err(WavError::Format("zero channels or sample rate".into()));
    }
    let samples: Vec<f32> = match (tag, bits) {
        (WAVE_FORMAT_PCM, 8) => data.iter().map(|&b| (b as f32 - 128.0) / 128.0).collect(),
        (WAVE_FORMAT_PCM, 16) => data
            .chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32_768.0)
            .collect(),
        (WAVE_FORMAT_PCM, 24) => data
            .chunks_exact(3)
            .map(|c| (i32::from_le_bytes([0, c[0], c[1], c[2]]) >> 8) as f32 / 8_388_608.0)
            .collect(),
        (WAVE_FORMAT_PCM, 32) => data
            .chunks_exact(4)
            .map(|c| i32::from_le_bytes([c[0], c[1], c[2], c[3]]) as f32 / 2_147_483_648.0)
            .collect(),
        (WAVE_FORMAT_IEEE_FLOAT, 32) => data
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .map(|v| if v.is_finite() { v } else { 0.0 })
            .collect(),
        (WAVE_FORMAT_IEEE_FLOAT, 64) => data
            .chunks_exact(8)
            .map(|c| f64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]) as f32)
            .map(|v| if v.is_finite() { v } else { 0.0 })
            .collect(),
        _ => {
            return Err(WavError::Format(format!(
                "unsupported encoding (format tag {tag}, {bits} bits)"
            )))
        }
    };
    let whole = samples.len() - samples.len() % channels as usize;
    let mut samples = samples;
    samples.truncate(whole);
    Ok(Audio {
        sample_rate: rate,
        channels,
        samples,
    })
}

/// Read a WAV file from disk.
pub fn read(path: &Path) -> Result<Audio, WavError> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?.read_to_end(&mut bytes)?;
    decode(&bytes)
}

/// Encode interleaved samples as a WAV file in memory.
pub fn encode(audio: &Audio, encoding: WavEncoding) -> Result<Vec<u8>, WavError> {
    let (tag, bits) = match encoding {
        WavEncoding::Pcm16 => (WAVE_FORMAT_PCM, 16u16),
        WavEncoding::Float32 => (WAVE_FORMAT_IEEE_FLOAT, 32u16),
    };
    let block_align = audio.channels as u32 * bits as u32 / 8;
    let data_len = audio.samples.len() as u64 * bits as u64 / 8;
    if data_len > u32::MAX as u64 - 64 {
        return Err(WavError::Format("audio too long for a WAV file".into()));
    }
    let data_len = data_len as u32;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&tag.to_le_bytes());
    out.extend_from_slice(&audio.channels.to_le_bytes());
    out.extend_from_slice(&audio.sample_rate.to_le_bytes());
    out.extend_from_slice(&(audio.sample_rate * block_align).to_le_bytes());
    out.extend_from_slice(&(block_align as u16).to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    match encoding {
        WavEncoding::Pcm16 => {
            for &s in &audio.samples {
                let v = (s.clamp(-1.0, 1.0) * 32_767.0).round() as i16;
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
        WavEncoding::Float32 => {
            for &s in &audio.samples {
                out.extend_from_slice(&s.to_le_bytes());
            }
        }
    }
    Ok(out)
}

/// Write a WAV file to disk.
pub fn write(path: &Path, audio: &Audio, encoding: WavEncoding) -> Result<(), WavError> {
    let bytes = encode(audio, encoding)?;
    let mut f = std::fs::File::create(path)?;
    f.write_all(&bytes)?;
    f.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_float() {
        let a = Audio {
            sample_rate: 44_100,
            channels: 2,
            samples: vec![0.0, 0.5, -0.5, 1.0, 0.25, -1.0],
        };
        let b = decode(&encode(&a, WavEncoding::Float32).expect("encode")).expect("decode");
        assert_eq!(a, b);
        assert_eq!(b.frames(), 3);
        assert_eq!(b.to_mono(), vec![0.25, 0.25, -0.375]);
    }

    #[test]
    fn round_trip_pcm16() {
        let a = Audio {
            sample_rate: 16_000,
            channels: 1,
            samples: vec![0.0, 0.5, -0.5, 0.999],
        };
        let b = decode(&encode(&a, WavEncoding::Pcm16).expect("encode")).expect("decode");
        for (x, y) in a.samples.iter().zip(&b.samples) {
            assert!((x - y).abs() < 1e-4);
        }
    }

    #[test]
    fn rejects_garbage() {
        assert!(decode(b"not a wav file at all").is_err());
        assert!(decode(b"RIFF\0\0\0\0WAVE").is_err());
    }

    #[test]
    fn reads_24_bit_extensible() {
        let mut b = Vec::new();
        b.extend_from_slice(b"RIFF\0\0\0\0WAVEfmt ");
        b.extend_from_slice(&40u32.to_le_bytes());
        b.extend_from_slice(&0xFFFEu16.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes()); // channels
        b.extend_from_slice(&48_000u32.to_le_bytes());
        b.extend_from_slice(&(48_000u32 * 3).to_le_bytes());
        b.extend_from_slice(&3u16.to_le_bytes());
        b.extend_from_slice(&24u16.to_le_bytes());
        b.extend_from_slice(&22u16.to_le_bytes()); // cbSize
        b.extend_from_slice(&24u16.to_le_bytes()); // valid bits
        b.extend_from_slice(&4u32.to_le_bytes()); // channel mask
        b.extend_from_slice(&1u16.to_le_bytes()); // sub-format: PCM
        b.extend_from_slice(&[0u8; 14]);
        b.extend_from_slice(b"data");
        b.extend_from_slice(&6u32.to_le_bytes());
        b.extend_from_slice(&[0x00, 0x00, 0x40, 0x00, 0x00, 0xC0]); // +0.5, -0.5
        let a = decode(&b).expect("decode");
        assert_eq!(a.samples, vec![0.5, -0.5]);
    }
}
