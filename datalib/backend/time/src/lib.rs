//! Timestamp utilities for the datalib workspace.
//!
//! Every `now()` and every inbound-timestamp parse funnels through here, so
//! two rules land in one place each instead of being re-litigated at every
//! callsite.
//!
//! **A generated timestamp carries the generating system's local offset,
//! not UTC.** An offset is strictly more information than the same instant
//! in UTC: you can recover UTC from `-07:00`, but not `-07:00` from `Z`.
//! In memory and on the wire it is one string with the offset inside it.
//! **A table keeps the two apart**: the stamp column holds UTC (`…+00:00`,
//! microseconds), and a `tz_offset` column beside it holds the offset the
//! stamp was made in, so that text order is instant order and `ORDER BY`
//! a stamp is right without parsing. [`IsoOffsetTimestamp::to_utc_and_offset`]
//! and [`split_stamp`] are the two ways to get from one form to the other.
//!
//! **`Z` means the clock is unknown, `+00:00` that it was UTC** (RFC 9557
//! §2, updating RFC 3339). An [`IsoOffsetTimestamp`] carries the clock
//! it was written on, none for `Z`, `-00:00` or a Unix stamp
//! ([`IsoOffsetTimestamp::known_offset_secs`]). A stamp we mint knows its
//! clock and is written with an explicit offset; a record stamp from Unix
//! millis is written `Z`, and [`written_offset_secs`] reads a source's `Z`
//! as no clock. The instant is a jiff `Timestamp`, and the RFC 3339 it
//! reads and writes is chrono's, byte for byte (`rfc3339.rs`); chrono
//! stays at the edges, in [`IsoOffsetTimestamp::inner`] and the strftime
//! parsers.
//!
//! **A timestamp we cannot parse becomes a null, never a stand-in.** Every
//! parse helper returns a `Result`, and callers are expected to let the
//! failure become a `None`. An `unwrap_or(0)` on the way out of one of these
//! puts a real-looking `1970-01-01T00:00:00+00:00` into the grid, where it
//! sorts into a real position and answers `before:` / `after:` queries it
//! should not.

use chrono::{DateTime, Datelike, FixedOffset, Local, NaiveDate, TimeZone, Utc};
use jiff::{tz::Offset, SignedDuration, Timestamp};
use rfc3339::{Clock, Precision};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::str::FromStr;

mod rfc3339;
mod run_clock;
mod spoken;
mod window;
mod zone;
pub use run_clock::{closed_now, RunClock};
pub use window::{widest_start, TimeBound, TimeWindow, WindowError};
pub use zone::NamedZone;

/// An instant and the clock it was written on: an explicit offset, or
/// none known (a stamp in `Z`, a Unix stamp). Every spelling it writes
/// carries an offset, `+00:00` where no clock is known. Instants run
/// from year -9999 to 9999-12-30T22:00Z, jiff's range.
#[derive(Clone)]
pub struct IsoOffsetTimestamp {
    at: Timestamp,
    clock: Clock,
}

/// A chrono instant past [`IsoOffsetTimestamp`]'s range.
#[derive(Debug, thiserror::Error)]
#[error("{0} is outside the instants a timestamp holds (years -9999 to 9999)")]
pub struct OutOfRange(String);

impl IsoOffsetTimestamp {
    fn known(at: Timestamp, offset: Offset) -> Self {
        Self {
            at,
            clock: Clock::Known(offset),
        }
    }

    /// Wall-clock now in the **local** timezone. The canonical "now"
    /// for stamping `fetched_at_utc`, `created_at`, run-start markers, and
    /// the like. See module docs for why local-offset beats UTC.
    pub fn now_local() -> Self {
        Self::try_from(Local::now().fixed_offset()).expect("the clock reads a year before 10000")
    }

    /// A Unix epoch-millisecond value (typical of chat upstreams: Signal,
    /// Beeper, Slack `ts`), which names no clock. `None` past the range.
    pub fn from_unix_millis(ms: i64) -> Option<Self> {
        Some(Self {
            at: Timestamp::from_millisecond(ms).ok()?,
            clock: Clock::Unknown,
        })
    }

    /// The instant `ms` on the clock the source wrote it in, `offset_secs`
    /// east of UTC; no known clock when the source named no offset (a Unix
    /// stamp). `None` for an instant past the range or an offset of a day
    /// or more.
    pub fn from_unix_millis_at(ms: i64, offset_secs: Option<i32>) -> Option<Self> {
        let unknown = Self::from_unix_millis(ms)?;
        match offset_secs {
            None => Some(unknown),
            Some(secs) => Some(Self::known(unknown.at, rfc3339::offset_from_secs(secs)?)),
        }
    }

    /// The offset this stamp is shown in, in seconds east of UTC; 0 where
    /// no clock is known.
    pub fn offset_secs(&self) -> i32 {
        self.clock.offset().seconds()
    }

    /// The offset of the clock this stamp was written on, in seconds east
    /// of UTC; `None` where it names no clock.
    pub fn known_offset_secs(&self) -> Option<i32> {
        match self.clock {
            Clock::Known(o) => Some(o.seconds()),
            Clock::Unknown => None,
        }
    }

    /// Bump this timestamp forward by `n` microseconds. The canonical
    /// recipe for synthesizing sub-item stamps when upstream gave the
    /// parent a time but didn't give one to each child (claude /
    /// chatgpt blocks within a message, etc.). Keeps within-parent
    /// ordering stable. `n` can be negative.
    pub fn bump_micros(&self, n: i64) -> Self {
        Self {
            at: self
                .at
                .checked_add(SignedDuration::from_micros(n))
                .expect("a bump of a few microseconds stays in range"),
            clock: self.clock,
        }
    }

    fn write(&self, precision: Precision) -> String {
        rfc3339::write(
            self.at,
            self.clock.offset(),
            precision,
            rfc3339::Utc::Numeric,
        )
    }

    /// Render as RFC 3339 with auto-selected sub-second precision and
    /// an explicit offset (never bare `Z`, which says the clock is unknown).
    pub fn to_rfc3339(&self) -> String {
        self.write(Precision::Auto)
    }

    pub fn to_rfc3339_secs(&self) -> String {
        self.write(Precision::Secs)
    }

    pub fn to_rfc3339_micros(&self) -> String {
        self.write(Precision::Micros)
    }

    pub fn to_rfc3339_millis(&self) -> String {
        self.write(Precision::Millis)
    }

    /// RFC 9557's spelling to the second: `Z` where no clock is known,
    /// the offset otherwise. What a rendered page's `<time>` carries.
    pub fn to_rfc9557_secs(&self) -> String {
        self.to_rfc9557(Precision::Secs)
    }

    /// RFC 9557's spelling: `Z` where no clock is known, the offset
    /// otherwise.
    fn to_rfc9557(&self, precision: Precision) -> String {
        match self.clock {
            Clock::Known(_) => self.write(precision),
            Clock::Unknown => rfc3339::write(self.at, Offset::UTC, precision, rfc3339::Utc::Zulu),
        }
    }

