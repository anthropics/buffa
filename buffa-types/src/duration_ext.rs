//! Ergonomic helpers for [`google::protobuf::Duration`](crate::google::protobuf::Duration).

use crate::google::protobuf::Duration;

/// Errors that can occur when converting a protobuf [`Duration`] to a Rust type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DurationError {
    /// The duration is negative and cannot be represented as [`core::time::Duration`].
    #[error("negative protobuf Duration cannot be converted to core::time::Duration")]
    NegativeDuration,
    /// The `nanos` field is outside its valid range, or its sign is inconsistent
    /// with the `seconds` field.
    ///
    /// Per the protobuf spec, `nanos` must be in `[-999_999_999, 999_999_999]`
    /// and must have the same sign (or be zero) as `seconds`.
    #[error("nanos field has invalid value or sign mismatch with seconds")]
    InvalidNanos,
}

impl TryFrom<Duration> for core::time::Duration {
    type Error = DurationError;

    /// Convert a protobuf [`Duration`] to a [`core::time::Duration`].
    ///
    /// Available without the `std` feature. In `std` builds, this also covers
    /// `std::time::Duration`, which is the same type.
    ///
    /// # Errors
    ///
    /// Returns [`DurationError::InvalidNanos`] if `nanos` is outside
    /// `[-999_999_999, 999_999_999]` or if its sign is inconsistent with
    /// `seconds` (e.g. positive nanos with negative seconds).
    ///
    /// Returns [`DurationError::NegativeDuration`] if the duration is
    /// negative but otherwise well-formed (e.g. `seconds < 0`, `nanos ≤ 0`),
    /// since [`core::time::Duration`] cannot represent negative values.
    fn try_from(d: Duration) -> Result<Self, Self::Error> {
        Self::try_from(&d)
    }
}

impl TryFrom<&Duration> for core::time::Duration {
    type Error = DurationError;

    /// Convert a borrowed protobuf [`Duration`] to a [`core::time::Duration`],
    /// leaving the message in place.
    ///
    /// Available without the `std` feature.
    ///
    /// # Examples
    ///
    /// ```
    /// use buffa_types::Duration;
    ///
    /// let proto = Duration::from_millis(1_500);
    /// let duration: core::time::Duration = (&proto).try_into().unwrap();
    /// assert_eq!(duration, core::time::Duration::from_millis(1_500));
    /// assert_eq!(proto.seconds, 1);
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`DurationError::InvalidNanos`] if `nanos` is out of range or
    /// its sign is inconsistent with `seconds`. Returns
    /// [`DurationError::NegativeDuration`] for a well-formed negative duration.
    fn try_from(d: &Duration) -> Result<Self, Self::Error> {
        // Protobuf spec: nanos ∈ [-999_999_999, 999_999_999].
        // Use a range check rather than .abs() to avoid overflow on i32::MIN.
        if !(-999_999_999..=999_999_999).contains(&d.nanos) {
            return Err(DurationError::InvalidNanos);
        }
        // Protobuf spec: nanos sign must match seconds sign (or nanos is zero).
        let sign_mismatch = (d.seconds > 0 && d.nanos < 0) || (d.seconds < 0 && d.nanos > 0);
        if sign_mismatch {
            return Err(DurationError::InvalidNanos);
        }
        // core::time::Duration is unsigned; reject well-formed negative durations.
        if d.seconds < 0 || d.nanos < 0 {
            return Err(DurationError::NegativeDuration);
        }
        Ok(Self::new(d.seconds as u64, d.nanos as u32))
    }
}

impl From<core::time::Duration> for Duration {
    /// Convert a [`core::time::Duration`] to a protobuf [`Duration`].
    ///
    /// Available without the `std` feature.
    ///
    /// # Saturation
    ///
    /// Durations whose `as_secs()` exceeds `i64::MAX` (~292 billion years) are
    /// saturated to `i64::MAX` seconds rather than wrapping, which would produce
    /// an incorrect negative value.
    ///
    /// # Warning: protobuf `Duration` range
    ///
    /// The protobuf spec limits `Duration.seconds` to ±315,576,000,000. This
    /// conversion does not enforce that smaller limit. Values outside it can
    /// still be encoded in binary, but JSON serialization (`json` feature)
    /// rejects them.
    fn from(d: core::time::Duration) -> Self {
        Self {
            // Saturate at i64::MAX rather than wrapping for extremely large durations.
            seconds: d.as_secs().min(i64::MAX as u64) as i64,
            nanos: d.subsec_nanos() as i32,
            ..Default::default()
        }
    }
}

