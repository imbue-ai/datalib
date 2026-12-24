//! When an event happens, as its source wrote it, and the instant that
//! means. iCalendar has four ways to say a time (a date, UTC, a named
//! zone, floating) and Google a fifth (an offset beside a zone name);
//! they are kept apart until something needs the instant.

use datalib_time::{IsoOffsetTimestamp, NamedZone};
use jiff::civil::{Date, DateTime, Time};
use jiff::tz::Offset;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum EventTime {
    /// An all-day event's day. No zone: the 13th is the 13th everywhere.
    Date(#[serde(with = "as_text")] Date),
    /// A wall-clock time and what it is relative to.
    At {
        #[serde(with = "as_text")]
        local: DateTime,
        zone: Zone,
    },
}

/// jiff's own `serde` feature is off.
mod as_text {
    use serde::{de::Error, Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(t: &impl std::fmt::Display, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(t)
    }

    pub fn deserialize<'de, T, D: Deserializer<'de>>(d: D) -> Result<T, D::Error>
    where
        T: std::str::FromStr<Err: std::fmt::Display>,
    {
        String::deserialize(d)?.parse().map_err(D::Error::custom)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Zone {
    Utc,
    /// A `TZID`'s name, resolved by `NamedZone::get`.
    Named(String),
    /// A time that came with its offset (Google's `dateTime`), and the
    /// zone name it was written in, if the source said.
    Fixed {
        offset_seconds: i32,
        name: Option<String>,
    },
    /// No zone at all: the same wall-clock time wherever you are.
    Floating,
}

/// Why a time has no instant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unresolved {
    /// A `TZID` `NamedZone::get` does not know (Outlook's `Customized Time
    /// Zone`, a typo). The wall-clock time is still shown.
    UnknownZone(String),
    /// The offset is out of range.
    BadOffset(i32),
    /// The instant is past the years a timestamp holds (-9999 to 9999).
    OutOfRange,
}

/// A resolved instant, and whether reading it took a guess.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instant {
    pub at: IsoOffsetTimestamp,
    /// A floating time with no calendar zone to read it in, taken as UTC.
    pub floating_as_utc: bool,
}

impl EventTime {
    /// An iCalendar `DATE` or `DATE-TIME` value with its `TZID`
    /// parameter: `20260913`, `20260913T090000`, `20260913T160000Z`.
    pub fn from_ical(value: &str, tzid: Option<&str>) -> Option<Self> {
        let v = value.trim();
        if v.len() == 8 {
            return Date::strptime("%Y%m%d", v).ok().map(EventTime::Date);
        }
        let (body, utc) = match v.strip_suffix('Z').or_else(|| v.strip_suffix('z')) {
            Some(b) => (b, true),
            None => (v, false),
        };
        let local = DateTime::strptime("%Y%m%dT%H%M%S", body).ok()?;
        let zone = match (utc, tzid) {
            (true, _) => Zone::Utc,
            (false, Some(tz)) if !tz.trim().is_empty() => Zone::Named(tz.trim().to_string()),
            (false, _) => Zone::Floating,
        };
        Some(EventTime::At { local, zone })
    }

    /// Google's `{"date": "2026-09-13"}` or `{"dateTime":
    /// "2026-09-13T09:00:00-07:00", "timeZone": "America/Los_Angeles"}`.
    ///
    /// Google writes `dateTime` in the *calendar's* offset and names in
    /// `timeZone` the zone the event was made in, which can differ: a
    /// flight booked in Tokyo on a New York calendar comes back as
    /// `02:00-05:00` beside `Asia/Tokyo`. The wall clock is read in the
    /// named zone, so it and its label agree; a name the zone database
    /// does not know is dropped rather than put beside the wrong clock.
    pub fn from_google(
        date: Option<&str>,
        date_time: Option<&str>,
        zone: Option<&str>,
    ) -> Option<Self> {
        if let Some(dt) = date_time {
            let at = datalib_time::parse_strict(dt).ok()?;
            let named = zone.and_then(|z| Some((z, NamedZone::get(z)?)));
            let (there, name) = match named {
                Some((name, tz)) => (tz.at(at.timestamp()), Some(name.to_string())),
                None => (at, None),
            };
            let (local, offset_seconds) = (there.wall(), there.offset_secs());
            return Some(EventTime::At {
                local,
                zone: Zone::Fixed {
                    offset_seconds,
                    name,
                },
            });
        }
        Date::strptime("%Y-%m-%d", date?).ok().map(EventTime::Date)
    }

    pub fn is_all_day(&self) -> bool {
        matches!(self, EventTime::Date(_))
    }

    /// The instant this time means. An all-day date is its midnight UTC,
    /// so `after:2026-09-13` finds an event on the 13th whatever zone
    /// the reader is in. A floating time is read in `floating_zone`, the
    /// calendar's own, else as UTC — and says so.
    pub fn instant(&self, floating_zone: Option<&str>) -> Result<Instant, Unresolved> {
        let exact = |at| Instant {
            at,
            floating_as_utc: false,
        };
        match self {
            EventTime::Date(d) => as_utc(d.to_datetime(Time::midnight())).map(exact),
            EventTime::At { local, zone } => match zone {
                Zone::Utc => as_utc(*local).map(exact),
                Zone::Named(name) => in_named_zone(local, name).map(exact),
                Zone::Fixed { offset_seconds, .. } => {
                    let offset = fixed_offset(*offset_seconds)
                        .ok_or(Unresolved::BadOffset(*offset_seconds))?;
                    on_clock(*local, offset).map(exact)
                }
                Zone::Floating => match floating_zone.and_then(|z| in_named_zone(local, z).ok()) {
                    Some(at) => Ok(exact(at)),
                    None => Ok(Instant {
                        at: as_utc(*local)?,
                        floating_as_utc: true,
                    }),
                },
            },
        }
    }

    /// A stable spelling of this time for keys and matching: the UTC
    /// instant where it resolves (`20260312T160000Z`), the date for an
    /// all-day one, the wall-clock time otherwise. `RECURRENCE-ID`s
    /// written in different zones for the same occurrence spell the same.
    pub fn key(&self, floating_zone: Option<&str>) -> String {
        match self {
            EventTime::Date(d) => d.strftime("%Y%m%d").to_string(),
            EventTime::At { local, .. } => match self.instant(floating_zone) {
                Ok(i) => Offset::UTC
                    .to_datetime(i.at.timestamp())
                    .strftime("%Y%m%dT%H%M%SZ")
                    .to_string(),
                Err(_) => local.strftime("%Y%m%dT%H%M%S").to_string(),
            },
        }
    }

    /// `Thu 12 Mar 2026`.
    pub fn display_date(&self) -> String {
        match self {
            EventTime::Date(d) => fmt_date(*d),
            EventTime::At { local, .. } => fmt_date(local.date()),
        }
    }

    /// `Thu 12 Mar 2026, 09:00 (America/Los_Angeles)`.
    pub fn display(&self) -> String {
        match self {
            EventTime::Date(d) => fmt_date(*d),
            EventTime::At { local, zone } => format!(
                "{}, {} ({})",
                fmt_date(local.date()),
                local.strftime("%H:%M"),
                zone_label(zone)
            ),
        }
    }

    /// The zone this time is written in, where it names one.
    pub fn zone_name(&self) -> Option<&str> {
        match self {
            EventTime::At {
                zone: Zone::Named(n),
                ..
            }
            | EventTime::At {
                zone: Zone::Fixed { name: Some(n), .. },
                ..
            } => Some(n),
            _ => None,
        }
    }
}

fn in_named_zone(local: &DateTime, name: &str) -> Result<IsoOffsetTimestamp, Unresolved> {
    let tz = NamedZone::get(name).ok_or_else(|| Unresolved::UnknownZone(name.to_string()))?;
    in_zone(&tz, *local).ok_or_else(|| Unresolved::UnknownZone(name.to_string()))
}

/// The instant `local` is in `tz`. A time the clocks skip does not exist;
/// RFC 5545 §3.3.5 reads it on the offset before the gap, which moves it
/// past the gap by the gap's length. A time they pass twice is the first.
pub(crate) fn in_zone(tz: &NamedZone, local: DateTime) -> Option<IsoOffsetTimestamp> {
    tz.from_local(local).compatible().ok().map(|at| tz.at(at))
}

/// A clock `seconds` east of UTC; `None` for a day or more.
pub(crate) fn fixed_offset(seconds: i32) -> Option<Offset> {
    if seconds.unsigned_abs() >= 86_400 {
        return None;
    }
    Offset::from_seconds(seconds).ok()
}

/// `local` on the clock `offset` east of UTC.
fn on_clock(local: DateTime, offset: Offset) -> Result<IsoOffsetTimestamp, Unresolved> {
    offset
        .to_timestamp(local)
        .ok()
        .and_then(|at| IsoOffsetTimestamp::new(at, offset))
        .ok_or(Unresolved::OutOfRange)
}

fn as_utc(local: DateTime) -> Result<IsoOffsetTimestamp, Unresolved> {
    on_clock(local, Offset::UTC)
}

fn fmt_date(d: Date) -> String {
    d.strftime("%a %-d %b %Y").to_string()
}

fn zone_label(zone: &Zone) -> String {
    match zone {
        Zone::Utc => "UTC".to_string(),
        Zone::Named(n) => n.clone(),
        Zone::Fixed { name: Some(n), .. } => n.clone(),
        Zone::Fixed {
            offset_seconds,
            name: None,
        } => {
            let sign = if *offset_seconds < 0 { '−' } else { '+' };
            let m = offset_seconds.unsigned_abs() / 60;
            format!("UTC{sign}{:02}:{:02}", m / 60, m % 60)
        }
        Zone::Floating => "local time".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(v: &str, tz: Option<&str>) -> EventTime {
        EventTime::from_ical(v, tz).unwrap()
    }

    #[test]
    fn a_named_zone_resolves_across_daylight_saving() {
        let winter = at("20260105T090000", Some("America/Los_Angeles"));
        let summer = at("20260706T090000", Some("America/Los_Angeles"));
        assert_eq!(
            winter.instant(None).unwrap().at.to_rfc3339(),
            "2026-01-05T09:00:00-08:00"
        );
        assert_eq!(
            summer.instant(None).unwrap().at.to_rfc3339(),
            "2026-07-06T09:00:00-07:00"
        );
        assert_eq!(summer.key(None), "20260706T160000Z");
    }

    /// British Columbia stayed at -07:00 from 2026 on (tzdata 2026b).
    /// chrono-tz 0.10.4's older database fell back to -08:00 on 1 Nov, an
    /// hour off Google and Fastmail for every Vancouver event.
    #[test]
    fn vancouver_stays_at_minus_seven_after_november_2026() {
        let t = at("20261118T113000", Some("America/Vancouver"));
        assert_eq!(
            t.instant(None).unwrap().at.to_rfc3339(),
            "2026-11-18T11:30:00-07:00"
        );
    }

    #[test]
    fn a_time_in_the_spring_gap_moves_past_it() {
        let gap = at("20260308T023000", Some("America/Los_Angeles"));
        assert_eq!(
            gap.instant(None).unwrap().at.to_rfc3339(),
            "2026-03-08T03:30:00-07:00"
        );
    }

    /// Lord Howe Island's clocks skip half an hour, 02:00 to 02:30: a time
    /// in it moves half an hour, not the hour most zones skip.
    #[test]
    fn a_time_in_a_half_hour_gap_moves_past_it_by_half_an_hour() {
        let gap = at("20261004T021500", Some("Australia/Lord_Howe"));
        assert_eq!(
            gap.instant(None).unwrap().at.to_rfc3339(),
            "2026-10-04T02:45:00+11:00"
        );
    }

    #[test]
    fn floating_reads_in_the_calendar_zone_else_as_utc_and_says_so() {
        let t = at("20260115T200000", None);
        let la = t.instant(Some("America/Los_Angeles")).unwrap();
        assert_eq!(la.at.to_rfc3339(), "2026-01-15T20:00:00-08:00");
        assert!(!la.floating_as_utc);
        let guess = t.instant(None).unwrap();
        assert_eq!(guess.at.to_rfc3339(), "2026-01-15T20:00:00+00:00");
        assert!(guess.floating_as_utc);
    }

    #[test]
    fn an_unknown_zone_is_not_guessed() {
        let t = at("20260115T200000", Some("Customized Time Zone"));
        assert_eq!(
            t.instant(None),
            Err(Unresolved::UnknownZone("Customized Time Zone".into()))
        );
        assert_eq!(t.key(None), "20260115T200000");
        assert!(t.display().contains("Customized Time Zone"));
    }

    /// Fastmail held events with `TZID=GMT-0700` and `TZID=Pacific
    /// Standard Time`; each start was nulled as an unknown zone.
    #[test]
    fn an_outlook_or_offset_tzid_has_an_instant() {
        let outlook = at("20260706T090000", Some("Pacific Standard Time"));
        assert_eq!(
            outlook.instant(None).unwrap().at.to_rfc3339(),
            "2026-07-06T09:00:00-07:00"
        );
        let offset = at("20260105T090000", Some("GMT-0700"));
        assert_eq!(offset.key(None), "20260105T160000Z");
        assert!(offset.display().ends_with("(GMT-0700)"));
    }

    #[test]
    fn a_google_time_keeps_its_offset_and_its_zone_name() {
        let t = EventTime::from_google(
            None,
            Some("2026-09-18T19:00:00-07:00"),
            Some("America/Los_Angeles"),
        )
        .unwrap();
        assert_eq!(
            t.instant(None).unwrap().at.to_rfc3339(),
            "2026-09-18T19:00:00-07:00"
        );
        assert_eq!(t.display(), "Fri 18 Sep 2026, 19:00 (America/Los_Angeles)");
        let d = EventTime::from_google(Some("2026-07-13"), None, None).unwrap();
        assert_eq!(d, EventTime::Date(jiff::civil::date(2026, 7, 13)));
    }

    /// Measured live: Google writes `dateTime` in the calendar's offset and
    /// `timeZone` in the event's own zone. The page showed New York's wall
    /// clock labelled Tokyo — a different instant from the one stored.
    #[test]
    fn a_google_time_is_shown_in_its_own_zone_not_the_calendars() {
        let t = EventTime::from_google(None, Some("2023-12-10T02:00:00-05:00"), Some("Asia/Tokyo"))
            .unwrap();
        assert_eq!(t.display(), "Sun 10 Dec 2023, 16:00 (Asia/Tokyo)");
        assert_eq!(
            t.instant(None).unwrap().at.timestamp(),
            "2023-12-10T07:00:00Z".parse::<jiff::Timestamp>().unwrap()
        );
        let unknown = EventTime::from_google(
            None,
            Some("2023-12-10T02:00:00-05:00"),
            Some("Customized Time Zone"),
        )
        .unwrap();
        assert_eq!(unknown.display(), "Sun 10 Dec 2023, 02:00 (UTC−05:00)");
    }

    #[test]
    fn a_google_date_is_a_date() {
        let d = EventTime::from_google(Some("2026-07-13"), None, None).unwrap();
        assert_eq!(d, EventTime::Date(jiff::civil::date(2026, 7, 13)));
    }
}