    pub fn to_unix_millis(&self) -> i64 {
        unix_millis(self.at)
    }

    /// The same instant as a UTC stamp (`…+00:00`, microseconds) plus
    /// the offset it was written in (`+02:00`), for a store that keeps
    /// the two in separate columns so that text order is instant order.
    pub fn to_utc_and_offset(&self) -> (String, String) {
        let utc = rfc3339::write(
            self.at,
            Offset::UTC,
            Precision::Micros,
            rfc3339::Utc::Numeric,
        );
        (utc, rfc3339::offset_text(self.clock.offset()))
    }

    pub fn inner(&self) -> DateTime<FixedOffset> {
        let offset = FixedOffset::east_opt(self.offset_secs()).expect("an offset within a day");
        let nanos = self.at.as_nanosecond();
        let (secs, subsec) = (
            nanos.div_euclid(1_000_000_000),
            nanos.rem_euclid(1_000_000_000),
        );
        DateTime::from_timestamp(secs as i64, subsec as u32)
            .expect("chrono's range holds jiff's")
            .with_timezone(&offset)
    }
}

/// Floored toward the past, as chrono's `timestamp_millis` is: a
/// pre-1970 instant's part-millisecond counts back, not toward zero.
fn unix_millis(at: Timestamp) -> i64 {
    at.as_nanosecond().div_euclid(1_000_000) as i64
}

/// Two stamps are equal when they name the same instant, whatever clock
/// each was written on.
impl PartialEq for IsoOffsetTimestamp {
    fn eq(&self, other: &Self) -> bool {
        self.at == other.at
    }
}

impl Eq for IsoOffsetTimestamp {}

impl Hash for IsoOffsetTimestamp {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.at.hash(state);
    }
}

impl fmt::Debug for IsoOffsetTimestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("IsoOffsetTimestamp")
            .field(&self.inner())
            .finish()
    }
}

impl fmt::Display for IsoOffsetTimestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_rfc3339())
    }
}

impl TryFrom<DateTime<FixedOffset>> for IsoOffsetTimestamp {
    type Error = OutOfRange;
    fn try_from(dt: DateTime<FixedOffset>) -> Result<Self, OutOfRange> {
        let out_of_range = || OutOfRange(dt.to_rfc3339());
        let at = Timestamp::new(dt.timestamp(), dt.timestamp_subsec_nanos() as i32)
            .map_err(|_| out_of_range())?;
        let offset =
            rfc3339::offset_from_secs(dt.offset().local_minus_utc()).ok_or_else(out_of_range)?;
        Ok(Self::known(at, offset))
    }
}

impl TryFrom<DateTime<Utc>> for IsoOffsetTimestamp {
    type Error = OutOfRange;
    fn try_from(dt: DateTime<Utc>) -> Result<Self, OutOfRange> {
        Self::try_from(dt.fixed_offset())
    }
}

impl Serialize for IsoOffsetTimestamp {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_rfc3339())
    }
}

impl<'de> Deserialize<'de> for IsoOffsetTimestamp {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        parse_strict(&s).map_err(serde::de::Error::custom)
    }
}

impl FromStr for IsoOffsetTimestamp {
    type Err = TimestampParseError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        parse_strict(s)
    }
}

/// Error returned by the parse helpers.
#[derive(Debug, thiserror::Error)]
pub enum TimestampParseError {
    #[error("timestamp {input:?} has no offset; explicit offset required")]
    MissingOffset { input: String },
    #[error("invalid RFC 3339 / ISO 8601 timestamp {input:?}: {reason}")]
    Invalid { input: String, reason: String },
}

fn invalid(input: &str, reason: impl fmt::Display) -> TimestampParseError {
    TimestampParseError::Invalid {
        input: input.to_string(),
        reason: reason.to_string(),
    }
}

fn known_chrono(
    input: &str,
    dt: DateTime<FixedOffset>,
) -> Result<IsoOffsetTimestamp, TimestampParseError> {
    IsoOffsetTimestamp::try_from(dt).map_err(|_| invalid(input, rfc3339::OUT_OF_RANGE))
}

pub fn parse_strict(s: &str) -> Result<IsoOffsetTimestamp, TimestampParseError> {
    rfc3339::parse(s)
        .map(|(at, clock)| IsoOffsetTimestamp { at, clock })
        .map_err(|reason| invalid(s, reason))
}

/// Parse a timestamp that **might** have an explicit offset; if not, assume
/// UTC.
///
/// The **only** place in the repo where assuming UTC is allowed, and only for
/// upstream feeds we have audited and confirmed naive-means-UTC. Any other
/// fallback — local time, midnight, run start — is wrong.
pub fn parse_with_assumed_utc(s: &str) -> Result<IsoOffsetTimestamp, TimestampParseError> {
    if let Ok(t) = parse_strict(s) {
        return Ok(t);
    }
    let naive = chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f")
        .or_else(|_| chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S"))
        .map_err(|e| invalid(s, e))?;
    known_chrono(s, Utc.from_utc_datetime(&naive).fixed_offset())
}

/// Parse a string with an arbitrary `chrono` strftime format. The
/// format **must** include `%z` / `%:z` / `%#z` so the result carries
/// an explicit offset — that's the contract we enforce on every
/// parsed timestamp in the workspace.
pub fn parse_custom_strftime(
    s: &str,
    fmt: &str,
) -> Result<IsoOffsetTimestamp, TimestampParseError> {
    debug_assert!(
        fmt.contains("%z") || fmt.contains("%:z") || fmt.contains("%#z"),
        "parse_custom_strftime format {fmt:?} lacks an offset spec — every parse path \
         must keep an explicit offset (use parse_with_assumed_utc for naive inputs)",
    );
    let dt = DateTime::parse_from_str(s, fmt).map_err(|e| invalid(s, e))?;
    known_chrono(s, dt)
}

/// Parse a timestamp in an arbitrary `chrono` strftime format that carries
/// **no offset**, assuming UTC.
///
/// Inherits [`parse_with_assumed_utc`]'s restriction: only for a feed we have
/// audited. It exists because some exports state their zone as a literal word
/// rather than a numeric offset (Google Chat's `"… AM UTC"`, LinkedIn's
/// `"2026-06-16 22:11:33 UTC"`), which chrono cannot turn into a
/// `FixedOffset`. The format must not contain an offset spec — if the input
/// can carry a real offset, use [`parse_custom_strftime`].
pub fn parse_custom_strftime_assumed_utc(
    s: &str,
    fmt: &str,
) -> Result<IsoOffsetTimestamp, TimestampParseError> {
    debug_assert!(
        !(fmt.contains("%z") || fmt.contains("%:z") || fmt.contains("%#z")),
        "parse_custom_strftime_assumed_utc format {fmt:?} has an offset spec — an input that \
         carries a real offset must be parsed with parse_custom_strftime, not assumed UTC",
    );
    let naive = chrono::NaiveDateTime::parse_from_str(s, fmt).map_err(|e| invalid(s, e))?;
    known_chrono(s, Utc.from_utc_datetime(&naive).fixed_offset())
}

/// Parse a bare `YYYY-MM-DD` date as **midnight UTC** of that day.
///
/// The one helper whose purpose is to fabricate the missing time-of-day and
/// offset, for human-typed CLI input (`--since 2026-01-15`) where rejecting
/// friendly input is the only alternative. Never for upstream values.
pub fn parse_yyyy_mm_dd_assumed_utc(s: &str) -> Result<IsoOffsetTimestamp, TimestampParseError> {
    let naive = NaiveDate::parse_from_str(s, "%Y-%m-%d").map_err(|e| invalid(s, e))?;
    let ndt = naive
        .and_hms_opt(0, 0, 0)
        .expect("00:00:00 is always a valid time-of-day");
    known_chrono(s, Utc.from_utc_datetime(&ndt).fixed_offset())
}

/// How much of an upstream epoch-millis stamp a provider keeps in the
/// `created_at` it stores.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordStampPrecision {
    /// `2026-06-05T19:18:39+00:00` — chat-common, signal.
    Seconds,
    /// `2026-06-05T19:18:39.123+00:00` — beeper.
    Millis,
}

