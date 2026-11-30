//! Deterministic math for processors.
//!
//! Cooked bytes must be identical on every machine that shares a DDC (D-022, D-026), so
//! processors avoid `powf`, `acos` and friends: they come from the platform's math library and
//! may round differently between CRT versions and platforms. Everything here uses only IEEE 754
//! operations that are correctly rounded everywhere (`+ - * /`, `sqrt`) in a fixed order.

use std::sync::OnceLock;

/// `x^(12/5)` for `x` in `[0, 1]`: the root of `y^5 = x^12`, by bisection to full `f64`
/// precision (64 halvings of `[0, 1]`).
fn pow_12_5(x: f64) -> f64 {
    let x2 = x * x;
    let x4 = x2 * x2;
    let target = x4 * x4 * x4;
    let (mut lo, mut hi) = (0.0f64, 1.0f64);
    for _ in 0..64 {
        let mid = 0.5 * (lo + hi);
        let m2 = mid * mid;
        if m2 * m2 * mid < target {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    0.5 * (lo + hi)
}

/// The sRGB electro-optical transfer function: encoded `[0, 1]` → linear `[0, 1]`.
pub fn srgb_to_linear(encoded: f64) -> f64 {
    let s = encoded.clamp(0.0, 1.0);
    if s <= 0.04045 {
        s / 12.92
    } else {
        pow_12_5((s + 0.055) / 1.055)
    }
}

struct Srgb8 {
    /// Linear value of each 8-bit code.
    decode: [f32; 256],
    /// `thresholds[i]`: the linear value halfway (in encoded space) between codes `i` and
    /// `i + 1`. Encoding is a search, so it always rounds to the nearest code.
    thresholds: [f32; 255],
}

fn srgb8() -> &'static Srgb8 {
    static TABLES: OnceLock<Srgb8> = OnceLock::new();
    TABLES.get_or_init(|| Srgb8 {
        decode: std::array::from_fn(|i| srgb_to_linear(i as f64 / 255.0) as f32),
        thresholds: std::array::from_fn(|i| srgb_to_linear((i as f64 + 0.5) / 255.0) as f32),
    })
}

/// Linear value of an 8-bit sRGB code.
pub fn srgb8_to_linear(code: u8) -> f32 {
    srgb8().decode[usize::from(code)]
}

/// The nearest 8-bit sRGB code of a linear value (clamped to `[0, 1]`).
pub fn linear_to_srgb8(linear: f32) -> u8 {
    let thresholds = &srgb8().thresholds;
    // NaN compares false everywhere and maps to 0.
    thresholds.partition_point(|&t| t <= linear) as u8
}

/// Linear value of a 16-bit sRGB code.
pub fn srgb16_to_linear(code: u16) -> f32 {
    static TABLE: OnceLock<Vec<f32>> = OnceLock::new();
    TABLE.get_or_init(|| {
        (0..=u16::MAX)
            .map(|c| srgb_to_linear(f64::from(c) / 65535.0) as f32)
            .collect()
    })[usize::from(code)]
}

/// The nearest 8-bit unsigned-normalized code of `v` (clamped to `[0, 1]`).
pub fn unorm8(v: f32) -> u8 {
    if v.is_nan() {
        return 0;
    }
    (v.clamp(0.0, 1.0) * 255.0 + 0.5).floor() as u8
}

/// `atan(z)` for `z >= 0`: range reduction to `|z| <= tan(π/12)`, then the odd Taylor series,
/// summed to well below `f64` precision.
fn atan_nonneg(z: f64) -> f64 {
    const FRAC_PI_2: f64 = std::f64::consts::FRAC_PI_2;
    const FRAC_PI_6: f64 = std::f64::consts::FRAC_PI_6;
    const TAN_PI_12: f64 = 0.267_949_192_431_122_7; // 2 - √3
    if z > 1.0 {
        return FRAC_PI_2 - atan_nonneg(1.0 / z);
    }
    if z > TAN_PI_12 {
        let sqrt3 = 3.0f64.sqrt();
        // atan(z) = π/6 + atan((√3·z − 1) / (√3 + z)); the argument is in [-tan(π/12), ...].
        let w = (sqrt3 * z - 1.0) / (sqrt3 + z);
        return FRAC_PI_6 + atan_small(w);
    }
    atan_small(z)
}

/// `atan(w)` for `|w| <= tan(π/12)`: 30 terms leave an error below `0.27^61`.
fn atan_small(w: f64) -> f64 {
    let w2 = w * w;
    let mut term = w;
    let mut sum = 0.0;
    for k in 0..30u32 {
        let t = term / f64::from(2 * k + 1);
        sum += if k % 2 == 0 { t } else { -t };
        term *= w2;
    }
    sum
}

/// `acos(x)` for `x` in `[-1, 1]` (clamped), as `2·atan(√((1 − x) / (1 + x)))`.
pub fn acos(x: f64) -> f64 {
    let x = x.clamp(-1.0, 1.0);
    if x <= -1.0 {
        return std::f64::consts::PI;
    }
    2.0 * atan_nonneg(((1.0 - x) / (1.0 + x)).sqrt())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn srgb_matches_the_reference_curve() {
        for i in 0..=1000 {
            let s = f64::from(i) / 1000.0;
            let reference = if s <= 0.04045 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            };
            assert!((srgb_to_linear(s) - reference).abs() < 1e-14, "at {s}");
        }
        assert_eq!(srgb8_to_linear(0), 0.0);
        assert_eq!(srgb8_to_linear(255), 1.0);
        assert_eq!(srgb16_to_linear(u16::MAX), 1.0);
    }

    #[test]
    fn srgb8_round_trips_and_rounds_to_nearest() {
        for code in 0..=255u8 {
            assert_eq!(linear_to_srgb8(srgb8_to_linear(code)), code);
        }
        assert_eq!(linear_to_srgb8(-1.0), 0);
        assert_eq!(linear_to_srgb8(2.0), 255);
        assert_eq!(linear_to_srgb8(f32::NAN), 0);
        // Linear 0.5 is sRGB 0.7354 = code 187.5 → 188 (the classic "mid gray" mip).
        assert_eq!(linear_to_srgb8(0.5), 188);
        assert_eq!(unorm8(0.5), 128);
        assert_eq!(unorm8(1.5), 255);
    }

    #[test]
    fn acos_matches_std() {
        for i in -1000..=1000 {
            let x = f64::from(i) / 1000.0;
            assert!((acos(x) - x.acos()).abs() < 1e-14, "at {x}");
        }
        assert_eq!(acos(1.0), 0.0);
        assert_eq!(acos(-1.0), std::f64::consts::PI);
        assert!((acos(0.0) - std::f64::consts::FRAC_PI_2).abs() < 1e-15);
    }
}
