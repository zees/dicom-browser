//! Gradient noise for surface displacement and tissue textures.
//!
//! Written in-house (plan-58 §2) so that a seed's output can only change when
//! this code changes. Only integer hashing, multiplication and addition are
//! used, never `sin`/`exp`.

use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::rng::mix32;

/// An upper bound on `|∇ perlin|` in noise-lattice units. Measured maximum is
/// about 2.1; the margin covers points the sampling test never hit.
pub const PERLIN_GRADIENT_BOUND: f32 = 3.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum NoiseKind {
    /// Fractal Brownian motion: smooth, signed, roughly in `[-1, 1]`.
    Fbm,
    /// Ridged multifractal: sharp creases, mapped to `[-1, 1]`. Used for
    /// sulci and trabecular bone.
    Ridged,
}

/// One noise field: kind, frequency and octaves.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct NoiseSpec {
    pub seed: u32,
    pub kind: NoiseKind,
    /// Base frequency in cycles per mm.
    pub frequency: f32,
    pub octaves: u8,
    /// Frequency factor between octaves.
    pub lacunarity: f32,
    /// Amplitude factor between octaves.
    pub gain: f32,
}

impl NoiseSpec {
    pub fn fbm(seed: u32, frequency: f32, octaves: u8) -> Self {
        Self {
            seed,
            kind: NoiseKind::Fbm,
            frequency,
            octaves,
            lacunarity: 2.0,
            gain: 0.5,
        }
    }

    pub fn ridged(seed: u32, frequency: f32, octaves: u8) -> Self {
        Self {
            kind: NoiseKind::Ridged,
            ..Self::fbm(seed, frequency, octaves)
        }
    }

    /// Value at `p` (mm), roughly in `[-1, 1]`.
    pub fn sample(&self, p: Vec3) -> f32 {
        let mut freq = self.frequency;
        let mut amp = 1.0;
        let mut sum = 0.0;
        let mut norm = 0.0;
        for o in 0..self.octaves.max(1) {
            let seed = self.seed.wrapping_add((o as u32).wrapping_mul(0x632B_E5AB));
            let n = perlin(p * freq, seed);
            sum += amp
                * match self.kind {
                    NoiseKind::Fbm => n,
                    NoiseKind::Ridged => {
                        let r = 1.0 - n.abs();
                        2.0 * r * r - 1.0
                    }
                };
            norm += amp;
            freq *= self.lacunarity;
            amp *= self.gain;
        }
        sum / norm
    }

    /// Upper bound on `|∇ sample|` in 1/mm.
    pub fn lipschitz(&self) -> f32 {
        let kind = match self.kind {
            NoiseKind::Fbm => 1.0,
            // d/dn (2 (1-|n|)^2 - 1) = 4 (1-|n|) ≤ 4
            NoiseKind::Ridged => 4.0,
        };
        let mut freq = self.frequency;
        let mut amp = 1.0;
        let (mut sum, mut norm) = (0.0, 0.0);
        for _ in 0..self.octaves.max(1) {
            sum += amp * freq;
            norm += amp;
            freq *= self.lacunarity;
            amp *= self.gain;
        }
        kind * PERLIN_GRADIENT_BOUND * sum / norm
    }
}

#[inline]
fn fade(t: f32) -> f32 {
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

#[inline]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + t * (b - a)
}

/// The twelve cube-edge directions of improved Perlin noise, padded to
/// sixteen by repeating four of them.
const GRADIENTS: [[f32; 3]; 16] = [
    [1.0, 1.0, 0.0],
    [-1.0, 1.0, 0.0],
    [1.0, -1.0, 0.0],
    [-1.0, -1.0, 0.0],
    [1.0, 0.0, 1.0],
    [-1.0, 0.0, 1.0],
    [1.0, 0.0, -1.0],
    [-1.0, 0.0, -1.0],
    [0.0, 1.0, 1.0],
    [0.0, -1.0, 1.0],
    [0.0, 1.0, -1.0],
    [0.0, -1.0, -1.0],
    [1.0, 1.0, 0.0],
    [-1.0, 1.0, 0.0],
    [0.0, -1.0, 1.0],
    [0.0, -1.0, -1.0],
];

