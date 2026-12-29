//! Google Chat orders a space's messages by when each was made, and its
//! filters take an RFC 3339 time. A time here is microseconds since
//! 1970, the finest Google writes, so it is one number that keys,
//! `coverage` spans and the history walk can share.

use datalib_time::IsoOffsetTimestamp;
use jiff::Timestamp;

/// The microseconds since 1970 an RFC 3339 time names; `None` for text
/// that is not one, or a time before 1970.
pub fn parse(rfc3339: &str) -> Option<u64> {
    let at = datalib_time::parse_strict(rfc3339).ok()?.timestamp();
    u64::try_from(at.as_nanosecond().div_euclid(1_000)).ok()
}

/// `micros` as Google's filters take it, in UTC.
pub fn rfc3339(micros: u64) -> String {
    let micros = i64::try_from(micros).unwrap_or(i64::MAX);
    let at = Timestamp::from_microsecond(micros).unwrap_or(Timestamp::MAX);
    IsoOffsetTimestamp::from_timestamp(at).to_rfc9557_micros()
}

pub fn from_millis(ms: i64) -> u64 {
    u64::try_from(ms.max(0)).unwrap_or_default() * 1000
}

/// When `record` (a message, an event) says it was made.
pub fn create_time(record: &serde_json::Value) -> Option<u64> {
    parse(record.get("createTime")?.as_str()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_comes_back_as_it_went() {
        let t = parse("2364-03-21T17:03:12.345678Z").unwrap();
        assert_eq!(rfc3339(t), "2364-03-21T17:03:12.345678Z");
        assert_eq!(
            parse("2024-03-21T10:03:12-07:00"),
            parse("2024-03-21T17:03:12Z")
        );
        assert_eq!(from_millis(1_500), 1_500_000);
    }

    #[test]
    fn what_is_not_a_time_is_none() {
        for no in ["", "stardate 41153.7", "1969-12-31T23:59:59Z"] {
            assert_eq!(parse(no), None, "{no}");
        }
    }
}
