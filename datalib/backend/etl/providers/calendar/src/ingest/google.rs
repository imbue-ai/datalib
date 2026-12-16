//! Google Calendar download, through the Calendar API v3 (latchkey's
//! `google-calendar` service). Events are listed unexpanded
//! (`singleEvents=false`): a recurring event is one resource with its
//! rule, and each changed or cancelled occurrence is its own resource
//! naming the series in `recurringEventId`. The listing carries whole
//! events, so nothing is owed after it: each page is one transaction,
//! and the token moves with the prune that ends a listing.

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result};
use datalib_etl::control::DownloadControl;
use datalib_etl::doltlite_raw as dr;
use datalib_etl::progress::Progress;
use datalib_etl::raw_store::Sealer;
use datalib_etl::run_problems::{self, RunProblems};
use datalib_etl_web::google::{ApiError, GoogleApi};
use datalib_etl_web::http::{percent_encode, HttpService, LatchkeySettings};
use serde_json::Value;
use tracing::{info, warn};

use super::db::RawDb;
use super::schema_raw::{AccountRow, CalendarRow, GoogleEventRow, GOOGLE_EVENT_VOLATILE_PATHS};
use super::{select_calendars, summarized, FetchSummary, Window};

pub const API: GoogleApi = GoogleApi {
    service: HttpService::GoogleCalendar,
    latchkey_service: "google-calendar",
};
pub const BASE: &str = "https://www.googleapis.com/calendar/v3";

pub struct FetchOptions {
    pub db: RawDb,
    /// Calendar names or ids to mirror; empty for every calendar on the
    /// account's list.
    pub calendars: Vec<String>,
    /// Only what falls in these days; `None` mirrors everything.
    pub window: Option<Window>,
    pub latchkey: LatchkeySettings,
    pub progress: Progress,
    pub control: DownloadControl,
    /// Told after each page is stored, so it seals when a seal is due;
    /// the processor passes the one `RunCtx::run_store` gives it.
    pub sealer: Option<Sealer>,
    /// The run's now, which every stamp this download writes says.
    pub now: datalib_time::IsoOffsetTimestamp,
}

pub async fn fetch(opts: FetchOptions) -> Result<FetchSummary> {
    let (pool, stop) = (opts.db.pool().clone(), opts.control.stop.clone());
    let sealer = opts.sealer.clone();
    let now = opts.now.clone();
    run_problems::collecting_sealed(&pool, &stop, sealer.as_ref(), &now, |found| {
        summarized(found.clone(), sync_account(opts, found))
    })
    .await
}

async fn wrote(sealer: Option<&Sealer>, rows: u64) {
    if let Some(sealer) = sealer {
        sealer.wrote(rows).await;
    }
}

async fn sync_account(opts: FetchOptions, found: RunProblems) -> Result<FetchSummary> {
    let db = &opts.db;
    let lk = &opts.latchkey;
    let mut summary = FetchSummary::default();

    let list = list_calendars(lk, &mut summary).await?;
    let login = primary_id(&list);
    db.upsert_account(
        &AccountRow {
            id: "google".into(),
            method: "google".into(),
            server_url: Some(BASE.into()),
            principal_href: None,
            login,
        },
        found.now(),
    )
    .await?;
    let rows: Vec<CalendarRow> = list.iter().filter_map(calendar_row).collect();
    db.upsert_calendars(&rows, found.now()).await?;
    let unidentified = list.len() - rows.len();
    if unidentified == 0 {
        let listed: Vec<String> = rows.iter().map(|c| c.id.clone()).collect();
        summary.events_deleted += db.delete_calendars_not_in("google", &listed).await?;
    } else {
        found.listing(
            "calendars",
            format!(
                "the account's list named {unidentified} calendar(s) with no id, which could be \
                 any stored calendar, so none it did not name was deleted"
            ),
        );
    }

    let selected = select_calendars(
        &found,
        &opts.calendars,
        rows.iter().map(|c| (&c.id, c.display_name.as_deref())),
    )?;
    summary.calendars = selected.len();

    for cal in rows.iter().filter(|c| selected.contains(&c.id)) {
        if opts.control.stop.requested() {
            break;
        }
        let label = cal.display_name.as_deref().unwrap_or(&cal.id);
        opts.progress
            .set_message(&format!("syncing calendar {label}"));
        let listing = format!("calendar {label}");
        let cal_opts = CalendarOptions {
            db,
            window: opts.window.as_ref(),
            lk,
            sealer: opts.sealer.as_ref(),
            now: found.now(),
        };
        match sync_calendar(&cal_opts, &cal.id, &mut summary).await {
            Ok(None) => {}
            Ok(Some(held_back)) => found.listing(&listing, held_back),
            Err(e) => {
                summary.errors += 1;
                found.listing(&listing, format!("{e:#}"));
            }
        }
    }
    Ok(summary)
}