/// Dot product of the lattice gradient picked by `h` with `(x, y, z)`.
/// A table lookup: the hash bits are random, so a branch per corner would
/// be mispredicted half the time.
#[inline]
fn grad(h: u32, x: f32, y: f32, z: f32) -> f32 {
    let [gx, gy, gz] = GRADIENTS[(h & 15) as usize];
    gx * x + gy * y + gz * z
}

/// Hash of a lattice corner: one mixing round over the combined
/// coordinates (the three primes keep the axes apart).
#[inline]
fn corner_hash(seed: u32, x: i32, y: i32, z: i32) -> u32 {
    mix32(
        seed ^ (x as u32).wrapping_mul(0x8DA6_B343)
            ^ (y as u32).wrapping_mul(0xD816_3841)
            ^ (z as u32).wrapping_mul(0xCB1A_B31F),
    )
}

/// `floor` as an integer without a libm call (the baseline target has no
/// rounding instruction). Exact for |x| < 2³¹.
#[inline]
fn fast_floor(x: f32) -> i32 {
    let i = x as i32;
    if (i as f32) > x { i - 1 } else { i }
}

/// Improved Perlin noise at `p` (lattice units), roughly in `[-1, 1]`.
pub fn perlin(p: Vec3, seed: u32) -> f32 {
    let (x0, y0, z0) = (fast_floor(p.x), fast_floor(p.y), fast_floor(p.z));
    let (x, y, z) = (p.x - x0 as f32, p.y - y0 as f32, p.z - z0 as f32);
    let (u, v, w) = (fade(x), fade(y), fade(z));
    let seed = mix32(seed ^ 0x9E37_79B9);
    let g = |dx: i32, dy: i32, dz: i32| {
        let h = corner_hash(seed, x0 + dx, y0 + dy, z0 + dz);
        grad(h, x - dx as f32, y - dy as f32, z - dz as f32)
    };
    let x00 = lerp(g(0, 0, 0), g(1, 0, 0), u);
    let x10 = lerp(g(0, 1, 0), g(1, 1, 0), u);
    let x01 = lerp(g(0, 0, 1), g(1, 0, 1), u);
    let x11 = lerp(g(0, 1, 1), g(1, 1, 1), u);
    lerp(lerp(x00, x10, v), lerp(x01, x11, v), w)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rng::SplitMix64;

    fn random_points(n: usize, seed: u64, extent: f32) -> Vec<Vec3> {
        let mut r = SplitMix64::new(seed);
        (0..n)
            .map(|_| {
                Vec3::new(
                    r.range_f32(-extent, extent),
                    r.range_f32(-extent, extent),
                    r.range_f32(-extent, extent),
                )
            })
            .collect()
    }

    #[test]
    fn perlin_is_deterministic_and_bounded() {
        for p in random_points(20_000, 7, 50.0) {
            let a = perlin(p, 3);
            assert_eq!(a, perlin(p, 3));
            assert!(a.abs() <= 1.1, "{a} at {p}");
        }
        // Zero at lattice points.
        assert_eq!(perlin(Vec3::new(3.0, -2.0, 7.0), 9), 0.0);
    }

    #[test]
    fn seeds_differ() {
        let p = Vec3::new(0.3, 0.6, 0.2);
        assert_ne!(perlin(p, 1), perlin(p, 2));
    }

    #[test]
    fn lipschitz_bound_holds() {
        let h = 1e-3;
        for spec in [
            NoiseSpec::fbm(5, 0.1, 3),
            NoiseSpec::ridged(6, 0.07, 4),
            NoiseSpec::fbm(7, 0.5, 1),
        ] {
            let l = spec.lipschitz();
            for p in random_points(20_000, 11, 40.0) {
                let gx = spec.sample(p + Vec3::X * h) - spec.sample(p - Vec3::X * h);
                let gy = spec.sample(p + Vec3::Y * h) - spec.sample(p - Vec3::Y * h);
                let gz = spec.sample(p + Vec3::Z * h) - spec.sample(p - Vec3::Z * h);
                let g = Vec3::new(gx, gy, gz).length() / (2.0 * h);
                assert!(g <= l, "{spec:?}: |grad| {g} > {l} at {p}");
            }
        }
    }
}
