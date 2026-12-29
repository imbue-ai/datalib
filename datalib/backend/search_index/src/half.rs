//! Half precision (IEEE 754 binary16), as the bits of a `u16`: how the
//! cache keeps a vector, half the size of the f32 the model returns.
//! Only finite values are read back: a kept vector is unit length.

/// 2^112: rescales a binary16 exponent, shifted into an f32's place, from
/// binary16's bias (15) to f32's (127).
const REBIAS: f32 = f32::from_bits(0x7780_0000);

/// The value of finite binary16 bits, exactly. Branch-free, so a loop
/// over a vector of them compiles to vector instructions: the exponent
/// and mantissa shifted into an f32's place read as that value times
/// 2^-112, subnormals included, and one multiply undoes it.
#[inline]
pub fn to_f32(h: u16) -> f32 {
    let h = u32::from(h);
    let magnitude = f32::from_bits((h & 0x7fff) << 13) * REBIAS;
    f32::from_bits(magnitude.to_bits() | ((h & 0x8000) << 16))
}

/// The binary16 nearest `f`, ties to even; past binary16's range, infinity.
pub fn from_f32(f: f32) -> u16 {
    const INFINITY: u32 = 0xff << 23;
    const OVERFLOW: u32 = (127 + 16) << 23;
    const SUBNORMAL_BELOW: u32 = 113 << 23;
    const DENORMAL_MAGIC: u32 = ((127 - 15) + (23 - 10) + 1) << 23;
    let bits = f.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let x = bits & 0x7fff_ffff;
    let magnitude = if x >= OVERFLOW {
        if x > INFINITY {
            0x7e00
        } else {
            0x7c00
        }
    } else if x < SUBNORMAL_BELOW {
        // Adding 0.5 x 2^-14 lines the binary16 subnormal's bits up with
        // the f32 mantissa's low bits, and the f32 add rounds them.
        let sum = f32::from_bits(x) + f32::from_bits(DENORMAL_MAGIC);
        (sum.to_bits() - DENORMAL_MAGIC) as u16
    } else {
        let odd = (x >> 13) & 1;
        let rebiased = x
            .wrapping_add(((15i32 - 127) << 23) as u32)
            .wrapping_add(0xfff + odd);
        (rebiased >> 13) as u16
    };
    magnitude | sign
}

/// Scales `v` to unit length; false for a vector of zeros, which no query
/// is near.
pub fn unit(v: &mut [f32]) -> bool {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm == 0.0 || !norm.is_finite() {
        return false;
    }
    v.iter_mut().for_each(|x| *x /= norm);
    true
}

/// `v` scaled to unit length, in binary16: what the cache keeps of a
/// model's vector. `None` for a vector of zeros.
pub fn unit_half(v: &[f32]) -> Option<Vec<u16>> {
    let mut v = v.to_vec();
    unit(&mut v).then(|| v.iter().map(|x| from_f32(*x)).collect())
}

/// `v · q`, with `v` in binary16. A search takes this of every vector
/// held, so it uses the CPU's own binary16 conversion, 8 times the speed
/// of [`to_f32`]'s arithmetic: every 64-bit ARM CPU has it, and an x86_64
/// one is asked.
pub fn dot(v: &[u16], q: &[f32]) -> f32 {
    let n = v.len().min(q.len());
    let (v_body, v_tail) = v[..n].as_chunks::<LANES>();
    let (q_body, q_tail) = q[..n].as_chunks::<LANES>();
    dot_body(v_body, q_body) + dot_portable(v_tail, q_tail)
}

/// How many products each turn of the CPU's loops adds: enough running
/// sums that an addition never waits for the one before it.
const LANES: usize = 32;

#[cfg(target_arch = "aarch64")]
fn dot_body(v: &[[u16; LANES]], q: &[[f32; LANES]]) -> f32 {
    use std::arch::aarch64::*;
    // SAFETY: NEON is part of 64-bit ARM, and each load reads 4 values
    // that start 4 or more before the end of an array of `LANES`.
    unsafe {
        let mut acc = [vdupq_n_f32(0.0); LANES / 4];
        for (v, q) in v.iter().zip(q) {
            for (i, acc) in acc.iter_mut().enumerate() {
                let half = vreinterpret_f16_u16(vld1_u16(v.as_ptr().add(4 * i)));
                *acc = vfmaq_f32(*acc, vcvt_f32_f16(half), vld1q_f32(q.as_ptr().add(4 * i)));
            }
        }
        acc.iter().map(|a| vaddvq_f32(*a)).sum()
    }
}