// ── RFC 3339-style decimal-seconds formatting ─────────────────────────────────

// ── Decimal seconds formatting ──────────────────────────────────────────────
//
// The shared formatting and parsing primitives live in
// `buffa::json_helpers::wkt`. Both this typed serde impl and `buffa-descriptor`'s
// reflective JSON codec call into the same code, so the two paths can't drift
// on edge cases the conformance suite exercises. The functions below are thin
// adapters that preserve the `Option`-returning private API the test suite
// targets.

#[cfg(feature = "json")]
fn duration_to_string(secs: i64, nanos: i32) -> alloc::string::String {
    // The serde `Serialize` impl validates `(seconds, nanos)` with
    // `is_valid_duration` before calling this; `expect` documents the invariant.
    buffa::json_helpers::wkt::fmt_duration(secs, nanos)
        .expect("Duration validated before formatting")
}

#[cfg(feature = "json")]
fn parse_duration_string(s: &str) -> Option<(i64, i32)> {
    buffa::json_helpers::wkt::parse_duration(s).ok()
}

#[cfg(feature = "json")]
fn is_valid_duration(secs: i64, nanos: i32) -> bool {
    buffa::json_helpers::wkt::validate_duration(secs, nanos).is_ok()
}

// ── serde impls ──────────────────────────────────────────────────────────────

#[cfg(feature = "json")]
impl serde::Serialize for Duration {
    /// Serializes as a decimal seconds string (e.g. `"1.5s"`, `"-0.001s"`).
    ///
    /// # Errors
    ///
    /// Returns a serialization error if the duration is outside the proto
    /// spec range of ±315,576,000,000 seconds, or if nanos is invalid.
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use alloc::format;
        if !is_valid_duration(self.seconds, self.nanos) {
            return Err(serde::ser::Error::custom(format!(
                "invalid Duration: seconds={}, nanos={} is out of range",
                self.seconds, self.nanos
            )));
        }
        s.serialize_str(&duration_to_string(self.seconds, self.nanos))
    }
}

#[cfg(feature = "json")]
impl<'de> serde::Deserialize<'de> for Duration {
    /// Deserializes from a decimal seconds string (e.g. `"1.5s"`).
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use alloc::{format, string::String};
        let s: String = serde::Deserialize::deserialize(d)?;
        let (seconds, nanos) = parse_duration_string(&s)
            .ok_or_else(|| serde::de::Error::custom(format!("invalid Duration string: {s}")))?;
        Ok(Self {
            seconds,
            nanos,
            ..Default::default()
        })
    }
}

impl Duration {
    /// Create a [`Duration`] from a whole number of seconds.
    pub fn from_secs(seconds: i64) -> Self {
        Self {
            seconds,
            nanos: 0,
            ..Default::default()
        }
    }

    /// Create a [`Duration`] from seconds and nanoseconds.
    ///
    /// # Panics
    ///
    /// Panics in debug mode if `nanos` is outside `[-999_999_999, 999_999_999]`
    /// or if its sign is inconsistent with `seconds`.  When `seconds` is zero,
    /// `nanos` may be positive, negative, or zero.  In release mode the value
    /// is stored as-is.  Use [`Duration::from_secs_nanos_checked`] for a variant
    /// that returns `None` on invalid input.
    pub fn from_secs_nanos(seconds: i64, nanos: i32) -> Self {
        // Use a range check rather than .abs() to avoid overflow on i32::MIN.
        debug_assert!(
            (-999_999_999..=999_999_999).contains(&nanos),
            "nanos ({nanos}) must be in [-999_999_999, 999_999_999]"
        );
        debug_assert!(
            !((seconds > 0 && nanos < 0) || (seconds < 0 && nanos > 0)),
            "nanos sign must be consistent with seconds sign"
        );
        Self {
            seconds,
            nanos,
            ..Default::default()
        }
    }

