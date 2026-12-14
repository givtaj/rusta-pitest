//! Arrival rates: whole or fractional arrivals per second.
use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

/// Rates are held in millionths of an arrival per second, so a fractional
/// rate such as 0.25 (one arrival every 4 seconds) schedules exactly.
const SCALE: u64 = 1_000_000;
/// Decimal places a rate may have; `SCALE` is ten to this power.
pub(crate) const RATE_DECIMALS: usize = 6;
/// Values within this many millionths of a whole millionth count as exact,
/// which absorbs binary floating-point rounding of decimal input.
const TOLERANCE: f64 = 1e-3;
/// Above this the decimal check is skipped: such a rate is rejected by the
/// ceiling check anyway, and its millionths no longer fit an exact float.
const LARGEST_CHECKED: f64 = 1e6;

/// What a rate accepts, for error messages.
pub(crate) const RATE_RULE: &str = "a number of arrivals per second from 0 to 2000 with at most \
     6 decimal places, such as 0.25 for one arrival every 4 seconds";

/// Arrivals per second, whole or fractional, never negative.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Rate(u64);

impl Rate {
    pub(crate) const fn per_sec(arrivals: u32) -> Self {
        Self(arrivals as u64 * SCALE)
    }

    pub(crate) fn is_zero(self) -> bool {
        self.0 == 0
    }

    pub(crate) fn exceeds(self, arrivals_per_sec: u32) -> bool {
        self.0 > u64::from(arrivals_per_sec) * SCALE
    }

    pub(crate) fn as_f64(self) -> f64 {
        self.0 as f64 / SCALE as f64
    }

    /// Arrivals a phase of `duration_ms` offers: `ceil(duration_ms × rate / 1000)`.
    pub(crate) fn offers(self, duration_ms: u64) -> u64 {
        let offers =
            (u128::from(duration_ms) * u128::from(self.0)).div_ceil(1000 * u128::from(SCALE));
        u64::try_from(offers).unwrap_or(u64::MAX)
    }

    /// When arrival `index` is due, in nanoseconds after its phase starts.
    /// A zero rate offers nothing, so it is never asked.
    pub(crate) fn offset_ns(self, index: u64) -> u64 {
        let offset =
            u128::from(index) * 1_000_000_000 * u128::from(SCALE) / u128::from(self.0.max(1));
        u64::try_from(offset).unwrap_or(u64::MAX)
    }

    /// A rate from a JSON number, or `None` for a negative or non-finite value
    /// or one with more than six decimal places. Values far above the ceiling
    /// saturate; the ceiling check rejects them.
    pub(crate) fn from_f64(value: f64) -> Option<Self> {
        if !value.is_finite() || value < 0.0 {
            return None;
        }
        if value > LARGEST_CHECKED {
            return Some(Self((value * SCALE as f64) as u64));
        }
        let scaled = value * SCALE as f64;
        let rounded = scaled.round();
        ((scaled - rounded).abs() <= TOLERANCE).then_some(Self(rounded as u64))
    }

    /// A rate typed on the command line, such as `20` or `0.5`, read exactly.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
        let digits = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
        if whole.is_empty() || !digits(whole) || !digits(fraction) || fraction.len() > RATE_DECIMALS
        {
            return None;
        }
        if text.ends_with('.') {
            return None;
        }
        let whole: u64 = whole.parse().ok()?;
        let fraction: u64 = format!("{fraction:0<RATE_DECIMALS$}").parse().ok()?;
        whole.checked_mul(SCALE)?.checked_add(fraction).map(Self)
    }
}

impl fmt::Display for Rate {
    /// Whole rates print without a fraction; others with only the digits they need.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let whole = self.0 / SCALE;
        let fraction = self.0 % SCALE;
        if fraction == 0 {
            write!(formatter, "{whole}")
        } else {
            let digits = format!("{fraction:0RATE_DECIMALS$}");
            write!(formatter, "{whole}.{}", digits.trim_end_matches('0'))
        }
    }
}

impl Serialize for Rate {
    /// Whole rates stay JSON integers, as they were before fractions existed.
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if self.0.is_multiple_of(SCALE) {
            serializer.serialize_u64(self.0 / SCALE)
        } else {
            serializer.serialize_f64(self.as_f64())
        }
    }
}

impl<'de> Deserialize<'de> for Rate {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(RateVisitor)
    }
}

struct RateVisitor;