impl RecordStampPrecision {
    /// The instant [`record_stamp_from_unix_millis`] would store for
    /// `ms`, read back as epoch millis: the value to put in an entity
    /// id's stamp so it equals the row's `created_at` exactly. `None`
    /// whenever the stored stamp would be null.
    pub fn stored_ms(self, ms: Option<i64>) -> Option<i64> {
        let ms = ms?;
        IsoOffsetTimestamp::from_unix_millis(ms)?;
        Some(match self {
            RecordStampPrecision::Seconds => ms.div_euclid(1000) * 1000,
            RecordStampPrecision::Millis => ms,
        })
    }
}

/// An upstream epoch-millis stamp as a grid-ready `created_at`, or `None` when
/// there is no answer.
///
/// **Both ways of having no answer land on `None`, and that is the point.**
/// A stamp upstream never set and one that is not a representable instant are
/// equally "we do not know when this happened", which is a null column rather
/// than a stand-in.
///
/// `precision` is per-provider and not a free choice: the value is stored
/// on every grid row, so changing it rewrites that provider's whole tree.
pub fn record_stamp_from_unix_millis(
    ms: Option<i64>,
    precision: RecordStampPrecision,
) -> Option<String> {
    record_stamp_on_clock(ms, None, precision, IsoOffsetTimestamp::write)
}

/// [`record_stamp_from_unix_millis`] on the clock the source wrote the
/// stamp in, `offset_secs` east of UTC, so the offset reaches the row.
/// `None` is a source that names no clock at all (a Unix stamp): the
/// instant in UTC with the local offset unknown, `Z` ([`UNKNOWN_OFFSET`]).
pub fn record_stamp_from_unix_millis_at(
    ms: Option<i64>,
    offset_secs: Option<i32>,
    precision: RecordStampPrecision,
) -> Option<String> {
    record_stamp_on_clock(ms, offset_secs, precision, IsoOffsetTimestamp::to_rfc9557)
}

/// An instant whose UTC is known and whose local offset is not, as RFC
/// 9557 §2 spells it: `Z`, where `+00:00` says the clock really was UTC.
/// (RFC 3339 wrote this `-00:00`, which ISO 8601 refuses; RFC 9557 asks
/// for `Z` instead.) A viewer shows such an instant on its reader's clock.
pub const UNKNOWN_OFFSET: &str = "Z";

fn record_stamp_on_clock(
    ms: Option<i64>,
    offset_secs: Option<i32>,
    precision: RecordStampPrecision,
    spell: fn(&IsoOffsetTimestamp, Precision) -> String,
) -> Option<String> {
    let ms = ms?;
    match IsoOffsetTimestamp::from_unix_millis_at(ms, offset_secs) {
        Some(t) => Some(spell(
            &t,
            match precision {
                RecordStampPrecision::Seconds => Precision::Secs,
                RecordStampPrecision::Millis => Precision::Millis,
            },
        )),
        None => {
            tracing::warn!(
                ms,
                "record_stamp_from_unix_millis: epoch-ms is not a representable instant; \
                 created_at left null"
            );
            None
        }
    }
}

/// Human-readable timestamp for a rendered markdown body.
///
/// Three cases, deliberately spelled differently: a real instant renders
/// normally; an item upstream never stamped says so in words; and a stamp
/// that exists but is not representable keeps its raw value on screen, because
/// "we have a number and it is nonsense" is a different fact from "we have
/// nothing", and the number is the only lead a reader has.
///
/// Display only — nothing derived from this reaches the index, so unlike
/// [`record_stamp_from_unix_millis`] the formatting here is safe to change.
pub fn display_ts_from_unix_millis(ms: Option<i64>) -> String {
    let Some(ms) = ms else {
        return "(no timestamp)".to_string();
    };
    IsoOffsetTimestamp::from_unix_millis(ms)
        .map(|t| full_ts(&t))
        .unwrap_or_else(|| format!("@{ms}ms"))
}

/// The whole instant, for a stamp's hover: `2369-04-15 08:30:00 UTC`,
/// or the offset the stamp was written in where it is not UTC
/// (`2026-01-06 08:00:00 +01:00`). Display only.
pub fn full_ts(t: &IsoOffsetTimestamp) -> String {
    let dt = t.inner();
    if dt.offset().local_minus_utc() == 0 {
        dt.format("%Y-%m-%d %H:%M:%S UTC").to_string()
    } else {
        dt.format("%Y-%m-%d %H:%M:%S %:z").to_string()
    }
}

/// Compact, Slack-style stamp for a rendered message header:
/// `Tue Apr 15th, 2369 at 08:30`.
///
/// Deliberately absolute rather than relative ("Today at 11:02"): the
/// markdown is written once and read for years, so a word that means
/// "the day this document was rendered" would be a lie by the next
/// morning. The full instant stays one hover away — see
/// [`display_ts_from_unix_millis`], which is what the renderer puts in
/// the `title` attribute.
///
/// This is the *default* spelling, not the only possible one. The
/// renderer also writes the machine-readable instant into the
/// `<time datetime="…">` attribute beside it, so a UI that later grows
/// a per-user format setting can restyle every stamp on screen without
/// re-rendering a single document.
///
/// Display only; nothing derived from it reaches the index.
pub fn short_ts(t: &IsoOffsetTimestamp) -> String {
    let dt = t.inner();
    format!("{} at {}", short_date(dt.date_naive()), dt.format("%H:%M"))
}

/// A day with no time of day, in [`short_ts`]'s words: `Tue Apr 15th, 2369`.
pub fn short_date(d: NaiveDate) -> String {
    let day = d.day();
    format!(
        "{dow} {mon} {day}{ord}, {year}",
        dow = d.format("%a"),
        mon = d.format("%b"),
        ord = ordinal_suffix(day),
        year = d.format("%Y"),
    )
}

