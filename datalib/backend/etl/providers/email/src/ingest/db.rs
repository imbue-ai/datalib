//! Open + non-DDL data-manipulation for the email raw store, which every
//! download mode writes.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use anyhow::{Context, Result};
use serde_json::Value;
use sqlx::{Row, Sqlite, Transaction};

use datalib_etl::bulk::bulk_upsert_entity_in_tx;
use datalib_etl::doltlite_raw::{self as dr};

use super::schema_raw::{full_ddl, EmailKeywordRow, EmailMailboxRow, EmlBlobRow, LADDER};
pub use super::schema_raw::{EmailRow, BLOB_KIND_EML};
use datalib_sql::sql;

pub use datalib_etl::doltlite_raw::db_path_for;

// State-token namespacing

pub fn state_scope(account_id: &str, type_name: &str) -> String {
    format!("jmap:{account_id}:state:{type_name}")
}

// RawDb

datalib_etl::raw_db!(pub RawDb: CasEntityStore, full_ddl(), LADDER);

impl RawDb {
    // ── state tokens ────────────────────────────────────────────────

    pub async fn load_state(&self, account_id: &str, type_name: &str) -> Result<Option<String>> {
        self.load_token(&state_scope(account_id, type_name)).await
    }

    pub async fn save_state(&self, account_id: &str, type_name: &str, token: &str) -> Result<()> {
        self.save_token(&state_scope(account_id, type_name), token)
            .await
    }

    /// Upstream's token under a caller-supplied scope key.
    pub async fn load_token(&self, scope: &str) -> Result<Option<String>> {
        dr::scope_token(self.pool(), scope).await
    }

    pub async fn save_token(&self, scope: &str, token: &str) -> Result<()> {
        dr::upsert_scope_token(self.pool(), scope, token).await
    }

    /// A time kept under `scope`, in UTC.
    pub async fn load_stamp(&self, scope: &str) -> Result<Option<String>> {
        sql!(
            "email.read_scope_stamp",
            "SELECT last_seen_at_utc FROM sync_scope_state \
             WHERE scope = ? AND last_seen_at_utc IS NOT NULL"
        )
        .query_scalar()
        .bind(scope)
        .fetch_optional(self.pool())
        .await
        .with_context(|| format!("read the time kept under {scope}"))
    }

    pub async fn save_stamp(
        &self,
        scope: &str,
        at: &datalib_time::IsoOffsetTimestamp,
    ) -> Result<()> {
        dr::upsert_scope_stamp(self.pool(), scope, at).await
    }

    // ── loads (consumed by render) ───────────────────────────────

    pub async fn load_accounts(&self) -> Result<Vec<Value>> {
        dr::load_payloads(self.pool(), "accounts").await
    }

    pub async fn load_mailboxes(&self) -> Result<Vec<Value>> {
        dr::load_payloads(self.pool(), "mailboxes").await
    }

    pub async fn load_threads(&self) -> Result<Vec<Value>> {
        dr::load_payloads(self.pool(), "threads").await
    }

