//! Time zones by name. Every named zone in the workspace is read here,
//! from the tz database bundled into the binary (`jiff-tzdb`), never from
//! the host's: a mac, a Linux container with no `/usr/share/zoneinfo` and
//! Windows then give the same answer, and that answer is as current as the
//! `jiff-tzdb` in `Cargo.lock`. Besides IANA's names, two kinds turn up that
//! each mean one thing wherever they appear: Windows' names (`Pacific
//! Standard Time`) and a bare offset (`GMT-0700`).

mod windows;

use crate::IsoOffsetTimestamp;
use jiff::civil::DateTime;
use jiff::tz::{AmbiguousTimestamp, Offset, TimeZoneDatabase};
use jiff::Timestamp;
use std::sync::LazyLock;

static BUNDLED: LazyLock<TimeZoneDatabase> = LazyLock::new(TimeZoneDatabase::bundled);

/// A named zone: `America/Vancouver`, `UTC`, `Pacific Standard Time`,
/// `GMT-0700`.
#[derive(Clone, Debug)]
pub struct NamedZone(jiff::tz::TimeZone);

impl NamedZone {
    /// An IANA name, else a Windows name (CLDR's mapping), else `GMT` or
    /// `UTC` and an offset, which is that offset all year. `None` for
    /// anything else (Outlook's `Customized Time Zone`, a typo), which is
    /// never guessed. Case is ignored.
    pub fn get(name: &str) -> Option<Self> {
        let name = name.trim();
        Self::iana(name)
            .or_else(|| windows(name))
            .or_else(|| offset(name))
    }

    fn iana(name: &str) -> Option<Self> {
        BUNDLED.get(name).ok().map(Self)
    }

    /// A clock that is `offset_seconds` east of UTC all year, with no
    /// daylight saving; `None` past ±25:59:59.
    pub fn fixed(offset_seconds: i32) -> Option<Self> {
        let offset = Offset::from_seconds(offset_seconds).ok()?;
        Some(Self(jiff::tz::TimeZone::fixed(offset)))
    }

    /// This machine's zone, as its clock is set: the `TZ` variable, else
    /// the system's setting.
    pub fn system() -> Self {
        Self(jiff::tz::TimeZone::system())
    }

    /// The zone itself, for jiff's arithmetic on its wall clock.
    pub fn time_zone(&self) -> jiff::tz::TimeZone {
        self.0.clone()
    }

    /// The offset from UTC here at `instant`.
    pub fn offset_at(&self, instant: Timestamp) -> Offset {
        self.0.to_offset(instant)
    }

    /// The wall clock here at `instant`.
    pub fn at(&self, instant: Timestamp) -> IsoOffsetTimestamp {
        on_clock(instant, self.offset_at(instant))
    }

    /// What a wall-clock time here means: one instant, two in the hour
    /// the clocks go back, none in the hour they skip.
    pub fn from_local(&self, local: DateTime) -> AmbiguousTimestamp {
        self.0.to_ambiguous_timestamp(local)
    }
}

fn on_clock(at: Timestamp, offset: Offset) -> IsoOffsetTimestamp {
    IsoOffsetTimestamp::new(at, offset).expect("a zone's offset is within a day")
}

fn windows(name: &str) -> Option<NamedZone> {
    let (_, iana) = windows::WINDOWS
        .iter()
        .find(|(w, _)| w.eq_ignore_ascii_case(name))?;
    NamedZone::iana(iana)
}

