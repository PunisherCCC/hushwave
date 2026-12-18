//! App and tray icons, drawn in code (no image files to ship).
//!
//! The logo is a rounded square with a sine wave: orange (#FF6D33) with a dark
//! wave when noise cancellation is active, gray with a white one when it is
//! off. Shapes are rendered with
//! 4×4 supersampling for smooth edges.

/// Straight-alpha RGBA8 pixels, row-major.
pub struct Rgba {
    pub size: u32,
    pub pixels: Vec<u8>,
}

/// Colours of a logo: background and wave.
#[derive(Clone, Copy, Debug)]
pub struct Colors {
    pub back: [u8; 3],
    pub wave: [u8; 3],
}

/// Noise cancellation is on.
pub const ACTIVE: Colors = Colors {
    back: [0xFF, 0x6D, 0x33],
    wave: [0x2A, 0x0B, 0x05],
};
/// Noise cancellation is off.
pub const INACTIVE: Colors = Colors {
    back: [0x6B, 0x62, 0x64],
    wave: [0xFF, 0xFF, 0xFF],
};

fn coverage_rounded_square(x: f32, y: f32, size: f32, radius: f32) -> bool {
    let (cx, cy) = (
        x.clamp(radius, size - radius),
        y.clamp(radius, size - radius),
    );
    let (dx, dy) = (x - cx, y - cy);
    dx * dx + dy * dy <= radius * radius
}

/// Distance from (x, y) to the sine wave drawn across the icon.
fn wave_distance(x: f32, y: f32, size: f32) -> f32 {
    let margin = size * 0.2;
    let amp = size * 0.17;
    let mid = size * 0.5;
    let width = size - 2.0 * margin;
    if x < margin || x > size - margin {
        // Round caps at both ends.
        let ex = x.clamp(margin, size - margin);
        let ey = mid - amp * ((ex - margin) / width * 2.0 * core::f32::consts::PI).sin();
        return ((x - ex).powi(2) + (y - ey).powi(2)).sqrt();
    }
    // Sample the curve near x and take the closest point.
    let mut best = f32::MAX;
    let steps = 24;
    for i in 0..=steps {
        let px =
            (x - size * 0.08 + size * 0.16 * i as f32 / steps as f32).clamp(margin, size - margin);
        let py = mid - amp * ((px - margin) / width * 2.0 * core::f32::consts::PI).sin();
        best = best.min(((x - px).powi(2) + (y - py).powi(2)).sqrt());
    }
    best
}

/// Draw the logo at `size`×`size` pixels.
pub fn logo(size: u32, colors: Colors) -> Rgba {
    const SS: u32 = 4;
    let s = size as f32;
    let radius = s * 0.22;
    let stroke = (s * 0.075).max(1.2);
    let mut pixels = vec![0u8; (size * size * 4) as usize];
    for py in 0..size {
        for px in 0..size {
            let (mut shape, mut line) = (0u32, 0u32);
            for sy in 0..SS {
                for sx in 0..SS {
                    let x = px as f32 + (sx as f32 + 0.5) / SS as f32;
                    let y = py as f32 + (sy as f32 + 0.5) / SS as f32;
                    if coverage_rounded_square(x, y, s, radius) {
                        shape += 1;
                        if wave_distance(x, y, s) <= stroke * 0.5 {
                            line += 1;
                        }
                    }
                }
            }
            let n = (SS * SS) as f32;
            let a = shape as f32 / n;
            let w = if shape > 0 {
                line as f32 / shape as f32
            } else {
                0.0
            };
            let o = ((py * size + px) * 4) as usize;
            for c in 0..3 {
                pixels[o + c] =
                    (colors.back[c] as f32 * (1.0 - w) + colors.wave[c] as f32 * w).round() as u8;
            }
            pixels[o + 3] = (a * 255.0).round() as u8;
        }
    }
    Rgba { size, pixels }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn px(img: &Rgba, x: u32, y: u32) -> [u8; 4] {
        let o = ((y * img.size + x) * 4) as usize;
        [
            img.pixels[o],
            img.pixels[o + 1],
            img.pixels[o + 2],
            img.pixels[o + 3],
        ]
    }

    #[test]
    fn corners_are_transparent_and_body_is_orange() {
        let img = logo(32, ACTIVE);
        assert_eq!(img.pixels.len(), 32 * 32 * 4);
        assert_eq!(px(&img, 0, 0)[3], 0);
        assert_eq!(px(&img, 31, 31)[3], 0);
        // Near the top centre: background colour, fully opaque.
        assert_eq!(px(&img, 16, 2), [0xFF, 0x6D, 0x33, 255]);
    }

    #[test]
    fn inactive_wave_is_white() {
        let img = logo(64, INACTIVE);
        // The wave crosses the centre line at x = 32.
        let p = px(&img, 32, 32);
        assert!(p[0] > 200 && p[1] > 200 && p[2] > 200, "{p:?}");
    }
}
