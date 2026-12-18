//! The glowing sound wave with the dial in its middle, drawn into an image.
//! Shared by the app and the installer.
//!
//! Sound comes in from the left as rough strands, reaches the dial and leaves
//! on the right as one smooth ribbon. In the app the height of both sides is
//! the real level of the last 0.8 s (microphone on the left, cleaned voice on
//! the right); the fine movement inside is decoration. With noise
//! cancellation off the strands simply pass through.
//!
//! Light is added up per pixel, blurred at a quarter of the size for the glow
//! and laid over the background. Everything is sized once in [`Visual::new`];
//! drawing a frame does not allocate.

/// Strands on the noisy side, and lines that make up the ribbon.
const STRANDS: usize = 34;
const RIBBON_LINES: usize = 20;
const DUST: usize = 150;
/// The glow is computed at 1/GLOW of the size.
const GLOW: usize = 4;
const GLOW_STRENGTH: f32 = 0.55;
const HALO_STEPS: f32 = 640.0;
/// Marks around the dial, over 270 degrees.
const TICKS: usize = 61;

type Rgb = [f32; 3];
/// Colour with an unused fourth part: the compiler handles four at once.
type Wide = [f32; 4];

// Colours, 0..1.
const BACKGROUND_TOP: Rgb = [0.133, 0.043, 0.071];
const BACKGROUND_END: Rgb = [0.074, 0.024, 0.039];
const PLUM: Rgb = [0.50, 0.15, 0.28];
const ROSE: Rgb = [0.84, 0.27, 0.33];
const EMBER: Rgb = [1.00, 0.44, 0.22];
const CORAL: Rgb = [1.00, 0.33, 0.22];
const AMBER: Rgb = [1.00, 0.60, 0.34];
const PEACH: Rgb = [1.00, 0.82, 0.66];
const ASH: Rgb = [0.49, 0.44, 0.45];

/// Where things are, in image pixels.
#[derive(Clone, Copy, Debug)]
pub struct Layout {
    pub width: usize,
    pub height: usize,
    /// Centre of the dial.
    pub center: (f32, f32),
    /// Radius of the dial's disc.
    pub dial: f32,
    /// Largest deflection of the wave.
    pub swing: f32,
    /// Image pixels per logical pixel.
    pub scale: f32,
    /// Position of the image in the window and height of the window, so that
    /// its background continues the window's.
    pub top: f32,
    pub window_height: f32,
}

/// What to draw in one frame.
#[derive(Clone, Copy, Debug)]
pub struct Scene<'a> {
    /// Seconds; drives the fine movement.
    pub time: f32,
    /// 0 = switched off (grey), 1 = working.
    pub active: f32,
    /// Levels 0..1 of the incoming and outgoing sound, newest first.
    pub noise: &'a [f32],
    pub voice: &'a [f32],
    /// Filled part of the marks around the dial, 0..1.
    pub meter: f32,
}