/// A day written `YYYY-MM-DD`, in [`short_date`]'s words. `None` for
/// anything else.
pub fn short_day(s: &str) -> Option<String> {
    let d = NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()?;
    (d.format("%Y-%m-%d").to_string() == s).then(|| short_date(d))
}

fn ordinal_suffix(day: u32) -> &'static str {
    // The teens are the exception the last digit alone gets wrong:
    // 11th, 12th, 13th — not 11st, 12nd, 13rd.
    match (day % 100, day % 10) {
        (11..=13, _) => "th",
        (_, 1) => "st",
        (_, 2) => "nd",
        (_, 3) => "rd",
        _ => "th",
    }
}

/// A record stamp in ISO 8601's basic form (no separators, such as
/// Fastmail's vCard REV), which is not RFC 3339, rewritten as RFC 3339:
/// `DatalibNode::build` refuses a stamp that is not, and the row loses it.
/// Already-valid values pass through **verbatim** so callers that
/// persist them don't churn historical strings.
pub fn coerce_record_stamp(s: &str) -> Option<String> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    // Extended forms (with separators), including bare `Z`, are already
    // grid-valid — keep them exactly as written.
    if validate_iso_offset(s).is_ok() {
        return Some(s.to_string());
    }
    // Basic forms: chrono's `%z` wants a numeric offset, so fold a trailing
    // `Z` (UTC) to `+0000` first, then try with and without sub-seconds.
    let folded = match s.strip_suffix('Z').or_else(|| s.strip_suffix('z')) {
        Some(prefix) => format!("{prefix}+0000"),
        None => s.to_string(),
    };
    for fmt in ["%Y%m%dT%H%M%S%z", "%Y%m%dT%H%M%S%.f%z"] {
        if let Ok(dt) = DateTime::parse_from_str(&folded, fmt) {
            return IsoOffsetTimestamp::try_from(dt)
                .ok()
                .map(|t| t.to_rfc3339_secs());
        }
    }
    None
}

/// The instant a stored record stamp (`datalib_nodes.created_at`, as the
/// source wrote it) reads back as from `created_at_utc`, in epoch
/// millis: the value an entity id's stamp must carry to equal the
/// row's. `None` for anything [`record_stamp_utc`] would not read.
pub fn record_stamp_ms(s: &str) -> Option<i64> {
    let utc = record_stamp_utc(s)?;
    parse_strict(&utc).ok().map(|t| t.to_unix_millis())
}

/// The clock an RFC 3339 stamp was written on, in seconds east of UTC:
/// `+01:00` is 3600 and `+00:00` is 0. `None` for a stamp in `Z` (or
/// `-00:00`), which is a service stamping its own UTC rather than
/// anyone's wall clock (Google Drive, Todoist, a JMAP `receivedAt`), and
/// for anything that is not a stamp.
pub fn written_offset_secs(s: &str) -> Option<i32> {
    parse_strict(s.trim()).ok()?.known_offset_secs()
}

/// A record stamp's instant as `created_at_utc` spells it (see
/// [`utc_micros`]). The clock the source wrote it on is not split out: it
/// stays in the stamp, where a `Z` says the clock is unknown.
pub fn record_stamp_utc(s: &str) -> Option<String> {
    parse_strict(s).ok().map(|t| utc_micros(&t))
}

/// Render an offsetted instant in the canonical `created_at_utc` form:
/// UTC, fixed microsecond precision, `Z` suffix. The `Z` (rather than
/// `+00:00`) states the intent — *this column is UTC* — instead of a
/// local zone that merely happens to sit at zero offset. The single
/// spelling is also what keeps the column lexically sortable; the
/// original local offset stays in the stamp the column is derived from.
fn utc_micros(t: &IsoOffsetTimestamp) -> String {
    rfc3339::write(t.at, Offset::UTC, Precision::Micros, rfc3339::Utc::Zulu)
}

fn utc_micros_chrono(dt: DateTime<FixedOffset>) -> Option<String> {
    IsoOffsetTimestamp::try_from(dt)
        .ok()
        .map(|t| utc_micros(&t))
}

/// Normalize a user-typed time bound (the value behind a `before:` /
/// `after:` / `since:` search filter) into the **same canonical UTC form**
/// as the `created_at_utc` index column, so the two compare correctly as
/// plain strings.
///
/// **A user-typed time with no offset means local machine time**, since
/// people type wall-clock times in the zone they are sitting in. An explicit
/// offset is honored as given. `None` when the input matches no accepted
/// shape: an RFC 3339 instant, a day (`2026-01-15`, `2026/01/15`), a month
/// or a year (`2026-01`, `2026`, its first day), a day and time with no zone, an offset from now (`-30d`, the grammar a source's
/// window uses), or a day as a person writes one (`Tuesday, April 3, 2026`).
/// During a spring-forward gap the wall-clock instant does not exist
/// locally; we take the earlier candidate.
pub fn normalize_user_time_to_utc(s: &str) -> Option<String> {
    user_time_to_utc(s, Local::now())
}

/// [`normalize_user_time_to_utc`] with `now` given, for an offset from it.
pub fn user_time_to_utc(s: &str, now: DateTime<Local>) -> Option<String> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    // 1. Already offset-bearing (RFC 3339, incl. bare `Z`) — honor it.
    if let Ok(t) = parse_strict(s) {
        return Some(utc_micros(&t));
    }
    // 2. An offset from now, as a source's `since` writes one.
    if let Ok(window::TimeBound::Relative(span)) = window::TimeBound::parse(s) {
        return utc_micros_chrono((now + span).fixed_offset());
    }
    // 3. Naive date-time → local wall-clock.
    let naive = chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f")
        .or_else(|_| chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S"))
        .ok()
        // 4. Bare date → local midnight; `2026/11/01` is how Gmail's search
        // writes one, and people porting a Gmail query type it so.
        .or_else(|| {
            NaiveDate::parse_from_str(s, "%Y-%m-%d")
                .or_else(|_| NaiveDate::parse_from_str(s, "%Y/%m/%d"))
                .ok()
                .or_else(|| first_day(s))?
                .and_hms_opt(0, 0, 0)
        })
        // 5. A day as a person writes or pastes one.
        .or_else(|| spoken::spoken(s))?;
    let local = Local.from_local_datetime(&naive).earliest()?;
    utc_micros_chrono(local.fixed_offset())
}

/// The day a bare year (`2026`) or month (`2026-10`, `2026/10`) starts on:
/// what a person means by `before:2026`. chrono reads no date without a
/// day, so these are read by hand.
fn first_day(s: &str) -> Option<NaiveDate> {
    let digits = |p: &str, n: usize| p.len() == n && p.bytes().all(|b| b.is_ascii_digit());
    let (year, month) = match s.split_once(['-', '/']) {
        None => (s, "1"),
        Some((y, m)) if digits(m, 2) => (y, m),
        Some(_) => return None,
    };
    if !digits(year, 4) {
        return None;
    }
    NaiveDate::from_ymd_opt(year.parse().ok()?, month.parse().ok()?, 1)
}