    /// Create a [`Duration`] from seconds and nanoseconds, returning `None`
    /// if `nanos` is out of range or has a sign inconsistent with `seconds`.
    pub fn from_secs_nanos_checked(seconds: i64, nanos: i32) -> Option<Self> {
        // Use a range check rather than .abs() to avoid overflow on i32::MIN.
        if !(-999_999_999..=999_999_999).contains(&nanos) {
            return None;
        }
        if (seconds > 0 && nanos < 0) || (seconds < 0 && nanos > 0) {
            return None;
        }
        Some(Self {
            seconds,
            nanos,
            ..Default::default()
        })
    }

    /// Create a [`Duration`] from a number of milliseconds.
    ///
    /// The sign of `millis` determines the sign of both `seconds` and the
    /// sub-second `nanos` field, per the protobuf sign-consistency rule.
    pub fn from_millis(millis: i64) -> Self {
        Self {
            seconds: millis / 1_000,
            // Remainder is in [-999, 999]; after ×1_000_000 → [-999_000_000, 999_000_000],
            // which fits in i32 (max ≈ ±2.1 billion). Cast is lossless.
            nanos: ((millis % 1_000) * 1_000_000) as i32,
            ..Default::default()
        }
    }

    /// Create a [`Duration`] from a number of microseconds.
    pub fn from_micros(micros: i64) -> Self {
        Self {
            seconds: micros / 1_000_000,
            // Remainder is in [-999_999, 999_999]; after ×1_000 → [-999_999_000, 999_999_000],
            // which fits in i32. Cast is lossless.
            nanos: ((micros % 1_000_000) * 1_000) as i32,
            ..Default::default()
        }
    }

