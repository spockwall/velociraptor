//! Wall-clock reads and exchange-timestamp parsing, all normalised to Unix
//! time.
//!
//! * Every `now_*` function derives from the same [`SystemTime`] read via
//!   [`since_epoch`], so the units differ only in resolution — never in source.
//! * [`TimestampParser`] turns the timestamp strings exchanges send into Unix
//!   nanoseconds, with one uniform fallback: `0` means "no timestamp
//!   available" (the convention `OrderbookUpdate::ex_timestamp` relies on).

use chrono::{DateTime, Utc};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

// ── now_* ────────────────────────────────────────────────────────────────

/// Elapsed time since the Unix epoch — the single source for every `now_*`.
fn since_epoch() -> Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock is set before the Unix epoch")
}

/// Current Unix time in whole seconds.
pub fn now_secs() -> u64 {
    since_epoch().as_secs()
}

/// Current Unix time in milliseconds.
pub fn now_ms() -> i64 {
    since_epoch().as_millis() as i64
}

/// Current Unix time in nanoseconds.
pub fn now_ns() -> i64 {
    since_epoch().as_nanos() as i64
}

/// Today's UTC date as `YYYY-MM-DD`, read from the same clock as `now_*`.
pub fn current_date() -> String {
    DateTime::<Utc>::from(UNIX_EPOCH + since_epoch())
        .format("%Y-%m-%d")
        .to_string()
}

// ── parsing ──────────────────────────────────────────────────────────────

/// Parses the timestamp formats exchanges put on the wire into Unix
/// nanoseconds.
///
/// Stateless — every method is an associated function. All of them return
/// `0` when the input is empty or malformed, so callers can treat `0`
/// uniformly as "no exchange timestamp".
pub struct TimestampParser;

impl TimestampParser {
    const NS_PER_MS: i64 = 1_000_000;

    /// Unix-millisecond string (e.g. `"1750428146322"`, as sent by OKX and
    /// Polymarket) → Unix nanoseconds.
    pub fn parse_ms(ts: &str) -> i64 {
        ts.trim()
            .parse::<i64>()
            .map(|ms| ms * Self::NS_PER_MS)
            .unwrap_or(0)
    }

    /// RFC 3339 string (e.g. `"2022-08-04T15:25:05.010758Z"`, as sent by
    /// Coinbase and Kalshi) → Unix nanoseconds.
    pub fn parse_rfc3339(ts: &str) -> i64 {
        DateTime::parse_from_rfc3339(ts.trim())
            .map(|dt| Self::datetime_to_ns(dt.with_timezone(&Utc)))
            .unwrap_or(0)
    }

    /// `DateTime<Utc>` → Unix nanoseconds (`0` if outside the i64 range,
    /// i.e. beyond year 2262).
    pub fn datetime_to_ns(dt: DateTime<Utc>) -> i64 {
        dt.timestamp_nanos_opt().unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn now_units_agree() {
        let secs = now_secs() as i64;
        let ms = now_ms();
        let ns = now_ns();
        // Same source, so coarser units are the finer ones truncated
        // (allow one unit of slack for the tiny gap between reads).
        assert!((ms / 1_000 - secs).abs() <= 1);
        assert!((ns / 1_000_000 - ms).abs() <= 1);
    }

    #[test]
    fn current_date_is_iso_utc() {
        let d = current_date();
        assert_eq!(d.len(), 10);
        assert_eq!(&d[4..5], "-");
        assert_eq!(&d[7..8], "-");
    }

    #[test]
    fn parse_ms_scales_and_falls_back_to_zero() {
        assert_eq!(
            TimestampParser::parse_ms("1750428146322"),
            1_750_428_146_322_000_000
        );
        assert_eq!(TimestampParser::parse_ms(" 7 "), 7_000_000);
        assert_eq!(TimestampParser::parse_ms(""), 0);
        assert_eq!(TimestampParser::parse_ms("not-a-number"), 0);
    }

    #[test]
    fn parse_rfc3339_handles_fraction_and_offset() {
        assert_eq!(
            TimestampParser::parse_rfc3339("2022-08-04T15:25:05.010758Z"),
            1_659_626_705_010_758_000
        );
        // Same instant expressed with a zone offset.
        assert_eq!(
            TimestampParser::parse_rfc3339("2022-08-04T17:25:05.010758+02:00"),
            1_659_626_705_010_758_000
        );
        assert_eq!(TimestampParser::parse_rfc3339(""), 0);
        assert_eq!(TimestampParser::parse_rfc3339("yesterday"), 0);
    }

    #[test]
    fn datetime_roundtrip() {
        let dt = DateTime::<Utc>::from_timestamp_nanos(1_659_626_705_010_758_000);
        assert_eq!(
            TimestampParser::datetime_to_ns(dt),
            1_659_626_705_010_758_000
        );
    }
}
