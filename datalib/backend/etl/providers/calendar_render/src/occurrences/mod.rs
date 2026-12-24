//! The `render_occurrences` step's rows: every occurrence of every event
//! in a window of time, one row each, the way Google's
//! `events.list?singleEvents=true` lists them. A series is run forward
//! (`datalib_etl_calendar_common::occurrences`), the dates it no longer
//! has are taken out, and each moved or edited occurrence stands in for
//! the date it replaced. `README.md` beside this file has the columns.

pub mod store;

use std::collections::HashMap;
use std::path::Path;

use anyhow::Result;
use datalib_etl_calendar::ical::Component;
use datalib_etl_calendar::ingest::db::{
    LoadedCalendar, LoadedCalendlyEvent, LoadedGoogleEvent, LoadedIcsObject, RawDb,
};
use datalib_etl_calendar_common::occurrences::{self, Occurrence, Series, Window};
use datalib_etl_calendar_common::{Event, EventTime};
use datalib_time::IsoOffsetTimestamp;
use jiff::Timestamp;
use serde_json::{json, Value};

use crate::{calendly, google, ics};

/// The raw store's rows that hold events.
#[derive(Debug, Default)]
pub struct Raw {
    pub calendars: Vec<LoadedCalendar>,
    pub ics: Vec<LoadedIcsObject>,
    pub google: Vec<LoadedGoogleEvent>,
    pub calendly: Vec<LoadedCalendlyEvent>,
    /// The keys of those that would not read.
    pub unread: Vec<String>,
}

/// One occurrence, as `occurrences` stores it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OccurrenceRow {
    pub calendar_id: String,
    /// Google's id for the occurrence; for an iCalendar event, its `UID`,
    /// and for an occurrence of a series `<UID>_<when the rule put it>`.
    pub instance_id: String,
    /// The series it is an occurrence of; `None` for a one-off event.
    pub series_id: Option<String>,
    /// Where the rule put it, before any move.
    pub original_start_time: Option<String>,
    pub start_time: String,
    pub end_time: Option<String>,
    pub start_utc: String,
    pub end_utc: String,
    pub all_day: bool,
    pub time_zone: Option<String>,
    pub status: String,
    pub title: Option<String>,
    /// The raw store's row it was read from.
    pub event_row: String,
    pub payload: String,
}

impl OccurrenceRow {
    pub fn id(&self) -> String {
        datalib_etl_calendar::ingest::schema_raw::event_pk(&self.calendar_id, &self.instance_id)
    }
}

/// An event whose occurrences could not be listed, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unlisted {
    pub calendar_id: String,
    pub event_row: String,
    pub reason: String,
}

impl Unlisted {
    /// The node the render makes of the event.
    fn node_uuid(&self, source_id: &str) -> Option<String> {
        let event = self
            .event_row
            .strip_prefix(&self.calendar_id)?
            .strip_prefix('#')?;
        Some(crate::ids::event(source_id, event).uuid)
    }
}

#[derive(Debug, Default)]
pub struct Listed {
    pub rows: Vec<OccurrenceRow>,
    pub unlisted: Vec<Unlisted>,
}

impl Listed {
    /// A problem row for each event whose occurrences could not be
    /// listed: a warning, since its occurrences are left out and the
    /// rest are not. Two reasons for one event are one row
    /// (`datalib_step_problems::replace`).
    pub fn problems(&self, source_id: &str) -> Vec<datalib_schema::problems::ProblemRow> {
        use datalib_schema::problems::{Problem, ProblemRow, Reason, Scope, Severity, Stage};
        self.unlisted
            .iter()
            .map(|u| ProblemRow {
                // Set after the id is minted: a person's mute is on the id.
                item_uuid: u.node_uuid(source_id),
                ..ProblemRow::new(
                    source_id,
                    Stage::Occurrences,
                    Scope::Entity(&u.event_row),
                    None,
                    Severity::Warning,
                    Problem::explained(Reason::RenderFailed, None, &u.reason),
                )
            })
            .collect()
    }
}

/// Every occurrence the raw store at `raw_path` holds in `window`, read
/// at its head; `None` when there is no raw store yet.
pub fn read(raw_path: &Path, window: &Window) -> Result<Option<Listed>> {
    let path = datalib_etl_calendar::ingest::db_path_for(raw_path);
    if !path.exists() {
        return Ok(None);
    }
    let raw = tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(async {
            let Some(db) = RawDb::open_reader(&path, None).await? else {
                return Ok(None);
            };
            let raw = load(&db).await;
            db.close().await;
            raw.map(Some)
        })
    })?;
    Ok(raw.map(|raw| list(&raw, window)))
}

