//! Doltlite-backed raw store for the GitHub provider.

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result};
use datalib_time::IsoOffsetTimestamp;
use serde_json::Value;
use sqlx::{Sqlite, Transaction};

use datalib_etl::bulk::{bulk_upsert_entity_in_tx, bulk_upsert_in_tx};
use datalib_etl_forge_ingest_common::{numeric_id, prune_children};

pub use datalib_etl::doltlite_raw::db_path_for;

use super::schema_raw::{
    full_ddl, IssueCommentRow, PrReviewCommentRow, PrReviewRow, PullRequestRow, LADDER,
};
use datalib_sql::sql;

datalib_etl::raw_db!(pub RawDb: CasEntityStore, full_ddl(), LADDER);

impl RawDb {
    /// `GET /user`.
    pub async fn store_account(&self, payload: &Value, now: &IsoOffsetTimestamp) -> Result<()> {
        let id = numeric_id(payload, "/user response")?;
        let mut tx = self.pool().begin().await.context("begin account tx")?;
        datalib_etl::account::write(&mut tx, &id, payload, None, now).await?;
        tx.commit().await.context("commit account tx")
    }

    // ── pull_requests ───────────────────────────────────────────────

    /// The record alone: its sidecar is written by the fetch loop, in
    /// the same transaction, with the version it is held at.
    pub async fn store_pull_request(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        repo: &str,
        num: u32,
        payload: &Value,
    ) -> Result<()> {
        bulk_upsert_entity_in_tx(tx, &[PullRequestRow::from_payload(repo, num, payload)?]).await
    }

    // ── issue_comments / pr_reviews / pr_review_comments ────────────

    /// One PR's whole list from one child `table`.
    pub async fn store_children(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        table: &str,
        repo: &str,
        num: u32,
        payloads: &[Value],
        now: &IsoOffsetTimestamp,
    ) -> Result<()> {
        fn rows<T>(payloads: &[Value], row: impl Fn(&Value) -> Result<T>) -> Result<Vec<T>> {
            payloads.iter().map(row).collect()
        }
        match table {
            "issue_comments" => {
                let rows = rows(payloads, |p| IssueCommentRow::from_payload(repo, num, p))?;
                bulk_upsert_in_tx(tx, &rows, now).await
            }
            "pr_reviews" => {
                let rows = rows(payloads, |p| PrReviewRow::from_payload(repo, num, p))?;
                bulk_upsert_in_tx(tx, &rows, now).await
            }
            "pr_review_comments" => {
                let rows = rows(payloads, |p| PrReviewCommentRow::from_payload(repo, num, p))?;
                bulk_upsert_in_tx(tx, &rows, now).await
            }
            other => anyhow::bail!("{other} is not a PR child table"),
        }
    }

    /// Drop this PR's rows in `table` that the fresh listing did not name.
    pub async fn prune_pr_children(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        table: &'static str,
        by_pr: &'static str,
        repo: &str,
        num: u32,
        keep: &HashSet<String>,
    ) -> Result<usize> {
        let num = num.to_string();
        prune_children(
            tx,
            table,
            by_pr,
            &[("repo_full_name", repo), ("pr_number", &num)],
            keep,
        )
        .await
    }

    /// `pull request → its document's uuid`, for each whose bodies load
    /// remote media the store does not hold.
    pub async fn remote_media_documents(&self, source_id: &str) -> Result<HashMap<String, String>> {
        let rows: Vec<(String, Option<i64>, Option<String>)> = sql!(
            "github.remote_media.list_unheld_pull_requests",
            "SELECT DISTINCT p.id, json_extract(json(p.payload), '$.id'), \
                    json_extract(json(p.payload), '$.created_at') \
               FROM github_remote_media r JOIN pull_requests p ON p.id = r.owner_id \
              WHERE r.blake3 IS NULL"
        )
        .query_as()
        .fetch_all(self.pool())
        .await
        .context("list the pull requests of the remote media not held")?;
        Ok(rows
            .into_iter()
            .filter_map(|(row, id, created)| {
                let uuid = crate::ids::pull_request(source_id, id?, created.as_deref());
                Some((row, uuid.uuid))
            })
            .collect())
    }

    pub async fn any_pull_requests(&self) -> Result<bool> {
        let row = sql!(
            "github.has_any_pull_request",
            "SELECT 1 FROM pull_requests WHERE payload IS NOT NULL LIMIT 1"
        )
        .query()
        .fetch_optional(self.pool())
        .await
        .context("any_pull_requests")?;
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
            &json!({"id": 42, "login": "octocat"}),
            &IsoOffsetTimestamp::now_local(),
        )
        .await
        .unwrap();
        let (id, me) = datalib_etl::account::load(db.pool())
            .await
            .unwrap()
            .expect("the account");
        assert_eq!(id, me["id"].to_string());
        assert_eq!(me["id"], 42);
        assert_eq!(me["login"], "octocat");
    }

    #[tokio::test]
    async fn pr_and_children_round_trip() {
        let d = tempfile::tempdir().unwrap();
        let db = RawDb::open(&d.path().join("g.doltlite_db")).await.unwrap();
        let mut tx = db.pool().begin().await.unwrap();
        db.store_pull_request(
            &mut tx,
            "octocat/hello",
            7,
            &json!({
                "number": 7,
                "title": "T",
                "state": "open",
                "head": {"sha": "abc", "ref": "br"},
                "base": {"sha": "def", "ref": "main"},
            }),
        )
        .await
        .unwrap();
        db.store_children(
            &mut tx,
            "issue_comments",
            "octocat/hello",
            7,
            &[json!({"id": 101, "body": "hi", "user": {"login": "alice"}})],
            &IsoOffsetTimestamp::now_local(),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let held: Vec<String> =
            test_sql!("SELECT id FROM pull_requests UNION ALL SELECT id FROM issue_comments")
                .query_scalar()
                .fetch_all(db.pool())
                .await
                .unwrap();
        assert_eq!(held, ["octocat/hello#7", "101"]);
    }

    #[tokio::test]
    async fn payload_stored_as_jsonb_blob() {
        let d = tempfile::tempdir().unwrap();
        let db = RawDb::open(&d.path().join("g.doltlite_db")).await.unwrap();
        let mut tx = db.pool().begin().await.unwrap();
        db.store_pull_request(
            &mut tx,
            "octocat/hello",
            7,
            &json!({"number": 7, "title": "T"}),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let t: String =
            test_sql!("SELECT typeof(payload) AS t FROM pull_requests WHERE id='octocat/hello#7'")
                .query_scalar()
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(t, "blob", "payload should be JSONB-encoded BLOB");
    }
}