/// `GMT-0700`, `UTC+05:30`, `GMT+8`: east of UTC, as ISO 8601 signs it
/// (not POSIX's or `Etc/GMT+7`'s reversed sign).
fn offset(name: &str) -> Option<NamedZone> {
    let prefix = name.get(..3)?;
    if !(prefix.eq_ignore_ascii_case("GMT") || prefix.eq_ignore_ascii_case("UTC")) {
        return None;
    }
    let rest = &name[3..];
    let (sign, digits) = match rest.as_bytes().first()? {
        b'+' => (1, &rest[1..]),
        b'-' => (-1, &rest[1..]),
        _ => return None,
    };
    let digits = digits.replacen(':', "", 1);
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (h, m) = match digits.len() {
        1 | 2 => (digits.as_str(), "0"),
        4 => digits.split_at(2),
        _ => return None,
    };
    let (h, m): (i32, i32) = (h.parse().ok()?, m.parse().ok()?);
    if h > 14 || m >= 60 {
        return None;
    }
    NamedZone::fixed(sign * (h * 3600 + m * 60))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local(s: &str) -> DateTime {
        DateTime::strptime("%Y-%m-%dT%H:%M", s).unwrap()
    }

    /// British Columbia stayed at -07:00 from 2026 on (tzdata 2026b); a
    /// database from before it falls back to -08:00 on 1 Nov 2026.
    /// British Columbia stayed at -07:00 from 2026 on (tzdata 2026b); a
    /// database from before it falls back to -08:00 on 1 Nov 2026.
    #[test]
    fn vancouver_keeps_minus_seven_after_november_2026() {
        let van = NamedZone::get("America/Vancouver").unwrap();
        assert_eq!(wall(&van, "2026-11-18T11:30"), "2026-11-18T11:30:00-07:00");
        let noon_utc = "2026-12-01T19:00:00Z".parse().unwrap();
        assert_eq!(van.at(noon_utc).to_rfc3339(), "2026-12-01T12:00:00-07:00");
    }

    #[test]
    fn daylight_rules_run_past_the_listed_transitions() {
        let la = NamedZone::get("America/Los_Angeles").unwrap();
        assert_eq!(wall(&la, "2061-07-04T09:00"), "2061-07-04T09:00:00-07:00");
    }

    #[test]
    fn a_fixed_zone_has_no_daylight_saving() {
        let z = NamedZone::fixed(-7 * 3600).unwrap();
        assert_eq!(wall(&z, "2026-01-05T09:00"), "2026-01-05T09:00:00-07:00");
        assert_eq!(wall(&z, "2026-07-06T09:00"), "2026-07-06T09:00:00-07:00");
        assert!(NamedZone::fixed(30 * 3600).is_none());
    }

    #[test]
    fn an_iana_name_is_found_whatever_its_case() {
        assert!(NamedZone::get("UTC").is_some());
        let la = NamedZone::get("america/los_angeles").unwrap();
        assert_eq!(wall(&la, "2026-01-05T09:00"), "2026-01-05T09:00:00-08:00");
    }

    fn wall(zone: &NamedZone, local_time: &str) -> String {
        let at = zone.from_local(local(local_time)).unambiguous().unwrap();
        zone.at(at).to_rfc3339()
    }

    fn at(name: &str, local_time: &str) -> String {
        let zone = NamedZone::get(name).unwrap_or_else(|| panic!("{name} did not resolve"));
        wall(&zone, local_time)
    }

    #[test]
    fn every_windows_name_reaches_a_zone_the_database_holds() {
        let missing: Vec<_> = windows::WINDOWS
            .iter()
            .filter(|(_, iana)| NamedZone::iana(iana).is_none())
            .collect();
        assert!(missing.is_empty(), "{missing:?}");
    }

    /// Outlook writes `TZID=Pacific Standard Time` with the US rules in
    /// its `VTIMEZONE`; calendar events in it had no start.
    #[test]
    fn a_windows_name_keeps_its_daylight_saving() {
        assert_eq!(
            at("Pacific Standard Time", "2026-01-05T09:00"),
            "2026-01-05T09:00:00-08:00"
        );
        assert_eq!(
            at("Pacific Standard Time", "2026-07-06T09:00"),
            "2026-07-06T09:00:00-07:00"
        );
        assert_eq!(
            at("india standard time", "2026-07-06T09:00"),
            "2026-07-06T09:00:00+05:30"
        );
    }

    /// `TZID=GMT-0700` comes with a `VTIMEZONE` that is -07:00 all year;
    /// calendar events in it had no start.
    #[test]
    fn a_gmt_offset_is_that_offset_all_year() {
        assert_eq!(
            at("GMT-0700", "2026-01-05T09:00"),
            "2026-01-05T09:00:00-07:00"
        );
        assert_eq!(
            at("GMT-0700", "2026-07-06T09:00"),
            "2026-07-06T09:00:00-07:00"
        );
        assert_eq!(
            at("UTC+05:30", "2026-07-06T09:00"),
            "2026-07-06T09:00:00+05:30"
        );
        assert_eq!(at("GMT+8", "2026-07-06T09:00"), "2026-07-06T09:00:00+08:00");
    }

    #[test]
    fn anything_else_is_unknown() {
        for name in [
            "Customized Time Zone",
            "GMT-0760",
            "GMT+1500",
            "GMT 0700",
            "GMT-07000",
            "GMT-07:0",
        ] {
            assert!(NamedZone::get(name).is_none(), "{name}");
        }
    }
}
