//! Platform-independent random numbers and integer hashes.
//!
//! Everything here is integer arithmetic, so a seed gives the same numbers on
//! every platform and with every compiler version. No external crate is used,
//! so a dependency update can never change a phantom.

/// SplitMix64: small, fast, and good enough to draw phantom parameters.
#[derive(Clone, Debug)]
pub struct SplitMix64(u64);

impl SplitMix64 {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        mix64(self.0)
    }

    /// Uniform in `[0, 1)` with 53 bits of precision.
    pub fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 * (1.0 / (1u64 << 53) as f64)
    }

    /// Uniform in `[lo, hi)`.
    pub fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.unit()
    }

    /// Uniform in `[lo, hi)`, as `f32`.
    pub fn range_f32(&mut self, lo: f32, hi: f32) -> f32 {
        self.range(lo as f64, hi as f64) as f32
    }
}

/// The SplitMix64 finaliser: a bijective 64-bit mixer.
pub fn mix64(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// A 32-bit mixer with low bias ("lowbias32").
#[inline]
pub fn mix32(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^ (x >> 16)
}

/// Hash of a seed and an integer lattice point.
#[inline]
pub fn hash3(seed: u32, x: i32, y: i32, z: i32) -> u32 {
    let mut h = mix32(seed ^ 0x9E37_79B9);
    h = mix32(h ^ x as u32);
    h = mix32(h.wrapping_add(y as u32));
    mix32(h ^ (z as u32).wrapping_mul(0x85eb_ca6b))
}

/// Uniform in `[0, 1)` from a 32-bit hash.
#[inline]
pub fn unit_from_hash(h: u32) -> f32 {
    (h >> 8) as f32 * (1.0 / (1u32 << 24) as f32)
}

/// Approximately standard-normal from a 64-bit key: the Irwin–Hall sum of
/// four uniforms, rescaled to unit variance. No transcendental functions, so
/// it is bit-identical across platforms.
#[inline]
pub fn gaussian_from_key(key: u64) -> f32 {
    let h = mix64(key);
    let a = (h & 0xFFFF) as f32;
    let b = ((h >> 16) & 0xFFFF) as f32;
    let c = ((h >> 32) & 0xFFFF) as f32;
    let d = (h >> 48) as f32;
    let sum = (a + b + c + d + 2.0) * (1.0 / 65536.0); // each in (0, 1)
    (sum - 2.0) * 1.732_050_8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splitmix_is_stable() {
        // Reference values: a change here changes every phantom.
        let mut r = SplitMix64::new(1234567);
        assert_eq!(r.next_u64(), 6457827717110365317);
        assert_eq!(r.next_u64(), 3203168211198807973);
    }

    #[test]
    fn gaussian_has_unit_variance() {
        let n = 200_000u64;
        let (mut s, mut s2) = (0.0f64, 0.0f64);
        for k in 0..n {
            let g = gaussian_from_key(k) as f64;
            s += g;
            s2 += g * g;
        }
        let mean = s / n as f64;
        let var = s2 / n as f64 - mean * mean;
        assert!(mean.abs() < 0.01, "mean {mean}");
        assert!((var - 1.0).abs() < 0.02, "var {var}");
    }
}
