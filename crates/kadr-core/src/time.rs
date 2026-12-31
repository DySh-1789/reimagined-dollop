use serde::{Deserialize, Serialize};
use std::ops::{Add, AddAssign, Neg, Sub, SubAssign};

/// 705,600,000 ticks per second: evenly divisible by 24, 25, 30, 48, 50, 60,
/// 120, 240 fps and 44.1 kHz / 48 kHz / 96 kHz audio sample rates.
pub const TICKS_PER_SECOND: i64 = 705_600_000;

/// Exact timeline/source timestamp or duration in ticks.
#[derive(
    Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct Time(pub i64);

/// Exact rational number (always normalized with `den > 0`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Rational {
    pub num: i64,
    pub den: i64,
}

impl Rational {
    pub const ZERO: Self = Self { num: 0, den: 1 };
    pub const ONE: Self = Self { num: 1, den: 1 };

    pub fn new(num: i64, den: i64) -> Self {
        assert!(den != 0, "Rational denominator cannot be zero");
        if num == 0 {
            return Self::ZERO;
        }
        let mut n = num as i128;
        let mut d = den as i128;
        if d < 0 {
            n = -n;
            d = -d;
        }
        let g = gcd_u128(n.unsigned_abs(), d.unsigned_abs()) as i128;
        let rn = (n / g).clamp(i64::MIN as i128, i64::MAX as i128) as i64;
        let rd = (d / g).clamp(1, i64::MAX as i128) as i64;
        Self { num: rn, den: rd }
    }

    /// Creates a normalized `Rational`, returning `None` if `den == 0` or if the
    /// reduced numerator/denominator cannot fit in `i64`.
    pub fn checked_new(num: i64, den: i64) -> Option<Self> {
        if den == 0 {
            return None;
        }
        if num == 0 {
            return Some(Self::ZERO);
        }
        let mut n = num as i128;
        let mut d = den as i128;
        if d < 0 {
            n = -n;
            d = -d;
        }
        let g = gcd_u128(n.unsigned_abs(), d.unsigned_abs()) as i128;
        let rn = i64::try_from(n / g).ok()?;
        let rd = i64::try_from(d / g).ok()?;
        if rd <= 0 {
            return None;
        }
        Some(Self { num: rn, den: rd })
    }

    pub fn fps(num: i64, den: i64) -> Self {
        assert!(num > 0 && den > 0, "fps must be strictly positive");
        Self::new(num, den)
    }

    pub fn as_f64(self) -> f64 {
        self.num as f64 / self.den as f64
    }

    pub fn as_f32(self) -> f32 {
        self.as_f64() as f32
    }
}

impl Default for Rational {
    fn default() -> Self {
        Self::ONE
    }
}

fn gcd_u128(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a.max(1)
}

/// Computes the exact 256-bit product `(hi, lo)` of two `u128` integers.
#[inline]
fn mul_u128_wide(a: u128, b: u128) -> (u128, u128) {
    const MASK_64: u128 = (1u128 << 64) - 1;
    let a_lo = a & MASK_64;
    let a_hi = a >> 64;
    let b_lo = b & MASK_64;
    let b_hi = b >> 64;

    let p0 = a_lo * b_lo;
    let p1 = a_lo * b_hi;
    let p2 = a_hi * b_lo;
    let p3 = a_hi * b_hi;

    let mid = (p0 >> 64) + (p1 & MASK_64) + (p2 & MASK_64);
    let lo = (p0 & MASK_64) | (mid << 64);
    let hi = p3 + (p1 >> 64) + (p2 >> 64) + (mid >> 64);
    (hi, lo)
}

/// Exact restoring division of a 256-bit unsigned integer `(hi, lo)` by `den`.
/// Returns `None` if `den == 0` or the quotient overflows `u128`.
fn div_rem_u256_by_u128(mut hi: u128, lo: u128, den: u128) -> Option<(u128, u128)> {
    if den == 0 || hi >= den {
        return None;
    }
    let mut q = 0u128;
    for i in (0..128).rev() {
        let bit = (lo >> i) & 1;
        let carry = hi >> 127;
        hi = (hi << 1) | bit;
        q <<= 1;
        if carry != 0 || hi >= den {
            hi = hi.wrapping_sub(den);
            q |= 1;
        }
    }
    Some((q, hi))
}

/// Exact unsigned multiply-divide `round_half_up((a * b) / den)` using 256-bit
/// intermediate precision when `a * b` overflows `u128`. Saturates to `u128::MAX`
/// if the rounded quotient cannot fit in `u128`.
fn mul_div_u128_exact(a: u128, b: u128, den: u128) -> u128 {
    assert!(den != 0, "divisor cannot be zero");
    let (hi, lo) = mul_u128_wide(a, b);
    let half_up = den - (den / 2);
    if hi == 0 {
        let q = lo / den;
        let r = lo % den;
        q.saturating_add(u128::from(r >= half_up))
    } else {
        match div_rem_u256_by_u128(hi, lo, den) {
            Some((q, r)) => q.saturating_add(u128::from(r >= half_up)),
            None => u128::MAX,
        }
    }
}

