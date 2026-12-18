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

/// Rescales `val` from timebase `src_num / src_den` to `dst_num / dst_den`
/// using `i128` arithmetic and rounding half away from zero.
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

    for d in [&mut d_a, &mut d_b] {
        for n in [&mut n_a, &mut n_b, &mut n_c] {
            let g = gcd_u128(*n, *d);
            if g > 1 {
                *n /= g;
                *d /= g;
            }
        }
    }

    let rounded = if let (Some(num), Some(den)) = (
        n_a.checked_mul(n_b).and_then(|x| x.checked_mul(n_c)),
        d_a.checked_mul(d_b),
    ) {
        let half = den / 2;
        match num.checked_add(half) {
            Some(sum) => sum / den,
            None => {
                let q = num / den;
                let r = num % den;
                q.saturating_add(u128::from(r >= den - half))
            }
        }
    } else {
        let approx = (n_a as f64) * (n_b as f64) * (n_c as f64) / ((d_a as f64) * (d_b as f64));
        if !approx.is_finite() || approx >= (i64::MAX as f64) {
            return if neg { i64::MIN } else { i64::MAX };
        }
        approx.round() as u128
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