async fn load(db: &RawDb) -> Result<Raw> {
    let (ics, bad_ics) = db.load_ics_objects().await?;
    let (google, bad_google) = db.load_google_events().await?;
    let (calendly, bad_calendly) = db.load_calendly_events().await?;
    let unread = bad_ics.into_iter().chain(bad_google).chain(bad_calendly);
    Ok(Raw {
        calendars: db.load_calendars().await?,
        ics,
        google,
        calendly,
        unread: unread.map(|r| r.id).collect(),
    })
}

/// An event of a raw row, and what the row says of it.
struct Held<'a> {
    calendar_id: &'a str,
    row: &'a str,
    /// The calendar's.
    zone: Option<&'a str>,
    event: Event,
    said: Said<'a>,
}

enum Said<'a> {
    Ics(Component),
    Google(&'a Value),
    Calendly(Value),
}

impl Raw {
    fn events(&self) -> Vec<Held<'_>> {
        let zones: HashMap<&str, &str> = self
            .calendars
            .iter()
            .filter_map(|c| Some((c.id.as_str(), c.time_zone.as_deref()?)))
            .collect();
        let held = |calendar_id, row, event, said| Held {
            calendar_id,
            row,
            zone: zones.get(calendar_id).copied(),
            event,
            said,
        };
        let ics = self.ics.iter().flat_map(|o| {
            let zone = zones.get(o.calendar_id.as_str()).copied();
            let vevents = ics::vevents(&o.ics).into_iter();
            vevents.filter_map(move |v| {
                let event = ics::event(&o.uid, &v, zone)?;
                Some(held(&o.calendar_id, &o.id, event, Said::Ics(v)))
            })
        });
        let google = self.google.iter().filter_map(|e| {
            let event = google::event(&e.event)?;
            Some(held(&e.calendar_id, &e.id, event, Said::Google(&e.event)))
        });
        let calendly = self.calendly.iter().filter_map(|e| {
            let event = calendly::event(&e.event, &[], None, None)?;
            let mut said = e.event.clone();
            if let Some(invitees) = &e.invitees {
                said["invitees"] = json!(invitees);
            }
            Some(held(&e.calendar_id, &e.id, event, Said::Calendly(said)))
        });
        ics.chain(google).chain(calendly).collect()
    }
}

/// Every occurrence `raw` holds in `window`, in order of start.
pub fn list(raw: &Raw, window: &Window) -> Listed {
    let mut out = Listed::default();
    for row in &raw.unread {
        out.unlisted.push(Unlisted {
            calendar_id: row.split('#').next().unwrap_or_default().to_string(),
            event_row: row.clone(),
            reason: "the raw row would not read".into(),
        });
    }
    let events = raw.events();
    let mut series: HashMap<(&str, &str), &Event> = HashMap::new();
    // The dates of each series that a record of their own stands in for,
    // or cancels.
    let mut taken: HashMap<(&str, &str), Vec<EventTime>> = HashMap::new();
    for h in &events {
        match &h.event.series {
            Some(of) => {
                let taken = taken.entry((h.calendar_id, of)).or_default();
                taken.extend(h.event.original_start.clone());
            }
            None => {
                series.insert((h.calendar_id, &h.event.id), &h.event);
            }
        }
    }
    for h in events.iter().filter(|h| !h.event.is_cancelled()) {
        let of = h.event.series.as_deref();
        let series = of.and_then(|of| series.get(&(h.calendar_id, of)).copied());
        let taken = taken.get(&(h.calendar_id, h.event.id.as_str()));
        match h.occurrences(series, taken.map_or(&[], Vec::as_slice), window) {
            Ok(rows) => out.rows.extend(rows),
            Err(reason) => out.unlisted.push(Unlisted {
                calendar_id: h.calendar_id.to_string(),
                event_row: h.row.to_string(),
                reason,
            }),
        }
    }
    out.rows.sort_by(|a, b| {
        (&a.start_utc, &a.calendar_id, &a.instance_id).cmp(&(
            &b.start_utc,
            &b.calendar_id,
            &b.instance_id,
        ))
    });
    out.rows.dedup_by(|a, b| a.id() == b.id());
    out
}

/// Google expands a rule that never ends (no `COUNT`, no `UNTIL`) to
/// 730 occurrences from its first start and lists none after them;
/// measured on daily, weekly and monthly series. A daily meeting begun
/// in 2020 is over in July 2022 as far as Google's own calendar shows.
pub const GOOGLE_OPEN_RULE_COUNT: u32 = 730;

