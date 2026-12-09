//! Doltlite-backed raw store for the `calendar` provider.

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result};
use datalib_etl::bulk::{bulk_upsert_in_tx, BulkUpsertable};
use datalib_etl::doltlite_raw as dr;
use datalib_time::IsoOffsetTimestamp;
use sqlx::{Row, Sqlite, Transaction};

pub use datalib_etl::doltlite_raw::db_path_for;

use super::schema_raw::{
    full_ddl, AccountRow, CalendarRow, CalendlyEventRow, CalendlyInviteesRow, GoogleEventRow,
    IcsObjectRow, LADDER,
};
use datalib_sql::{sql, sql_id, Sql};

datalib_etl::raw_db!(pub RawDb: EntityStore, full_ddl(), LADDER);

/// The account row, for render.
#[derive(Debug, Clone, Default)]
pub struct LoadedAccount {
    pub id: String,
    pub method: String,
    pub server_url: Option<String>,
    /// The CalDAV principal; the Calendly user's URI.
    pub principal_href: Option<String>,
    pub login: Option<String>,
}

/// A calendar, for render.
#[derive(Debug, Clone)]
pub struct LoadedCalendar {
    pub id: String,
    pub display_name: Option<String>,
    pub time_zone: Option<String>,
}

/// One `ics_objects` row, for render.
#[derive(Debug, Clone)]
pub struct LoadedIcsObject {
    pub id: String,
    pub calendar_id: String,
    pub uid: String,
    pub ics: String,
}

/// One `google_events` row, for render.
#[derive(Debug, Clone)]
pub struct LoadedGoogleEvent {
    pub id: String,
    pub calendar_id: String,
    pub event: serde_json::Value,
}

/// One `calendly_events` row and the invitees stored for it, for render.
/// `invitees` is `None` until a fetch of them has landed.
#[derive(Debug, Clone)]
pub struct LoadedCalendlyEvent {
    pub id: String,
    pub calendar_id: String,
    pub event: serde_json::Value,
    pub invitees: Option<Vec<serde_json::Value>>,
}

/// A row render could not read, and what it held instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnreadableRow {
    pub id: String,
    pub sample: String,
}

