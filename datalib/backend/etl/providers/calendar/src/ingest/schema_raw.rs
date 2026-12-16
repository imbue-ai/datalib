//! Raw-store schema for the `calendar` provider. Each download method
//! keeps what its upstream sent: an iCalendar object per event for
//! CalDAV and `.ics` files, Google's JSON per event for Google, and
//! Calendly's JSON per scheduled event, with its invitees beside it.

use datalib_etl::bulk::BulkUpsertable;
use datalib_etl::doltlite_raw::{self as dr, Migration, WirePayload, WirePayloadRow};
use datalib_etl_macros::WirePayloadRow;
use datalib_sql::sql;
use sqlx::query::Query;
use sqlx::sqlite::SqliteArguments;
use sqlx::Sqlite;

pub const DATA_TABLES: &[&str] = &[
    "accounts",
    "calendars",
    "ics_objects",
    "google_events",
    "calendly_events",
    "calendly_invitees",
];

/// `accounts` — the login this store mirrors. One row.
pub const ACCOUNTS_DDL: &str = "CREATE TABLE IF NOT EXISTS accounts (
    id TEXT PRIMARY KEY,
    method TEXT NOT NULL,
    server_url TEXT NULL,
    principal_href TEXT NULL,
    login TEXT NULL
)";

#[derive(Debug, Clone, Default)]
pub struct AccountRow {
    /// The server's host for CalDAV, `google` for Google, `calendly` for
    /// Calendly, `ics` for files.
    pub id: String,
    /// `caldav`, `google`, `calendly` or `ics`.
    pub method: String,
    pub server_url: Option<String>,
    pub principal_href: Option<String>,
    /// Who the calendars belong to: the CalDAV principal's user, the
    /// Google account's primary calendar id (its address), the Calendly
    /// user's address.
    pub login: Option<String>,
}

impl BulkUpsertable for AccountRow {
    const TABLE: &'static str = "accounts";
    const TYPED_COLUMNS: &'static [&'static str] =
        &["method", "server_url", "principal_href", "login"];
    const PAYLOAD_COLUMN: Option<&'static str> = None;
    fn id(&self) -> &str {
        &self.id
    }
    fn bind_into<'q>(
        &'q self,
        q: Query<'q, Sqlite, SqliteArguments>,
    ) -> Query<'q, Sqlite, SqliteArguments> {
        q.bind(&self.id)
            .bind(&self.method)
            .bind(self.server_url.as_deref())
            .bind(self.principal_href.as_deref())
            .bind(self.login.as_deref())
    }
}

/// `calendars` — one row per calendar the account lists.
///
/// `id` is the calendar's own id, short enough to lead an event's key:
/// the last segment of a CalDAV collection's href (Fastmail and iCloud
/// mint a UUID there), Google's calendar id, the Calendly user's uuid
/// (Calendly keeps one list of meetings per user), an `.ics` file's path
/// under the configured directory without its extension.
pub const CALENDARS_DDL: &str = "CREATE TABLE IF NOT EXISTS calendars (
    id TEXT PRIMARY KEY,
    account_id TEXT NOT NULL,
    href TEXT NULL,
    display_name TEXT NULL,
    description TEXT NULL,
    color TEXT NULL,
    time_zone TEXT NULL,
    sync_token TEXT NULL
)";

#[derive(Debug, Clone, Default)]
pub struct CalendarRow {
    pub id: String,
    pub account_id: String,
    pub href: Option<String>,
    pub display_name: Option<String>,
    pub description: Option<String>,
    pub color: Option<String>,
    /// The IANA zone a floating time on this calendar is in, where the
    /// server says (`calendar-timezone`, Google's `timeZone`,
    /// `X-WR-TIMEZONE`).
    pub time_zone: Option<String>,
}