/// `rule` as Google runs it: one that never ends is given
/// [`GOOGLE_OPEN_RULE_COUNT`].
pub fn google_bounded(rule: &str) -> String {
    let ends = rule.split(';').any(|part| {
        let key = part.split('=').next().unwrap_or("").trim();
        key.eq_ignore_ascii_case("COUNT") || key.eq_ignore_ascii_case("UNTIL")
    });
    match ends {
        true => rule.to_string(),
        false => format!("{rule};COUNT={GOOGLE_OPEN_RULE_COUNT}"),
    }
}

/// The id of the occurrence of `series_id` its rule puts at `original`,
/// as Google spells it: `<id>_20261022T160000Z`, or `<id>_20261224` for an
/// all-day one. A Google series split by "this and following" is
/// `<id>_R20261001T160000`, and its occurrences drop the `_R…`.
pub fn instance_id(series_id: &str, original: &EventTime, zone: Option<&str>) -> String {
    format!("{}_{}", unsplit(series_id), original.key(zone))
}

fn unsplit(series_id: &str) -> &str {
    let Some((base, stamp)) = series_id.rsplit_once("_R") else {
        return series_id;
    };
    let (date, time) = stamp.split_once('T').unwrap_or((stamp, ""));
    let digits = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
    if digits(date, 8) && (time.is_empty() || digits(time, 6)) {
        base
    } else {
        series_id
    }
}

impl Held<'_> {
    /// The event's occurrences in `window`, or why they cannot be listed.
    /// `series` is the one it is an occurrence of, and `taken` the dates of
    /// its own rule that other records say something else of.
    fn occurrences(
        &self,
        series: Option<&Event>,
        taken: &[EventTime],
        window: &Window,
    ) -> Result<Vec<OccurrenceRow>, String> {
        let event = &self.event;
        let start = event.start.as_ref().or(event.original_start.as_ref());
        let start = start.ok_or("no start")?;
        // A changed occurrence that does not say how long it is keeps the
        // series' length.
        let length = || same_length(start, series?.start.as_ref()?, series?.end.as_ref()?);
        let end = event.end.clone().or_else(length);
        let rules: Vec<String> = match &self.said {
            Said::Google(_) => event.rules.iter().map(|r| google_bounded(r)).collect(),
            _ => event.rules.clone(),
        };
        let removed: Vec<EventTime> = match event.repeats() {
            true => event.exdates.iter().chain(taken).cloned().collect(),
            false => Vec::new(),
        };
        let run = Series {
            start,
            end: end.as_ref(),
            rules: &rules,
            rdates: &event.rdates,
            removed: &removed,
        };
        let occurrences = occurrences::expand(&run, window, self.zone);
        let occurrences = occurrences.map_err(|why| why.to_string())?;
        let title = event
            .title
            .as_ref()
            .or(series.and_then(|s| s.title.as_ref()));
        Ok(occurrences.iter().map(|o| self.row(o, title)).collect())
    }

    fn row(&self, occ: &Occurrence, title: Option<&String>) -> OccurrenceRow {
        let (event, zone) = (&self.event, self.zone);
        let (instance_id, series_id, original) = match (&event.series, &event.original_start) {
            _ if event.repeats() => {
                let id = instance_id(&event.id, &occ.start, zone);
                (id, Some(&event.id), Some(&occ.start))
            }
            (Some(of), Some(was)) if matches!(self.said, Said::Ics(_)) => {
                (instance_id(of, was, zone), Some(of), Some(was))
            }
            (of, was) => (event.id.clone(), of.as_ref(), was.as_ref()),
        };
        let payload = match &self.said {
            Said::Ics(vevent) => json!({ "ics": vevent_text(vevent) }),
            Said::Calendly(v) => v.clone(),
            Said::Google(v) => {
                let mut v = match event.repeats() {
                    true => google_instance(v, &instance_id, &event.id, occ),
                    false => (*v).clone(),
                };
                on_calendar_clock(&mut v, zone);
                v
            }
        };
        let (s, e) = occurrences::span(&occ.start, occ.end.as_ref(), zone)
            .expect("expand only returns occurrences whose span it read");
        let day_zone = zone.filter(|_| occ.start.is_all_day());
        OccurrenceRow {
            calendar_id: self.calendar_id.to_string(),
            instance_id,
            series_id: series_id.cloned(),
            original_start_time: original.map(|t| time_text(t, zone)),
            start_time: time_text(&occ.start, zone),
            end_time: occ.end.as_ref().map(|t| time_text(t, zone)),
            start_utc: utc_text(s),
            end_utc: utc_text(e),
            all_day: occ.start.is_all_day(),
            time_zone: occ.start.zone_name().or(day_zone).map(str::to_string),
            // RFC 5545 has no default; an event that does not say is on.
            status: event.status.clone().unwrap_or("confirmed".into()),
            title: title.cloned(),
            event_row: self.row.to_string(),
            payload: payload.to_string(),
        }
    }
}