    pub async fn load_emails(&self) -> Result<Vec<LoadedEmail>> {
        let rows = sql!(
            "email.load_all_emails",
            "SELECT id, account_id, thread_id, payload ->> '$.blobId' AS blob_id, message_id, in_reply_to,
                    references_header, received_at, sent_at, size, subject,
                    from_json, to_json, cc_json, has_attachment
             FROM emails
             ORDER BY thread_id, received_at, id"
        )
        .query()
        .fetch_all(self.pool())
        .await
        .context("select emails")?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(LoadedEmail {
                id: r.try_get("id").unwrap_or_default(),
                account_id: r.try_get("account_id").unwrap_or_default(),
                thread_id: r.try_get("thread_id").unwrap_or_default(),
                blob_id: r.try_get("blob_id").unwrap_or_default(),
                message_id: r.try_get::<Option<String>, _>("message_id").unwrap_or(None),
                in_reply_to: r
                    .try_get::<Option<String>, _>("in_reply_to")
                    .unwrap_or(None),
                references: r
                    .try_get::<Option<String>, _>("references_header")
                    .unwrap_or(None),
                received_at: r
                    .try_get::<Option<String>, _>("received_at")
                    .unwrap_or(None),
                sent_at: r.try_get::<Option<String>, _>("sent_at").unwrap_or(None),
                size: r.try_get::<Option<i64>, _>("size").unwrap_or(None),
                subject: r.try_get::<Option<String>, _>("subject").unwrap_or(None),
                from_json: r.try_get::<Option<String>, _>("from_json").unwrap_or(None),
                to_json: r.try_get::<Option<String>, _>("to_json").unwrap_or(None),
                cc_json: r.try_get::<Option<String>, _>("cc_json").unwrap_or(None),
                has_attachment: r
                    .try_get::<Option<i64>, _>("has_attachment")
                    .unwrap_or(None)
                    .unwrap_or(0)
                    != 0,
            });
        }
        Ok(out)
    }

    pub async fn load_email_joins(&self) -> Result<EmailJoins> {
        let mut mailboxes: HashMap<String, Vec<String>> = HashMap::new();
        for r in sql!(
            "email.load_email_mailbox_joins",
            "SELECT email_id, mailbox_id FROM email_mailboxes"
        )
        .query()
        .fetch_all(self.pool())
        .await
        .context("load email_mailboxes")?
        {
            let e: String = r.try_get("email_id").unwrap_or_default();
            let m: String = r.try_get("mailbox_id").unwrap_or_default();
            if !e.is_empty() && !m.is_empty() {
                mailboxes.entry(e).or_default().push(m);
            }
        }
        let mut keywords: HashMap<String, Vec<String>> = HashMap::new();
        for r in sql!(
            "email.load_email_keyword_joins",
            "SELECT email_id, keyword FROM email_keywords"
        )
        .query()
        .fetch_all(self.pool())
        .await
        .context("load email_keywords")?
        {
            let e: String = r.try_get("email_id").unwrap_or_default();
            let k: String = r.try_get("keyword").unwrap_or_default();
            if !e.is_empty() && !k.is_empty() {
                keywords.entry(e).or_default().push(k);
            }
        }
        Ok(EmailJoins {
            mailboxes,
            keywords,
            attachments: HashMap::new(),
        })
    }

    /// This account's mailbox rows: id → name.
    pub async fn mailbox_names(&self, account_id: &str) -> Result<BTreeMap<String, String>> {
        let rows: Vec<(String, Option<String>)> = sql!(
            "email.list_mailbox_names_of_account",
            "SELECT id, name FROM mailboxes WHERE account_id = ?"
        )
        .query_as()
        .bind(account_id)
        .fetch_all(self.pool())
        .await
        .context("select the account's mailboxes")?;
        Ok(rows
            .into_iter()
            .map(|(id, name)| (id, name.unwrap_or_default()))
            .collect())
    }

    /// Up to `limit` emails filed under `mailbox_id` with an id after
    /// `after`, in id order: each one's id, account and payload.
    pub async fn emails_filed_under(
        &self,
        mailbox_id: &str,
        after: &str,
        limit: usize,
    ) -> Result<Vec<(String, String, Value, Option<String>)>> {
        let rows: Vec<(String, String, String, Option<String>)> = sql!(
            "email.page_emails_filed_under_mailbox",
            "SELECT e.id, e.account_id, json(e.payload), e.preview FROM email_mailboxes m
             JOIN emails e ON e.id = m.email_id
             WHERE m.mailbox_id = ? AND e.id > ?
             ORDER BY e.id
             LIMIT ?"
        )
        .query_as()
        .bind(mailbox_id)
        .bind(after)
        .bind(limit as i64)
        .fetch_all(self.pool())
        .await
        .with_context(|| format!("select the emails filed under {mailbox_id}"))?;
        rows.into_iter()
            .map(|(id, account, payload, preview)| {
                let v = serde_json::from_str(&payload)
                    .with_context(|| format!("parse the payload of email {id}"))?;
                Ok((id, account, v, preview))
            })
            .collect()
    }

    /// Delete this account's emails an authoritative enumeration did not
    /// name, and the threads left with none. Only for a walk that listed
    /// every message the account has. Returns how many emails went.
    pub async fn prune_emails_to(
        &self,
        account_id: &str,
        seen: &BTreeSet<String>,
    ) -> Result<usize> {
        let held: Vec<String> = sql!(
            "email.prune.list_emails_of_account",
            "SELECT id FROM emails WHERE account_id = ?"
        )
        .query_scalar()
        .bind(account_id)
        .fetch_all(self.pool())
        .await
        .context("list the account's emails")?;
        let gone: Vec<String> = held
            .iter()
            .filter(|id| !seen.contains(id.as_str()))
            .cloned()
            .collect();
        self.delete_emails(&gone).await?;
        let mut tx = self.pool().begin().await.context("begin thread prune tx")?;
        for sql in [
            sql!("email.prune_emails_to.delete_threads_bookkeeping", "DELETE FROM threads_bookkeeping WHERE id IN (SELECT id FROM threads \
             WHERE account_id = ? AND id NOT IN (SELECT thread_id FROM emails))"),
            sql!("email.prune_emails_to.delete_threads", "DELETE FROM threads WHERE account_id = ? AND id NOT IN (SELECT thread_id FROM emails)"),
        ] {
            sql
                .query()
                .bind(account_id)
                .execute(&mut *tx)
                .await
                .context("delete threads with no emails")?;
        }
        tx.commit().await.context("commit thread prune tx")?;
        datalib_etl::prune::record("emails", held.len(), gone.len());
        Ok(gone.len())
    }

    // ── hard-deletes (JMAP destroy + parent-id cascades) ────────────

    pub async fn delete_mailboxes(&self, ids: &[String]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut tx = self
            .pool()
            .begin()
            .await
            .context("begin delete mailboxes tx")?;
        for id in ids {
            for sql in [
                sql!(
                    "email.delete_mailboxes.delete_mailboxes",
                    "DELETE FROM mailboxes WHERE id = ?"
                ),
                sql!(
                    "email.delete_mailboxes.delete_mailboxes_bookkeeping",
                    "DELETE FROM mailboxes_bookkeeping WHERE id = ?"
                ),
            ] {
                sql.query()
                    .bind(id)
                    .execute(&mut *tx)
                    .await
                    .with_context(|| format!("delete mailbox {id}"))?;
            }
        }
        tx.commit().await.context("commit delete mailboxes tx")?;
        Ok(())
    }

    pub async fn delete_emails(&self, ids: &[String]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut tx = self
            .pool()
            .begin()
            .await
            .context("begin delete emails tx")?;
        delete_emails_in_tx(&mut tx, ids).await?;
        tx.commit().await.context("commit delete emails tx")?;
        Ok(())
    }

    // ── blob skip-check ────────────────────────────────────────────

    /// `(blob_id, blake3)` for every `.eml` already resolved to CAS bytes.
    /// Loaded once per run (`sync_blobs`, the mbox reads), so the per-blob
    /// "do we have this?" decision is a `HashMap` hit rather than a SQLite
    /// round trip.
    pub async fn loaded_blob_ids(&self) -> Result<HashMap<String, String>> {
        let rows = sql!(
            "email.list_blobs_with_bytes",
            "SELECT DISTINCT blob_id, blake3 FROM email_blobs WHERE blake3 IS NOT NULL"
        )
        .query()
        .fetch_all(self.pool())
        .await
        .context("loaded_blob_ids")?;
        let mut out = HashMap::with_capacity(rows.len());
        for r in rows {
            let blob_id: String = r.try_get("blob_id").unwrap_or_default();
            let blake3: String = r.try_get("blake3").unwrap_or_default();
            if !blob_id.is_empty() && !blake3.is_empty() {
                out.insert(blob_id, blake3);
            }
        }
        Ok(out)
    }
}

/// Delete these email rows with their joins, read marks, `.eml` edges and
/// sidecars.
pub async fn delete_emails_in_tx(tx: &mut Transaction<'_, Sqlite>, ids: &[String]) -> Result<()> {
    for id in ids {
        // The `.eml`'s fetch problem goes with it: an email upstream no
        // longer has cannot fail to download.
        delete_eml_edges_in_tx(tx, id, None).await?;
        for sql in [
            sql!(
                "email.delete_emails_in_tx.delete_email_mailboxes",
                "DELETE FROM email_mailboxes WHERE email_id = ?"
            ),
            sql!(
                "email.delete_emails_in_tx.delete_email_keywords",
                "DELETE FROM email_keywords WHERE email_id = ?"
            ),
            sql!(
                "email.delete_emails_in_tx.delete_emails",
                "DELETE FROM emails WHERE id = ?"
            ),
            sql!(
                "email.delete_emails_in_tx.delete_emails_bookkeeping",
                "DELETE FROM emails_bookkeeping WHERE id = ?"
            ),
        ] {
            sql.query()
                .bind(id)
                .execute(&mut **tx)
                .await
                .with_context(|| format!("delete email {id}"))?;
        }
    }
    datalib_etl::read_marks::delete(tx, ids).await
}