impl BulkUpsertable for CalendarRow {
    const TABLE: &'static str = "calendars";
    // `sync_token` is the listing's (`RawDb::set_sync_token`), so the
    // upsert leaves it alone.
    const TYPED_COLUMNS: &'static [&'static str] = &[
        "account_id",
        "href",
        "display_name",
        "description",
        "color",
        "time_zone",
    ];
    const PAYLOAD_COLUMN: Option<&'static str> = None;
    fn id(&self) -> &str {
        &self.id
    }
    fn bind_into<'q>(
        &'q self,
        q: Query<'q, Sqlite, SqliteArguments>,
    ) -> Query<'q, Sqlite, SqliteArguments> {
        q.bind(&self.id)
            .bind(&self.account_id)
            .bind(self.href.as_deref())
            .bind(self.display_name.as_deref())
            .bind(self.description.as_deref())
            .bind(self.color.as_deref())
            .bind(self.time_zone.as_deref())
    }
}

/// `ics_objects` — one iCalendar object per event `UID`: the series or
/// single event and every changed occurrence of it, the way CalDAV
/// stores a resource. Payload `{"ics": "<VCALENDAR text>"}`.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "ics_objects")]
pub struct IcsObjectRow {
    pub id_and_payload: WirePayload,
    pub calendar_id: String,
    pub uid: String,
    /// The CalDAV resource href; `None` for an `.ics` file's event.
    pub href: Option<String>,
    pub etag: Option<String>,
}

impl IcsObjectRow {
    pub fn new(
        calendar_id: &str,
        uid: &str,
        href: Option<String>,
        etag: Option<String>,
        ics: &str,
    ) -> Self {
        Self {
            id_and_payload: WirePayload {
                id: event_pk(calendar_id, uid),
                payload: serde_json::json!({ "ics": ics }).to_string(),
            },
            calendar_id: calendar_id.to_string(),
            uid: uid.to_string(),
            href,
            etag,
        }
    }
}

/// `google_events` — one Google Calendar event resource, verbatim. A
/// changed or cancelled occurrence of a series is its own resource,
/// naming the series in `recurring_event_id`.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "google_events")]
pub struct GoogleEventRow {
    pub id_and_payload: WirePayload,
    pub calendar_id: String,
    pub event_id: String,
    pub recurring_event_id: Option<String>,
    pub status: Option<String>,
}

impl GoogleEventRow {
    pub fn new(calendar_id: &str, event: &serde_json::Value) -> Option<Self> {
        let event_id = event.get("id")?.as_str()?.to_string();
        let str_of = |k: &str| event.get(k).and_then(|v| v.as_str()).map(str::to_string);
        Some(Self {
            id_and_payload: WirePayload {
                id: event_pk(calendar_id, &event_id),
                payload: event.to_string(),
            },
            calendar_id: calendar_id.to_string(),
            recurring_event_id: str_of("recurringEventId"),
            status: str_of("status"),
            event_id,
        })
    }
}

/// Google bumps an event's `etag` and `updated` without changing
/// anything else, hundreds of events at a time, so they live in the
/// sidecar where the diff does not see them. Render still reads
/// `updated` as the event's `modified_at`.
pub const GOOGLE_EVENT_VOLATILE_PATHS: &[dr::VolatilePath] = &[&["etag"], &["updated"]];

/// `calendly_events` — one Calendly scheduled event, verbatim.
/// `listing_hash` is the blake3 of the payload: the version of the event
/// its invitees are fetched for, since the listing says nothing else of
/// them.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "calendly_events")]
pub struct CalendlyEventRow {
    pub id_and_payload: WirePayload,
    pub calendar_id: String,
    pub start_time: Option<String>,
    pub status: Option<String>,
    pub listing_hash: Option<String>,
}

impl CalendlyEventRow {
    /// `None` for an event whose `uri` names no uuid.
    pub fn new(calendar_id: &str, event: &serde_json::Value) -> Option<Self> {
        let uuid = calendly_uuid(event.get("uri")?.as_str()?)?;
        let str_of = |k: &str| event.get(k).and_then(|v| v.as_str()).map(str::to_string);
        let payload = event.to_string();
        Some(Self {
            listing_hash: Some(datalib_etl::blob_cas::blake3_hex(payload.as_bytes())),
            id_and_payload: WirePayload {
                id: event_pk(calendar_id, uuid),
                payload,
            },
            calendar_id: calendar_id.to_string(),
            start_time: str_of("start_time"),
            status: str_of("status"),
        })
    }
}