/// What `singleEvents=true` returns for an occurrence the rule gives:
/// the series' resource, without its rule, under the occurrence's id
/// and times.
fn google_instance(series: &Value, instance_id: &str, series_id: &str, occ: &Occurrence) -> Value {
    let zone_of = |key: &str| series.pointer(&format!("/{key}/timeZone")).cloned();
    let mut v = series.clone();
    if let Some(o) = v.as_object_mut() {
        o.remove("recurrence");
        o.insert("id".into(), json!(instance_id));
        o.insert("recurringEventId".into(), json!(series_id));
        o.insert(
            "originalStartTime".into(),
            google_time(&occ.start, zone_of("start")),
        );
        o.insert("start".into(), google_time(&occ.start, zone_of("start")));
        match &occ.end {
            Some(end) => o.insert("end".into(), google_time(end, zone_of("end"))),
            None => o.remove("end"),
        };
    }
    v
}

fn google_time(t: &EventTime, zone: Option<Value>) -> Value {
    let mut v = match t {
        EventTime::Date(d) => json!({ "date": d.to_string() }),
        EventTime::At { .. } => json!({ "dateTime": time_text(t, None) }),
    };
    if let (Some(zone), EventTime::At { .. }) = (zone, t) {
        v["timeZone"] = zone;
    }
    v
}

/// Google writes every `dateTime` in the calendar's offset and names the
/// event's own zone beside it, in what it stores and in what
/// `singleEvents=true` lists. A time already on that clock keeps its
/// spelling.
fn on_calendar_clock(payload: &mut Value, calendar_zone: Option<&str>) {
    let Some(tz) = calendar_zone.and_then(datalib_time::NamedZone::get) else {
        return;
    };
    for key in ["start", "end", "originalStartTime"] {
        let Some(slot) = payload.pointer_mut(&format!("/{key}/dateTime")) else {
            continue;
        };
        let Some(at) = slot
            .as_str()
            .and_then(|s| datalib_time::parse_strict(s).ok())
        else {
            continue;
        };
        let there = tz.at(at.timestamp());
        if there.offset() != at.offset() {
            *slot = json!(there.to_rfc3339_secs());
        }
    }
}

fn same_length(start: &EventTime, from: &EventTime, to: &EventTime) -> Option<EventTime> {
    match (start, from, to) {
        (EventTime::Date(s), EventTime::Date(f), EventTime::Date(t)) => {
            Some(EventTime::Date(*s + (*t - *f)))
        }
        (
            EventTime::At { local, zone },
            EventTime::At { local: f, .. },
            EventTime::At { local: t, .. },
        ) => Some(EventTime::At {
            local: *local + (*t - *f),
            zone: zone.clone(),
        }),
        _ => None,
    }
}

/// One `VEVENT` as content lines, for the row's payload.
fn vevent_text(c: &Component) -> String {
    fn write(c: &Component, out: &mut Vec<String>) {
        out.push(format!("BEGIN:{}", c.name));
        for p in &c.props {
            let mut line = String::new();
            if let Some(g) = &p.group {
                line.push_str(g);
                line.push('.');
            }
            line.push_str(&p.name);
            for (k, v) in &p.params {
                let quoted = v.contains([':', ';', ',']);
                match quoted {
                    true => line.push_str(&format!(";{k}=\"{v}\"")),
                    false => line.push_str(&format!(";{k}={v}")),
                }
            }
            line.push(':');
            line.push_str(&p.value);
            out.push(line);
        }
        for child in &c.children {
            write(child, out);
        }
        out.push(format!("END:{}", c.name));
    }
    let mut lines = Vec::new();
    write(c, &mut lines);
    lines.push(String::new());
    lines.join("\r\n")
}

/// A time as the event has it: a date for an all-day one, else the
/// instant with the offset its own zone has then.
fn time_text(t: &EventTime, zone: Option<&str>) -> String {
    match t {
        EventTime::Date(d) => d.to_string(),
        EventTime::At { local, .. } => match t.instant(zone) {
            Ok(i) => i.at.to_rfc3339_secs(),
            Err(_) => local.strftime("%Y-%m-%dT%H:%M:%S").to_string(),
        },
    }
}

fn utc_text(t: Timestamp) -> String {
    IsoOffsetTimestamp::from_timestamp(t).to_rfc9557_secs()
}

#[cfg(test)]
mod tests;
