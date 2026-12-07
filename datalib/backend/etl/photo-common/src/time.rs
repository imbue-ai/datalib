//! Times as photo libraries keep them. Lightroom and Apple Photos both
//! count seconds from 2001-01-01 UTC, Apple's reference date.

use chrono::{DateTime, FixedOffset, Utc};

/// Seconds from the unix epoch to 2001-01-01.
const APPLE_EPOCH: i64 = 978_307_200;

/// An instant counted from 2001, in UTC, to the second.
pub fn apple_seconds_utc(seconds: f64) -> Option<String> {
    let unix = APPLE_EPOCH.checked_add(seconds.floor() as i64)?;
    DateTime::<Utc>::from_timestamp(unix, 0)
        .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, false))
}

/// An instant counted from 2001, on the clock `offset_seconds` east of
/// UTC, to the second; `None` for an offset no clock has.
pub fn apple_seconds_at(seconds: f64, offset_seconds: i32) -> Option<String> {
    let offset = FixedOffset::east_opt(offset_seconds)?;
    let unix = APPLE_EPOCH.checked_add(seconds.floor() as i64)?;
    DateTime::<Utc>::from_timestamp(unix, 0).map(|t| {
        t.with_timezone(&offset)
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seconds_count_from_2001() {
        assert_eq!(
            apple_seconds_utc(0.5).as_deref(),
            Some("2001-01-01T00:00:00+00:00")
        );
        assert_eq!(
            apple_seconds_at(0.0, 7200).as_deref(),
            Some("2001-01-01T02:00:00+02:00")
        );
        assert_eq!(
            apple_seconds_at(-3600.0, -18000).as_deref(),
            Some("2000-12-31T18:00:00-05:00"),
            "a photo from before 2001 counts back"
        );
        assert_eq!(apple_seconds_at(0.0, 86_400), None);
    }
}