/// A sample's height on screen: -62 dBFS is the bottom, -8 dBFS the top.
pub fn level_of(sample: f32) -> f32 {
    let db = 20.0 * sample.abs().max(1e-6).log10();
    let x = (db + 62.0) / 54.0;
    if x.is_finite() {
        x.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Sine, accurate to about 0.001, which is plenty for drawing.
#[inline]
fn sin(x: f32) -> f32 {
    let t = x * core::f32::consts::FRAC_1_PI * 0.5;
    let t = t - (t + 0.5).floor();
    let y = 8.0 * t - 16.0 * t * t.abs();
    0.225 * (y * y.abs() - y) + y
}

#[inline]
fn cos(x: f32) -> f32 {
    sin(x + core::f32::consts::FRAC_PI_2)
}

#[inline]
fn add(to: &mut Wide, color: Rgb, k: f32) {
    let c = [color[0], color[1], color[2], 0.0];
    for (t, c) in to.iter_mut().zip(c) {
        *t += c * k;
    }
}

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

fn scaled(c: Rgb, k: f32) -> Rgb {
    [c[0] * k, c[1] * k, c[2] * k]
}

fn smooth(from: f32, to: f32, x: f32) -> f32 {
    let t = ((x - from) / (to - from)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Value at a fractional position, the ends extended.
fn sample_at(values: &[f32], at: f32) -> f32 {
    let Some(&last) = values.last() else {
        return 0.0;
    };
    let at = at.max(0.0);
    let i = at as usize;
    match values.get(i + 1) {
        Some(&b) => values[i] + (b - values[i]) * (at - i as f32),
        None => last,
    }
}

struct Grain {
    x: f32,
    y: f32,
    size: f32,
    light: f32,
    speed: f32,
}

/// Draws [`Scene`]s for one [`Layout`].
pub struct Visual {
    l: Layout,
    /// Background colour and, as fourth part, the strength of the dial's own
    /// glow (in steps of 1/`HALO_STEPS`).
    ground: Vec<[u8; 4]>,
    light: Vec<Wide>,
    small: Vec<Wide>,
    temp: Vec<Wide>,
    /// One row of the glow, between two rows of `small`.
    row: Vec<Wide>,
    /// One row of the image: all light together.
    line: Vec<Wide>,
    /// Per column: position between two columns of the glow.
    between: Vec<(u32, f32)>,
    /// Rows that got light in this frame.
    touched: Vec<bool>,
    small_size: (usize, usize),
    dust: Vec<Grain>,
    levels: Vec<f32>,
    soft: Vec<f32>,
}

impl Visual {
    pub fn new(l: Layout) -> Self {
        let pixels = l.width * l.height;
        let mut ground = Vec::with_capacity(pixels);
        let mut seed = 7u32;
        let mut random = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1u32 << 24) as f32
        };
        for y in 0..l.height {
            let down = (y as f32 + l.top) / l.window_height.max(1.0);
            let back = mix(BACKGROUND_TOP, BACKGROUND_END, down.clamp(0.0, 1.0));
            for x in 0..l.width {
                let (dx, dy) = (x as f32 + 0.5 - l.center.0, y as f32 + 0.5 - l.center.1);
                let r = (dx * dx + dy * dy).sqrt();
                // The disc: lighter at its top, like a lit button.
                let inside = (l.dial + 0.5 - r).clamp(0.0, 1.0);
                let lit = smooth(
                    1.5,
                    0.0,
                    (dx * dx + (dy + l.dial * 0.7).powi(2)).sqrt() / l.dial,
                );
                let c = mix(back, [0.10, 0.034, 0.05], inside);
                // Dithering, against visible steps in the dark.
                let d = random() - 0.5;
                let away = (r / l.dial - 1.0).max(0.0);
                let fade = smooth(1.25, 0.0, away);
                let halo = 0.30 * fade * fade * (1.0 - inside) + 0.26 * lit * inside;
                let c = c.map(|c| (c * 255.0 + d + 0.5) as u8);
                let halo = (halo * HALO_STEPS + random()) as u8;
                ground.push([c[0], c[1], c[2], halo]);
            }
        }
        let small_size = (l.width.div_ceil(GLOW), l.height.div_ceil(GLOW));
        let dust = (0..DUST)
            .map(|_| Grain {
                x: random(),
                y: (random() + random() + random() - 1.5) / 1.5,
                size: 0.5 + 0.9 * random(),
                light: 0.15 + 0.75 * random(),
                speed: 0.02 + 0.05 * random(),
            })
            .collect();
        Self {
            l,
            ground,
            light: vec![[0.0; 4]; pixels],
            small: vec![[0.0; 4]; small_size.0 * small_size.1],
            temp: vec![[0.0; 4]; small_size.0 * small_size.1],
            row: vec![[0.0; 4]; small_size.0 + 1],
            line: vec![[0.0; 4]; l.width],
            between: (0..l.width)
                .map(|x| {
                    let x = ((x as f32 + 0.5) / GLOW as f32 - 0.5).max(0.0);
                    (x as u32, x.fract())
                })
                .collect(),
            touched: vec![false; l.height],
            small_size,
            dust,
            levels: vec![0.0; l.width + 1],
            soft: Vec::with_capacity(l.width + 1),
        }
    }

    pub fn layout(&self) -> &Layout {
        &self.l
    }

    /// Draw `scene` as RGB pixels, row by row.
    pub fn render<P: From<[u8; 3]> + Copy>(&mut self, scene: &Scene, out: &mut [P]) {
        for (row, touched) in self
            .light
            .chunks_exact_mut(self.l.width)
            .zip(&mut self.touched)
        {
            if std::mem::take(touched) {
                row.fill([0.0; 4]);
            }
        }
        let on = scene.active.clamp(0.0, 1.0);
        self.prepare_levels(scene.noise, true);
        self.strands(scene.time, true, 1.0, on);
        self.dust(scene.time, on);
        self.prepare_levels(scene.voice, false);
        if on < 0.99 {
            // Switched off: the sound passes as it is.
            self.strands(scene.time, false, 1.0 - on, on);
        }
        if on > 0.01 {
            self.ribbon(scene.time, on);
        }
        self.cover_dial();
        self.dial(scene.meter.clamp(0.0, 1.0), on);
        self.glow();
        self.compose(on, out);
    }

    /// The wave's light does not shine over the dial.
    fn cover_dial(&mut self) {
        let (cx, cy) = self.l.center;
        let reach = self.l.dial * 1.9;
        let (x0, x1) = ((cx - reach).max(0.0) as usize, (cx + reach) as usize + 1);
        let (y0, y1) = ((cy - reach).max(0.0) as usize, (cy + reach) as usize + 1);
        for y in y0..y1.min(self.l.height) {
            let dy = y as f32 + 0.5 - cy;
            let row = &mut self.light[y * self.l.width..][..self.l.width];
            for (x, l) in row.iter_mut().enumerate().take(x1).skip(x0) {
                let dx = x as f32 + 0.5 - cx;
                let d = (dx * dx + dy * dy).sqrt();
                let pass = smooth(self.l.dial * 1.32, self.l.dial * 1.85, d);
                for v in l.iter_mut() {
                    *v *= pass;
                }
            }
        }
    }

    /// Level per column for one side, smoothed, newest at the dial.
    fn prepare_levels(&mut self, levels: &[f32], left: bool) {
        let cx = self.l.center.0;
        let side = if left { cx } else { self.l.width as f32 - cx };
        let per_pixel = levels.len().saturating_sub(1) as f32 / side.max(1.0);
        let mut recent = levels.first().copied().unwrap_or(0.0);
        let columns = side as usize;
        for i in 0..=columns {
            let v = sample_at(levels, i as f32 * per_pixel);
            // Quick to rise, slow to fall: an envelope without flicker.
            recent += (v - recent) * if v > recent { 0.30 } else { 0.07 };
            let x = if left {
                cx as i64 - i as i64
            } else {
                cx as i64 + i as i64
            };
            if let Some(slot) = usize::try_from(x).ok().and_then(|x| self.levels.get_mut(x)) {
                *slot = recent;
            }
        }
        if !left {
            // The ribbon bends gently, also when a word starts suddenly.
            let reach = (26.0 * self.l.scale) as usize;
            let from = cx as usize;
            for _ in 0..2 {
                self.soft.clear();
                self.soft.extend_from_slice(&self.levels[from..]);
                let n = self.soft.len();
                let mut sum: f32 = self.soft[..reach.min(n)].iter().sum();
                sum += self.soft[0] * (reach + 1) as f32;
                for i in 0..n {
                    self.levels[from + i] = sum / (2 * reach + 1) as f32;
                    sum += self.soft[(i + reach).min(n - 1)] - self.soft[i.saturating_sub(reach)];
                }
            }
        }
    }

    /// Add a piece of a line: column `x`, between heights `a` and `b`.
    #[inline]
    fn span(&mut self, x: usize, a: f32, b: f32, width: f32, color: Rgb) {
        let (lo, hi) = if a < b { (a, b) } else { (b, a) };
        let rise = hi - lo;
        let (lo, hi) = (lo - width * 0.5, hi + width * 0.5);
        // The same light per length of line, however steep it is.
        let light = width * (1.0 + rise * rise).sqrt() / (hi - lo).max(1.0);
        let first = lo.floor().max(0.0) as usize;
        let last = (hi.ceil().max(0.0) as usize).min(self.l.height);
        for y in first..last {
            let cover = (hi.min(y as f32 + 1.0) - lo.max(y as f32)).clamp(0.0, 1.0);
            let k = cover * light;
            add(&mut self.light[y * self.l.width + x], color, k);
            self.touched[y] = true;
        }
    }

    fn strands(&mut self, t: f32, left: bool, strength: f32, on: f32) {
        let (cx, cy) = self.l.center;
        let s = self.l.scale;
        let (from, to) = if left {
            (0, cx as usize)
        } else {
            (cx as usize, self.l.width)
        };
        for i in 0..STRANDS {
            let f = i as f32;
            let u = f / (STRANDS - 1) as f32 * 2.0 - 1.0;
            let outer = 0.35 + 0.65 * u.abs();
            let mut before = None;
            for x in from..to {
                let away = (x as f32 - cx).abs();
                let edge = smooth(
                    0.0,
                    240.0 * s,
                    if left {
                        x as f32
                    } else {
                        self.l.width as f32 - x as f32
                    },
                );
                // In logical pixels, drifting towards the right.
                let p = x as f32 / s - t * 46.0;
                let q = sin(p * 0.061 + f * 1.9 + t) * sin(p * 0.024 - f * 0.7)
                    + 0.8 * sin(p * 0.146 + f * 3.1) * cos(p * 0.042 + f * 1.3 - t * 0.7)
                    + 0.5 * sin(p * 0.31 + f * 5.3) * sin(p * 0.057 + f);
                let level = 0.09 + 0.91 * self.levels[x];
                let reach = (0.25 + 0.75 * edge) * level;
                let y = cy + (q * 0.50 * outer * self.l.swing + u * 5.0 * s) * reach;
                let near = smooth(250.0 * s, 100.0 * s, away);
                let warm = mix(mix(PLUM, ROSE, (u + 1.0) * 0.5), EMBER, near);
                let color = mix(ASH, warm, on);
                let light = strength * (0.16 + 0.30 * edge) * (0.55 + 0.45 * level);
                let last = before.replace(y).unwrap_or(y);
                self.span(x, last, y, 0.9 * s, scaled(color, light));
            }
        }
    }

    fn ribbon(&mut self, t: f32, on: f32) {
        // Two bands: a faint one behind, the bright one in front.
        self.band(t * 0.8 + 1.9, 0.62, 0.0150, 0.34 * on);
        self.band(t, 1.0, 0.0180, 1.15 * on);
    }

    fn band(&mut self, t: f32, size: f32, wave: f32, light: f32) {
        let (cx, cy) = self.l.center;
        let s = self.l.scale;
        let mut ys = [0.0f32; RIBBON_LINES];
        let mut before = [f32::NAN; RIBBON_LINES];
        for x in cx as usize..self.l.width {
            let k = (x as f32 - cx) / s;
            let start = smooth(60.0, 240.0, k);
            let level = self.levels[x];
            let swing = self.l.swing * size * start * (0.10 + 0.62 * level);
            let twist = self.l.swing * size * start * (0.05 + 0.27 * level);
            let calm = sin(k * wave - t * 1.5);
            for (i, y) in ys.iter_mut().enumerate() {
                let u = i as f32 / (RIBBON_LINES - 1) as f32 * 2.0 - 1.0;
                *y = cy - calm * swing
                    + sin(k * wave * 1.13 - t * 1.1 + u * 0.95 + 0.5) * twist
                    + u * (2.0 + 5.0 * start) * s;
            }
            let along = smooth(80.0, 420.0, k);
            let fade = light * smooth(66.0, 110.0, k);
            for i in 1..RIBBON_LINES {
                let v = i as f32 / (RIBBON_LINES - 1) as f32;
                let color = mix(mix(CORAL, AMBER, v), mix(EMBER, PEACH, v), along);
                let gap = (ys[i] - ys[i - 1]).abs().max(1.0);
                // A strip holds the same light whether seen flat or on edge.
                let k = fade * (2.6 * s / gap).clamp(0.26, 1.2);
                self.span(x, ys[i - 1], ys[i], 0.5, scaled(color, k));
            }
            // Bright edges.
            for (i, c) in [(0, AMBER), (RIBBON_LINES - 1, PEACH)] {
                let last = if before[i].is_nan() { ys[i] } else { before[i] };
                self.span(x, last, ys[i], 1.5 * s, scaled(c, 1.1 * fade));
            }
            before = ys;
        }
    }

    fn dust(&mut self, t: f32, on: f32) {
        let (cx, cy) = self.l.center;
        let s = self.l.scale;
        for i in 0..self.dust.len() {
            let g = &self.dust[i];
            let along = (g.x + t * g.speed).fract();
            let x = cx * (0.12 + 0.80 * along);
            let level = self.levels[(x as usize).min(self.l.width)];
            let y = cy + g.y * self.l.swing * (0.25 + 0.95 * level);
            let light =
                g.light * on * level.sqrt() * smooth(0.0, 0.2, along) * smooth(1.0, 0.85, along);
            let r = g.size * s;
            let color = scaled(mix(EMBER, AMBER, g.light), 1.4 * light);
            let (x0, x1) = ((x - r).floor().max(0.0), (x + r).ceil());
            let (y0, y1) = ((y - r).floor().max(0.0), (y + r).ceil());
            for py in y0 as usize..(y1 as usize).min(self.l.height) {
                for px in x0 as usize..(x1 as usize).min(self.l.width) {
                    let d = ((px as f32 + 0.5 - x).powi(2) + (py as f32 + 0.5 - y).powi(2)).sqrt();
                    let k = (r + 0.5 - d).clamp(0.0, 1.0);
                    add(&mut self.light[py * self.l.width + px], color, k);
                    self.touched[py] = true;
                }
            }
        }
    }

    /// The dial's rim and the marks around it.
    fn dial(&mut self, meter: f32, on: f32) {
        let (cx, cy) = self.l.center;
        let (s, r) = (self.l.scale, self.l.dial);
        let reach = r * 1.5;
        let rim = scaled(mix(ASH, [1.0, 0.62, 0.45], on), 0.95);
        let filled = meter * TICKS as f32;
        let step = 270.0f32.to_radians() / (TICKS - 1) as f32;
        let (y0, y1) = ((cy - reach).max(0.0) as usize, (cy + reach) as usize + 1);
        let (x0, x1) = ((cx - reach).max(0.0) as usize, (cx + reach) as usize + 1);
        for y in y0..y1.min(self.l.height) {
            for x in x0..x1.min(self.l.width) {
                let (dx, dy) = (x as f32 + 0.5 - cx, y as f32 + 0.5 - cy);
                let d = (dx * dx + dy * dy).sqrt();
                let ring = (0.75 * s + 0.5 - (d - r).abs()).clamp(0.0, 1.0);
                let mut shine = scaled(rim, ring);
                if d > r * 1.2 && d < r * 1.42 {
                    // Angle from the lower left, clockwise.
                    let turn =
                        (dy.atan2(dx) - 135.0f32.to_radians()).rem_euclid(core::f32::consts::TAU);
                    let i = (turn / step).round();
                    if i < TICKS as f32 {
                        let side = ((turn - i * step) * d).abs();
                        let lit = (filled - i).clamp(0.0, 1.0);
                        let inner = r * 1.235;
                        let outer = r * (1.33 + 0.06 * lit);
                        let cover = (1.0 * s + 0.5 - side).clamp(0.0, 1.0)
                            * (d - inner + 0.5).clamp(0.0, 1.0)
                            * (outer - d + 0.5).clamp(0.0, 1.0);
                        let warm = mix(CORAL, AMBER, i / TICKS as f32);
                        let bright = scaled(mix(ASH, warm, on), 2.2);
                        shine = mix(shine, mix([0.23, 0.17, 0.165], bright, lit), cover);
                    }
                }
                add(&mut self.light[y * self.l.width + x], shine, 1.0);
            }
            self.touched[y] = true;
        }
    }

    /// Blurred copy of the light at a quarter of the size.
    fn glow(&mut self) {
        let (w, h) = self.small_size;
        self.small.fill([0.0; 4]);
        for (y, row) in self.light.chunks_exact(self.l.width).enumerate() {
            if !self.touched[y] {
                continue;
            }
            let target = &mut self.small[y / GLOW * w..][..w];
            for (p, group) in target.iter_mut().zip(row.chunks(GLOW)) {
                for l in group {
                    for (p, l) in p.iter_mut().zip(l) {
                        *p += l.min(2.0);
                    }
                }
            }
        }
        let r = self.glow_radius();
        for _ in 0..2 {
            blur(&self.small, &mut self.temp, w, h, 1, w, r);
            blur(&self.temp, &mut self.small, h, w, w, 1, r);
        }
    }

    fn glow_radius(&self) -> usize {
        ((4.0 * self.l.scale).round() as usize).max(1)
    }

    fn compose<P: From<[u8; 3]> + Copy>(&mut self, on: f32, out: &mut [P]) {
        let (w, h) = self.small_size;
        let width = self.l.width;
        let per = GLOW_STRENGTH / (GLOW * GLOW) as f32;
        let halo = mix([0.10, 0.07, 0.075], EMBER, on);
        let halo = [halo[0], halo[1], halo[2], 0.0].map(|h| h / HALO_STEPS);
        let reach = (2 * self.glow_radius() + 1) * GLOW;
        // Columns that the dial's own glow can reach.
        let cx = self.l.center.0;
        let near = (cx - self.l.dial * 2.3).max(0.0) as usize
            ..((cx + self.l.dial * 2.3) as usize + 1).min(width);
        for (y, out) in out.chunks_exact_mut(width).take(self.l.height).enumerate() {
            let ground = &self.ground[y * width..][..width];
            let around = y.saturating_sub(reach)..(y + reach + 1).min(self.l.height);
            let columns = if self.touched[around].contains(&true) {
                0..width
            } else {
                // Nothing here but the background and the dial's glow.
                for (o, g) in out.iter_mut().zip(ground) {
                    *o = P::from([g[0], g[1], g[2]]);
                }
                near.clone()
            };
            let sy = ((y as f32 + 0.5) / GLOW as f32 - 0.5).max(0.0);
            let (y0, fy) = (sy as usize, sy.fract());
            let y1 = (y0 + 1).min(h - 1);
            for (x, o) in self.row[..w].iter_mut().enumerate() {
                let (a, b) = (&self.small[y0 * w + x], &self.small[y1 * w + x]);
                for c in 0..4 {
                    o[c] = (a[c] + (b[c] - a[c]) * fy) * per;
                }
            }
            self.row[w] = self.row[w - 1];
            let light = &self.light[y * width..][..width];
            // The glow in full width, then everything together: simple loops
            // that the compiler turns into vector code.
            for (x, v) in self.line[columns.clone()].iter_mut().enumerate() {
                let x = x + columns.start;
                let (x0, f) = self.between[x];
                let (a, b) = (&self.row[x0 as usize], &self.row[x0 as usize + 1]);
                let (l, g) = (&light[x], ground[x][3] as f32);
                for c in 0..4 {
                    v[c] = l[c] + a[c] + (b[c] - a[c]) * f + halo[c] * g;
                }
            }
            let line = &self.line[columns.clone()];
            for ((out, sum), back) in out[columns.clone()]
                .iter_mut()
                .zip(line)
                .zip(&ground[columns])
            {
                let mut v = [0.0f32; 4];
                for c in 0..4 {
                    // Close to 1 - exp(-sum): bright light saturates softly.
                    let s = sum[c];
                    let keep = 1.0 / (1.0 + s * (1.0 + s * (0.5 + s * 0.18)));
                    // Adding 2^23 leaves the whole number in the low bits.
                    v[c] = 255.0 - (255.0 - back[c] as f32) * keep + 8_388_608.0;
                }
                *out = P::from([
                    v[0].to_bits() as u8,
                    v[1].to_bits() as u8,
                    v[2].to_bits() as u8,
                ]);
            }
        }
    }
}

/// Running average over `2 * r + 1` values along lines of `n` values that lie
/// `step` apart; there are `lines` of them, `line_step` apart.
fn blur(
    from: &[Wide],
    to: &mut [Wide],
    n: usize,
    lines: usize,
    step: usize,
    line_step: usize,
    r: usize,
) {
    let k = 1.0 / (2 * r + 1) as f32;
    for line in 0..lines {
        let at = |i: usize| line * line_step + i * step;
        let mut sum = [0.0f32; 4];
        for i in 0..r.min(n) {
            for (s, v) in sum.iter_mut().zip(from[at(i)]) {
                *s += v;
            }
        }
        for i in 0..n {
            if i + r < n {
                for (s, v) in sum.iter_mut().zip(from[at(i + r)]) {
                    *s += v;
                }
            }
            if i > r {
                for (s, v) in sum.iter_mut().zip(from[at(i - r - 1)]) {
                    *s -= v;
                }
            }
            to[at(i)] = sum.map(|v| v * k);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout() -> Layout {
        Layout {
            width: 480,
            height: 148,
            center: (240.0, 72.0),
            dial: 31.0,
            swing: 62.0,
            scale: 0.5,
            top: 75.0,
            window_height: 314.0,
        }
    }

    fn draw(active: f32, noise: f32, voice: f32, meter: f32) -> Vec<[u8; 3]> {
        let l = layout();
        let mut out = vec![[0u8; 3]; l.width * l.height];
        Visual::new(l).render(
            &Scene {
                time: 1.0,
                active,
                noise: &[noise; 64],
                voice: &[voice; 64],
                meter,
            },
            &mut out,
        );
        out
    }

    /// Rows of the columns `x` that are clearly brighter than the background.
    fn spread(image: &[[u8; 3]], x: core::ops::Range<usize>) -> usize {
        let l = layout();
        (0..l.height)
            .filter(|y| x.clone().any(|x| image[y * l.width + x][0] > 110))
            .count()
    }

    #[test]
    fn louder_sound_makes_a_taller_wave() {
        let (quiet, loud) = (draw(1.0, 0.1, 0.1, 0.5), draw(1.0, 0.9, 0.9, 0.5));
        for side in [80..170, 320..460] {
            let (q, l) = (spread(&quiet, side.clone()), spread(&loud, side.clone()));
            assert!(l > 2 * q + 10, "{side:?}: quiet {q}, loud {l}");
        }
    }

    #[test]
    fn switched_off_is_grey() {
        // Red minus blue of the most colourful pixel.
        let colour = |image: Vec<[u8; 3]>| {
            let of = |p: &[u8; 3]| p[0].saturating_sub(p[2]);
            image.iter().map(of).max().unwrap_or(0)
        };
        let (on, off) = (draw(1.0, 0.7, 0.7, 0.7), draw(0.0, 0.7, 0.7, 0.0));
        let (on, off) = (colour(on), colour(off));
        assert!(on > 100 && off < 40, "on {on}, off {off}");
    }

    #[test]
    fn meter_fills_up() {
        let l = layout();
        let bright = |meter| {
            let image = draw(1.0, 0.0, 0.0, meter);
            let r = 31.0 * 1.28;
            (0..360)
                .filter(|a| {
                    let a = (*a as f32).to_radians();
                    let x = (l.center.0 + r * a.cos()) as usize;
                    let y = (l.center.1 + r * a.sin()) as usize;
                    image[y * l.width + x][0] > 150
                })
                .count()
        };
        assert!(bright(1.0) > bright(0.5) + 20 && bright(0.5) > bright(0.0) + 20);
    }

    #[test]
    fn any_input_is_safe() {
        assert_eq!(level_of(0.0), 0.0);
        assert_eq!(level_of(f32::NAN), 0.0);
        assert_eq!(level_of(8.0), 1.0);
        assert!(level_of(0.1) > level_of(0.01));
        let l = layout();
        let mut v = Visual::new(l);
        let mut out = vec![[0u8; 3]; l.width * l.height];
        for (noise, voice) in [(&[][..], &[1.0][..]), (&[5.0; 900][..], &[-3.0; 2][..])] {
            v.render(
                &Scene {
                    time: 1e5,
                    active: 2.0,
                    noise,
                    voice,
                    meter: -1.0,
                },
                &mut out,
            );
        }
    }
}
