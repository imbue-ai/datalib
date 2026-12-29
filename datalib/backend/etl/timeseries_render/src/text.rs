//! Number and time formatting for the rendered page.

use datalib_etl_render::blocks::{text, Inline};

pub fn iso(ms: i64) -> Option<String> {
    datalib_time::IsoOffsetTimestamp::from_unix_millis(ms).map(|t| t.to_rfc3339())
}

pub fn short(ms: i64) -> Option<String> {
    datalib_time::IsoOffsetTimestamp::from_unix_millis(ms)
        .map(|t| t.wall().strftime("%Y-%m-%d %H:%M").to_string())
}

pub fn short_ts(ms: i64) -> String {
    short(ms).unwrap_or_else(|| ms.to_string())
}

/// A stamp on the page, as every document writes one; `short_ts` is for
/// a node's text.
pub fn stamp(ms: i64) -> Inline {
    match datalib_time::IsoOffsetTimestamp::from_unix_millis(ms) {
        Some(t) => Inline::Time(t.to_rfc9557_secs()),
        None => text(ms.to_string()),
    }
}

pub fn human_gap(ms: i64) -> String {
    let s = ms as f64 / 1000.0;
    if s < 90.0 {
        format!("{s:.0}s")
    } else if s < 5400.0 {
        format!("{:.1}m", s / 60.0)
    } else if s < 129_600.0 {
        format!("{:.1}h", s / 3600.0)
    } else {
        format!("{:.1}d", s / 86_400.0)
    }
}

pub fn thousands(n: i64) -> String {
    let neg = n < 0;
    let digits = n.unsigned_abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 1);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    if neg {
        format!("-{out}")
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thousands_groups_digits() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1_000), "1,000");
        assert_eq!(thousands(149_564), "149,564");
        assert_eq!(thousands(-1_234_567), "-1,234,567");
    }

    #[test]
    fn human_gap_picks_a_readable_unit() {
        assert_eq!(human_gap(30_000), "30s");
        assert_eq!(human_gap(300_000), "5.0m");
        assert_eq!(human_gap(7_200_000), "2.0h");
        assert_eq!(human_gap(432_000_000), "5.0d");
    }

    #[test]
    fn iso_stamps_carry_an_explicit_offset() {
        // An epoch-derived timestamp renders as UTC with an explicit
        // `+00:00`. Garmin's render uses it for a page's own stamps, which
        // take an explicit offset; only a message's time is written `Z`
        // when its source names no clock (docs/user/rendered_documents.md
        // §"A time").
        let s = iso(1_781_481_609_000).unwrap();
        assert!(s.starts_with("2026-"), "{s}");
        assert!(s.ends_with("+00:00"), "{s}");
    }
}