    /// Create a [`Duration`] from a number of nanoseconds.
    pub fn from_nanos(nanos: i64) -> Self {
        Self {
            seconds: nanos / 1_000_000_000,
            // Remainder is in [-999_999_999, 999_999_999], which fits in i32. Cast is lossless.
            nanos: (nanos % 1_000_000_000) as i32,
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn core_duration_roundtrip() {
        let d = core::time::Duration::new(300, 500_000_000);
        let proto: Duration = d.into();
        assert_eq!(proto.seconds, 300);
        assert_eq!(proto.nanos, 500_000_000);
        let back: core::time::Duration = proto.try_into().unwrap();
        assert_eq!(back, d);
    }

    #[test]
    fn zero_duration_roundtrip() {
        let d = core::time::Duration::ZERO;
        let proto: Duration = d.into();
        let back: core::time::Duration = proto.try_into().unwrap();
        assert_eq!(back, d);
    }

    #[test]
    fn negative_duration_rejected() {
        let neg = Duration {
            seconds: -5,
            nanos: 0,
            ..Default::default()
        };
        let result: Result<core::time::Duration, _> = neg.try_into();
        assert_eq!(result, Err(DurationError::NegativeDuration));
    }

    #[test]
    fn negative_duration_error_names_core_duration_type() {
        assert_eq!(
            DurationError::NegativeDuration.to_string(),
            "negative protobuf Duration cannot be converted to core::time::Duration"
        );
    }

    #[test]
    fn invalid_nanos_rejected() {
        let bad = Duration {
            seconds: 1,
            nanos: 1_000_000_000,
            ..Default::default()
        };
        let result: Result<core::time::Duration, _> = bad.try_into();
        assert_eq!(result, Err(DurationError::InvalidNanos));
    }

    // ---- from_millis / from_micros / from_nanos ---------------------------

    #[test]
    fn from_millis_positive() {
        let d = Duration::from_millis(1_500);
        assert_eq!(d.seconds, 1);
        assert_eq!(d.nanos, 500_000_000);
    }

    #[test]
    fn from_millis_negative() {
        let d = Duration::from_millis(-1_500);
        assert_eq!(d.seconds, -1);
        assert_eq!(d.nanos, -500_000_000);
    }

    #[test]
    fn from_millis_exact_seconds() {
        let d = Duration::from_millis(2_000);
        assert_eq!(d.seconds, 2);
        assert_eq!(d.nanos, 0);
    }

    #[test]
    fn from_micros_positive() {
        let d = Duration::from_micros(1_500_000);
        assert_eq!(d.seconds, 1);
        assert_eq!(d.nanos, 500_000_000);
    }

    #[test]
    fn from_micros_negative() {
        let d = Duration::from_micros(-750);
        assert_eq!(d.seconds, 0);
        assert_eq!(d.nanos, -750_000);
    }

    #[test]
    fn from_nanos_positive() {
        let d = Duration::from_nanos(1_500_000_000);
        assert_eq!(d.seconds, 1);
        assert_eq!(d.nanos, 500_000_000);
    }

    #[test]
    fn from_nanos_negative() {
        let d = Duration::from_nanos(-2_000_000_000);
        assert_eq!(d.seconds, -2);
        assert_eq!(d.nanos, 0);
    }

    #[test]
    fn from_nanos_sub_second() {
        let d = Duration::from_nanos(999_999_999);
        assert_eq!(d.seconds, 0);
        assert_eq!(d.nanos, 999_999_999);
    }

    #[test]
    fn from_millis_i64_min() {
        // i64::MIN = -9_223_372_036_854_775_808
        // remainder = i64::MIN % 1_000 = -808 (Rust truncation remainder)
        // nanos cast: -808 * 1_000_000 = -808_000_000, fits in i32
        let d = Duration::from_millis(i64::MIN);
        assert_eq!(d.nanos, -808_000_000_i32);
    }

    #[test]
    fn from_millis_i64_max() {
        // i64::MAX = 9_223_372_036_854_775_807; remainder = 807
        let d = Duration::from_millis(i64::MAX);
        assert_eq!(d.nanos, 807_000_000_i32);
    }

    #[test]
    fn from_micros_i64_min() {
        // remainder = i64::MIN % 1_000_000 = -775_808
        // nanos cast: -775_808 * 1_000 = -775_808_000, fits in i32
        let d = Duration::from_micros(i64::MIN);
        assert_eq!(d.nanos, -775_808_000_i32);
    }

    #[test]
    fn from_nanos_i64_min() {
        // remainder = i64::MIN % 1_000_000_000 = -854_775_808, fits in i32
        let d = Duration::from_nanos(i64::MIN);
        assert_eq!(d.nanos, -854_775_808_i32);
    }

    #[test]
    fn from_nanos_i64_max() {
        // remainder = i64::MAX % 1_000_000_000 = 854_775_807, fits in i32
        let d = Duration::from_nanos(i64::MAX);
        assert_eq!(d.nanos, 854_775_807_i32);
    }

    // ---- TryFrom edge cases -----------------------------------------------

    #[test]
    fn nanos_i32_min_is_invalid() {
        // i32::MIN cannot be represented as a valid protobuf nanos value
        // (valid range is [-999_999_999, 999_999_999]).  Using .abs() on
        // i32::MIN overflows; we use a range check to avoid that.
        let bad = Duration {
            seconds: 0,
            nanos: i32::MIN,
            ..Default::default()
        };
        let result: Result<core::time::Duration, _> = bad.try_into();
        assert_eq!(result, Err(DurationError::InvalidNanos));
    }

    #[test]
    fn negative_seconds_and_negative_nanos_is_negative_duration() {
        // A well-formed negative duration (sign-consistent) must return
        // NegativeDuration, not InvalidNanos.
        let neg = Duration {
            seconds: -5,
            nanos: -500_000_000,
            ..Default::default()
        };
        let result: Result<core::time::Duration, _> = neg.try_into();
        assert_eq!(result, Err(DurationError::NegativeDuration));
    }

    // ---- from_secs --------------------------------------------------------

    #[test]
    fn from_secs_zero() {
        let d = Duration::from_secs(0);
        assert_eq!(d.seconds, 0);
        assert_eq!(d.nanos, 0);
    }

    #[test]
    fn from_secs_positive() {
        let d = Duration::from_secs(300);
        assert_eq!(d.seconds, 300);
        assert_eq!(d.nanos, 0);
    }

    #[test]
    fn from_secs_negative() {
        let d = Duration::from_secs(-7);
        assert_eq!(d.seconds, -7);
        assert_eq!(d.nanos, 0);
    }

    // ---- from_secs_nanos_checked ------------------------------------------

    #[test]
    fn from_secs_nanos_checked_valid_positive() {
        let d = Duration::from_secs_nanos_checked(1, 999_999_999).unwrap();
        assert_eq!(d.seconds, 1);
        assert_eq!(d.nanos, 999_999_999);
    }

    #[test]
    fn from_secs_nanos_checked_valid_negative() {
        let d = Duration::from_secs_nanos_checked(-1, -999_999_999).unwrap();
        assert_eq!(d.seconds, -1);
        assert_eq!(d.nanos, -999_999_999);
    }

    #[test]
    fn from_secs_nanos_checked_nanos_out_of_range() {
        assert!(Duration::from_secs_nanos_checked(1, 1_000_000_000).is_none());
    }

    #[test]
    fn from_secs_nanos_checked_i32_min_nanos_is_none() {
        // i32::MIN would overflow .abs(); the range check must handle it.
        assert!(Duration::from_secs_nanos_checked(0, i32::MIN).is_none());
    }

    #[test]
    fn from_secs_nanos_checked_sign_mismatch_is_none() {
        assert!(Duration::from_secs_nanos_checked(-1, 1).is_none());
        assert!(Duration::from_secs_nanos_checked(1, -1).is_none());
    }

    #[test]
    fn from_secs_nanos_checked_zero_seconds_allows_negative_nanos() {
        // When seconds == 0, the sign rule does not apply; nanos may be negative.
        let d = Duration::from_secs_nanos_checked(0, -500_000_000).unwrap();
        assert_eq!(d.seconds, 0);
        assert_eq!(d.nanos, -500_000_000);
    }

    // ---- from_secs_nanos (panic path tested via checked variant above) ----

    #[test]
    fn from_secs_nanos_valid() {
        let d = Duration::from_secs_nanos(2, 500_000_000);
        assert_eq!(d.seconds, 2);
        assert_eq!(d.nanos, 500_000_000);
    }

    // ---- saturation -------------------------------------------------------

    #[test]
    fn large_core_duration_saturates_to_i64_max_seconds() {
        // core::time::Duration can represent values far beyond i64::MAX seconds
        // (its seconds are stored as u64).  The From impl must saturate rather
        // than wrap, which would produce a negative seconds value.
        let huge = core::time::Duration::from_secs(u64::MAX);
        let proto: Duration = huge.into();
        assert_eq!(proto.seconds, i64::MAX);
        // Subsecond nanos are zero because u64::MAX is a whole number of seconds.
        assert_eq!(proto.nanos, 0);
    }

    // ---- serde ----------------------------------------------------------------

    #[cfg(feature = "json")]
    mod serde_tests {
        use super::*;

        #[test]
        fn duration_zero_roundtrip() {
            let d = Duration::from_secs(0);
            let json = serde_json::to_string(&d).unwrap();
            assert_eq!(json, r#""0s""#);
            let back: Duration = serde_json::from_str(&json).unwrap();
            assert_eq!(back.seconds, 0);
            assert_eq!(back.nanos, 0);
        }

        #[test]
        fn core_duration_proto_json_seconds_boundary() {
            let at_limit: Duration = core::time::Duration::from_secs(315_576_000_000).into();
            assert!(serde_json::to_string(&at_limit).is_ok());

            let above_limit: Duration = core::time::Duration::from_secs(315_576_000_001).into();
            assert!(serde_json::to_string(&above_limit).is_err());
        }

        #[test]
        fn duration_positive_whole_seconds_roundtrip() {
            let d = Duration::from_secs(300);
            let json = serde_json::to_string(&d).unwrap();
            assert_eq!(json, r#""300s""#);
            let back: Duration = serde_json::from_str(&json).unwrap();
            assert_eq!(back.seconds, 300);
            assert_eq!(back.nanos, 0);
        }

        #[test]
        fn duration_millis_precision_roundtrip() {
            let d = Duration::from_secs_nanos(1, 500_000_000);
            let json = serde_json::to_string(&d).unwrap();
            assert_eq!(json, r#""1.500s""#);
            let back: Duration = serde_json::from_str(&json).unwrap();
            assert_eq!(back.seconds, 1);
            assert_eq!(back.nanos, 500_000_000);
        }

        #[test]
        fn duration_micros_precision_roundtrip() {
            let d = Duration::from_secs_nanos(0, 1_000);
            let json = serde_json::to_string(&d).unwrap();
            assert_eq!(json, r#""0.000001s""#);
            let back: Duration = serde_json::from_str(&json).unwrap();
            assert_eq!(back.nanos, 1_000);
        }

        #[test]
        fn duration_nanos_precision_roundtrip() {
            let d = Duration::from_secs_nanos(0, 1);
            let json = serde_json::to_string(&d).unwrap();
            assert_eq!(json, r#""0.000000001s""#);
            let back: Duration = serde_json::from_str(&json).unwrap();
            assert_eq!(back.nanos, 1);
        }

        #[test]
        fn duration_negative_roundtrip() {
            let d = Duration::from_secs_nanos(-1, -500_000_000);
            let json = serde_json::to_string(&d).unwrap();
            assert_eq!(json, r#""-1.500s""#);
            let back: Duration = serde_json::from_str(&json).unwrap();
            assert_eq!(back.seconds, -1);
            assert_eq!(back.nanos, -500_000_000);
        }

        #[test]
        fn duration_invalid_string_is_error() {
            let result: Result<Duration, _> = serde_json::from_str(r#""1.5""#); // missing 's'
            assert!(result.is_err());
        }

        #[test]
        fn duration_empty_fraction_is_error() {
            for input in [r#""1.s""#, r#""-1.s""#] {
                assert!(
                    serde_json::from_str::<Duration>(input).is_err(),
                    "input should be rejected: {input}"
                );
            }
            let valid: Duration = serde_json::from_str(r#""1.0s""#).unwrap();
            assert_eq!((valid.seconds, valid.nanos), (1, 0));
        }

        #[test]
        fn parse_duration_rejects_double_sign() {
            // Regression: "--5s" used to strip one '-' then parse "-5"
            // via i64::parse, yielding +5 via double negation. Now rejected.
            assert_eq!(parse_duration_string("--5s"), None);
            assert_eq!(parse_duration_string("-+5s"), None);
            assert_eq!(parse_duration_string("+5s"), None); // '+' never valid
                                                            // The fractional variant was already caught by sign mismatch,
                                                            // but verify it still is.
            assert_eq!(parse_duration_string("--5.5s"), None);
            // Sanity: valid negative still works.
            assert_eq!(parse_duration_string("-5s"), Some((-5, 0)));
        }

        #[test]
        fn parse_duration_rejects_non_digit_fractional() {
            // Regression (fuzzer-found): "5.-3s" previously parsed with
            // nano_str="-3" → i32::parse accepts it → nanos=-300000000.
            // Same class as the double-sign bug but in the fractional part.
            assert_eq!(parse_duration_string("5.-3s"), None, "minus in frac");
            assert_eq!(parse_duration_string("5.+3s"), None, "plus in frac");
            assert_eq!(parse_duration_string("-5.-3s"), None, "double neg frac");
            assert_eq!(parse_duration_string("5.3as"), None, "alpha in frac");
            assert_eq!(parse_duration_string("5. s"), None, "space in frac");
            // Valid fractional still works.
            assert_eq!(parse_duration_string("5.3s"), Some((5, 300_000_000)));
            assert_eq!(parse_duration_string("-5.3s"), Some((-5, -300_000_000)));
        }
    }

    #[test]
    fn negative_nanos_on_positive_seconds_is_invalid_nanos() {
        // Duration { seconds: 5, nanos: -1 } has a sign mismatch — nanos is negative
        // while seconds is positive.  This should be InvalidNanos, not NegativeDuration.
        let bad = Duration {
            seconds: 5,
            nanos: -1,
            ..Default::default()
        };
        let result: Result<core::time::Duration, _> = bad.try_into();
        assert_eq!(result, Err(DurationError::InvalidNanos));
    }
}