pub fn validate_iso_offset(s: &str) -> Result<(), TimestampParseError> {
    parse_strict(s).map(|_| ())
}

/// A stamp as a table keeps it: the instant in UTC (`…+00:00`,
/// microseconds) in a column named `<something>_at_utc`, and the offset
/// it was made in (`+02:00`) in `tz_offset` beside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredStamp {
    pub utc: String,
    pub tz_offset: Option<String>,
}

/// An offset-bearing stamp that arrived as a string — the run-pinned
/// `DATALIB_DAG_NOW`, a cursor a provider chose — as the pair a table
/// keeps. A stamp that will not parse is kept as written, with no
/// offset: better a row with an odd clock than a row lost.
pub fn split_stamp(iso: &str) -> StoredStamp {
    match parse_strict(iso) {
        Ok(t) => {
            let (utc, offset) = t.to_utc_and_offset();
            StoredStamp {
                utc,
                tz_offset: Some(offset),
            }
        }
        Err(_) => StoredStamp {
            utc: iso.to_string(),
            tz_offset: None,
        },
    }
}

/// A stored stamp back as the one offset-bearing string it was split
/// from: the UTC instant in the offset it was made in, to the precision
/// it carries. [`split_stamp`] undone. A UTC value that will not parse is
/// handed back as it is, and so is one whose offset will not.
pub fn join_stamp(utc: &str, tz_offset: Option<&str>) -> String {
    let (Ok(t), Some(Some(offset))) = (
        parse_strict(utc),
        tz_offset.map(|o| {
            o.parse::<FixedOffset>()
                .ok()
                .and_then(|o| rfc3339::offset_from_secs(o.local_minus_utc()))
        }),
    ) else {
        return utc.to_string();
    };
    IsoOffsetTimestamp::known(t.at, offset).to_rfc3339()
}

#[cfg(test)]
mod tests {
    /// A stamp that went into a table comes back out as it went in, so
    /// the wire never sees the storage form.
    #[test]
    fn a_split_stamp_joins_back_to_what_was_split() {
        use super::{join_stamp, split_stamp};
        for stamp in [
            "2026-08-31T10:00:12+01:00",
            "2026-08-31T10:00:12.250+01:00",
            "2026-08-31T10:00:12-07:00",
            "2026-08-31T10:00:12+00:00",
        ] {
            let stored = split_stamp(stamp);
            assert_eq!(join_stamp(&stored.utc, stored.tz_offset.as_deref()), stamp);
        }
        assert_eq!(join_stamp("not a stamp", Some("+01:00")), "not a stamp");
        assert_eq!(
            join_stamp("2026-08-31T09:00:12.000000+00:00", None),
            "2026-08-31T09:00:12.000000+00:00"
        );
    }
    /// `stored_ms` is what the stored stamp reads back as, so an id
    /// minted from it matches the row's `created_at`. Floors toward
    /// minus infinity so a pre-1970 stamp behaves like the string does.
    #[test]
    fn stored_ms_agrees_with_the_stored_stamp() {
        use super::{record_stamp_from_unix_millis, RecordStampPrecision};
        for (precision, ms) in [
            (RecordStampPrecision::Seconds, 1_700_000_000_999),
            (RecordStampPrecision::Seconds, -1_500),
            (RecordStampPrecision::Millis, 1_700_000_000_999),
        ] {
            let stored = record_stamp_from_unix_millis(Some(ms), precision).unwrap();
            let back = super::parse_strict(&stored).unwrap().to_unix_millis();
            assert_eq!(precision.stored_ms(Some(ms)), Some(back), "{stored}");
        }
        assert_eq!(RecordStampPrecision::Seconds.stored_ms(None), None);
        assert_eq!(
            RecordStampPrecision::Seconds.stored_ms(Some(i64::MAX)),
            None
        );
    }

    /// The stamp an id carries is what the row's `created_at_utc` reads
    /// back as, whatever spelling the source used.
    #[test]
    fn record_stamp_ms_reads_the_stored_column_back() {
        for (s, ms) in [
            ("2023-11-14T22:13:20Z", 1_700_000_000_000),
            ("2023-11-14T22:13:20+00:00", 1_700_000_000_000),
            ("2023-11-15T00:13:20.5+02:00", 1_700_000_000_500),
        ] {
            assert_eq!(super::record_stamp_ms(s), Some(ms), "{s}");
        }
        assert_eq!(super::record_stamp_ms(""), None);
        assert_eq!(super::record_stamp_ms("stardate 47988.1"), None);
    }

    /// The UTC half sorts as text the way the instants sort; the offset
    /// half is what the stamp would have shown where it was made.
    #[test]
    fn utc_and_offset_split_one_stamp_into_two_columns() {
        let t = super::parse_strict("2026-09-11T17:10:41.113+02:00").unwrap();
        assert_eq!(
            t.to_utc_and_offset(),
            (
                "2026-09-11T15:10:41.113000+00:00".to_string(),
                "+02:00".to_string()
            )
        );
        let z = super::parse_strict("2026-09-11T15:10:41Z").unwrap();
        assert_eq!(z.to_utc_and_offset().1, "+00:00");
    }

    use super::*;

    #[test]
    fn split_stamp_keeps_an_unparseable_stamp_as_written() {
        assert_eq!(
            split_stamp("2026-09-11T17:10:41+02:00"),
            StoredStamp {
                utc: "2026-09-11T15:10:41.000000+00:00".to_string(),
                tz_offset: Some("+02:00".to_string()),
            }
        );
        assert_eq!(
            split_stamp("not a stamp"),
            StoredStamp {
                utc: "not a stamp".to_string(),
                tz_offset: None,
            }
        );
    }

    /// Two instants whose offset-bearing strings sort the wrong way
    /// round sort correctly once each is in the UTC column.
    #[test]
    fn utc_column_sorts_by_instant_where_the_raw_stamp_does_not() {
        let later = "2026-01-01T23:00:00+00:00";
        let earlier = "2026-01-02T00:00:00+05:00";
        assert!(later < earlier, "the raw strings mis-sort");
        assert!(split_stamp(earlier).utc < split_stamp(later).utc);
    }

    #[test]
    fn now_local_has_explicit_offset() {
        let s = IsoOffsetTimestamp::now_local().to_rfc3339();
        // Last 6 chars must be like "+HH:MM" / "-HH:MM" — never "Z".
        let suffix = &s[s.len() - 6..];
        assert!(
            (suffix.starts_with('+') || suffix.starts_with('-')) && &suffix[3..4] == ":",
            "expected explicit offset suffix, got {s:?}"
        );
    }