/// Rescales `val` from timebase `src_num / src_den` to `dst_num / dst_den`
/// using exact cancellation and 256-bit overflow-proof arithmetic, rounding
/// half away from zero.
pub fn rescale_i128(val: i64, src_num: i64, src_den: i64, dst_num: i64, dst_den: i64) -> i64 {
    assert!(src_den != 0 && dst_num != 0, "invalid rescale denominator");
    if val == 0 || src_num == 0 || dst_den == 0 {
        return 0;
    }
    let mut n_a = (val as i128).unsigned_abs();
    let mut n_b = (src_num as i128).unsigned_abs();
    let mut n_c = (dst_den as i128).unsigned_abs();
    let mut d_a = (src_den as i128).unsigned_abs();
    let mut d_b = (dst_num as i128).unsigned_abs();
    let neg = (val < 0) ^ (src_num < 0) ^ (dst_den < 0) ^ (src_den < 0) ^ (dst_num < 0);

    // Explicit direct factor cancellations: gcd(src_num, dst_num) and gcd(src_den, dst_den).
    let g_num = gcd_u128(n_b, d_b);
    if g_num > 1 {
        n_b /= g_num;
        d_b /= g_num;
    }
    let g_den = gcd_u128(d_a, n_c);
    if g_den > 1 {
        d_a /= g_den;
        n_c /= g_den;
    }

    // Remaining cross-cancellations to minimize intermediate bit width.
    for d in [&mut d_a, &mut d_b] {
        for n in [&mut n_a, &mut n_b, &mut n_c] {
            let g = gcd_u128(*n, *d);
            if g > 1 {
                *n /= g;
                *d /= g;
            }
        }
    }

    // Each input is <= 2^63, so d_a * d_b <= 2^126 and n_a * n_b <= 2^126 always fit in u128.
    let den = d_a * d_b;
    let ab = n_a * n_b;
    let rounded = if let Some(num) = ab.checked_mul(n_c) {
        let half_up = den - (den / 2);
        let q = num / den;
        let r = num % den;
        q.saturating_add(u128::from(r >= half_up))
    } else {
        mul_div_u128_exact(ab, n_c, den)
    };

    if neg {
        let max_abs = (i64::MAX as u128) + 1;
        if rounded >= max_abs {
            i64::MIN
        } else {
            -(rounded as i64)
        }
    } else {
        rounded.min(i64::MAX as u128) as i64
    }
}

impl Time {
    pub const ZERO: Self = Self(0);

    pub fn from_ticks(ticks: i64) -> Self {
        Self(ticks)
    }

    pub fn ticks(self) -> i64 {
        self.0
    }

    pub fn from_secs_f64(secs: f64) -> Self {
        if !secs.is_finite() {
            return Self::ZERO;
        }
        Self((secs * TICKS_PER_SECOND as f64).round() as i64)
    }

    pub fn as_secs_f64(self) -> f64 {
        self.0 as f64 / TICKS_PER_SECOND as f64
    }

    pub fn from_millis(ms: i64) -> Self {
        Self(rescale_i128(ms, 1, 1_000, 1, TICKS_PER_SECOND))
    }

    pub fn from_micros(us: i64) -> Self {
        Self(rescale_i128(us, 1, 1_000_000, 1, TICKS_PER_SECOND))
    }

    pub fn to_micros(self) -> i64 {
        rescale_i128(self.0, 1, TICKS_PER_SECOND, 1, 1_000_000)
    }

    pub fn frame_duration(fps: Rational) -> Self {
        Self::from_frames(1, fps)
    }

    pub fn from_frames(frame_index: i64, fps: Rational) -> Self {
        Self(rescale_i128(
            frame_index,
            fps.den,
            fps.num,
            1,
            TICKS_PER_SECOND,
        ))
    }

    pub fn to_frame_floor(self, fps: Rational) -> i64 {
        assert!(fps.num > 0 && fps.den > 0, "fps must be strictly positive");
        let num = (self.0 as i128) * (fps.num as i128);
        let den = (TICKS_PER_SECOND as i128) * (fps.den as i128);
        num.div_euclid(den)
            .clamp(i64::MIN as i128, i64::MAX as i128) as i64
    }

    pub fn to_frame_round(self, fps: Rational) -> i64 {
        rescale_i128(self.0, 1, TICKS_PER_SECOND, fps.den, fps.num)
    }