/// `calendly_invitees` — every invitee of one scheduled event, as
/// `/scheduled_events/{uuid}/invitees` lists them, keyed like the event.
/// Payload `{"invitees": [...]}`, in Calendly's order (`created_at`
/// ascending). Held at the event's `listing_hash`.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "calendly_invitees")]
pub struct CalendlyInviteesRow {
    pub id_and_payload: WirePayload,
}

impl CalendlyInviteesRow {
    pub fn new(event_key: &str, invitees: &[serde_json::Value]) -> Self {
        Self {
            id_and_payload: WirePayload {
                id: event_key.to_string(),
                payload: serde_json::json!({ "invitees": invitees }).to_string(),
            },
        }
    }
}

/// The uuid a Calendly resource URI ends in:
/// `https://api.calendly.com/scheduled_events/<uuid>`.
pub fn calendly_uuid(uri: &str) -> Option<&str> {
    uri.trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty() && !s.contains(':'))
}

/// An event row's key: `"{calendar_id}#{uid, Google event id or
/// Calendly event uuid}"`.
pub fn event_pk(calendar_id: &str, event_key: &str) -> String {
    format!("{calendar_id}#{event_key}")
}

/// The raw store's migration ladder (etl/README.md §"The migration
/// ladder").
pub const LADDER: &[Migration] = &[
    Migration {
        version: 1,
        name: "dav_resources lists what each CalDAV calendar holds",
        apply: |conn| {
            Box::pin(datalib_etl_web::dav::state::adopt(
                conn,
                "ics_objects",
                "calendar_id",
            ))
        },
    },
    Migration {
        version: 2,
        name: "ics_objects lose their calendar index; ics_objects_by_href starts with it",
        apply: |conn| {
            Box::pin(async move {
                sql!(
                    "calendar.migrate_drop_ics_objects_by_calendar",
                    "DROP INDEX IF EXISTS ics_objects_by_calendar"
                )
                .query()
                .execute(&mut *conn)
                .await?;
                Ok(())
            })
        },
    },
    Migration {
        version: 3,
        name: "dav_resources is listed_dav_resources, its etag the version",
        apply: |conn| Box::pin(datalib_etl_web::dav::state::rung_rename_listing(conn)),
    },
    // Earlier builds dropped the confirmed occurrences of a cancelled
    // series, which a listing of changes never names again.
    Migration {
        version: 4,
        name: "Google calendars are listed whole once more",
        apply: |conn| {
            Box::pin(async move {
                sql!(
                    "calendar.migrate_clear_google_sync_tokens",
                    "UPDATE calendars SET sync_token = NULL WHERE account_id = 'google'"
                )
                .query()
                .execute(&mut *conn)
                .await?;
                Ok(())
            })
        },
    },
];

pub fn full_ddl() -> Vec<String> {
    let mut out: Vec<String> = vec![
        ACCOUNTS_DDL.to_string(),
        CALENDARS_DDL.to_string(),
        IcsObjectRow::ddl(),
        "CREATE INDEX IF NOT EXISTS ics_objects_by_href ON ics_objects(calendar_id, href)"
            .to_string(),
        GoogleEventRow::ddl(),
        "CREATE INDEX IF NOT EXISTS google_events_by_calendar ON google_events(calendar_id)"
            .to_string(),
        CalendlyEventRow::ddl(),
        "CREATE INDEX IF NOT EXISTS calendly_events_by_calendar ON calendly_events(calendar_id)"
            .to_string(),
        CalendlyInviteesRow::ddl(),
        // The `.ics` method's resume cursor: a file whose size and mtime
        // have not moved is not read again.
        datalib_etl_files::file_checkpoint::INGESTED_FILES_DDL.to_string(),
    ];
    out.extend(datalib_etl_web::dav::state::ddl());
    for table in DATA_TABLES {
        out.push(dr::bookkeeping_ddl_for(table));
    }
    out
}