pub(crate) async fn list_calendars(
    lk: &LatchkeySettings,
    summary: &mut FetchSummary,
) -> Result<Vec<Value>> {
    let mut out = Vec::new();
    let mut page: Option<String> = None;
    loop {
        let url = calendar_list_url(page.as_deref());
        summary.requests += 1;
        let v = API.get_json(&url, lk).await.context("list calendars")?;
        // As with events, Google sends `items` on every reply; without it
        // this is not a listing, and reading it as one would delete every
        // stored calendar.
        let items = v
            .get("items")
            .and_then(Value::as_array)
            .context("the calendar list reply carried no `items` list")?;
        out.extend(
            items
                .iter()
                .filter(|c| c.get("deleted").and_then(Value::as_bool) != Some(true))
                .cloned(),
        );
        page = str_of(&v, "nextPageToken");
        if page.is_none() {
            return Ok(out);
        }
    }
}

/// The primary calendar's id, which is the account's address.
pub(crate) fn primary_id(list: &[Value]) -> Option<String> {
    list.iter()
        .find(|c| c.get("primary").and_then(Value::as_bool) == Some(true))
        .and_then(|c| str_of(c, "id"))
}

pub fn calendar_list_url(page: Option<&str>) -> String {
    let mut url = format!("{BASE}/users/me/calendarList?maxResults=250&showHidden=true");
    if let Some(p) = page {
        url.push_str(&format!("&pageToken={}", percent_encode(p)));
    }
    url
}

pub(crate) fn calendar_row(c: &Value) -> Option<CalendarRow> {
    Some(CalendarRow {
        id: str_of(c, "id")?,
        account_id: "google".into(),
        href: None,
        display_name: str_of(c, "summaryOverride").or_else(|| str_of(c, "summary")),
        description: str_of(c, "description"),
        color: str_of(c, "backgroundColor"),
        time_zone: str_of(c, "timeZone"),
    })
}

struct CalendarOptions<'a> {
    db: &'a RawDb,
    window: Option<&'a Window>,
    lk: &'a LatchkeySettings,
    sealer: Option<&'a Sealer>,
    now: &'a datalib_time::IsoOffsetTimestamp,
}

/// One calendar: the changes since its sync token, or everything when
/// it has none. A full listing is the calendar as it is, so what it
/// does not name is dropped. Each page is one transaction; what goes
/// is settled in the last, where the token moves. A listing that held an
/// event it could not identify, which could be any stored one, drops
/// nothing it did not name and leaves the token, and the returned reason
/// says why.
async fn sync_calendar(
    o: &CalendarOptions<'_>,
    calendar_id: &str,
    summary: &mut FetchSummary,
) -> Result<Option<String>> {
    let (db, window, lk) = (o.db, o.window, o.lk);
    // Google refuses a sync token beside a time bound, so a windowed
    // calendar is listed whole every run, and keeps no token for a later
    // unwindowed run to resume from.
    let token = match window {
        Some(_) => None,
        None => db.sync_token(calendar_id).await?,
    };
    let full = token.is_none();
    let known = db.google_event_payloads(calendar_id).await?;
    let mut seen = Seen::default();
    let mut page: Option<String> = None;
    loop {
        let url = match window {
            Some(w) => windowed_events_url(calendar_id, w, page.as_deref()),
            None => events_url(calendar_id, token.as_deref(), page.as_deref()),
        };
        summary.requests += 1;
        let v = match API.get_json(&url, lk).await {
            Ok(v) => v,
            Err(e) if token.is_some() && is_gone(&e) => {
                warn!(
                    event = "google_calendar_sync_token_expired",
                    calendar = %calendar_id,
                    "Google expired the sync token; listing the calendar whole"
                );
                let mut tx = db.pool().begin().await.context("begin")?;
                RawDb::set_sync_token(&mut tx, calendar_id, None).await?;
                tx.commit().await.context("commit")?;
                return Box::pin(sync_calendar(o, calendar_id, summary)).await;
            }
            Err(e) => return Err(e),
        };
        // Google sends `items` on every events reply, `[]` when there is
        // nothing (measured live); a reply without it is not a page.
        let items = v
            .get("items")
            .and_then(Value::as_array)
            .cloned()
            .context("the events reply carried no `items` list")?;
        page = str_of(&v, "nextPageToken");
        let last = page.is_none();
        let mut tx = db.pool().begin().await.context("begin a page")?;
        let mut wrote_rows = apply(
            &mut tx,
            calendar_id,
            &items,
            &known,
            &mut seen,
            summary,
            o.now,
        )
        .await?;
        if !last {
            tx.commit().await.context("commit a page")?;
            wrote(o.sealer, wrote_rows).await;
            continue;
        }
        let held_back = seen.held_back();
        let settled = settle(&known, seen, full && held_back.is_none());
        wrote_rows += store(&mut tx, &settled.called_off, &known, summary, o.now).await?;
        summary.events_deleted += settled
            .gone
            .iter()
            .filter(|id| known.contains_key(*id))
            .count();
        wrote_rows += settled.gone.len() as u64;
        RawDb::delete_google_events(&mut tx, calendar_id, &settled.gone).await?;
        let list_whole = held_back.is_none() && !settled.unanswered.is_empty();
        let next_sync = match held_back {
            Some(_) => token.clone(),
            None if list_whole => None,
            None => str_of(&v, "nextSyncToken").filter(|_| window.is_none()),
        };
        RawDb::set_sync_token(&mut tx, calendar_id, next_sync.as_deref()).await?;
        tx.commit().await.context("commit a page")?;
        wrote(o.sealer, wrote_rows).await;
        if list_whole {
            info!(
                event = "google_calendar_cancelled_series_listed_whole",
                calendar = %calendar_id,
                occurrences = settled.unanswered.len(),
                "Google cancelled a series without saying whether its stored occurrences \
                 stand; listing the calendar whole"
            );
            return Box::pin(sync_calendar(o, calendar_id, summary)).await;
        }
        return Ok(held_back);
    }
}