    pub fn to_frame_ceil(self, fps: Rational) -> i64 {
        assert!(fps.num > 0 && fps.den > 0, "fps must be strictly positive");
        let num = (self.0 as i128) * (fps.num as i128);
        let den = (TICKS_PER_SECOND as i128) * (fps.den as i128);
        let q = if num >= 0 {
            (num + den - 1) / den
        } else {
            num / den
        };
        q.clamp(i64::MIN as i128, i64::MAX as i128) as i64
    }

    pub fn saturating_add(self, rhs: Self) -> Self {
        Self(self.0.saturating_add(rhs.0))
    }

    pub fn saturating_sub(self, rhs: Self) -> Self {
        Self(self.0.saturating_sub(rhs.0))
    }

    pub fn checked_add(self, rhs: Self) -> Option<Self> {
        self.0.checked_add(rhs.0).map(Self)
    }

    pub fn checked_sub(self, rhs: Self) -> Option<Self> {
        self.0.checked_sub(rhs.0).map(Self)
    }

    pub fn scale(self, factor: Rational) -> Self {
        Self(rescale_i128(self.0, factor.num, factor.den, 1, 1))
    }

    pub fn div_rational(self, factor: Rational) -> Self {
        Self(rescale_i128(self.0, factor.den, factor.num, 1, 1))
    }

    pub fn format_timecode(self, fps: Rational) -> String {
        let neg = self.0 < 0;
        let abs_t = Self(self.0.saturating_abs());
        let fps_nom = fps.as_f64().round().max(1.0) as i64;
        let total_frames = abs_t.to_frame_round(fps).max(0);
        let ff = total_frames % fps_nom;
        let total_secs = total_frames / fps_nom;
        let ss = total_secs % 60;
        let mm = (total_secs / 60) % 60;
        let hh = total_secs / 3600;
        if neg {
            format!("-{hh:02}:{mm:02}:{ss:02}:{ff:02}")
        } else {
            format!("{hh:02}:{mm:02}:{ss:02}:{ff:02}")
        }
    }

    /// Formats SMPTE ST 12-1 drop-frame timecode (`HH:MM:SS;FF`) for `30000/1001`
    /// (drops 2 frames/min except every 10th minute) and `60000/1001` (drops 4
    /// frames/min except every 10th minute). Falls back to [`Self::format_timecode`]
    /// for all other frame rates.
    pub fn format_timecode_drop_frame(self, fps: Rational) -> String {
        let (nominal_fps, drop_frames) = if fps.num > 0 && fps.den > 0 {
            let g = gcd_u128(fps.num as u128, fps.den as u128) as i64;
            match (fps.num / g, fps.den / g) {
                (30_000, 1_001) => (30_i64, 2_i64),
                (60_000, 1_001) => (60_i64, 4_i64),
                _ => return self.format_timecode(fps),
            }
        } else {
            return self.format_timecode(fps);
        };

        let neg = self.0 < 0;
        let abs_t = Self(self.0.saturating_abs());
        let total_frames = abs_t.to_frame_round(fps).max(0);

        let frames_per_min = nominal_fps * 60 - drop_frames;
        let frames_per_10_min = nominal_fps * 600 - drop_frames * 9;

        let d = total_frames / frames_per_10_min;
        let m = total_frames % frames_per_10_min;
        let skipped = if m >= drop_frames {
            drop_frames * 9 * d + drop_frames * ((m - drop_frames) / frames_per_min)
        } else {
            drop_frames * 9 * d
        };
        let adj_frames = total_frames.saturating_add(skipped);

        let ff = adj_frames % nominal_fps;
        let total_secs = adj_frames / nominal_fps;
        let ss = total_secs % 60;
        let mm = (total_secs / 60) % 60;
        let hh = total_secs / 3600;
        if neg {
            format!("-{hh:02}:{mm:02}:{ss:02};{ff:02}")
        } else {
            format!("{hh:02}:{mm:02}:{ss:02};{ff:02}")
        }
    }
}

impl Add for Time {
    type Output = Self;
    fn add(self, rhs: Self) -> Self::Output {
        Self(self.0 + rhs.0)
    }
}

impl Sub for Time {
    type Output = Self;
    fn sub(self, rhs: Self) -> Self::Output {
        Self(self.0 - rhs.0)
    }
}

impl Neg for Time {
    type Output = Self;
    fn neg(self) -> Self::Output {
        Self(-self.0)
    }
}

impl AddAssign for Time {
    fn add_assign(&mut self, rhs: Self) {
        self.0 += rhs.0;
    }
}

