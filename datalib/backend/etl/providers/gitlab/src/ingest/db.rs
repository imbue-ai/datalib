//! Doltlite-backed raw store for the GitLab provider.

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result};
use datalib_time::IsoOffsetTimestamp;
use serde_json::Value;
use sqlx::{Sqlite, Transaction};

use datalib_etl::bulk::{bulk_upsert_entity_in_tx, bulk_upsert_in_tx};
use datalib_etl::doltlite_raw::{self as dr};
use datalib_etl_forge_ingest_common::{numeric_id, prune_children};

use super::canonicalize::canonicalize_payload;
use super::schema_raw::{
    full_ddl, DiscussionRow, MergeRequestRow, ACCOUNT_VOLATILE_PATHS, DISCUSSIONS_BY_MR, LADDER,
};
use datalib_sql::sql;

pub use datalib_etl::doltlite_raw::db_path_for;

datalib_etl::raw_db!(pub RawDb: CasEntityStore, full_ddl(), LADDER);

impl RawDb {
    /// `GET /user`, its clock reading in the sidecar (see
    /// `ACCOUNT_VOLATILE_PATHS`).
    pub async fn store_account(&self, payload: &Value, now: &IsoOffsetTimestamp) -> Result<()> {
        let payload = canonicalize_payload(payload);
        let (base, volatile) = dr::split_volatile(&payload, ACCOUNT_VOLATILE_PATHS);
        let id = numeric_id(&base, "/user response")?;
        let mut tx = self.pool().begin().await.context("begin account tx")?;
        datalib_etl::account::write(&mut tx, &id, &base, volatile.as_ref(), now).await?;
        tx.commit().await.context("commit account tx")
    }

    // ── merge_requests ──────────────────────────────────────────────

    /// The record alone: its sidecar is written by the fetch loop, in
    /// the same transaction, with the version it is held at.
    pub async fn store_merge_request(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        proj: &str,
        iid: u32,
        payload: &Value,
    ) -> Result<()> {
        let row = MergeRequestRow::from_payload(proj, iid, &canonicalize_payload(payload))?;
        bulk_upsert_entity_in_tx(tx, &[row]).await
    }

    // ── discussions ─────────────────────────────────────────────────

    /// Every discussion of one MR.
    pub async fn store_discussions(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        proj: &str,
        iid: u32,
        payloads: &[Value],
        now: &IsoOffsetTimestamp,
    ) -> Result<()> {
        let rows: Vec<DiscussionRow> = payloads
            .iter()
            .map(|p| DiscussionRow::from_payload(proj, iid, &canonicalize_payload(p)))
            .collect::<Result<Vec<_>>>()?;
        bulk_upsert_in_tx(tx, &rows, now).await
    }

    /// Drop this MR's discussion rows that the fresh listing did not name.
    pub async fn prune_mr_discussions(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        proj: &str,
        iid: u32,
        listed: &[Value],
    ) -> Result<usize> {
        let keep: HashSet<String> = listed
            .iter()
            .filter_map(|d| d.get("id").and_then(|v| v.as_str()))
            .map(|id| super::schema_raw::discussion_pk_recipe(proj, iid, id))
            .collect();
        let iid = iid.to_string();
        prune_children(
            tx,
            "discussions",
            DISCUSSIONS_BY_MR,
            &[("project_full_path", proj), ("mr_iid", &iid)],
            &keep,
        )
        .await
    }

    /// `merge request → its document's uuid`, for each whose bodies load
    /// remote media the store does not hold.
    pub async fn remote_media_documents(&self, source_id: &str) -> Result<HashMap<String, String>> {
        let rows: Vec<(String, Option<i64>, Option<String>)> = sql!(
            "gitlab.remote_media.list_unheld_merge_requests",
            "SELECT DISTINCT m.id, json_extract(json(m.payload), '$.id'), \
                    json_extract(json(m.payload), '$.created_at') \
               FROM gitlab_remote_media r JOIN merge_requests m ON m.id = r.owner_id \
              WHERE r.blake3 IS NULL"
        )
        .query_as()
        .fetch_all(self.pool())
        .await
        .context("list the merge requests of the remote media not held")?;
        Ok(rows
            .into_iter()
            .filter_map(|(row, id, created)| {
                let uuid = crate::ids::merge_request(source_id, id?, created.as_deref());
                Some((row, uuid.uuid))
            })
            .collect())
    }

    pub async fn any_merge_requests(&self) -> Result<bool> {
        let row = sql!(
            "gitlab.has_any_merge_request",
            "SELECT 1 FROM merge_requests WHERE payload IS NOT NULL LIMIT 1"
        )
        .query()
        .fetch_optional(self.pool())
        .await
        .context("any_merge_requests")?;
        Ok(row.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    use datalib_sql::test_sql;
    #[tokio::test]
    async fn the_account_round_trips() {
        let d = tempfile::tempdir().unwrap();
        let db = RawDb::open(&d.path().join("g.doltlite_db")).await.unwrap();
        db.store_account(
            &json!({"id": 7, "username": "tt", "web_url": "https://gitlab.com/tt"}),
            &IsoOffsetTimestamp::now_local(),
        )
        .await
        .unwrap();
        let (id, me) = datalib_etl::account::load(db.pool())
            .await
            .unwrap()
            .expect("the account");
        assert_eq!(id, me["id"].to_string());
        assert_eq!(me["id"], 7);
        assert_eq!(me["username"], "tt");
    }

    #[tokio::test]
    async fn mr_and_discussion_round_trip() {
        let d = tempfile::tempdir().unwrap();
        let db = RawDb::open(&d.path().join("g.doltlite_db")).await.unwrap();
        let mut tx = db.pool().begin().await.unwrap();
        db.store_merge_request(
            &mut tx,
            "ns/proj",
            12,
            &json!({
                "iid": 12,
                "web_url": "https://gitlab.com/ns/proj/-/merge_requests/12",
                "state": "opened",
                "source_branch": "feat",
                "target_branch": "main",
            }),
        )
        .await
        .unwrap();
        db.store_discussions(
            &mut tx,
            "ns/proj",
            12,
            &[json!({"id": "abc", "individual_note": false, "notes": [{"updated_at": "2025-01-01T00:00:00Z"}]})],
            &IsoOffsetTimestamp::now_local(),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let held: Vec<String> =
            test_sql!("SELECT id FROM merge_requests UNION ALL SELECT id FROM discussions")
                .query_scalar()
                .fetch_all(db.pool())
                .await
                .unwrap();
        assert_eq!(held, ["ns/proj!12", "ns/proj!12#abc"]);
    }

    #[tokio::test]
    async fn payload_stored_as_jsonb_blob() {
        let d = tempfile::tempdir().unwrap();
        let db = RawDb::open(&d.path().join("g.doltlite_db")).await.unwrap();
        let mut tx = db.pool().begin().await.unwrap();
        db.store_merge_request(
            &mut tx,
            "ns/proj",
            12,
            &json!({"iid": 12, "state": "opened"}),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let t: String =
            test_sql!("SELECT typeof(payload) AS t FROM merge_requests WHERE id='ns/proj!12'")
                .query_scalar()
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(t, "blob", "payload should be JSONB-encoded BLOB");
    }
}