    /// A message header built from epoch millis alone wrote every email
    /// in UTC, though the email said `+01:00`.
    #[test]
    fn a_stamp_from_millis_keeps_the_offset_it_was_written_in() {
        let written = parse_strict("2364-04-11T09:30:00+01:00").unwrap();
        let back =
            IsoOffsetTimestamp::from_unix_millis_at(written.to_unix_millis(), Some(3600)).unwrap();
        assert_eq!(back.to_rfc3339_secs(), "2364-04-11T09:30:00+01:00");
        assert_eq!(back.offset_secs(), 3600);
        assert_eq!(
            IsoOffsetTimestamp::from_unix_millis_at(written.to_unix_millis(), None)
                .unwrap()
                .to_rfc3339_secs(),
            "2364-04-11T08:30:00+00:00"
        );
        assert_eq!(
            record_stamp_from_unix_millis_at(
                Some(written.to_unix_millis()),
                Some(-7 * 3600),
                RecordStampPrecision::Seconds
            )
            .as_deref(),
            Some("2364-04-11T01:30:00-07:00")
        );
    }

    #[test]
    fn a_stamp_in_z_names_no_ones_clock() {
        assert_eq!(written_offset_secs("2364-04-11T08:30:00+01:00"), Some(3600));
        assert_eq!(written_offset_secs("2364-04-11T08:30:00+00:00"), Some(0));
        assert_eq!(written_offset_secs("2364-04-11T08:30:00Z"), None);
        assert_eq!(written_offset_secs("2364-04-11"), None);
    }

    /// RFC 3339's `-00:00` is RFC 9557's `Z`: an instant with no clock.
    /// It read as a stamp made on UTC's clock.
    #[test]
    fn minus_zero_names_no_ones_clock() {
        assert_eq!(written_offset_secs("2364-04-11T08:30:00-00:00"), None);
        let t = parse_strict("2364-04-11T08:30:00-00:00").unwrap();
        assert_eq!(t.known_offset_secs(), None);
        assert_eq!(t.offset_secs(), 0);
        assert_eq!(t.to_rfc3339(), "2364-04-11T08:30:00+00:00");
    }

    /// The clock a stamp names is carried by the stamp, not read back off
    /// its spelling; the spellings it writes are the ones it wrote before.
    #[test]
    fn a_stamp_knows_whether_it_names_a_clock() {
        let known = parse_strict("2364-04-11T08:30:00+00:00").unwrap();
        let unknown = parse_strict("2364-04-11T08:30:00Z").unwrap();
        assert_eq!(known.known_offset_secs(), Some(0));
        assert_eq!(unknown.known_offset_secs(), None);
        assert_eq!(known, unknown, "equal as instants");
        assert_eq!(unknown.to_rfc3339(), known.to_rfc3339());
        let unix = IsoOffsetTimestamp::from_unix_millis(unknown.to_unix_millis()).unwrap();
        assert_eq!(unix.known_offset_secs(), None);
        assert_eq!(unix.to_rfc9557(Precision::Secs), "2364-04-11T08:30:00Z");
        assert_eq!(
            known.to_rfc9557(Precision::Secs),
            "2364-04-11T08:30:00+00:00"
        );
        let local = IsoOffsetTimestamp::now_local();
        assert_eq!(local.known_offset_secs(), Some(local.offset_secs()));
    }

    /// jiff counts a pre-1970 instant's part-second back toward zero,
    /// chrono forward from the second before; `inner` panicked on one.
    #[test]
    fn a_stamp_before_1970_reaches_chrono_as_the_same_instant() {
        for s in [
            "1969-12-31T23:59:59.250+00:00",
            "1969-07-20T16:17:40.5-04:00",
            "0001-01-01T00:00:00.000001Z",
        ] {
            let t = parse_strict(s).unwrap();
            assert_eq!(t.inner(), DateTime::parse_from_rfc3339(s).unwrap(), "{s}");
            assert_eq!(IsoOffsetTimestamp::try_from(t.inner()).unwrap(), t, "{s}");
        }
    }

    /// chrono holds instants past year 9999; a timestamp refuses them
    /// rather than moving them.
    #[test]
    fn a_chrono_instant_past_the_range_is_refused() {
        let last = DateTime::parse_from_rfc3339("9999-12-30T21:59:59Z").unwrap();
        let t = IsoOffsetTimestamp::try_from(last).unwrap();
        assert_eq!(t.inner(), last);
        let past = DateTime::parse_from_rfc3339("9999-12-31T23:59:59Z").unwrap();
        assert!(IsoOffsetTimestamp::try_from(past).is_err());
        assert!(parse_strict("9999-12-31T23:59:59Z").is_err());
        assert_eq!(record_stamp_utc("9999-12-31T23:59:59Z"), None);
    }

    /// A Unix stamp names no clock, and `+00:00` claimed UTC was its
    /// sender's, so "as written" showed every such message in UTC.
    #[test]
    fn a_stamp_with_no_clock_says_its_offset_is_unknown() {
        let ms = parse_strict("2364-04-11T08:30:00Z")
            .unwrap()
            .to_unix_millis();
        let stamp = record_stamp_from_unix_millis_at(Some(ms), None, RecordStampPrecision::Seconds)
            .unwrap();
        assert_eq!(stamp, "2364-04-11T08:30:00Z");
        // Every reader of a stored stamp still takes it as that instant.
        assert_eq!(parse_strict(&stamp).unwrap().to_unix_millis(), ms);
        assert_eq!(record_stamp_ms(&stamp), Some(ms));
        assert!(validate_iso_offset(&stamp).is_ok());
        assert_eq!(
            record_stamp_from_unix_millis(Some(ms), RecordStampPrecision::Seconds).as_deref(),
            Some("2364-04-11T08:30:00+00:00")
        );
        assert!(IsoOffsetTimestamp::from_unix_millis_at(0, Some(86_400)).is_none());
    }

    #[test]
    fn parse_strict_requires_offset() {
        assert!(parse_strict("2026-06-10T21:23:00Z").is_ok());
        assert!(parse_strict("2026-06-10T14:23:00-07:00").is_ok());
        assert!(matches!(
            parse_strict("2026-06-10T21:23:00"),
            Err(TimestampParseError::Invalid { .. })
        ));
    }

    #[test]
    fn coerce_record_stamp_canonicalizes_basic_iso_and_preserves_valid() {
        // Basic ISO 8601 (no separators), Fastmail's vCard REV shape.
        assert_eq!(
            coerce_record_stamp("20260605T191839Z").as_deref(),
            Some("2026-06-05T19:18:39+00:00")
        );
        // Basic ISO 8601 with a numeric offset.
        assert_eq!(
            coerce_record_stamp("20260605T121839-0700").as_deref(),
            Some("2026-06-05T12:18:39-07:00")
        );
        // Already grid-valid extended forms pass through verbatim (no churn).
        assert_eq!(
            coerce_record_stamp("2370-04-15T00:00:00Z").as_deref(),
            Some("2370-04-15T00:00:00Z")
        );
        assert_eq!(
            coerce_record_stamp("2026-06-05T12:18:39-07:00").as_deref(),
            Some("2026-06-05T12:18:39-07:00")
        );
        // Unparseable / offset-less → None (caller drops it).
        assert_eq!(coerce_record_stamp("not a timestamp"), None);
        assert_eq!(coerce_record_stamp("20260605T191839"), None);
        assert_eq!(coerce_record_stamp(""), None);
    }