/// Delete `email_id`'s `.eml` edges but `keep`, with their sidecar rows
/// and their problems; every one when `keep` is `None`.
async fn delete_eml_edges_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    email_id: &str,
    keep: Option<&str>,
) -> Result<()> {
    sql!(
        "email.delete_problems_of_email_blobs",
        "DELETE FROM problems INDEXED BY problems_by_scope \
         WHERE scope_kind = ?1 AND scope_key IN \
         (SELECT 'email_blobs:' || id FROM email_blobs INDEXED BY email_blobs_by_email_id \
           WHERE email_id = ?2 AND id IS NOT ?3)"
    )
    .query()
    .bind(datalib_problems::ScopeKind::Entity.as_str())
    .bind(email_id)
    .bind(keep)
    .execute(&mut **tx)
    .await
    .with_context(|| format!("delete the problems of the .eml edges of email {email_id}"))?;
    for sql in [
        sql!(
            "email.delete_email_blobs_bookkeeping",
            "DELETE FROM email_blobs_bookkeeping
              WHERE id IN (SELECT id FROM email_blobs INDEXED BY email_blobs_by_email_id
                            WHERE email_id = ?1 AND id IS NOT ?2)"
        ),
        sql!(
            "email.delete_email_blobs",
            "DELETE FROM email_blobs INDEXED BY email_blobs_by_email_id
              WHERE email_id = ?1 AND id IS NOT ?2"
        ),
    ] {
        sql.query()
            .bind(email_id)
            .bind(keep)
            .execute(&mut **tx)
            .await
            .with_context(|| format!("delete the .eml edges of email {email_id}"))?;
    }
    Ok(())
}

/// An email names one `.eml`, the one last written for it: an mbox or
/// Takeout message relabeled in Gmail comes back with other bytes, as the
/// labels are in them. Deletes every other edge of each row's email.
pub async fn drop_superseded_eml_edges_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    rows: &[EmlBlobRow],
) -> Result<()> {
    for row in rows {
        delete_eml_edges_in_tx(tx, &row.email_id, Some(&row.id)).await?;
    }
    Ok(())
}

/// Write `.eml` edges, each the one edge of its email. One that holds bytes
/// is upserted; one without (a body skipped or failed) is added only where
/// no row holds bytes for it already, since a failed read is not news that
/// the bytes changed.
pub async fn write_eml_edges_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    rows: &[EmlBlobRow],
) -> Result<()> {
    let holding: Vec<EmlBlobRow> = rows
        .iter()
        .filter(|r| r.blake3.is_some())
        .cloned()
        .collect();
    bulk_upsert_entity_in_tx(tx, &holding).await?;
    for row in rows.iter().filter(|r| r.blake3.is_none()) {
        sql!(
            "email.insert_empty_eml_edge",
            "INSERT INTO email_blobs (id, email_id, blob_id, blake3) VALUES (?, ?, ?, NULL)
             ON CONFLICT(id) DO NOTHING"
        )
        .query()
        .bind(&row.id)
        .bind(&row.email_id)
        .bind(&row.blob_id)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("write the empty .eml edge {}", row.id))?;
    }
    drop_superseded_eml_edges_in_tx(tx, rows).await
}

// Email join-table refresh

/// Refresh the two email-side join tables (`email_mailboxes`,
/// `email_keywords`) for one email. Delete-then-insert because the
/// join tables mirror current upstream state — anything we
/// previously had for this id that's no longer present must
/// disappear.
pub async fn refresh_email_joins(tx: &mut Transaction<'_, Sqlite>, row: &EmailRow) -> Result<()> {
    let email_id = row.id();

    sql!(
        "email.clear_mailboxes_of_email",
        "DELETE FROM email_mailboxes WHERE email_id = ?"
    )
    .query()
    .bind(email_id)
    .execute(&mut **tx)
    .await
    .with_context(|| format!("clear email_mailboxes {email_id}"))?;
    let mbox_rows: Vec<EmailMailboxRow> = row
        .mailbox_ids()
        .iter()
        .map(|m| EmailMailboxRow::new(email_id, m))
        .collect();
    bulk_upsert_entity_in_tx(tx, &mbox_rows)
        .await
        .with_context(|| format!("insert email_mailboxes {email_id}"))?;

    sql!(
        "email.clear_keywords_of_email",
        "DELETE FROM email_keywords WHERE email_id = ?"
    )
    .query()
    .bind(email_id)
    .execute(&mut **tx)
    .await
    .with_context(|| format!("clear email_keywords {email_id}"))?;
    let kw_rows: Vec<EmailKeywordRow> = row
        .keywords()
        .iter()
        .map(|k| EmailKeywordRow::new(email_id, k))
        .collect();
    bulk_upsert_entity_in_tx(tx, &kw_rows)
        .await
        .with_context(|| format!("insert email_keywords {email_id}"))?;

    Ok(())
}

// Loaded shapes (consumed by render)

#[derive(Debug, Clone)]
pub struct LoadedEmail {
    pub id: String,
    pub account_id: String,
    pub thread_id: String,
    pub blob_id: String,
    pub message_id: Option<String>,
    pub in_reply_to: Option<String>,
    pub references: Option<String>,
    pub received_at: Option<String>,
    pub sent_at: Option<String>,
    pub size: Option<i64>,
    pub subject: Option<String>,
    /// Serialized JSON of the From/To/Cc header(s) as
    /// `[{name?, email}, …]`. Same shape on the JMAP path and the
    /// mbox path. Render uses these for cheap header rendering
    /// without paying for a full mail-parser pass on the headers.
    pub from_json: Option<String>,
    pub to_json: Option<String>,
    pub cc_json: Option<String>,
    pub has_attachment: bool,
}

