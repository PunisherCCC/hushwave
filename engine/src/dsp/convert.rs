//! Conversion between device sample formats and the internal mono `f32`
//! stream: channel downmix for capture, upmix for playback.
//!
//! Device buffers are raw little-endian byte slices (as WASAPI hands them
//! out); nothing here assumes alignment.

/// Sample encoding of a device buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SampleFormat {
    /// IEEE float, 32 bit.
    F32,
    /// Signed integer, 16 bit.
    I16,
    /// Signed integer, 24 bit packed in 3 bytes.
    I24,
    /// Signed integer, 32 bit container (also used for 24-in-32).
    I32,
}

impl SampleFormat {
    /// Bytes per sample.
    pub fn bytes(self) -> usize {
        match self {
            SampleFormat::F32 | SampleFormat::I32 => 4,
            SampleFormat::I16 => 2,
            SampleFormat::I24 => 3,
        }
    }
}

/// Layout of an interleaved device buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceLayout {
    pub format: SampleFormat,
    pub channels: usize,
}

impl DeviceLayout {
    /// Bytes per frame (one sample for every channel).
    pub fn frame_bytes(&self) -> usize {
        self.format.bytes() * self.channels
    }
}

#[inline(always)]
fn read_sample(b: &[u8], fmt: SampleFormat) -> f32 {
    match fmt {
        SampleFormat::F32 => {
            let v = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            // Never let NaN/Inf from a broken driver into the pipeline.
            if v.is_finite() {
                v
            } else {
                0.0
            }
        }
        SampleFormat::I16 => i16::from_le_bytes([b[0], b[1]]) as f32 * (1.0 / 32_768.0),
        SampleFormat::I24 => {
            let v = i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8;
            v as f32 * (1.0 / 8_388_608.0)
        }
        SampleFormat::I32 => {
            i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 * (1.0 / 2_147_483_648.0)
        }
    }
}

#[inline(always)]
fn write_sample(b: &mut [u8], fmt: SampleFormat, v: f32) {
    match fmt {
        SampleFormat::F32 => b[..4].copy_from_slice(&v.to_le_bytes()),
        SampleFormat::I16 => {
            let s = (v.clamp(-1.0, 1.0) * 32_767.0).round() as i16;
            b[..2].copy_from_slice(&s.to_le_bytes());
        }
        SampleFormat::I24 => {
            let s = (v.clamp(-1.0, 1.0) * 8_388_607.0).round() as i32;
            let bytes = s.to_le_bytes();
            b[..3].copy_from_slice(&bytes[..3]);
        }
        SampleFormat::I32 => {
            let s = (v.clamp(-1.0, 1.0) as f64 * 2_147_483_647.0).round() as i32;
            b[..4].copy_from_slice(&s.to_le_bytes());
        }
    }
}

/// Decode `frames` interleaved frames from `src` and average all channels
/// into `dst`. Returns the number of frames written (bounded by both
/// buffers).
pub fn downmix_to_mono(src: &[u8], layout: DeviceLayout, frames: usize, dst: &mut [f32]) -> usize {
    let fb = layout.frame_bytes();
    if fb == 0 {
        return 0;
    }
    let n = frames.min(src.len() / fb).min(dst.len());
    let inv = 1.0 / layout.channels as f32;
    let sb = layout.format.bytes();
    for (i, d) in dst.iter_mut().take(n).enumerate() {
        let frame = &src[i * fb..(i + 1) * fb];
        let mut acc = 0.0f32;
        for c in 0..layout.channels {
            acc += read_sample(&frame[c * sb..], layout.format);
        }
        *d = acc * inv;
    }
    n
}

/// Encode mono `src` into an interleaved device buffer, copying the sample
/// to every channel. Returns the number of frames written.
pub fn upmix_from_mono(src: &[f32], layout: DeviceLayout, dst: &mut [u8]) -> usize {
    let fb = layout.frame_bytes();
    if fb == 0 {
        return 0;
    }
    let n = src.len().min(dst.len() / fb);
    let sb = layout.format.bytes();
    for (i, &v) in src.iter().take(n).enumerate() {
        let frame = &mut dst[i * fb..(i + 1) * fb];
        for c in 0..layout.channels {
            write_sample(&mut frame[c * sb..], layout.format, v);
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f32_stereo_downmix_averages() {
        let mut bytes = Vec::new();
        for (l, r) in [(0.5f32, -0.5f32), (1.0, 0.0), (0.25, 0.75)] {
            bytes.extend_from_slice(&l.to_le_bytes());
            bytes.extend_from_slice(&r.to_le_bytes());
        }
        let layout = DeviceLayout {
            format: SampleFormat::F32,
            channels: 2,
        };
        let mut out = [0.0f32; 3];
        assert_eq!(downmix_to_mono(&bytes, layout, 3, &mut out), 3);
        assert_eq!(out, [0.0, 0.5, 0.5]);
    }

    #[test]
    fn nan_is_replaced_with_silence() {
        let bytes = f32::NAN.to_le_bytes();
        let layout = DeviceLayout {
            format: SampleFormat::F32,
            channels: 1,
        };
        let mut out = [1.0f32];
        downmix_to_mono(&bytes, layout, 1, &mut out);
        assert_eq!(out[0], 0.0);
    }

    #[test]
    fn integer_formats_round_trip() {
        for fmt in [
            SampleFormat::I16,
            SampleFormat::I24,
            SampleFormat::I32,
            SampleFormat::F32,
        ] {
            let layout = DeviceLayout {
                format: fmt,
                channels: 2,
            };
            let src = [0.0f32, 0.5, -0.5, 0.999, -1.0, 0.123_456];
            let mut bytes = vec![0u8; src.len() * layout.frame_bytes()];
            assert_eq!(upmix_from_mono(&src, layout, &mut bytes), src.len());
            let mut back = [0.0f32; 6];
            assert_eq!(
                downmix_to_mono(&bytes, layout, src.len(), &mut back),
                src.len()
            );
            let tol = match fmt {
                SampleFormat::I16 => 1.0 / 16_000.0,
                _ => 1e-6,
            };
            for (a, b) in src.iter().zip(&back) {
                assert!((a - b).abs() < tol, "{fmt:?}: {a} vs {b}");
            }
        }
    }

    #[test]
    fn clips_instead_of_wrapping() {
        let layout = DeviceLayout {
            format: SampleFormat::I16,
            channels: 1,
        };
        let mut bytes = [0u8; 4];
        upmix_from_mono(&[2.0, -2.0], layout, &mut bytes);
        assert_eq!(i16::from_le_bytes([bytes[0], bytes[1]]), 32_767);
        assert_eq!(i16::from_le_bytes([bytes[2], bytes[3]]), -32_767);
    }

    #[test]
    fn short_buffers_are_bounded() {
        let layout = DeviceLayout {
            format: SampleFormat::I16,
            channels: 2,
        };
        let bytes = [0u8; 7]; // one full frame plus garbage
        let mut out = [9.0f32; 4];
        assert_eq!(downmix_to_mono(&bytes, layout, 4, &mut out), 1);
    }
}
