//! Minimal complex number type for the FFT and spectral processing.

use core::ops::{Add, AddAssign, Mul, MulAssign, Sub};

/// Single-precision complex number, laid out as `[re, im]`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Complex {
    pub re: f32,
    pub im: f32,
}

impl Complex {
    pub const ZERO: Complex = Complex { re: 0.0, im: 0.0 };

    #[inline(always)]
    pub const fn new(re: f32, im: f32) -> Self {
        Self { re, im }
    }

    /// Complex conjugate.
    #[inline(always)]
    pub fn conj(self) -> Self {
        Self::new(self.re, -self.im)
    }

    /// Squared magnitude `|z|^2`.
    #[inline(always)]
    pub fn norm_sqr(self) -> f32 {
        self.re * self.re + self.im * self.im
    }

    /// Multiply by a real scalar.
    #[inline(always)]
    pub fn scale(self, s: f32) -> Self {
        Self::new(self.re * s, self.im * s)
    }

    /// `e^{i*theta}` computed in double precision for accurate twiddle tables.
    pub fn from_angle(theta: f64) -> Self {
        Self::new(theta.cos() as f32, theta.sin() as f32)
    }
}

// `as_interleaved_mut` relies on this layout.
const _: () = assert!(
    core::mem::size_of::<Complex>() == 2 * core::mem::size_of::<f32>()
        && core::mem::align_of::<Complex>() == core::mem::align_of::<f32>()
);

/// View a complex slice as interleaved `[re0, im0, re1, im1, ...]` floats,
/// the layout the neural model works on. No copy.
#[inline]
pub fn as_interleaved_mut(s: &mut [Complex]) -> &mut [f32] {
    let len = s.len() * 2;
    // SAFETY: `Complex` is `repr(C)` with exactly two `f32` fields, so it has
    // the size and alignment of `[f32; 2]` (checked above). The new slice
    // covers the same memory and borrows `s` mutably for its lifetime.
    unsafe { core::slice::from_raw_parts_mut(s.as_mut_ptr().cast::<f32>(), len) }
}

impl Add for Complex {
    type Output = Complex;
    #[inline(always)]
    fn add(self, o: Complex) -> Complex {
        Complex::new(self.re + o.re, self.im + o.im)
    }
}

impl AddAssign for Complex {
    #[inline(always)]
    fn add_assign(&mut self, o: Complex) {
        self.re += o.re;
        self.im += o.im;
    }
}

impl Sub for Complex {
    type Output = Complex;
    #[inline(always)]
    fn sub(self, o: Complex) -> Complex {
        Complex::new(self.re - o.re, self.im - o.im)
    }
}

impl Mul for Complex {
    type Output = Complex;
    #[inline(always)]
    fn mul(self, o: Complex) -> Complex {
        Complex::new(
            self.re * o.re - self.im * o.im,
            self.re * o.im + self.im * o.re,
        )
    }
}

impl MulAssign for Complex {
    #[inline(always)]
    fn mul_assign(&mut self, o: Complex) {
        *self = *self * o;
    }
}
