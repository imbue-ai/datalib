//! How a config says where a source's time window starts and ends: the
//! one grammar every `since` / `until` shares. A bound is a day
//! (`2026-09-01`), an instant (`2026-09-01T09:00:00-07:00`), or an offset
//! from the run's `now` (`-30d`, `+21d`, `-12h`, `-2w`). A day and an
//! offset are both read where the run is: in the offset `now` carries
//! (`DATALIB_DAG_NOW`, stamped in the machine's local offset). An offset
//! is resolved afresh each run, so the window slides; what a source does
//! with records that slide out of it is the source's to say
//! (docs/dev/config_model.md, "Time windows").

use jiff::civil::{Date, Time};
use jiff::tz::Offset;
use jiff::{SignedDuration, Timestamp};

use crate::IsoOffsetTimestamp;

/// The furthest an offset from now reaches, about 5,000 years: any
/// further and `now` plus it can pass the last instant a timestamp holds.
const LONGEST_DAYS: i64 = 5_000 * 365;

/// The last day a bound can name: its midnight is in range on any clock.
const LAST_DAY: Date = jiff::civil::date(9999, 12, 29);

/// The start of two windows that add up, `None` being no start at all: a
/// thing two config sections select is fetched as far back as either asks.
pub fn widest_start(
    a: Option<IsoOffsetTimestamp>,
    b: Option<IsoOffsetTimestamp>,
) -> Option<IsoOffsetTimestamp> {
    match (a, b) {
        (Some(a), Some(b)) => Some(if a.timestamp() <= b.timestamp() { a } else { b }),
        _ => None,
    }
}

/// One end of a window, as written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeBound {
    /// `YYYY-MM-DD`. As an instant it is midnight in `now`'s offset, so
    /// across a daylight-saving change it is an hour off the zone's own
    /// midnight; as a day, itself.
    Day(Date),
    /// RFC 3339: the instant and the offset it was written in. As a day,
    /// its date in that offset.
    Instant(Timestamp, Offset),
    /// `-30d`, `+21d`: this far from the run's `now`. As a day, the date
    /// it lands on in `now`'s offset.
    Relative(SignedDuration),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WindowError {
    #[error(
        "{input:?} is not a time: write a day (2026-09-01), an RFC 3339 instant \
         (2026-09-01T09:00:00-07:00), or an offset from now with its sign (-30d, +21d; \
         units h, d, w)"
    )]
    Unreadable { input: String },
    #[error("`until` ({until}) is before `since` ({since})")]
    Reversed { since: String, until: String },
}

impl TimeBound {
    pub fn parse(s: &str) -> Result<Self, WindowError> {
        let unreadable = || WindowError::Unreadable {
            input: s.to_string(),
        };
        if let Some(rest) = s.strip_prefix('-').or_else(|| s.strip_prefix('+')) {
            let sign = if s.starts_with('-') { -1 } else { 1 };
            let unit = rest.chars().last().ok_or_else(unreadable)?;
            let digits = &rest[..rest.len() - unit.len_utf8()];
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return Err(unreadable());
            }
            let n: i64 = digits.parse().map_err(|_| unreadable())?;
            let hours = match unit {
                'h' => Some(1),
                'd' => Some(24),
                'w' => Some(24 * 7),
                _ => None,
            };
            let span = hours
                .and_then(|h| n.checked_mul(h))
                .and_then(SignedDuration::try_from_hours)
                .filter(|span| *span <= SignedDuration::from_hours(24 * LONGEST_DAYS))
                .ok_or_else(unreadable)?;
            return Ok(Self::Relative(span * sign));
        }
        if let Ok(t) = crate::parse_strict(s) {
            return Ok(Self::Instant(t.timestamp(), t.offset()));
        }
        crate::parse_day(s)
            .filter(|d| *d <= LAST_DAY)
            .map(Self::Day)
            .ok_or_else(unreadable)
    }

    /// `s` as an RFC 3339 instant on this run: an instant as written, a
    /// day or an offset resolved against `now`.
    pub fn absolute(s: &str, now: &IsoOffsetTimestamp) -> Result<String, WindowError> {
        Ok(match Self::parse(s)? {
            Self::Instant(..) => s.to_string(),
            b => b.instant(now).to_rfc3339(),
        })
    }

    pub fn instant(&self, now: &IsoOffsetTimestamp) -> IsoOffsetTimestamp {
        let within = "parse keeps a bound within a few thousand years of now";
        match *self {
            Self::Day(d) => {
                let offset = now.offset();
                let at = offset.to_timestamp(d.to_datetime(Time::midnight()));
                IsoOffsetTimestamp::new(at.expect(within), offset).expect(within)
            }
            Self::Instant(at, offset) => IsoOffsetTimestamp::new(at, offset).expect(within),
            Self::Relative(span) => now.checked_add(span).expect(within),
        }
    }

    pub fn day(&self, now: &IsoOffsetTimestamp) -> Date {
        match *self {
            Self::Day(d) => d,
            Self::Instant(at, offset) => offset.to_datetime(at).date(),
            Self::Relative(_) => self.instant(now).wall().date(),
        }
    }

    /// Whether `self` comes after `other` whatever the run's clock and
    /// offset; `false` when only a run could tell (an offset against a
    /// date, or a day against an instant).
    fn surely_after(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Relative(a), Self::Relative(b)) => a > b,
            (Self::Day(a), Self::Day(b)) => a > b,
            (Self::Instant(a, _), Self::Instant(b, _)) => a > b,
            _ => false,
        }
    }
}