/// The listing of one window: every event with some part inside it —
/// a series whose occurrences reach into it included — and the changed
/// occurrences that fall inside it.
pub fn windowed_events_url(calendar_id: &str, window: &Window, page: Option<&str>) -> String {
    let mut url = events_url(calendar_id, None, page);
    if let Some(start) = window.start {
        url.push_str(&format!(
            "&timeMin={}",
            percent_encode(&format!("{start}T00:00:00Z"))
        ));
    }
    if let Some(end) = window.end {
        url.push_str(&format!(
            "&timeMax={}",
            percent_encode(&format!("{end}T00:00:00Z"))
        ));
    }
    url
}

pub fn events_url(calendar_id: &str, sync_token: Option<&str>, page: Option<&str>) -> String {
    let mut url = format!(
        "{BASE}/calendars/{}/events?maxResults=2500&showDeleted=true&singleEvents=false",
        percent_encode(calendar_id)
    );
    if let Some(t) = sync_token {
        url.push_str(&format!("&syncToken={}", percent_encode(t)));
    }
    if let Some(p) = page {
        url.push_str(&format!("&pageToken={}", percent_encode(p)));
    }
    url
}

/// Store a page's live events in `tx`, and note in `seen` what it
/// cancelled. Pages come in no particular order, so whether a cancelled
/// occurrence is kept is known only once the listing ends (`settle`).
/// Returns how many rows the page wrote.
async fn apply(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    calendar_id: &str,
    items: &[Value],
    known: &HashMap<String, Value>,
    seen: &mut Seen,
    summary: &mut FetchSummary,
    now: &datalib_time::IsoOffsetTimestamp,
) -> Result<u64> {
    let mut live = Vec::new();
    for item in items {
        let (content, volatile) = dr::split_volatile(item, GOOGLE_EVENT_VOLATILE_PATHS);
        let Some(row) = GoogleEventRow::new(calendar_id, &content) else {
            summary.errors += 1;
            seen.unidentified += 1;
            continue;
        };
        let event = Listed { row, volatile };
        if seen.note(&event) {
            live.push(event);
        }
    }
    store(tx, &live, known, summary, now).await
}

async fn store(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    events: &[Listed],
    known: &HashMap<String, Value>,
    summary: &mut FetchSummary,
    now: &datalib_time::IsoOffsetTimestamp,
) -> Result<u64> {
    for Listed { row, .. } in events {
        // Google re-stamps `etag` and `updated` on events nobody edited;
        // those are volatile, so the content compared here is without them.
        match known.get(&row.event_id) {
            None => summary.events_new += 1,
            Some(held)
                if serde_json::from_str::<Value>(&row.id_and_payload.payload)
                    .ok()
                    .as_ref()
                    != Some(held) =>
            {
                summary.events_updated += 1
            }
            Some(_) => {}
        }
    }
    let (rows, volatile): (Vec<GoogleEventRow>, Vec<Option<Value>>) = events
        .iter()
        .map(|e| (e.row.clone(), e.volatile.clone()))
        .unzip();
    RawDb::upsert_google_events_in_tx(tx, &rows, &volatile, now).await?;
    Ok(rows.len() as u64)
}