    #[test]
    fn assumed_utc_accepts_naive() {
        let t = parse_with_assumed_utc("2026-06-10T21:23:00").unwrap();
        assert_eq!(t.to_rfc3339(), "2026-06-10T21:23:00+00:00");
        let t = parse_with_assumed_utc("2026-06-10T21:23:00.123456").unwrap();
        assert_eq!(t.to_rfc3339(), "2026-06-10T21:23:00.123456+00:00");
    }

    #[test]
    fn assumed_utc_passes_offsetted_through() {
        let t = parse_with_assumed_utc("2026-06-10T14:23:00-07:00").unwrap();
        assert_eq!(t.to_rfc3339(), "2026-06-10T14:23:00-07:00");
    }

    #[test]
    fn bump_micros_preserves_offset() {
        let t = parse_strict("2026-06-10T14:23:00-07:00").unwrap();
        assert_eq!(
            t.bump_micros(1).to_rfc3339(),
            "2026-06-10T14:23:00.000001-07:00"
        );
        assert_eq!(
            t.bump_micros(-1).to_rfc3339(),
            "2026-06-10T14:22:59.999999-07:00"
        );
    }

    #[test]
    fn serde_roundtrips_through_string() {
        let t = parse_strict("2026-06-10T14:23:00-07:00").unwrap();
        let j = serde_json::to_string(&t).unwrap();
        assert_eq!(j, "\"2026-06-10T14:23:00-07:00\"");
        let back: IsoOffsetTimestamp = serde_json::from_str(&j).unwrap();
        assert_eq!(back, t);
    }

    #[test]
    fn from_unix_millis_round_trips_utc() {
        let t = IsoOffsetTimestamp::from_unix_millis(0).unwrap();
        assert_eq!(t.to_rfc3339_millis(), "1970-01-01T00:00:00.000+00:00");
        let t = IsoOffsetTimestamp::from_unix_millis(1_780_000_000_000).unwrap();
        assert_eq!(t.to_rfc3339_secs(), "2026-05-28T20:26:40+00:00");
    }

    #[test]
    fn parse_custom_strftime_yolink_shape() {
        let t = parse_custom_strftime("2026/06/10 14:23:00-0700", "%Y/%m/%d %H:%M:%S%z").unwrap();
        assert_eq!(t.to_rfc3339_secs(), "2026-06-10T14:23:00-07:00");
    }

    #[test]
    fn parse_custom_strftime_assumed_utc_google_chat_and_linkedin_shapes() {
        // Google Chat's export states its zone as the literal word "UTC".
        let t = parse_custom_strftime_assumed_utc(
            "Tuesday, February 11, 2025 at 11:33:35 AM UTC",
            "%A, %B %d, %Y at %I:%M:%S %p UTC",
        )
        .unwrap();
        assert_eq!(t.to_rfc3339_secs(), "2025-02-11T11:33:35+00:00");
        // LinkedIn's, with the trailing " UTC" already trimmed off.
        let t =
            parse_custom_strftime_assumed_utc("2026-06-16 22:11:33", "%Y-%m-%d %H:%M:%S").unwrap();
        assert_eq!(t.to_rfc3339_secs(), "2026-06-16T22:11:33+00:00");
        // Unparseable input is an error, never a fabricated stamp.
        assert!(parse_custom_strftime_assumed_utc("", "%Y-%m-%d %H:%M:%S").is_err());
        assert!(
            parse_custom_strftime_assumed_utc("not a date", "%Y-%m-%d %H:%M:%S").is_err(),
            "a shape we don't recognize must not resolve to the epoch",
        );
    }

    #[test]
    fn to_unix_millis_round_trips() {
        let t = parse_strict("2026-06-10T14:23:00-07:00").unwrap();
        assert_eq!(
            IsoOffsetTimestamp::from_unix_millis(t.to_unix_millis())
                .unwrap()
                .to_unix_millis(),
            t.to_unix_millis(),
        );
        assert_eq!(
            parse_strict("1970-01-01T00:00:00Z")
                .unwrap()
                .to_unix_millis(),
            0
        );
    }

    #[test]
    fn parse_yyyy_mm_dd_assumed_utc_explicit() {
        let t = parse_yyyy_mm_dd_assumed_utc("2026-01-15").unwrap();
        assert_eq!(t.to_rfc3339_secs(), "2026-01-15T00:00:00+00:00");
        assert!(parse_yyyy_mm_dd_assumed_utc("not-a-date").is_err());
    }

    #[test]
    fn a_record_stamp_reads_as_its_instant_in_utc() {
        assert_eq!(
            record_stamp_utc("2026-06-10T14:23:00-07:00").as_deref(),
            Some("2026-06-10T21:23:00.000000Z")
        );
        assert_eq!(
            record_stamp_utc("2026-06-10T21:23:00+00:00").as_deref(),
            Some("2026-06-10T21:23:00.000000Z")
        );
        assert_eq!(
            record_stamp_utc("2026-06-10T21:23:00Z").as_deref(),
            Some("2026-06-10T21:23:00.000000Z")
        );
        // Far-future (24th-century TNG-era) dates read fine.
        assert_eq!(
            record_stamp_utc("2369-04-15T14:00:00-07:00").as_deref(),
            Some("2369-04-15T21:00:00.000000Z")
        );
        // Empty / unparseable → None, so the caller leaves the column NULL.
        assert!(record_stamp_utc("").is_none());
        assert!(record_stamp_utc("2026-06-10T21:23:00").is_none());
    }

    #[test]
    fn a_record_stamps_utc_sorts_chronologically() {
        // Two instants whose raw `created_at` strings sort the *opposite* way
        // from true chronological order, because the offsets differ:
        //   a = 2026-01-01T23:00:00+00:00  → 23:00 UTC (the later instant)
        //   b = 2026-01-02T00:00:00+05:00  → 19:00 UTC (the earlier instant)
        // As plain text a < b (date "...01T23" < "...02T00"), yet b happens
        // four hours before a. The UTC column must put b first.
        let a = "2026-01-01T23:00:00+00:00";
        let b = "2026-01-02T00:00:00+05:00";
        let a_utc = record_stamp_utc(a).unwrap();
        let b_utc = record_stamp_utc(b).unwrap();
        assert!(
            a < b,
            "raw strings mis-sort: text order puts the later instant first"
        );
        assert!(b_utc < a_utc, "UTC column sorts by true instant");
    }