/// A source's `since` and `until`, either one open.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TimeWindow {
    pub since: Option<TimeBound>,
    pub until: Option<TimeBound>,
}

impl TimeWindow {
    /// Both ends read, and `until` not before `since` wherever that can
    /// be told without a clock; [`Self::days`] and [`Self::instants`]
    /// tell the rest each run.
    pub fn parse(since: Option<&str>, until: Option<&str>) -> Result<Self, WindowError> {
        let w = Self {
            since: since.map(TimeBound::parse).transpose()?,
            until: until.map(TimeBound::parse).transpose()?,
        };
        if let (Some(s), Some(u)) = (&w.since, &w.until) {
            if s.surely_after(u) {
                return Err(reversed(since, until));
            }
        }
        Ok(w)
    }

    /// [`Self::parse`] for a config's `validate`, its message naming the
    /// key as `<table>.since`.
    pub fn check(table: &str, since: Option<&str>, until: Option<&str>) -> Result<Self, String> {
        for (key, v) in [("since", since), ("until", until)] {
            if let Some(v) = v {
                TimeBound::parse(v).map_err(|e| format!("`{table}.{key}`: {e}"))?;
            }
        }
        Self::parse(since, until).map_err(|e| format!("`{table}`: {e}"))
    }

    pub fn is_open(&self) -> bool {
        self.since.is_none() && self.until.is_none()
    }

    /// Both ends as instants on this run.
    pub fn instants(
        &self,
        now: &IsoOffsetTimestamp,
    ) -> Result<(Option<IsoOffsetTimestamp>, Option<IsoOffsetTimestamp>), WindowError> {
        let since = self.since.map(|b| b.instant(now));
        let until = self.until.map(|b| b.instant(now));
        if let (Some(s), Some(u)) = (&since, &until) {
            if s.timestamp() > u.timestamp() {
                return Err(reversed(Some(&s.to_rfc3339()), Some(&u.to_rfc3339())));
            }
        }
        Ok((since, until))
    }

    /// Both ends as days on this run, `until` included.
    pub fn days(
        &self,
        now: &IsoOffsetTimestamp,
    ) -> Result<(Option<Date>, Option<Date>), WindowError> {
        let since = self.since.map(|b| b.day(now));
        let until = self.until.map(|b| b.day(now));
        if let (Some(s), Some(u)) = (since, until) {
            if s > u {
                return Err(reversed(Some(&s.to_string()), Some(&u.to_string())));
            }
        }
        Ok((since, until))
    }
}