#[cfg(target_arch = "x86_64")]
fn dot_body(v: &[[u16; LANES]], q: &[[f32; LANES]]) -> f32 {
    let has = std::is_x86_feature_detected!("avx2")
        && std::is_x86_feature_detected!("fma")
        && std::is_x86_feature_detected!("f16c");
    if has {
        // SAFETY: the CPU was just found to have all three.
        return unsafe { dot_f16c(v, q) };
    }
    dot_portable(v.as_flattened(), q.as_flattened())
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma,f16c")]
fn dot_f16c(v: &[[u16; LANES]], q: &[[f32; LANES]]) -> f32 {
    use std::arch::x86_64::*;
    let mut acc = [_mm256_setzero_ps(); LANES / 8];
    for (v, q) in v.iter().zip(q) {
        for (i, acc) in acc.iter_mut().enumerate() {
            // SAFETY: each load reads 8 values that start 8 or more before
            // the end of an array of `LANES`.
            let (half, q) = unsafe {
                (
                    _mm_loadu_si128(v.as_ptr().add(8 * i).cast()),
                    _mm256_loadu_ps(q.as_ptr().add(8 * i)),
                )
            };
            *acc = _mm256_fmadd_ps(_mm256_cvtph_ps(half), q, *acc);
        }
    }
    let mut sums = [[0f32; 8]; LANES / 8];
    for (sum, acc) in sums.iter_mut().zip(acc) {
        // SAFETY: `sum` is 8 values long.
        unsafe { _mm256_storeu_ps(sum.as_mut_ptr(), acc) };
    }
    sums.as_flattened().iter().sum()
}

#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
fn dot_body(v: &[[u16; LANES]], q: &[[f32; LANES]]) -> f32 {
    dot_portable(v.as_flattened(), q.as_flattened())
}

/// The dot by [`to_f32`]'s arithmetic, on any CPU.
fn dot_portable(v: &[u16], q: &[f32]) -> f32 {
    v.iter().zip(q).map(|(a, b)| to_f32(*a) * b).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finite(h: u16) -> bool {
        h & 0x7c00 != 0x7c00
    }

    /// Every finite binary16 reads back as itself: `to_f32` is exact and
    /// `from_f32` returns it.
    #[test]
    fn every_finite_value_round_trips() {
        for h in (0..=u16::MAX).filter(|h| finite(*h)) {
            assert_eq!(from_f32(to_f32(h)), h, "{h:#06x}");
        }
        assert_eq!(to_f32(0x3c00), 1.0);
        assert_eq!(to_f32(0xc000), -2.0);
        assert_eq!(to_f32(0x0001), 2f32.powi(-24), "the smallest subnormal");
        assert_eq!(to_f32(0x7bff), 65504.0, "the largest finite");
    }

    /// An f32 goes to the nearest binary16, and a tie to the even one.
    #[test]
    fn an_f32_rounds_to_the_nearest_binary16() {
        let mut x = 1e-9f32;
        while x < 60000.0 {
            for f in [x, -x] {
                let h = from_f32(f);
                let err = (to_f32(h) - f).abs();
                for n in [h.wrapping_sub(1), h.wrapping_add(1)] {
                    if finite(n) && (n & 0x8000) == (h & 0x8000) {
                        let other = (to_f32(n) - f).abs();
                        assert!(
                            err < other || (err == other && h & 1 == 0),
                            "{f}: {h:#06x} is not the nearest"
                        );
                    }
                }
            }
            x *= 1.000_37;
        }
        let one_and_a_half_ulp = 1.0 + 3.0 * 2f32.powi(-11);
        assert_eq!(from_f32(1.0 + 2f32.powi(-11)), 0x3c00, "a tie goes to even");
        assert_eq!(from_f32(one_and_a_half_ulp), 0x3c02, "a tie goes to even");
        assert_eq!(from_f32(70000.0), 0x7c00, "past the range");
    }

    /// The dot of a binary16 unit vector with a query is the f32 dot to
    /// within what half precision keeps.
    #[test]
    fn a_dot_is_the_f32_dot_to_half_precision() {
        let dim = 771;
        let v: Vec<f32> = (0..dim).map(|i| (i * 37 % 101) as f32 - 50.0).collect();
        let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        let v: Vec<f32> = v.iter().map(|x| x / norm).collect();
        let q: Vec<f32> = (0..dim).map(|i| ((i * 13 % 7) as f32) - 3.0).collect();
        let exact: f32 = v.iter().zip(&q).map(|(a, b)| a * b).sum();
        let half: Vec<u16> = v.iter().map(|x| from_f32(*x)).collect();
        assert!((dot(&half, &q) - exact).abs() < 1e-2 * exact.abs().max(1.0));
    }

    /// The CPU's conversion reads every finite value, subnormals included,
    /// as [`to_f32`] does, so a search scores the same on every machine.
    #[test]
    fn the_cpus_conversion_is_the_arithmetic_one() {
        for h in (0..=u16::MAX).filter(|h| finite(*h)) {
            for len in [1, 32] {
                let mut v = vec![0u16; len];
                v[len - 1] = h;
                let q = vec![1f32; len];
                assert_eq!(dot(&v, &q), dot_portable(&v, &q), "{h:#06x}");
            }
        }
    }
}