    #[test]
    fn normalize_user_time_honors_explicit_offset() {
        // An explicit offset is honored and converted to UTC (spelled `Z`).
        assert_eq!(
            normalize_user_time_to_utc("2026-01-15T00:00:00-08:00").as_deref(),
            Some("2026-01-15T08:00:00.000000Z")
        );
        // Bare `Z` is accepted and stays `Z`.
        assert_eq!(
            normalize_user_time_to_utc("2026-01-15T12:00:00Z").as_deref(),
            Some("2026-01-15T12:00:00.000000Z")
        );
        assert!(normalize_user_time_to_utc("not-a-date").is_none());
        assert!(normalize_user_time_to_utc("   ").is_none());
    }

    #[test]
    fn normalize_user_time_assumes_local_for_naive() {
        use chrono::SecondsFormat;
        // Naive input is interpreted in the local machine zone. We verify
        // by computing the same instant through chrono's `Local`
        // independently, so the test is machine-timezone-agnostic.
        let expect_local = |y, mo, d, h, mi| {
            let naive = NaiveDate::from_ymd_opt(y, mo, d)
                .unwrap()
                .and_hms_opt(h, mi, 0)
                .unwrap();
            Local
                .from_local_datetime(&naive)
                .earliest()
                .unwrap()
                .with_timezone(&Utc)
                .to_rfc3339_opts(SecondsFormat::Micros, true)
        };
        assert_eq!(
            normalize_user_time_to_utc("2026-01-15T09:30:00").as_deref(),
            Some(expect_local(2026, 1, 15, 9, 30).as_str())
        );
        // Bare date → local midnight.
        assert_eq!(
            normalize_user_time_to_utc("2026-01-15").as_deref(),
            Some(expect_local(2026, 1, 15, 0, 0).as_str())
        );
        // Gmail's spelling of a day, which a filter typed from a Gmail
        // query uses; it read as no date and the filter was dropped.
        assert_eq!(
            normalize_user_time_to_utc("2026/01/15").as_deref(),
            Some(expect_local(2026, 1, 15, 0, 0).as_str())
        );
    }

    /// `before:2026` in a search, refused before: a year or a month
    /// starts at local midnight on its first day, as a bare day does.
    #[test]
    fn user_time_reads_a_bare_year_or_month_as_its_first_day() {
        let now = Local::now();
        let midnight = |y, m| {
            utc_micros_chrono(
                Local
                    .with_ymd_and_hms(y, m, 1, 0, 0, 0)
                    .earliest()
                    .unwrap()
                    .fixed_offset(),
            )
        };
        assert_eq!(user_time_to_utc("2026", now), midnight(2026, 1));
        assert_eq!(user_time_to_utc("1898", now), midnight(1898, 1));
        assert_eq!(user_time_to_utc("2026-10", now), midnight(2026, 10));
        assert_eq!(user_time_to_utc("2026/10", now), midnight(2026, 10));
        for refused in ["26", "20261", "2026-13", "2026-1", "2026-10-", "-2026"] {
            assert_eq!(user_time_to_utc(refused, now), None, "{refused}");
        }
    }

    /// `since:-30d` in a search: the offset grammar a source's window uses,
    /// from the moment of the search.
    #[test]
    fn user_time_reads_an_offset_from_now() {
        let now = Local.with_ymd_and_hms(2026, 11, 9, 12, 0, 0).unwrap();
        let back =
            |d: i64| utc_micros_chrono((now - chrono::Duration::days(d)).fixed_offset()).unwrap();
        assert_eq!(user_time_to_utc("-30d", now), Some(back(30)));
        assert_eq!(user_time_to_utc("-2w", now), Some(back(14)));
        assert_eq!(
            user_time_to_utc("-12h", now),
            utc_micros_chrono((now - chrono::Duration::hours(12)).fixed_offset())
        );
        assert_eq!(user_time_to_utc("30d", now), None, "the sign is required");
    }

    /// A date pasted from a page or typed in words, quoted in the query.
    #[test]
    fn user_time_reads_a_day_in_words_as_local() {
        let now = Local::now();
        let midnight = utc_micros_chrono(
            Local
                .with_ymd_and_hms(2029, 4, 3, 0, 0, 0)
                .earliest()
                .unwrap()
                .fixed_offset(),
        )
        .unwrap();
        assert_eq!(
            user_time_to_utc("Tuesday, April 3, 2029", now),
            Some(midnight.clone())
        );
        assert_eq!(user_time_to_utc("Tue Apr 3rd, 2029", now), Some(midnight));
        assert_eq!(user_time_to_utc("Monday, April 3, 2029", now), None);
    }

    #[test]
    fn short_ts_reads_like_a_chat_header() {
        let at = |s: &str| short_ts(&parse_strict(s).unwrap());
        assert_eq!(
            at("2369-04-15T08:30:00+00:00"),
            "Tue Apr 15th, 2369 at 08:30"
        );
        // 24-hour clock, and the offset in the input is the clock the
        // reader sees — we render the wall time as given, not in UTC.
        assert_eq!(
            at("2026-08-22T17:03:09-07:00"),
            "Sat Aug 22nd, 2026 at 17:03"
        );
        // The four ordinal shapes, teens included.
        let day = |s: &str| {
            at(s)
                .split(' ')
                .nth(2)
                .unwrap()
                .trim_end_matches(',')
                .to_string()
        };
        assert_eq!(day("2026-08-01T00:00:00Z"), "1st");
        assert_eq!(day("2026-08-02T00:00:00Z"), "2nd");
        assert_eq!(day("2026-08-03T00:00:00Z"), "3rd");
        assert_eq!(day("2026-08-11T00:00:00Z"), "11th");
        assert_eq!(day("2026-08-12T00:00:00Z"), "12th");
        assert_eq!(day("2026-08-13T00:00:00Z"), "13th");
        assert_eq!(day("2026-08-21T00:00:00Z"), "21st");
        assert_eq!(day("2026-08-23T00:00:00Z"), "23rd");
        assert_eq!(day("2026-08-31T00:00:00Z"), "31st");
    }

    #[test]
    fn a_day_and_a_full_stamp_read_like_the_short_one() {
        assert_eq!(
            short_day("2369-03-18").as_deref(),
            Some("Tue Mar 18th, 2369")
        );
        assert_eq!(short_day("2369-3-18"), None, "only the padded spelling");
        assert_eq!(short_day("2369-03-18T00:00:00Z"), None);
        let full = |s: &str| full_ts(&parse_strict(s).unwrap());
        assert_eq!(full("2369-04-15T08:30:00Z"), "2369-04-15 08:30:00 UTC");
        assert_eq!(
            full("2026-01-06T08:00:00+01:00"),
            "2026-01-06 08:00:00 +01:00"
        );
    }

    #[test]
    fn validate_iso_offset_rejects_naive() {
        assert!(validate_iso_offset("2026-06-10T14:23:00-07:00").is_ok());
        assert!(validate_iso_offset("2026-06-10T21:23:00").is_err());
    }
}