/// One attachment part extracted from a `.eml` at parse time.
#[derive(Debug, Clone)]
pub struct LoadedAttachment {
    pub part_id: String,
    pub blob_id: String,
    pub name: Option<String>,
    pub content_type: Option<String>,
    pub size: Option<i64>,
    pub disposition: Option<String>,
    pub cid: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct EmailJoins {
    pub mailboxes: HashMap<String, Vec<String>>,
    pub keywords: HashMap<String, Vec<String>>,
    /// Per-email attachment parts, filled by the render's
    /// `extract_attachments_from_emls` from the mail-parsed `.eml`. Not
    /// loaded from a DB table.
    pub attachments: HashMap<String, Vec<LoadedAttachment>>,
}

/// Bag passed to render's sync render path. Attachment bytes are
/// loaded per render unit as a [`BlobBundle`] by `render::parse`, not
/// here.
#[derive(Clone, Default)]
pub struct LoadedRaw {
    pub accounts: Vec<Value>,
    pub mailboxes: Vec<Value>,
    pub threads: Vec<Value>,
    pub emails: Vec<LoadedEmail>,
    pub joins: EmailJoins,
}

/// Synchronous loader for tests / ad-hoc callers that want every
/// entity table at once. Production render calls
/// `datalib_etl_email_render::render::parse::open` instead.
pub fn block_on_load_all(db_path: &Path) -> Result<LoadedRaw> {
    let path = db_path.to_path_buf();
    tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(async move {
            let db = RawDb::open(&path).await?;
            Ok::<_, anyhow::Error>(LoadedRaw {
                accounts: db.load_accounts().await?,
                mailboxes: db.load_mailboxes().await?,
                threads: db.load_threads().await?,
                emails: db.load_emails().await?,
                joins: db.load_email_joins().await?,
            })
        })
    })
}