fn reversed(since: Option<&str>, until: Option<&str>) -> WindowError {
    WindowError::Reversed {
        since: since.unwrap_or_default().to_string(),
        until: until.unwrap_or_default().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rule behind every source's `fetch` sections: windows add up, and
    /// no start at all reaches furthest.
    #[test]
    fn the_widest_start_of_two_is_the_earlier_or_none() {
        let t = |s: &str| Some(s.parse::<IsoOffsetTimestamp>().unwrap());
        let (aug, sep) = (
            t("2026-08-01T00:00:00+00:00"),
            t("2026-09-01T00:00:00+00:00"),
        );
        assert_eq!(widest_start(aug.clone(), sep.clone()), aug);
        assert_eq!(widest_start(sep.clone(), aug.clone()), aug);
        assert_eq!(widest_start(None, sep.clone()), None);
        assert_eq!(widest_start(sep, None), None);
    }

    /// An instant is compared as an instant, not as the text its offset gives.
    #[test]
    fn the_widest_start_compares_instants_across_offsets() {
        let t = |s: &str| Some(s.parse::<IsoOffsetTimestamp>().unwrap());
        let earlier = t("2026-09-01T02:00:00+05:00");
        let later = t("2026-09-01T00:00:00+00:00");
        assert_eq!(widest_start(later, earlier.clone()), earlier);
    }

    fn now() -> IsoOffsetTimestamp {
        crate::parse_strict("2026-10-26T15:30:00-07:00").unwrap()
    }

    fn day(s: &str) -> Date {
        crate::parse_day(s).unwrap()
    }

    /// A day is the run's own midnight: `since = "2026-09-01"` means
    /// the start of that day where the person running the sync is.
    #[test]
    fn a_day_is_midnight_where_the_run_is_and_itself() {
        let b = TimeBound::parse("2026-09-01").unwrap();
        assert_eq!(b.instant(&now()).to_rfc3339(), "2026-09-01T00:00:00-07:00");
        let in_berlin = crate::parse_strict("2026-10-26T23:30:00+01:00").unwrap();
        assert_eq!(
            b.instant(&in_berlin).to_rfc3339(),
            "2026-09-01T00:00:00+01:00"
        );
        assert_eq!(b.day(&now()), day("2026-09-01"));
    }

    #[test]
    fn an_instant_keeps_its_offset_and_its_own_date() {
        let b = TimeBound::parse("2026-09-01T23:30:00-07:00").unwrap();
        assert_eq!(b.instant(&now()).to_rfc3339(), "2026-09-01T23:30:00-07:00");
        assert_eq!(
            b.day(&now()),
            day("2026-09-01"),
            "the date where it was written"
        );
    }

    #[test]
    fn an_offset_counts_from_now_in_each_unit() {
        let at = |s: &str| TimeBound::parse(s).unwrap().instant(&now()).to_rfc3339();
        assert_eq!(at("-30d"), "2026-09-26T15:30:00-07:00");
        assert_eq!(at("+21d"), "2026-11-16T15:30:00-07:00");
        assert_eq!(at("-12h"), "2026-10-26T03:30:00-07:00");
        assert_eq!(at("-2w"), "2026-10-12T15:30:00-07:00");
        assert_eq!(at("+0d"), now().to_rfc3339());
    }

    /// 15:30 at -07:00 is already the 27th in UTC; the day an offset
    /// lands on is read in the run's own offset, as `today` is.
    #[test]
    fn an_offsets_day_is_read_in_nows_offset() {
        let b = TimeBound::parse("-1d").unwrap();
        let late = crate::parse_strict("2026-10-26T20:00:00-07:00").unwrap();
        assert_eq!(b.day(&late), day("2026-10-25"));
    }

    #[test]
    fn what_is_not_a_bound_is_refused() {
        for bad in [
            "",
            "30d",
            "-30",
            "-d",
            "-30m",
            "-30D",
            "- 30d",
            "-3.5d",
            "2026/09/01",
            "yesterday",
            "-99999999999999w",
            "2026-09-01T09:00:00",
        ] {
            assert!(
                matches!(TimeBound::parse(bad), Err(WindowError::Unreadable { .. })),
                "{bad:?}"
            );
        }
    }

    /// Every value that loaded before the grammar still loads: an
    /// instant to the same instant, a day to that day's midnight where
    /// the run is (it was midnight UTC), and Slack's "before 1970 is
    /// everything" stays before 1970.
    #[test]
    fn values_written_before_the_grammar_still_load() {
        for (s, at) in [
            ("2024-01-01", "2024-01-01T00:00:00-07:00"),
            ("1900-01-01", "1900-01-01T00:00:00-07:00"),
            ("2024-03-20T18:28:51Z", "2024-03-20T18:28:51+00:00"),
            ("2024-03-20T18:28:51+02:00", "2024-03-20T18:28:51+02:00"),
        ] {
            assert_eq!(
                TimeBound::parse(s).unwrap().instant(&now()).to_rfc3339(),
                at
            );
        }
    }

    #[test]
    fn a_window_refuses_until_before_since_when_no_clock_is_needed() {
        let parse = |s, u| TimeWindow::parse(Some(s), Some(u));
        assert!(parse("2026-09-02", "2026-09-01").is_err());
        assert!(parse("-1d", "-2d").is_err());
        assert!(parse("2026-09-01T12:00:00Z", "2026-09-01T11:00:00Z").is_err());
        assert!(
            parse("2026-09-01T12:00:00Z", "2026-09-01").is_ok(),
            "where midnight falls depends on the run's offset"
        );
        assert!(
            parse("2026-09-01", "2026-09-01").is_ok(),
            "one day, both ends included"
        );
        assert!(parse("-2d", "+21d").is_ok());
        assert!(parse("2099-01-01", "-1d").is_ok(), "only a run can tell");
    }

    #[test]
    fn a_run_refuses_a_window_that_resolves_reversed() {
        let w = TimeWindow::parse(Some("2099-01-01"), Some("-1d")).unwrap();
        assert!(matches!(w.days(&now()), Err(WindowError::Reversed { .. })));
        assert!(matches!(
            w.instants(&now()),
            Err(WindowError::Reversed { .. })
        ));
    }

    #[test]
    fn a_window_resolves_both_ends_against_one_now() {
        let w = TimeWindow::parse(Some("-2d"), Some("+21d")).unwrap();
        assert_eq!(
            w.days(&now()).unwrap(),
            (Some(day("2026-10-24")), Some(day("2026-11-16")))
        );
        assert!(TimeWindow::parse(None, None).unwrap().is_open());
    }

    #[test]
    fn absolute_keeps_an_instant_and_resolves_a_day_or_an_offset() {
        let abs = |s| TimeBound::absolute(s, &now()).unwrap();
        assert_eq!(abs("2024-01-01"), "2024-01-01T00:00:00-07:00");
        assert_eq!(abs("2024-03-20T18:28:51Z"), "2024-03-20T18:28:51Z");
        assert_eq!(abs("-30d"), "2026-09-26T15:30:00-07:00");
        assert!(TimeBound::absolute("soon", &now()).is_err());
    }

    #[test]
    fn a_configs_check_names_the_key() {
        let err = TimeWindow::check("api", Some("-30"), None).unwrap_err();
        assert!(
            err.starts_with("`api.since`: \"-30\" is not a time"),
            "{err}"
        );
        let err = TimeWindow::check("google", Some("-1d"), Some("-2d")).unwrap_err();
        assert_eq!(err, "`google`: `until` (-2d) is before `since` (-1d)");
    }

    /// A bound past the last instant a timestamp holds is refused when
    /// the config is read, rather than failing the run that resolves it.
    #[test]
    fn a_bound_past_year_9999_is_unreadable() {
        for s in [
            "9999-12-30",
            "9999-12-31",
            "9999-12-31T00:00:00Z",
            "-2000000d",
            "+300000w",
        ] {
            assert!(TimeBound::parse(s).is_err(), "{s}");
        }
        let now = now();
        for s in ["9999-12-29", "-1800000d", "+260000w"] {
            TimeBound::parse(s).unwrap().instant(&now);
        }
    }
}