impl de::Visitor<'_> for RateVisitor {
    type Value = Rate;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(RATE_RULE)
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Rate, E> {
        Ok(Rate(value.saturating_mul(SCALE)))
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<Rate, E> {
        u64::try_from(value)
            .map(|value| Rate(value.saturating_mul(SCALE)))
            .map_err(|_| E::invalid_value(de::Unexpected::Other("a negative number"), &self))
    }

    fn visit_f64<E: de::Error>(self, value: f64) -> Result<Rate, E> {
        Rate::from_f64(value).ok_or_else(|| {
            let found = if value < 0.0 {
                "a negative number"
            } else {
                "a number with more than 6 decimal places"
            };
            E::invalid_value(de::Unexpected::Other(found), &self)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_rates_schedule_as_before() {
        for rate in [1u32, 3, 7, 10, 999, 2000] {
            let exact = Rate::per_sec(rate);
            for duration_ms in [1u64, 999, 1000, 1001, 60_000] {
                assert_eq!(
                    exact.offers(duration_ms),
                    (duration_ms * u64::from(rate)).div_ceil(1000)
                );
            }
            for index in [0u64, 1, 2, 999, 123_456] {
                assert_eq!(
                    exact.offset_ns(index),
                    ((u128::from(index) * 1_000_000_000) / u128::from(rate)) as u64
                );
            }
        }
    }

    #[test]
    fn fractional_rates_space_arrivals_seconds_apart() {
        let quarter = Rate::from_f64(0.25).unwrap();
        // One arrival every 4 seconds: offsets 0, 4 s and 8 s in a 10 s phase.
        assert_eq!(quarter.offers(10_000), 3);
        assert_eq!(quarter.offset_ns(1), 4_000_000_000);
        assert_eq!(quarter.offset_ns(2), 8_000_000_000);
        assert_eq!(quarter.offers(8_000), 2);
        assert_eq!(quarter.offers(8_001), 3);
        // A phase always offers its first arrival at offset zero.
        assert_eq!(Rate::from_f64(0.001).unwrap().offers(1), 1);
        let tenth = Rate::from_f64(0.1).unwrap();
        assert_eq!(tenth.offers(10_000), 1);
        assert_eq!(tenth.offers(60_000), 6);
        assert_eq!(tenth.offset_ns(5), 50_000_000_000);
    }

    #[test]
    fn decimals_are_read_exactly_up_to_six_places() {
        for (value, millionths) in [
            (0.0, 0),
            (0.000001, 1),
            (0.25, 250_000),
            (0.1, 100_000),
            (0.333333, 333_333),
            (1.5, 1_500_000),
            (1999.999999, 1_999_999_999),
            (2000.0, 2_000_000_000),
        ] {
            assert_eq!(Rate::from_f64(value), Some(Rate(millionths)), "{value}");
        }
        for invalid in [-0.5, 0.1234567, 0.0000001, f64::NAN, f64::INFINITY] {
            assert_eq!(Rate::from_f64(invalid), None, "{invalid}");
        }
        // Far above the ceiling the value saturates instead of failing here.
        assert!(Rate::from_f64(1e300).unwrap().exceeds(2000));
    }

    #[test]
    fn typed_rates_parse_without_floating_point() {
        for (text, millionths) in [
            ("20", 20_000_000),
            ("0.5", 500_000),
            ("0.25", 250_000),
            ("2000", 2_000_000_000),
            ("0.000001", 1),
            ("007.10", 7_100_000),
        ] {
            assert_eq!(Rate::parse(text), Some(Rate(millionths)), "{text}");
        }
        for invalid in [
            "",
            ".5",
            "5.",
            "-1",
            "1e3",
            "0.1234567",
            "1,5",
            " 1",
            "1.2.3",
            "NaN",
        ] {
            assert_eq!(Rate::parse(invalid), None, "{invalid}");
        }
    }

    #[test]
    fn rates_print_and_serialize_like_their_input() {
        for (rate, text) in [
            (Rate(250_000), "0.25"),
            (Rate::per_sec(10), "10"),
            (Rate(1_500_000), "1.5"),
        ] {
            assert_eq!(rate.to_string(), text);
            assert_eq!(serde_json::to_string(&rate).unwrap(), text);
        }
        assert_eq!(Rate(1).to_string(), "0.000001");
        let parsed: Rate = serde_json::from_str("0.25").unwrap();
        assert_eq!(parsed, Rate(250_000));
        let whole: Rate = serde_json::from_str("10").unwrap();
        assert_eq!(whole, Rate::per_sec(10));
        let negative = serde_json::from_str::<Rate>("-1").unwrap_err().to_string();
        assert!(
            negative.contains("expected a number of arrivals per second"),
            "{negative}"
        );
        let precise = serde_json::from_str::<Rate>("0.1234567")
            .unwrap_err()
            .to_string();
        assert!(precise.contains("more than 6 decimal places"), "{precise}");
    }
}