/// One event a listing named, split for storing.
#[derive(Clone)]
struct Listed {
    row: GoogleEventRow,
    volatile: Option<Value>,
}

/// What one calendar's listing has shown so far, across its pages.
#[derive(Default)]
struct Seen {
    /// Every live event, stored as its page came.
    live: HashSet<String>,
    /// One-off events and series listed as cancelled.
    cancelled: HashSet<String>,
    /// Occurrences listed as cancelled, by event id.
    called_off: HashMap<String, Listed>,
    /// Events listed without an id, which no stored row can be matched to.
    unidentified: usize,
}

impl Seen {
    /// Files one listed event, the last listing of it counting, and says
    /// whether it is live.
    fn note(&mut self, event: &Listed) -> bool {
        let id = &event.row.event_id;
        self.live.remove(id);
        self.cancelled.remove(id);
        self.called_off.remove(id);
        let is_live = event.row.status.as_deref() != Some("cancelled");
        if is_live {
            self.live.insert(id.clone());
        } else if event.row.recurring_event_id.is_none() {
            self.cancelled.insert(id.clone());
        } else {
            self.called_off.insert(id.clone(), event.clone());
        }
        is_live
    }

    fn held_back(&self) -> Option<String> {
        (self.unidentified > 0).then(|| {
            format!(
                "the listing named {} event(s) with no id, which were not stored and could be any \
                 stored event, so nothing it did not name was deleted; the next run asks again",
                self.unidentified
            )
        })
    }
}

/// What the end of a listing does to the store.
#[derive(Default)]
struct Settled {
    /// Cancelled occurrences to store: each is how its series says one of
    /// its dates is off.
    called_off: Vec<Listed>,
    /// Event ids to delete.
    gone: Vec<String>,
    /// Stored occurrences whose series the listing cancelled while saying
    /// nothing of them.
    unanswered: Vec<String>,
}

/// `known` is what the store held when the listing began. `whole` says
/// the listing named everything the calendar has, so a stored event it
/// did not name is gone.
///
/// A cancelled series does not take its confirmed occurrences with it:
/// Google can cancel the one and leave the others on the calendar. A
/// cancelled occurrence is kept only beside its series.
fn settle(known: &HashMap<String, Value>, seen: Seen, whole: bool) -> Settled {
    let Seen {
        live,
        cancelled,
        called_off,
        ..
    } = seen;
    let held = |id: &String| {
        live.contains(id) || (!whole && known.contains_key(id) && !cancelled.contains(id))
    };
    let mut out = Settled::default();
    for (id, event) in known {
        if live.contains(id) || cancelled.contains(id) || called_off.contains_key(id) {
            continue;
        }
        let of_cancelled_series =
            str_of(event, "recurringEventId").is_some_and(|series| cancelled.contains(&series));
        if whole || (of_cancelled_series && str_of(event, "status").as_deref() == Some("cancelled"))
        {
            out.gone.push(id.clone());
        } else if of_cancelled_series {
            out.unanswered.push(id.clone());
        }
    }
    for (id, event) in called_off {
        if event.row.recurring_event_id.as_ref().is_some_and(held) {
            out.called_off.push(event);
        } else {
            out.gone.push(id);
        }
    }
    out.gone.extend(cancelled);
    out
}

/// The token expired or Google dropped it.
fn is_gone(e: &anyhow::Error) -> bool {
    ApiError::in_chain(e).is_some_and(|e| e.status == 410)
}

fn str_of(v: &Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_calendar_id_is_encoded_into_the_path() {
        let url = events_url("en.usa#holiday@group.v.calendar.google.com", None, None);
        assert!(
            url.contains("/calendars/en.usa%23holiday%40group.v.calendar.google.com/events?"),
            "{url}"
        );
        assert!(url.contains("singleEvents=false"));
        let url = events_url("picard@enterprise.test", Some("tok+1"), Some("p2"));
        assert!(url.ends_with("&syncToken=tok%2B1&pageToken=p2"), "{url}");
    }

    #[test]
    fn a_calendar_list_entry_prefers_the_users_own_name() {
        let row = calendar_row(&serde_json::json!({
            "id": "c1@group.calendar.google.com", "summary": "Shared", "summaryOverride": "Away team",
            "timeZone": "America/Los_Angeles"
        }))
        .unwrap();
        assert_eq!(row.display_name.as_deref(), Some("Away team"));
        assert_eq!(row.time_zone.as_deref(), Some("America/Los_Angeles"));
    }
}