impl SubAssign for Time {
    fn sub_assign(&mut self, rhs: Self) {
        self.0 -= rhs.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn exact_frame_ticks_for_standard_rates() {
        for (num, den) in [
            (24, 1),
            (25, 1),
            (30, 1),
            (48, 1),
            (50, 1),
            (60, 1),
            (30000, 1001),
        ] {
            let fps = Rational::fps(num, den);
            let dur = Time::frame_duration(fps);
            assert_eq!(
                (dur.ticks() as i128) * (num as i128),
                (TICKS_PER_SECOND as i128) * (den as i128),
                "non-exact ticks for {num}/{den}"
            );
        }
    }

    #[test]
    fn timecode_formatting() {
        let fps = Rational::fps(30, 1);
        assert_eq!(
            Time::from_frames(0, fps).format_timecode(fps),
            "00:00:00:00"
        );
        assert_eq!(
            Time::from_frames(35, fps).format_timecode(fps),
            "00:00:01:05"
        );
        assert_eq!(
            Time::from_frames(30 * 3661 + 12, fps).format_timecode(fps),
            "01:01:01:12"
        );
    }

    #[test]
    fn drop_frame_timecode_smpte_vectors() {
        let fps_2997 = Rational::fps(30_000, 1_001);
        assert_eq!(
            Time::from_frames(0, fps_2997).format_timecode_drop_frame(fps_2997),
            "00:00:00;00"
        );
        assert_eq!(
            Time::from_frames(1_799, fps_2997).format_timecode_drop_frame(fps_2997),
            "00:00:59;29"
        );
        assert_eq!(
            Time::from_frames(1_800, fps_2997).format_timecode_drop_frame(fps_2997),
            "00:01:00;02"
        );
        assert_eq!(
            Time::from_frames(17_981, fps_2997).format_timecode_drop_frame(fps_2997),
            "00:09:59;29"
        );
        assert_eq!(
            Time::from_frames(17_982, fps_2997).format_timecode_drop_frame(fps_2997),
            "00:10:00;00"
        );
        assert_eq!(
            Time::from_frames(17_982 * 6, fps_2997).format_timecode_drop_frame(fps_2997),
            "01:00:00;00"
        );

        let fps_5994 = Rational::fps(60_000, 1_001);
        assert_eq!(
            Time::from_frames(3_599, fps_5994).format_timecode_drop_frame(fps_5994),
            "00:00:59;59"
        );
        assert_eq!(
            Time::from_frames(3_600, fps_5994).format_timecode_drop_frame(fps_5994),
            "00:01:00;04"
        );
        assert_eq!(
            Time::from_frames(35_964, fps_5994).format_timecode_drop_frame(fps_5994),
            "00:10:00;00"
        );

        // Non-drop-frame rate falls back to standard colon format.
        let fps_30 = Rational::fps(30, 1);
        assert_eq!(
            Time::from_frames(1_800, fps_30).format_timecode_drop_frame(fps_30),
            "00:01:00:00"
        );
    }

    #[test]
    fn checked_new_and_overflow_proof_rescale() {
        assert_eq!(Rational::checked_new(1, 0), None);
        assert_eq!(Rational::checked_new(i64::MIN, -1), None);
        assert_eq!(
            Rational::checked_new(60_000, 2_002),
            Some(Rational::fps(30_000, 1_001))
        );

        // Forces the 256-bit path: large coprime numerators with exact identity result.
        let p = 1_000_000_000_000_000_003_i64;
        assert_eq!(rescale_i128(p, p, p, p, p), p);
        assert_eq!(rescale_i128(i64::MAX, i64::MAX, 1, 1, i64::MAX), i64::MAX);
        assert_eq!(rescale_i128(i64::MIN, 1, 1, 1, 1), i64::MIN);
    }

    proptest! {
        #[test]
        fn frame_round_trip(frame in 0i64..100_000) {
            for (n, d) in [(24, 1), (25, 1), (30, 1), (60, 1), (30000, 1001)] {
                let fps = Rational::fps(n, d);
                let t = Time::from_frames(frame, fps);
                prop_assert_eq!(t.to_frame_round(fps), frame);
                prop_assert_eq!(t.to_frame_floor(fps), frame);
            }
        }

        #[test]
        fn frame_monotonic(a in 0i64..50_000, b in 0i64..50_000) {
            let fps = Rational::fps(30000, 1001);
            let ta = Time::from_frames(a, fps);
            let tb = Time::from_frames(b, fps);
            prop_assert_eq!(a.cmp(&b), ta.cmp(&tb));
        }

        #[test]
        fn rescale_preserves_zero_and_sign(val in -1_000_000i64..1_000_000) {
            let r = rescale_i128(val, 1, 15360, 1, TICKS_PER_SECOND);
            if val == 0 {
                prop_assert_eq!(r, 0);
            } else if val > 0 {
                prop_assert!(r >= 0);
            } else {
                prop_assert!(r <= 0);
            }
        }
    }
}