impl RawDb {
    async fn upsert<T: BulkUpsertable>(
        &self,
        rows: &[T],
        what: &str,
        now: &IsoOffsetTimestamp,
    ) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let mut tx = self
            .pool()
            .begin()
            .await
            .with_context(|| format!("begin {what} tx"))?;
        bulk_upsert_in_tx(&mut tx, rows, now).await?;
        tx.commit()
            .await
            .with_context(|| format!("commit {what} tx"))?;
        Ok(())
    }

    // ── accounts and calendars ──────────────────────────────────────

    pub async fn upsert_account(&self, row: &AccountRow, now: &IsoOffsetTimestamp) -> Result<()> {
        self.upsert(std::slice::from_ref(row), "account", now).await
    }

    pub async fn upsert_calendars(
        &self,
        rows: &[CalendarRow],
        now: &IsoOffsetTimestamp,
    ) -> Result<()> {
        self.upsert(rows, "calendars", now).await
    }

    /// The token the last listing page of this calendar left; `None`
    /// lists it whole.
    pub async fn sync_token(&self, calendar_id: &str) -> Result<Option<String>> {
        let row = sql!(
            "calendar.find_sync_token",
            "SELECT sync_token FROM calendars WHERE id = ?"
        )
        .query()
        .bind(calendar_id)
        .fetch_optional(self.pool())
        .await
        .context("select sync_token")?;
        Ok(row
            .and_then(|r| r.try_get::<Option<String>, _>("sync_token").ok().flatten())
            .filter(|t| !t.is_empty()))
    }

    /// In the transaction that stores what the token covers.
    pub async fn set_sync_token(
        tx: &mut Transaction<'_, Sqlite>,
        calendar_id: &str,
        token: Option<&str>,
    ) -> Result<()> {
        sql!(
            "calendar.update_sync_token",
            "UPDATE calendars SET sync_token = ? WHERE id = ?"
        )
        .query()
        .bind(token)
        .bind(calendar_id)
        .execute(&mut **tx)
        .await
        .context("update sync_token")?;
        Ok(())
    }

    // ── ics_objects ─────────────────────────────────────────────────

    pub async fn upsert_ics_objects(
        &self,
        rows: &[IcsObjectRow],
        now: &IsoOffsetTimestamp,
    ) -> Result<()> {
        self.upsert(rows, "ics_objects", now).await
    }

    pub async fn upsert_ics_objects_in_tx(
        tx: &mut Transaction<'_, Sqlite>,
        rows: &[&IcsObjectRow],
        now: &IsoOffsetTimestamp,
    ) -> Result<()> {
        let owned: Vec<IcsObjectRow> = rows.iter().map(|r| (*r).clone()).collect();
        bulk_upsert_in_tx(tx, &owned, now).await
    }

    pub async fn ics_uids(&self, calendar_id: &str) -> Result<HashSet<String>> {
        let uids: Vec<String> = sql!(
            "calendar.list_ics_uids",
            "SELECT uid FROM ics_objects INDEXED BY ics_objects_by_href WHERE calendar_id = ?"
        )
        .query_scalar()
        .bind(calendar_id)
        .fetch_all(self.pool())
        .await
        .context("select ics uids")?;
        Ok(uids.into_iter().collect())
    }

    /// Drop the objects of one calendar with these uids, and their
    /// sidecar rows. Idempotent.
    pub async fn delete_ics_uids(&self, calendar_id: &str, uids: &[String]) -> Result<()> {
        let ids: Vec<String> = uids
            .iter()
            .map(|u| super::schema_raw::event_pk(calendar_id, u))
            .collect();
        let mut tx = self.pool().begin().await.context("begin delete tx")?;
        Self::delete_ids_in_tx(&mut tx, "ics_objects", &ids).await?;
        tx.commit().await.context("commit delete tx")
    }

    /// Drop the object at a CalDAV `href`, with its sidecar row. Returns
    /// how many went. Idempotent.
    pub async fn delete_ics_href(
        tx: &mut Transaction<'_, Sqlite>,
        calendar_id: &str,
        href: &str,
    ) -> Result<u64> {
        let ids: Vec<String> = sql!(
            "calendar.find_ics_objects_by_href",
            "SELECT id FROM ics_objects INDEXED BY ics_objects_by_href \
             WHERE calendar_id = ? AND href = ?"
        )
        .query_scalar()
        .bind(calendar_id)
        .bind(href)
        .fetch_all(&mut **tx)
        .await
        .context("select ics object for delete")?;
        Self::delete_ids_in_tx(tx, "ics_objects", &ids).await?;
        Ok(ids.len() as u64)
    }

    /// Drop the calendar an `.ics` file was, with its events and sidecar
    /// rows, and delete the file's `ingested_files` row — in one
    /// transaction, so a crash leaves that row in place and the next run
    /// retries. Returns how many events went.
    pub async fn delete_file_calendar(
        &self,
        calendar_id: &str,
        checkpoint_scope: &str,
        rel: &str,
    ) -> Result<usize> {
        let mut tx = self
            .pool()
            .begin()
            .await
            .context("begin delete calendar tx")?;
        let events = Self::delete_calendar(&mut tx, calendar_id).await?;
        datalib_etl_files::file_checkpoint::delete_file_stamp(&mut tx, checkpoint_scope, rel)
            .await?;
        tx.commit().await.context("commit delete calendar tx")?;
        Ok(events)
    }

    /// The calendars of `account_id` upstream no longer lists, with
    /// everything stored for them: a calendar listing is whole by
    /// nature, so absence from it is deletion. Returns how many events
    /// went.
    pub async fn delete_calendars_not_in(
        &self,
        account_id: &str,
        listed: &[String],
    ) -> Result<usize> {
        let stored: Vec<String> = sql!(
            "calendar.list_calendars_of_account",
            "SELECT id FROM calendars WHERE account_id = ?"
        )
        .query_scalar()
        .bind(account_id)
        .fetch_all(self.pool())
        .await
        .context("select calendars")?;
        let gone: Vec<&String> = stored.iter().filter(|id| !listed.contains(id)).collect();
        if gone.is_empty() {
            return Ok(0);
        }
        let mut tx = self
            .pool()
            .begin()
            .await
            .context("begin delete calendars tx")?;
        let mut events = 0;
        for id in gone {
            events += Self::delete_calendar(&mut tx, id).await?;
            datalib_etl_web::dav::state::delete_collection(&mut tx, id).await?;
        }
        tx.commit().await.context("commit delete calendars tx")?;
        Ok(events)
    }

    /// The calendar, its events of any shape and their sidecars.
    /// Returns how many events went.
    async fn delete_calendar(tx: &mut Transaction<'_, Sqlite>, calendar_id: &str) -> Result<usize> {
        // Keyed like the events they belong to, so they go first.
        let invitees: Vec<String> = sql!(
            "calendar.list_calendly_events_of_calendar",
            "SELECT id FROM calendly_events WHERE calendar_id = ?"
        )
        .query_scalar()
        .bind(calendar_id)
        .fetch_all(&mut **tx)
        .await
        .context("select the calendar's calendly events")?;
        Self::delete_calendly_invitees(tx, &invitees).await?;
        let mut events = 0;
        for (table, by_calendar) in [
            ("ics_objects", "ics_objects_by_href"),
            ("google_events", "google_events_by_calendar"),
            ("calendly_events", "calendly_events_by_calendar"),
        ] {
            // Audited: `table` and `by_calendar` are the literals above.
            Sql::dynamic(
                sql_id!("calendar.delete_event_sidecars_of_calendar"),
                format!(
                    "DELETE FROM {table}_bookkeeping WHERE id IN \
                 (SELECT id FROM {table} INDEXED BY {by_calendar} WHERE calendar_id = ?)"
                ),
            )
            .query()
            .bind(calendar_id)
            .execute(&mut **tx)
            .await
            .context("delete the calendar's event sidecars")?;
            events += Sql::dynamic(
                sql_id!("calendar.delete_events_of_calendar"),
                format!("DELETE FROM {table} INDEXED BY {by_calendar} WHERE calendar_id = ?"),
            )
            .query()
            .bind(calendar_id)
            .execute(&mut **tx)
            .await
            .context("delete the calendar's events")?
            .rows_affected();
        }
        for sql in [
            sql!(
                "calendar.delete_calendar.delete_calendars",
                "DELETE FROM calendars WHERE id = ?"
            ),
            sql!(
                "calendar.delete_calendar.delete_calendars_bookkeeping",
                "DELETE FROM calendars_bookkeeping WHERE id = ?"
            ),
        ] {
            sql.query()
                .bind(calendar_id)
                .execute(&mut **tx)
                .await
                .context("delete calendar")?;
        }
        Ok(events as usize)
    }

    // ── google_events ───────────────────────────────────────────────

    pub async fn upsert_google_events_in_tx(
        tx: &mut Transaction<'_, Sqlite>,
        rows: &[GoogleEventRow],
        volatile: &[Option<serde_json::Value>],
        now: &IsoOffsetTimestamp,
    ) -> Result<()> {
        bulk_upsert_in_tx(tx, rows, now).await?;
        let volatile: Vec<(&str, &serde_json::Value)> = rows
            .iter()
            .zip(volatile)
            .filter_map(|(row, v)| Some((row.id_and_payload.id.as_str(), v.as_ref()?)))
            .collect();
        dr::set_volatile_payloads_in_tx(tx, "google_events", &volatile).await
    }

    /// Every stored event of the calendar, with its content: what a
    /// listing's events are compared to, to count only a changed one as
    /// updated.
    pub async fn google_event_payloads(
        &self,
        calendar_id: &str,
    ) -> Result<HashMap<String, serde_json::Value>> {
        let rows: Vec<(String, String)> = sql!(
            "calendar.list_google_event_payloads",
            "SELECT event_id, json(payload) FROM google_events INDEXED BY google_events_by_calendar WHERE calendar_id = ?"
        )
        .query_as()
        .bind(calendar_id)
        .fetch_all(self.pool())
        .await
        .context("select google events")?;
        rows.into_iter()
            .map(|(id, payload)| {
                let payload = serde_json::from_str::<serde_json::Value>(&payload)
                    .with_context(|| format!("parse the stored event {id}"))?;
                Ok((id, payload))
            })
            .collect()
    }

    /// The stored occurrences of these series.
    pub async fn google_occurrences_of(
        tx: &mut Transaction<'_, Sqlite>,
        calendar_id: &str,
        series_ids: &[String],
    ) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for series in series_ids {
            let ids: Vec<String> = sql!(
                "calendar.list_google_occurrences_of_series",
                "SELECT event_id FROM google_events
                 WHERE calendar_id = ? AND recurring_event_id = ?"
            )
            .query_scalar()
            .bind(calendar_id)
            .bind(series)
            .fetch_all(&mut **tx)
            .await
            .context("select google occurrences")?;
            out.extend(ids);
        }
        Ok(out)
    }

    pub async fn delete_google_events(
        tx: &mut Transaction<'_, Sqlite>,
        calendar_id: &str,
        event_ids: &[String],
    ) -> Result<()> {
        let ids: Vec<String> = event_ids
            .iter()
            .map(|e| super::schema_raw::event_pk(calendar_id, e))
            .collect();
        Self::delete_ids_in_tx(tx, "google_events", &ids).await
    }

    // ── calendly_events, calendly_invitees ──────────────────────────

    pub async fn upsert_calendly_events_in_tx(
        tx: &mut Transaction<'_, Sqlite>,
        rows: &[CalendlyEventRow],
        now: &IsoOffsetTimestamp,
    ) -> Result<()> {
        bulk_upsert_in_tx(tx, rows, now).await
    }

    /// `key → listing_hash` of the Calendly events stored for this
    /// calendar.
    pub async fn calendly_listing_hashes(
        &self,
        calendar_id: &str,
    ) -> Result<HashMap<String, Option<String>>> {
        let rows: Vec<(String, Option<String>)> = sql!(
            "calendar.list_calendly_listing_hashes",
            "SELECT id, listing_hash FROM calendly_events WHERE calendar_id = ?"
        )
        .query_as()
        .bind(calendar_id)
        .fetch_all(self.pool())
        .await
        .context("select calendly event keys")?;
        Ok(rows.into_iter().collect())
    }

    /// Every stored Calendly event of this calendar at the version its
    /// invitees are owed for, soonest first.
    pub async fn calendly_listed(
        &self,
        calendar_id: &str,
    ) -> Result<Vec<datalib_etl_web::owed::Listed>> {
        let rows: Vec<(String, String)> = sql!(
            "calendar.list_calendly_events_as_listed",
            "SELECT id, listing_hash FROM calendly_events \
             WHERE calendar_id = ? AND listing_hash IS NOT NULL ORDER BY start_time, id"
        )
        .query_as()
        .bind(calendar_id)
        .fetch_all(self.pool())
        .await
        .context("select the calendly events as listed")?;
        Ok(rows
            .into_iter()
            .map(|(id, hash)| datalib_etl_web::owed::Listed::new(id, Some(hash)))
            .collect())
    }

    pub async fn upsert_calendly_invitees_in_tx(
        tx: &mut Transaction<'_, Sqlite>,
        rows: &[CalendlyInviteesRow],
        now: &IsoOffsetTimestamp,
    ) -> Result<()> {
        bulk_upsert_in_tx(tx, rows, now).await
    }

    /// Drop these Calendly events with their invitees, the sidecars of
    /// both and the invitees' fetch problems.
    pub async fn delete_calendly_events(
        tx: &mut Transaction<'_, Sqlite>,
        keys: &[String],
    ) -> Result<()> {
        Self::delete_calendly_invitees(tx, keys).await?;
        Self::delete_ids_in_tx(tx, "calendly_events", keys).await
    }

    async fn delete_calendly_invitees(
        tx: &mut Transaction<'_, Sqlite>,
        keys: &[String],
    ) -> Result<()> {
        Self::delete_ids_in_tx(tx, "calendly_invitees", keys).await?;
        for key in keys {
            datalib_etl::prune::delete_record_problems_in_tx(tx, "calendly_invitees", key).await?;
        }
        Ok(())
    }

    async fn delete_ids_in_tx(
        tx: &mut Transaction<'_, Sqlite>,
        table: &'static str,
        ids: &[String],
    ) -> Result<()> {
        for id in ids {
            // Audited: `table` is a `&'static str` at every callsite.
            Sql::dynamic(
                sql_id!("calendar.delete_row_by_id"),
                format!("DELETE FROM {table} WHERE id = ?"),
            )
            .query()
            .bind(id)
            .execute(&mut **tx)
            .await
            .with_context(|| format!("delete {table} {id}"))?;
            Sql::dynamic(
                sql_id!("calendar.delete_sidecar_by_id"),
                format!("DELETE FROM {table}_bookkeeping WHERE id = ?"),
            )
            .query()
            .bind(id)
            .execute(&mut **tx)
            .await
            .with_context(|| format!("delete {table}_bookkeeping {id}"))?;
        }
        Ok(())
    }

    // ── render reads ────────────────────────────────────────────────

    pub async fn load_account(&self) -> Result<Option<LoadedAccount>> {
        let row = sql!(
            "calendar.read_account",
            "SELECT id, method, server_url, principal_href, login FROM accounts \
             ORDER BY id LIMIT 1"
        )
        .query()
        .fetch_optional(self.pool())
        .await
        .context("select account")?;
        Ok(row.map(|r| LoadedAccount {
            id: r.try_get("id").unwrap_or_default(),
            method: r.try_get("method").unwrap_or_default(),
            server_url: r.try_get::<Option<String>, _>("server_url").ok().flatten(),
            principal_href: r
                .try_get::<Option<String>, _>("principal_href")
                .ok()
                .flatten(),
            login: r.try_get::<Option<String>, _>("login").ok().flatten(),
        }))
    }

    pub async fn load_calendars(&self) -> Result<Vec<LoadedCalendar>> {
        let rows = sql!(
            "calendar.list_calendars",
            "SELECT id, display_name, time_zone FROM calendars ORDER BY id"
        )
        .query()
        .fetch_all(self.pool())
        .await
        .context("select calendars")?;
        Ok(rows
            .into_iter()
            .map(|r| LoadedCalendar {
                id: r.try_get("id").unwrap_or_default(),
                display_name: r
                    .try_get::<Option<String>, _>("display_name")
                    .ok()
                    .flatten(),
                time_zone: r.try_get::<Option<String>, _>("time_zone").ok().flatten(),
            })
            .collect())
    }

    pub async fn load_ics_objects(&self) -> Result<(Vec<LoadedIcsObject>, Vec<UnreadableRow>)> {
        let rows = sql!(
            "calendar.list_ics_objects",
            "SELECT id, calendar_id, uid, json_extract(payload, '$.ics') AS ics
             FROM ics_objects ORDER BY id"
        )
        .query()
        .fetch_all(self.pool())
        .await
        .context("select ics_objects")?;
        let mut out = Vec::with_capacity(rows.len());
        let mut unreadable = Vec::new();
        for r in rows {
            let id: String = r.try_get("id").unwrap_or_default();
            let ics: Option<String> = r.try_get::<Option<String>, _>("ics").ok().flatten();
            let Some(ics) = ics else {
                unreadable.push(UnreadableRow {
                    id,
                    sample: "the payload holds no `ics` text".into(),
                });
                continue;
            };
            out.push(LoadedIcsObject {
                id,
                calendar_id: r.try_get("calendar_id").unwrap_or_default(),
                uid: r.try_get("uid").unwrap_or_default(),
                ics,
            });
        }
        Ok((out, unreadable))
    }

    pub async fn load_google_events(&self) -> Result<(Vec<LoadedGoogleEvent>, Vec<UnreadableRow>)> {
        // A row written before `etag` and `updated` moved to the sidecar
        // still has them in its payload; the overlay reads either.
        let rows = sql!(
            "calendar.list_google_events_with_volatile",
            "SELECT e.id, e.calendar_id, json(e.payload) AS payload,
                    json(b.volatile_payload) AS volatile
               FROM google_events e
               LEFT JOIN google_events_bookkeeping b ON b.id = e.id
              ORDER BY e.id"
        )
        .query()
        .fetch_all(self.pool())
        .await
        .context("select google_events")?;
        let mut out = Vec::with_capacity(rows.len());
        let mut unreadable = Vec::new();
        for r in rows {
            let id: String = r.try_get("id").unwrap_or_default();
            let payload: Option<String> = r.try_get("payload").ok().flatten();
            let volatile: Option<serde_json::Value> = r
                .try_get::<Option<String>, _>("volatile")
                .ok()
                .flatten()
                .and_then(|v| serde_json::from_str(&v).ok());
            let Some(event) = payload
                .as_deref()
                .and_then(|p| serde_json::from_str(p).ok())
                .map(|p| match &volatile {
                    Some(v) => dr::overlay(&p, v),
                    None => p,
                })
            else {
                unreadable.push(UnreadableRow {
                    id,
                    sample: payload.unwrap_or_else(|| "the payload is not JSON".into()),
                });
                continue;
            };
            out.push(LoadedGoogleEvent {
                id,
                calendar_id: r.try_get("calendar_id").unwrap_or_default(),
                event,
            });
        }
        Ok((out, unreadable))
    }

    pub async fn load_calendly_events(
        &self,
    ) -> Result<(Vec<LoadedCalendlyEvent>, Vec<UnreadableRow>)> {
        let rows = sql!(
            "calendar.list_calendly_events_with_invitees",
            "SELECT e.id, e.calendar_id, json(e.payload) AS payload,
                    json(i.payload) AS invitees
               FROM calendly_events e
               LEFT JOIN calendly_invitees i ON i.id = e.id
              ORDER BY e.id"
        )
        .query()
        .fetch_all(self.pool())
        .await
        .context("select calendly_events")?;
        let mut out = Vec::with_capacity(rows.len());
        let mut unreadable = Vec::new();
        for r in rows {
            let id: String = r.try_get("id").unwrap_or_default();
            let payload: Option<String> = r.try_get("payload").ok().flatten();
            let Some(event) = payload
                .as_deref()
                .and_then(|p| serde_json::from_str::<serde_json::Value>(p).ok())
            else {
                unreadable.push(UnreadableRow {
                    id,
                    sample: payload.unwrap_or_else(|| "the payload is not JSON".into()),
                });
                continue;
            };
            let invitees = r
                .try_get::<Option<String>, _>("invitees")
                .ok()
                .flatten()
                .and_then(|p| serde_json::from_str::<serde_json::Value>(&p).ok())
                .and_then(|v| v.get("invitees").and_then(|i| i.as_array()).cloned());
            out.push(LoadedCalendlyEvent {
                id,
                calendar_id: r.try_get("calendar_id").unwrap_or_default(),
                event,
                invitees,
            });
        }
        Ok((out, unreadable))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingest::schema_raw::{event_pk, DATA_TABLES};

    use datalib_sql::test_sql;

    fn now() -> IsoOffsetTimestamp {
        IsoOffsetTimestamp::now_local()
    }

    #[tokio::test]
    async fn open_creates_every_table_and_its_sidecar() {
        let dir = tempfile::tempdir().unwrap();
        let db = RawDb::open(&dir.path().join("entities.doltlite_db"))
            .await
            .unwrap();
        for t in DATA_TABLES {
            for name in [t.to_string(), format!("{t}_bookkeeping")] {
                let n: i64 =
                    test_sql!("SELECT count(*) FROM sqlite_master WHERE type='table' AND name = ?")
                        .query_scalar()
                        .bind(&name)
                        .fetch_one(db.pool())
                        .await
                        .unwrap();
                assert_eq!(n, 1, "{name}");
            }
        }
        db.close().await;
    }

    #[tokio::test]
    async fn a_sync_token_survives_a_calendar_upsert_and_deletes_are_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let db = RawDb::open(&dir.path().join("entities.doltlite_db"))
            .await
            .unwrap();
        let cal = CalendarRow {
            id: "bridge".into(),
            account_id: "caldav.enterprise.test".into(),
            display_name: Some("Bridge".into()),
            ..Default::default()
        };
        db.upsert_calendars(std::slice::from_ref(&cal), &now())
            .await
            .unwrap();
        let mut tx = db.pool().begin().await.unwrap();
        RawDb::set_sync_token(&mut tx, "bridge", Some("tok-1"))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        db.upsert_calendars(&[cal], &now()).await.unwrap();
        assert_eq!(
            db.sync_token("bridge").await.unwrap().as_deref(),
            Some("tok-1")
        );

        let row = IcsObjectRow::new(
            "bridge",
            "staff",
            Some("/c/staff.ics".into()),
            None,
            "BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n",
        );
        db.upsert_ics_objects(&[row], &now()).await.unwrap();
        let mut tx = db.pool().begin().await.unwrap();
        assert_eq!(
            RawDb::delete_ics_href(&mut tx, "bridge", "/c/staff.ics")
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            RawDb::delete_ics_href(&mut tx, "bridge", "/c/staff.ics")
                .await
                .unwrap(),
            0
        );
        tx.commit().await.unwrap();
        db.delete_ics_uids("bridge", &["staff".into()])
            .await
            .unwrap();
        let n: i64 = test_sql!("SELECT count(*) FROM ics_objects_bookkeeping WHERE id = ?")
            .query_scalar()
            .bind(event_pk("bridge", "staff"))
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(n, 0);
        db.close().await;
    }
}