// Tests

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingest::schema_raw::{AccountRow, EmailRow, MailboxRow};
    use datalib_etl::bulk::bulk_upsert_in_tx;
    use datalib_time::IsoOffsetTimestamp;
    use serde_json::json;

    use datalib_sql::test_sql;
    async fn tmp_db() -> (tempfile::TempDir, RawDb) {
        let d = tempfile::tempdir().unwrap();
        let db = RawDb::open(&d.path().join("j.doltlite_db")).await.unwrap();
        (d, db)
    }

    fn now() -> IsoOffsetTimestamp {
        IsoOffsetTimestamp::now_local()
    }

    async fn bulk<T: datalib_etl::bulk::BulkUpsertable>(db: &RawDb, rows: &[T]) {
        if rows.is_empty() {
            return;
        }
        let mut tx = db.pool().begin().await.unwrap();
        bulk_upsert_in_tx(&mut tx, rows, &now()).await.unwrap();
        tx.commit().await.unwrap();
    }

    async fn upsert_email(db: &RawDb, row: &EmailRow) {
        let mut tx = db.pool().begin().await.unwrap();
        bulk_upsert_in_tx(&mut tx, std::slice::from_ref(row), &now())
            .await
            .unwrap();
        refresh_email_joins(&mut tx, row).await.unwrap();
        tx.commit().await.unwrap();
    }

    #[tokio::test]
    async fn account_round_trips() {
        let (_d, db) = tmp_db().await;
        let row = AccountRow::from_jmap_payload(
            "A1",
            &json!({"name": "thad@fastmail.com", "isPersonal": true}),
        )
        .unwrap();
        bulk(&db, &[row]).await;
        let accts = db.load_accounts().await.unwrap();
        assert_eq!(accts.len(), 1);
        assert_eq!(accts[0]["name"], "thad@fastmail.com");
    }

    #[tokio::test]
    async fn mailbox_round_trips_and_filters_by_account() {
        let (_d, db) = tmp_db().await;
        let rows = vec![
            MailboxRow::from_jmap_payload(
                "A1",
                &json!({"id": "M1", "name": "Inbox", "role": "inbox"}),
            )
            .unwrap(),
            MailboxRow::from_jmap_payload(
                "A1",
                &json!({"id": "M2", "name": "Sent", "role": "sent"}),
            )
            .unwrap(),
            MailboxRow::from_jmap_payload("A2", &json!({"id": "M3", "name": "Inbox"})).unwrap(),
        ];
        bulk(&db, &rows).await;
        assert_eq!(db.load_mailboxes().await.unwrap().len(), 3);
        let a1 = db.mailbox_names("A1").await.unwrap();
        assert_eq!(
            a1.into_iter().collect::<Vec<_>>(),
            vec![
                ("M1".to_string(), "Inbox".to_string()),
                ("M2".to_string(), "Sent".to_string())
            ]
        );
    }

    /// A store an older build wrote, with the mailbox counts as columns
    /// and in the content payload, opens on the first rung: the columns
    /// are gone, the payload keeps everything but the counts, and the
    /// rest of the store is untouched.
    #[tokio::test]
    async fn the_first_rung_takes_the_counts_out_of_the_mailbox_row() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("j.doltlite_db");
        {
            let ddl = full_ddl();
            let ddl: Vec<&str> = ddl.iter().map(String::as_str).collect();
            let pool = dr::open(&path, &ddl).await.unwrap();
            for sql in [
                test_sql!("ALTER TABLE mailboxes ADD COLUMN total_emails INTEGER NULL"),
                test_sql!("ALTER TABLE mailboxes ADD COLUMN unread_emails INTEGER NULL"),
                test_sql!("ALTER TABLE emails ADD COLUMN blob_id TEXT NOT NULL DEFAULT ''"),
                test_sql!("INSERT INTO mailboxes (id, payload, account_id, name, role, total_emails, unread_emails)
                 VALUES ('M1', jsonb('{\"id\":\"M1\",\"name\":\"Inbox\",\"totalEmails\":42,\"unreadEmails\":3,\"totalThreads\":40}'),
                         'A1', 'Inbox', 'inbox', 42, 3)"),
            ] {
                sql.query().execute(&pool).await.unwrap();
            }
            dr::commit_run(&pool, "an older build's rows")
                .await
                .unwrap();
            pool.close().await;
        }

        let db = RawDb::open(&path).await.expect("the rung carries it");
        let payload: String = test_sql!("SELECT json(payload) FROM mailboxes")
            .query_scalar()
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&payload).unwrap(),
            json!({"id": "M1", "name": "Inbox"})
        );
        let columns: Vec<String> = test_sql!("SELECT name FROM pragma_table_info('mailboxes')")
            .query_scalar()
            .fetch_all(db.pool())
            .await
            .unwrap();
        assert!(!columns.iter().any(|c| c.contains("emails")), "{columns:?}");
        let version: String =
            test_sql!("SELECT value FROM _datalib_meta WHERE key = 'schema_version'")
                .query_scalar()
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(version, super::LADDER.len().to_string());
        db.close().await;
    }

    /// The fourth rung drops `threads_by_account`, whose random thread
    /// ids made every checkpoint keep a page per thread written (#1259),
    /// and keeps the threads.
    #[tokio::test]
    async fn the_fourth_rung_drops_the_thread_account_index() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("j.doltlite_db");
        {
            let ddl = full_ddl();
            let ddl: Vec<&str> = ddl.iter().map(String::as_str).collect();
            let pool = dr::open(&path, &ddl).await.unwrap();
            for sql in [
                test_sql!("CREATE INDEX threads_by_account ON threads(account_id)"),
                test_sql!("ALTER TABLE emails ADD COLUMN blob_id TEXT NOT NULL DEFAULT ''"),
                test_sql!("INSERT INTO threads (id, payload, account_id) VALUES ('T1', jsonb('{}'), 'A1')"),
                test_sql!("UPDATE _datalib_meta SET value = '3' WHERE key = 'schema_version'"),
            ] {
                sql
                .query()
                .execute(&pool)
                .await
                .unwrap();
            }
            dr::commit_run(&pool, "the third rung's rows")
                .await
                .unwrap();
            pool.close().await;
        }

        let db = RawDb::open(&path)
            .await
            .expect("the fourth rung carries it");
        let index: Option<String> =
            test_sql!("SELECT name FROM sqlite_master WHERE name = 'threads_by_account'")
                .query_scalar()
                .fetch_optional(db.pool())
                .await
                .unwrap();
        assert_eq!(index, None);
        let threads: Vec<String> = test_sql!("SELECT id FROM threads")
            .query_scalar()
            .fetch_all(db.pool())
            .await
            .unwrap();
        assert_eq!(threads, ["T1"]);
        db.close().await;
    }

    /// The eighth rung: every email of a store an older build wrote gets a
    /// read mark, read where it had `$seen`; `$seen` leaves the keyword
    /// rows and the payload and `UNREAD` the Gmail label ids, and every
    /// other keyword and label stays.
    #[tokio::test]
    async fn the_eighth_rung_moves_seen_into_read_marks() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("j.doltlite_db");
        {
            let ddl: Vec<String> = full_ddl()
                .into_iter()
                .filter(|sql| !sql.contains("read_marks"))
                .collect();
            let ddl: Vec<&str> = ddl.iter().map(String::as_str).collect();
            let pool = dr::open(&path, &ddl).await.unwrap();
            for sql in [
                test_sql!("ALTER TABLE emails ADD COLUMN blob_id TEXT NOT NULL DEFAULT ''"),
                test_sql!(
                    r#"INSERT INTO emails (id, payload, account_id, thread_id, blob_id, label_ids) VALUES
                   ('E1', jsonb('{"id":"E1","keywords":{"$flagged":true,"$seen":true},"mailboxIds":{"M1":true}}'),
                    'A1', 'T1', 'B1', '["INBOX","STARRED"]'),
                   ('E2', jsonb('{"id":"E2","keywords":{"$important":true},"mailboxIds":{"M1":true}}'),
                    'A1', 'T1', 'B2', '["IMPORTANT","INBOX","UNREAD"]'),
                   ('E3', jsonb('{"id":"E3","keywords":{"$seen":true}}'), 'A1', 'T2', 'B3', NULL)"#
                ),
                test_sql!(
                    r#"INSERT INTO email_keywords (id, email_id, keyword) VALUES
                   ('E1#$flagged', 'E1', '$flagged'), ('E1#$seen', 'E1', '$seen'),
                   ('E2#$important', 'E2', '$important'), ('E3#$seen', 'E3', '$seen')"#
                ),
                test_sql!("UPDATE _datalib_meta SET value = '7' WHERE key = 'schema_version'"),
            ] {
                sql.query().execute(&pool).await.unwrap();
            }
            dr::commit_run(&pool, "the seventh rung's rows")
                .await
                .unwrap();
            pool.close().await;
        }

        let db = RawDb::open(&path)
            .await
            .expect("the eighth rung carries it");
        use datalib_etl::read_marks::ReadMark::Read;
        let marks = datalib_etl::read_marks::load(db.pool()).await.unwrap();
        assert_eq!(
            marks.into_iter().collect::<Vec<_>>(),
            vec![
                ("E1".to_string(), Read(true)),
                ("E2".to_string(), Read(false)),
                ("E3".to_string(), Read(true)),
            ]
        );
        let keywords: Vec<String> = test_sql!("SELECT id FROM email_keywords ORDER BY id")
            .query_scalar()
            .fetch_all(db.pool())
            .await
            .unwrap();
        assert_eq!(keywords, ["E1#$flagged", "E2#$important"]);
        let rows: Vec<(String, String, Option<String>)> =
            test_sql!("SELECT id, json(payload), label_ids FROM emails ORDER BY id")
                .query_as()
                .fetch_all(db.pool())
                .await
                .unwrap();
        assert_eq!(
            rows,
            vec![
                (
                    "E1".into(),
                    r#"{"id":"E1","keywords":{"$flagged":true},"mailboxIds":{"M1":true}}"#.into(),
                    Some(r#"["INBOX","STARRED"]"#.into())
                ),
                (
                    "E2".into(),
                    r#"{"id":"E2","keywords":{"$important":true},"mailboxIds":{"M1":true}}"#.into(),
                    Some(r#"["IMPORTANT","INBOX"]"#.into())
                ),
                ("E3".into(), r#"{"id":"E3","keywords":{}}"#.into(), None),
            ]
        );
        db.close().await;
    }

    /// What the eighth rung leaves of a payload is what a download writes
    /// for the same envelope, byte for byte, so the first sync after it
    /// rewrites no email.
    #[tokio::test]
    async fn a_payload_the_eighth_rung_strips_is_the_one_a_download_writes() {
        let envelope = json!({
            "id": "E1", "blobId": "B1", "threadId": "T1",
            "keywords": {"$flagged": true, "$seen": true},
            "mailboxIds": {"M1": true},
            "subject": "Caf\u{e9} \"quoted\" \\ \u{1} tab\t",
        });
        let (_d, db) = tmp_db().await;
        let migrated: Vec<u8> =
            test_sql!(r#"SELECT jsonb(json(jsonb_remove(jsonb(?), '$.keywords."$seen"')))"#)
                .query_scalar()
                .bind(serde_json::to_string(&envelope).unwrap())
                .fetch_one(db.pool())
                .await
                .unwrap();
        let row = EmailRow::from_jmap_envelope("A", &envelope).unwrap();
        let fresh: Vec<u8> = test_sql!("SELECT jsonb(?)")
            .query_scalar()
            .bind(&row.id_and_payload.payload)
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(migrated, fresh);
        db.close().await;
    }

    /// The ninth rung, on a store whose `read_marks` predates the column: a
    /// `$muted` keyword becomes a mark and leaves the row, what nothing has
    /// said stays NULL, and an mbox is read again for its labels.
    #[tokio::test]
    async fn the_ninth_rung_moves_muted_into_read_marks() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("j.doltlite_db");
        {
            let ddl: Vec<String> = full_ddl();
            let ddl: Vec<&str> = ddl.iter().map(String::as_str).collect();
            let pool = dr::open(&path, &ddl).await.unwrap();
            for sql in [
                test_sql!("ALTER TABLE read_marks DROP COLUMN muted"),
                test_sql!("ALTER TABLE emails ADD COLUMN blob_id TEXT NOT NULL DEFAULT ''"),
                test_sql!(r#"INSERT INTO emails (id, payload, account_id, thread_id, blob_id) VALUES
                   ('E1', jsonb('{"id":"E1","keywords":{"$flagged":true,"$muted":true}}'), 'A1', 'T1', 'B1'),
                   ('E2', jsonb('{"id":"E2","keywords":{}}'), 'A1', 'T2', 'B2')"#),
                test_sql!(r#"INSERT INTO email_keywords (id, email_id, keyword) VALUES
                   ('E1#$flagged', 'E1', '$flagged'), ('E1#$muted', 'E1', '$muted')"#),
                test_sql!("INSERT INTO read_marks (id, read) VALUES ('E1', 1), ('E2', 0)"),
                test_sql!("INSERT INTO ingested_files (scope, rel_path, blake3, size_bytes, last_finished_at_utc, tz_offset)
                 VALUES ('email/mbox_read', '', 'h', 1, '2026-01-01T00:00:00Z', '+00:00'),
                        ('email/takeout_seed', '', 'h', 1, '2026-01-01T00:00:00Z', '+00:00')"),
                test_sql!("UPDATE _datalib_meta SET value = '8' WHERE key = 'schema_version'"),
            ] {
                sql.query().execute(&pool).await.unwrap();
            }
            dr::commit_run(&pool, "the eighth rung's rows")
                .await
                .unwrap();
            pool.close().await;
        }

        let db = RawDb::open(&path).await.expect("the ninth rung carries it");
        let marks: Vec<(String, Option<i64>)> =
            test_sql!("SELECT id, muted FROM read_marks ORDER BY id")
                .query_as()
                .fetch_all(db.pool())
                .await
                .unwrap();
        assert_eq!(
            marks,
            [("E1".to_string(), Some(1)), ("E2".to_string(), None)]
        );
        let keywords: Vec<String> = test_sql!("SELECT keyword FROM email_keywords")
            .query_scalar()
            .fetch_all(db.pool())
            .await
            .unwrap();
        assert_eq!(keywords, ["$flagged"]);
        let payload: String = test_sql!("SELECT json(payload) FROM emails WHERE id = 'E1'")
            .query_scalar()
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(payload, r#"{"id":"E1","keywords":{"$flagged":true}}"#);
        let stamps: Vec<String> = test_sql!("SELECT scope FROM ingested_files")
            .query_scalar()
            .fetch_all(db.pool())
            .await
            .unwrap();
        assert_eq!(stamps, ["email/takeout_seed"]);
        db.close().await;
    }

    /// The tenth rung, on a store an older build wrote: a label keyed by
    /// the sha256 of its name moves to its blake3 id, with its bookkeeping,
    /// its join rows and each email's `mailboxIds`; a JMAP mailbox, and a
    /// name-keyed row whose id is not the sha256 of its name, stay.
    #[tokio::test]
    async fn the_tenth_rung_rekeys_name_keyed_labels_by_blake3() {
        use datalib_sql::{test_sql_id, Sql};
        // `printf 'mbox:A1:Inbox' | shasum -a 256`, its first 12 bytes.
        let old = "mbox-631cf3be873a03c0fa2cd173";
        let new = crate::ingest::labels::mailbox_id("A1", "Inbox");
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("j.doltlite_db");
        {
            let ddl: Vec<String> = full_ddl();
            let ddl: Vec<&str> = ddl.iter().map(String::as_str).collect();
            let pool = dr::open(&path, &ddl).await.unwrap();
            let rows = format!(
                r#"INSERT INTO mailboxes (id, payload, account_id, name, role) VALUES
                   ('{old}', jsonb('{{"id":"{old}","name":"Inbox","role":"inbox"}}'), 'A1', 'Inbox', 'inbox'),
                   ('mbox-0000', jsonb('{{"id":"mbox-0000","name":"Odd"}}'), 'A1', 'Odd', NULL),
                   ('M1', jsonb('{{"id":"M1","name":"Work"}}'), 'A1', 'Work', NULL)"#
            );
            let bookkeeping = format!(
                "INSERT INTO mailboxes_bookkeeping (id, attempt_count) VALUES ('{old}', 0), ('M1', 0)"
            );
            let emails = format!(
                r#"INSERT INTO emails (id, payload, account_id, thread_id, blob_id) VALUES
                   ('E1', jsonb('{{"id":"E1","mailboxIds":{{"{old}":true,"M1":true}}}}'), 'A1', 'T1', 'B1'),
                   ('E2', jsonb('{{"id":"E2","mailboxIds":{{"M1":true}}}}'), 'A1', 'T2', 'B2')"#
            );
            let joins = format!(
                "INSERT INTO email_mailboxes (id, email_id, mailbox_id) VALUES
                 ('E1#{old}', 'E1', '{old}'), ('E1#M1', 'E1', 'M1'), ('E2#M1', 'E2', 'M1')"
            );
            let blob_id =
                "ALTER TABLE emails ADD COLUMN blob_id TEXT NOT NULL DEFAULT ''".to_string();
            for text in [rows, bookkeeping, blob_id, emails, joins] {
                Sql::dynamic(test_sql_id!(), text)
                    .query()
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            test_sql!("UPDATE _datalib_meta SET value = '9' WHERE key = 'schema_version'")
                .query()
                .execute(&pool)
                .await
                .unwrap();
            dr::commit_run(&pool, "the ninth rung's rows")
                .await
                .unwrap();
            pool.close().await;
        }

        let db = RawDb::open(&path).await.expect("the tenth rung carries it");
        let strings = |sql: Sql| {
            let pool = db.pool().clone();
            async move { sql.query_scalar::<String>().fetch_all(&pool).await.unwrap() }
        };
        let mut want = vec!["M1".to_string(), "mbox-0000".to_string(), new.clone()];
        want.sort();
        assert_eq!(
            strings(test_sql!("SELECT id FROM mailboxes ORDER BY id")).await,
            want
        );
        assert_eq!(
            strings(test_sql!(
                "SELECT payload ->> '$.id' FROM mailboxes WHERE name = 'Inbox'"
            ))
            .await,
            std::slice::from_ref(&new)
        );
        let mut want = vec!["M1".to_string(), new.clone()];
        want.sort();
        assert_eq!(
            strings(test_sql!(
                "SELECT id FROM mailboxes_bookkeeping ORDER BY id"
            ))
            .await,
            want
        );
        let mut want = vec![
            "E1#M1".to_string(),
            format!("E1#{new}"),
            "E2#M1".to_string(),
        ];
        want.sort();
        assert_eq!(
            strings(test_sql!(
                "SELECT id FROM email_mailboxes WHERE id = email_id || '#' || mailbox_id ORDER BY id"
            ))
            .await,
            want
        );
        assert_eq!(
            strings(test_sql!(
                "SELECT json(payload -> '$.mailboxIds') FROM emails ORDER BY id"
            ))
            .await,
            [
                format!(r#"{{"M1":true,"{new}":true}}"#),
                r#"{"M1":true}"#.to_string()
            ]
        );
        db.close().await;
    }

    /// The thirteenth rung keeps the `.eml` edge each email's `blob_id`
    /// names and deletes the one a relabel left behind, with its sidecar
    /// row and its problem, then drops the column.
    #[tokio::test]
    async fn the_thirteenth_rung_keeps_one_eml_edge_per_email() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("m.doltlite_db");
        {
            let ddl = full_ddl();
            let ddl: Vec<&str> = ddl.iter().map(String::as_str).collect();
            let pool = dr::open(&path, &ddl).await.unwrap();
            for sql in [
                test_sql!("ALTER TABLE emails ADD COLUMN blob_id TEXT NOT NULL DEFAULT ''"),
                test_sql!(
                    "INSERT INTO emails (id, payload, account_id, thread_id, blob_id) VALUES
                     ('E1', jsonb('{\"id\":\"E1\",\"blobId\":\"B2\"}'), 'A1', 'T1', 'B2'),
                     ('E2', jsonb('{\"id\":\"E2\",\"blobId\":\"B3\"}'), 'A1', 'T2', 'B3')"
                ),
                test_sql!(
                    "INSERT INTO email_blobs (id, email_id, blob_id, blake3) VALUES
                     ('E1#B1', 'E1', 'B1', NULL), ('E1#B2', 'E1', 'B2', NULL),
                     ('E2#B3', 'E2', 'B3', NULL)"
                ),
                test_sql!("UPDATE _datalib_meta SET value = '12' WHERE key = 'schema_version'"),
            ] {
                sql.query().execute(&pool).await.unwrap();
            }
            let mut tx = pool.begin().await.unwrap();
            let now = IsoOffsetTimestamp::now_local();
            for id in ["E1#B1", "E2#B3"] {
                dr::record_object_skipped(
                    &mut tx,
                    "email_blobs",
                    id,
                    datalib_problems::Reason::OverSizeLimit,
                    "over the cap",
                    &now,
                )
                .await
                .unwrap();
            }
            tx.commit().await.unwrap();
            dr::commit_run(&pool, "the twelfth rung's rows")
                .await
                .unwrap();
            pool.close().await;
        }

        let db = RawDb::open(&path)
            .await
            .expect("the thirteenth rung carries it");
        let strings = |sql: datalib_sql::Sql| {
            let pool = db.pool().clone();
            async move { sql.query_scalar::<String>().fetch_all(&pool).await.unwrap() }
        };
        assert_eq!(
            strings(test_sql!("SELECT id FROM email_blobs ORDER BY id")).await,
            ["E1#B2", "E2#B3"]
        );
        assert_eq!(
            strings(test_sql!(
                "SELECT id FROM email_blobs_bookkeeping ORDER BY id"
            ))
            .await,
            ["E2#B3"]
        );
        assert_eq!(
            strings(test_sql!(
                "SELECT scope_key FROM problems ORDER BY scope_key"
            ))
            .await,
            ["email_blobs:E2#B3"]
        );
        assert!(
            strings(test_sql!(
                "SELECT name FROM pragma_table_info('emails') WHERE name = 'blob_id'"
            ))
            .await
            .is_empty(),
            "the column is gone"
        );
        let loaded = db.load_emails().await.unwrap();
        let blobs: Vec<&str> = loaded.iter().map(|e| e.blob_id.as_str()).collect();
        assert_eq!(blobs, ["B2", "B3"], "the payload names the blob");
        db.close().await;
    }

    /// The fourteenth rung has every mbox read again, so its messages are
    /// stored without their labels header; a Takeout seed, which never
    /// rewrites an email it holds, is left alone.
    #[tokio::test]
    async fn the_fourteenth_rung_reads_every_mbox_again() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("m.doltlite_db");
        {
            let ddl = full_ddl();
            let ddl: Vec<&str> = ddl.iter().map(String::as_str).collect();
            let pool = dr::open(&path, &ddl).await.unwrap();
            for sql in [
                test_sql!("INSERT INTO ingested_files (scope, rel_path, blake3, size_bytes, last_finished_at_utc, tz_offset)
                 VALUES ('email/mbox_read', 'all.mbox', 'h', 1, '2026-01-01T00:00:00Z', '+00:00'),
                        ('email/takeout_seed', 'all.mbox', 'h', 1, '2026-01-01T00:00:00Z', '+00:00')"),
                test_sql!("UPDATE _datalib_meta SET value = '13' WHERE key = 'schema_version'"),
            ] {
                sql.query().execute(&pool).await.unwrap();
            }
            dr::commit_run(&pool, "the thirteenth rung's rows")
                .await
                .unwrap();
            pool.close().await;
        }

        let db = RawDb::open(&path)
            .await
            .expect("the fourteenth rung carries it");
        let stamps: Vec<String> = test_sql!("SELECT scope FROM ingested_files")
            .query_scalar()
            .fetch_all(db.pool())
            .await
            .unwrap();
        assert_eq!(stamps, ["email/takeout_seed"]);
        db.close().await;
    }

    /// An email that goes takes its read mark with it.
    #[tokio::test]
    async fn deleting_an_email_deletes_its_read_mark() {
        use datalib_etl::read_marks::{self, ReadMarkRow};
        let (_d, db) = tmp_db().await;
        let mut tx = db.pool().begin().await.unwrap();
        read_marks::write(
            &mut tx,
            &[
                ReadMarkRow::read("E1", true),
                ReadMarkRow::read("E2", false),
            ],
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        db.delete_emails(&["E1".to_string()]).await.unwrap();
        let marks = read_marks::load(db.pool()).await.unwrap();
        assert_eq!(marks.keys().collect::<Vec<_>>(), ["E2"]);
        db.close().await;
    }

    #[tokio::test]
    async fn email_round_trips_with_joins() {
        let (_d, db) = tmp_db().await;
        let payload = json!({
            "id": "E1",
            "blobId": "B-eml-1",
            "threadId": "T1",
            "messageId": ["<abc@example.com>"],
            "receivedAt": "2026-01-01T00:00:00Z",
            "sentAt": "2026-01-01T00:00:00Z",
            "size": 1234,
            "subject": "Hello",
            "from": [{"name": "Alice", "email": "a@x.test"}],
            "hasAttachment": true,
            "mailboxIds": {"M1": true, "M2": true},
            "keywords": {"$seen": true, "$flagged": true},
            "attachments": [
                {"partId": "2", "blobId": "B-att-1", "name": "doc.pdf",
                 "type": "application/pdf", "size": 999, "disposition": "attachment"}
            ],
        });
        let row = EmailRow::from_jmap_envelope("A1", &payload).expect("from_payload");
        upsert_email(&db, &row).await;

        let loaded = db.load_emails().await.unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, "E1");
        assert_eq!(loaded[0].thread_id, "T1");
        assert_eq!(loaded[0].blob_id, "B-eml-1");
        assert_eq!(loaded[0].subject.as_deref(), Some("Hello"));

        let joins = db.load_email_joins().await.unwrap();
        let mut mboxes = joins.mailboxes["E1"].clone();
        mboxes.sort();
        assert_eq!(mboxes, vec!["M1", "M2"]);
        assert_eq!(joins.keywords["E1"], vec!["$flagged"]);
    }

    /// Re-upserting an email with a different set of keywords drops the
    /// old ones — the join table mirrors current upstream state, never
    /// accumulates.
    #[tokio::test]
    async fn email_join_refresh_drops_stale_entries() {
        let (_d, db) = tmp_db().await;
        let mut payload = json!({
            "id": "E1", "blobId": "B", "threadId": "T",
            "mailboxIds": {"M1": true},
            "keywords": {"$important": true},
        });
        upsert_email(&db, &EmailRow::from_jmap_envelope("A", &payload).unwrap()).await;
        payload["keywords"] = json!({"$flagged": true});
        payload["mailboxIds"] = json!({"M2": true});
        upsert_email(&db, &EmailRow::from_jmap_envelope("A", &payload).unwrap()).await;
        let joins = db.load_email_joins().await.unwrap();
        assert_eq!(joins.mailboxes["E1"], vec!["M2"]);
        assert_eq!(joins.keywords["E1"], vec!["$flagged"]);
    }

    /// Hard-delete cascades: the email row, its joins and its bookkeeping all
    /// go. CAS bytes are untouched, verified by inserting a `cas_objects` row
    /// directly, deleting the owning email, and checking the bytes survive.
    #[tokio::test]
    async fn delete_email_cascades_to_joins_and_bookkeeping() {
        let (_d, db) = tmp_db().await;
        let p = json!({
            "id": "E1", "blobId": "B-eml", "threadId": "T",
            "mailboxIds": {"M1": true},
            "keywords": {"$seen": true},
            "attachments": [{"partId": "1", "blobId": "B-att"}],
        });
        upsert_email(&db, &EmailRow::from_jmap_envelope("A", &p).unwrap()).await;
        // Insert an entry in the sibling CAS directly so we can prove
        // it survives.
        let stashed = db.cas().put(b"raw", Some("message/rfc822")).await.unwrap();

        db.delete_emails(&["E1".to_string()]).await.unwrap();

        assert!(db.load_emails().await.unwrap().is_empty());
        let joins = db.load_email_joins().await.unwrap();
        assert!(!joins.mailboxes.contains_key("E1"));
        assert!(!joins.keywords.contains_key("E1"));
        let bk_count: i64 = test_sql!("SELECT count(*) FROM emails_bookkeeping WHERE id = 'E1'")
            .query_scalar()
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(bk_count, 0);
        // CAS untouched.
        let cas_bytes: Option<Vec<u8>> =
            test_sql!("SELECT bytes FROM cas_objects WHERE blake3 = ?")
                .query_scalar()
                .bind(&stashed)
                .fetch_optional(db.cas().pool())
                .await
                .unwrap();
        assert_eq!(cas_bytes.as_deref(), Some(&b"raw"[..]));
    }

    #[tokio::test]
    async fn payload_stored_as_jsonb_blob() {
        let (_d, db) = tmp_db().await;
        let row =
            MailboxRow::from_jmap_payload("A1", &json!({"id": "M1", "name": "Inbox"})).unwrap();
        bulk(&db, &[row]).await;
        let t: String = test_sql!("SELECT typeof(payload) FROM mailboxes WHERE id='M1'")
            .query_scalar()
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(t, "blob", "payload should be JSONB-encoded BLOB");
    }

    #[tokio::test]
    async fn state_token_round_trips() {
        let (_d, db) = tmp_db().await;
        assert!(db.load_state("A1", "Email").await.unwrap().is_none());
        db.save_state("A1", "Email", "state-token-xyz")
            .await
            .unwrap();
        assert_eq!(
            db.load_state("A1", "Email").await.unwrap().as_deref(),
            Some("state-token-xyz"),
        );
        // Namespaced — other type/account don't leak.
        assert!(db.load_state("A1", "Mailbox").await.unwrap().is_none());
        assert!(db.load_state("A2", "Email").await.unwrap().is_none());
    }
}
