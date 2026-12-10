//! Doltlite-backed raw store for the Claude provider: what the store
//! lists for the attachment loop, the sweep markers that say when a
//! listing is due, and how a fetched record is written in the
//! transaction the loop hands over. The loop (`datalib_etl_web::owed`)
//! records what is held; nothing here stamps a record done on its own.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result};
use serde_json::Value;
use sqlx::sqlite::SqlitePool;
use sqlx::{Row, Sqlite, Transaction};

use datalib_etl::blob_cas::CasEdgeRow as _;
use datalib_etl::bulk::{bulk_upsert_entity_in_tx, bulk_upsert_in_tx};
use datalib_etl::doltlite_raw::{self as dr, WirePayload};
use datalib_etl::prune::Scope;
use datalib_etl::sweep::{self, Sweeps};
use datalib_etl_claude_config::WhenDeletedUpstream;
use datalib_etl_web::owed::{self, Listed};
use datalib_time::IsoOffsetTimestamp;

use super::schema_raw::{
    full_ddl, ClaudeRemoteMediaRow, ConversationAttachmentRow, ConversationRow, CoworkEventRow,
    CoworkSessionRow, ProjectDocRow, ProjectRow, ATTACHMENTS, CONVERSATIONS_BY_ORG, COWORK_EVENTS,
    COWORK_SESSIONS, COWORK_SESSIONS_BY_ORG, LADDER, PROJECTS, REMOTE_MEDIA,
};
use datalib_sql::{sql, Sql};

pub use datalib_etl::doltlite_raw::db_path_for;

datalib_etl::raw_db!(pub RawDb: CasEntityStore, full_ddl(), LADDER);

/// One conversation as the detail endpoint answered it, ready to store:
/// the payload canonicalized, and the file objects its messages name.
#[derive(Debug, Clone)]
pub struct Conversation {
    pub uuid: String,
    pub org_uuid: String,
    pub org_name: String,
    pub name: Option<String>,
    pub updated_at: Option<String>,
    pub payload: String,
    /// `chat_messages[].files[]`, each `file_uuid` once.
    pub files: Vec<Value>,
}

/// One project as the listing names it, ready to store.
#[derive(Debug, Clone)]
pub struct ProjectUpsert {
    pub uuid: String,
    pub org_uuid: String,
    pub org_name: String,
    pub name: Option<String>,
    pub updated_at: Option<String>,
    pub payload: String,
}

const SWEEPS: Sweeps = Sweeps::new("claude");

impl RawDb {
    // ── users and orgs ───────────────────────────────────────────────

    pub async fn has_any_user(&self) -> Result<bool> {
        let row = sql!("claude.has_any_user", "SELECT 1 FROM users LIMIT 1")
            .query()
            .fetch_optional(self.pool())
            .await
            .context("has_any_user")?;
        Ok(row.is_some())
    }

    /// How long before `now` the sweep `key` last completed. `now` is the
    /// run's pinned now: the answer decides whether a listing is
    /// requested at all.
    pub async fn sweep_age(
        &self,
        key: &str,
        now: &IsoOffsetTimestamp,
    ) -> Result<Option<chrono::Duration>> {
        SWEEPS.age(self.pool(), key, now).await
    }

    /// How long before `now` each project's docs were last listed, by
    /// project, for every project whose docs a listing has held: its
    /// `project_docs_listings` sidecar is stamped by every listing.
    pub async fn project_docs_sweep_ages(
        &self,
        now: &IsoOffsetTimestamp,
    ) -> Result<HashMap<String, chrono::Duration>> {
        let rows: Vec<(String, String)> = sql!(
            "claude.list_project_docs_listing_ages",
            "SELECT id, fetched_at_utc FROM project_docs_listings_bookkeeping \
             WHERE fetched_at_utc IS NOT NULL"
        )
        .query_as()
        .fetch_all(self.pool())
        .await
        .context("select when each project's docs were listed")?;
        let mut out = HashMap::with_capacity(rows.len());
        for (project, stamp) in rows {
            out.insert(project, sweep::age_of(&stamp, now)?);
        }
        Ok(out)
    }

    pub async fn record_sweep(&self, key: &str, now: &IsoOffsetTimestamp) -> Result<()> {
        let mut tx = self.pool().begin().await.context("begin sweep tx")?;
        record_sweep_in_tx(&mut tx, key, now).await?;
        tx.commit().await.context("commit sweep tx")
    }

    /// The orgs listed, and the marker that says when to list them
    /// again, in one transaction: a marker never stands over a listing
    /// that did not land.
    pub async fn store_orgs(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        rows: &[super::schema_raw::OrgRow],
        now: &IsoOffsetTimestamp,
    ) -> Result<()> {
        bulk_upsert_in_tx(tx, rows, now).await?;
        record_sweep_in_tx(tx, super::ORGS_SWEEP_KEY, now).await
    }

    /// The `orgs` rows we already have, as raw payloads — what a warm
    /// [`Self::sweep_age`] hit serves instead of re-listing upstream.
    pub async fn load_orgs(&self) -> Result<Vec<Value>> {
        dr::load_payloads(self.pool(), "orgs").await
    }

    pub async fn load_users(&self) -> Result<Vec<Value>> {
        dr::load_payloads(self.pool(), "users").await
    }

    pub async fn first_user_uuid(&self) -> Result<Option<String>> {
        first_user_uuid_from(self.pool()).await
    }

    // ── projects ───────────────────────────────────────────────────

    /// Each project's metadata, held at its `updated_at`. A project held
    /// at the version listed is not written: the listing is the content.
    pub async fn store_projects(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        rows: &[ProjectUpsert],
        now: &IsoOffsetTimestamp,
    ) -> Result<()> {
        let built: Vec<ProjectRow> = rows
            .iter()
            .map(|p| ProjectRow {
                id_and_payload: WirePayload {
                    id: p.uuid.clone(),
                    payload: p.payload.clone(),
                },
                org_uuid: Some(p.org_uuid.clone()),
                org_name: Some(p.org_name.clone()),
                name: p.name.clone(),
                updated_at: p.updated_at.clone(),
            })
            .collect();
        bulk_upsert_entity_in_tx(tx, &built).await?;
        for p in rows {
            owed::hold(tx, PROJECTS, &p.uuid, p.updated_at.as_deref(), now).await?;
        }
        Ok(())
    }

    /// One project's knowledge docs, listed whole: the docs, the
    /// project's `project_docs_listings` row, and the marker that says
    /// when to list them again. A doc the listing no longer names keeps
    /// its row: project deletions are not mirrored.
    pub async fn store_project_docs(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        project_uuid: &str,
        docs: &[Value],
        now: &IsoOffsetTimestamp,
    ) -> Result<usize> {
        let mut rows: Vec<ProjectDocRow> = Vec::with_capacity(docs.len());
        for doc in docs {
            let Some(id) = doc.get("uuid").and_then(Value::as_str) else {
                continue;
            };
            rows.push(ProjectDocRow {
                id_and_payload: WirePayload {
                    id: id.to_string(),
                    payload: serde_json::to_string(doc).context("serialize project doc")?,
                },
                project_uuid: Some(project_uuid.to_string()),
                file_name: doc
                    .get("file_name")
                    .and_then(Value::as_str)
                    .map(String::from),
                created_at: doc
                    .get("created_at")
                    .and_then(Value::as_str)
                    .map(String::from),
            });
        }
        bulk_upsert_in_tx(tx, &rows, now).await?;
        sql!(
            "claude.insert_project_docs_listing",
            "INSERT OR IGNORE INTO project_docs_listings (id) VALUES (?)"
        )
        .query()
        .bind(project_uuid)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("list the docs of {project_uuid}"))?;
        Ok(rows.len())
    }

    pub async fn load_projects(&self) -> Result<Vec<LoadedProject>> {
        load_projects_from(self.pool()).await
    }

    pub async fn load_project_docs(&self) -> Result<Vec<LoadedProjectDoc>> {
        load_project_docs_from(self.pool()).await
    }

    // ── conversations ──────────────────────────────────────────────

    /// A conversation, and the attachment edges for the files it names:
    /// an edge is listed by the conversation, and its bytes are what the
    /// attachment loop owes. The conversation was fetched whole, so its
    /// edges are the files it names and no other.
    pub async fn store_conversation(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        c: &Conversation,
    ) -> Result<()> {
        let row = ConversationRow {
            id_and_payload: WirePayload {
                id: c.uuid.clone(),
                payload: c.payload.clone(),
            },
            org_uuid: Some(c.org_uuid.clone()),
            org_name: Some(c.org_name.clone()),
            name: c.name.clone(),
            updated_at: c.updated_at.clone(),
        };
        bulk_upsert_entity_in_tx(tx, &[row]).await?;
        datalib_etl::remote_media::list_json::<ClaudeRemoteMediaRow>(
            tx,
            &c.uuid,
            &[&c.payload],
            true,
        )
        .await?;
        list_attachments_in_tx(tx, &c.uuid, &c.files).await
    }

    /// claude.ai no longer has the conversation: its row and its edges
    /// go. The loop takes the sidecar and the problem rows.
    pub async fn delete_conversation(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        uuid: &str,
    ) -> Result<()> {
        delete_edges_of(tx, &[uuid.to_string()]).await?;
        sql!(
            "claude.delete_conversation",
            "DELETE FROM conversations WHERE id = ?"
        )
        .query()
        .bind(uuid)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("delete conversation {uuid}"))?;
        Ok(())
    }
}

/// The attachment edges of `owner` (a conversation or a Cowork task),
/// one per file it names and no other: an edge is listed by its owner,
/// and its bytes are what the attachment loop owes.
async fn list_attachments_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &str,
    files: &[Value],
) -> Result<()> {
    let mut keep: HashSet<String> = HashSet::new();
    for file_uuid in files.iter().filter_map(file_uuid_of) {
        let id = ConversationAttachmentRow::pk_recipe(owner, file_uuid);
        sql!(
            "claude.insert_attachment_edge",
            "INSERT INTO claude_attachments (id, owner_id, name, blake3) \
             VALUES (?, ?, ?, NULL) ON CONFLICT(id) DO NOTHING"
        )
        .query()
        .bind(&id)
        .bind(owner)
        .bind(file_uuid)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("list attachment {id}"))?;
        sql!(
            "claude.insert_attachment_bookkeeping",
            "INSERT INTO claude_attachments_bookkeeping (id, attempt_count) VALUES (?, 0) \
             ON CONFLICT(id) DO NOTHING"
        )
        .query()
        .bind(&id)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("list attachment {id} in its sidecar"))?;
        keep.insert(id);
    }
    let by = ConversationAttachmentRow::OWNED_BY;
    datalib_etl::prune::prune_scope_in_tx(
        tx,
        ATTACHMENTS,
        Scope::by(by.index, &[(by.column, owner)]),
        &keep,
    )
    .await?;
    Ok(())
}

impl RawDb {
    /// Every attachment a stored conversation or Cowork task names, at
    /// the version its owner is held at: the bytes are owed once per
    /// fetch of the owner, and a file claude.ai no longer serves is asked
    /// for again only when the owner changes.
    pub async fn attachments_listed(&self) -> Result<Vec<Listed>> {
        let rows: Vec<(String, Option<String>)> = sql!(
            "claude.list_attachments_with_held_version",
            "SELECT a.id, coalesce(b.held_version, c.held_version) FROM claude_attachments a \
             LEFT JOIN conversations_bookkeeping b ON b.id = a.owner_id \
             LEFT JOIN cowork_sessions_bookkeeping c ON c.id = a.owner_id \
             ORDER BY a.owner_id, a.name"
        )
        .query_as()
        .fetch_all(self.pool())
        .await
        .context("list the attachments")?;
        Ok(rows
            .into_iter()
            .map(|(id, version)| Listed::new(id, version))
            .collect())
    }

    /// The bytes the CAS holds for a file under any conversation, by
    /// their hash: a file's bytes never change, so one landed under one
    /// conversation is not fetched for another.
    pub async fn blake3_of_file(&self, file_uuid: &str) -> Result<Option<String>> {
        sql!(
            "claude.find_blake3_by_file_uuid",
            "SELECT blake3 FROM claude_attachments INDEXED BY claude_attachments_by_name \
             WHERE name = ? AND blake3 IS NOT NULL LIMIT 1"
        )
        .query_scalar()
        .bind(file_uuid)
        .fetch_optional(self.pool())
        .await
        .context("look a file up in the attachment edges")
    }

    /// An edge's bytes landed in the CAS under `blake3`.
    pub async fn store_blob(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        edge_id: &str,
        blake3: &str,
    ) -> Result<()> {
        sql!(
            "claude.update_attachment_blake3",
            "UPDATE claude_attachments SET blake3 = ? WHERE id = ?"
        )
        .query()
        .bind(blake3)
        .bind(edge_id)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("record the bytes of {edge_id}"))?;
        Ok(())
    }

    /// This org's conversations that a **complete** listing of that org
    /// did not name: deleted with their attachment edges and the fetch
    /// problems of both, or, with `keep_local_copy`, kept and counted.
    /// Answers `(deleted, kept)`.
    ///
    /// Scoped to one `org_uuid`, and that scope is load-bearing twice over.
    /// An org whose listing 403'd was never enumerated, so it must not be
    /// passed here at all. And rows with a NULL `org_uuid` are the ones
    /// the `export` method ingested — the two methods share this store, and
    /// an API sync has no standing to say an export's conversations are
    /// gone.
    ///
    /// `/chat_conversations` is a single unpaginated GET, so if claude.ai
    /// ever starts capping it the symptom is a large prune rather than an
    /// error. That is what `prune::record`'s WARN is for — and why the rows
    /// go to history rather than away.
    pub async fn prune_org_conversations(
        &self,
        org_uuid: &str,
        keep: &HashSet<String>,
        when: WhenDeletedUpstream,
    ) -> Result<(usize, usize)> {
        let held: i64 = sql!(
            "claude.count_org_conversations",
            "SELECT COUNT(*) FROM conversations INDEXED BY conversations_org WHERE org_uuid = ?"
        )
        .query_scalar()
        .bind(org_uuid)
        .fetch_one(self.pool())
        .await
        .context("count org conversations for prune")?;
        let unlisted = self
            .prune_conversations_in(
                Scope::by(CONVERSATIONS_BY_ORG, &[("org_uuid", org_uuid)]),
                keep,
                when,
            )
            .await?;
        let collection = format!("claude org {org_uuid} conversations");
        datalib_etl::prune::record(&collection, held as usize, unlisted.deleted.len());
        datalib_etl::prune::record_kept(&collection, unlisted.kept.len());
        Ok((unlisted.deleted.len(), unlisted.kept.len()))
    }

    /// Delete the stubs of conversations whose every fetch failed — no
    /// payload, so no org — that no listing names any more. Only for a
    /// caller every org of which listed completely: a stub belongs to
    /// whichever org listed it, and nothing records which.
    pub async fn prune_unlisted_stubs(&self, listed: &HashSet<String>) -> Result<usize> {
        let stubs: Vec<String> = sql!(
            "claude.list_conversation_stubs",
            "SELECT id FROM conversations INDEXED BY conversations_org WHERE org_uuid IS NULL AND payload IS NULL"
        )
        .query_scalar()
        .fetch_all(self.pool())
        .await
        .context("list conversation stubs")?;
        let gone: HashSet<&String> = stubs.iter().filter(|id| !listed.contains(*id)).collect();
        if gone.is_empty() {
            return Ok(0);
        }
        let keep: HashSet<String> = sql!(
            "claude.list_conversation_ids",
            "SELECT id FROM conversations"
        )
        .query_scalar::<String>()
        .fetch_all(self.pool())
        .await
        .context("list conversation ids")?
        .into_iter()
        .filter(|id| !gone.contains(id))
        .collect();
        // A stub holds nothing to keep, so it goes whatever
        // `when_deleted_upstream` says.
        let n = self
            .prune_conversations_in(Scope::All, &keep, WhenDeletedUpstream::DeleteLocalCopy)
            .await?
            .deleted
            .len();
        datalib_etl::prune::record("claude conversation stubs", stubs.len(), n);
        Ok(n)
    }

    async fn prune_conversations_in(
        &self,
        scope: Scope<'_>,
        keep: &HashSet<String>,
        when: WhenDeletedUpstream,
    ) -> Result<datalib_etl::prune::Unlisted> {
        let mut tx = self.pool().begin().await.context("begin prune tx")?;
        let unlisted =
            datalib_etl::prune::follow_deletions_in_tx(&mut tx, when, "conversations", scope, keep)
                .await?;
        delete_edges_of(&mut tx, &unlisted.deleted).await?;
        tx.commit().await.context("commit prune tx")?;
        Ok(unlisted)
    }

    /// The conversation as stored, `None` for one never fetched.
    pub async fn load_conversation_payload(&self, id: &str) -> Result<Option<Value>> {
        let payload: Option<Option<String>> = sql!(
            "claude.read_conversation_payload",
            "SELECT json(payload) FROM conversations WHERE id = ?"
        )
        .query_scalar()
        .bind(id)
        .fetch_optional(self.pool())
        .await
        .context("select one conversation")?;
        payload
            .flatten()
            .map(|s| serde_json::from_str(&s).context("parse a stored conversation"))
            .transpose()
    }

    /// The org a stored conversation or Cowork task was fetched from;
    /// `None` for a conversation the bulk export filed, which names no
    /// org.
    pub async fn org_of_conversation(&self, id: &str) -> Result<Option<String>> {
        let org: Option<Option<String>> = sql!(
            "claude.find_org_of_conversation_or_task",
            "SELECT org_uuid FROM conversations WHERE id = ?1 \
                 UNION ALL SELECT org_uuid FROM cowork_sessions WHERE id = ?1 LIMIT 1"
        )
        .query_scalar()
        .bind(id)
        .fetch_optional(self.pool())
        .await
        .context("select one conversation's org")?;
        Ok(org.flatten())
    }

    pub async fn load_conversations(&self) -> Result<Vec<LoadedConversation>> {
        load_conversations_from(self.pool()).await
    }

    // ── Cowork tasks ───────────────────────────────────────────────

    /// A Cowork task and its whole log: the log was read whole, so an
    /// event it no longer has goes.
    pub async fn store_cowork_session(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        s: &CoworkSession,
    ) -> Result<()> {
        let row = CoworkSessionRow {
            id_and_payload: WirePayload {
                id: s.id.clone(),
                payload: serde_json::to_string(&s.session).context("serialize cowork session")?,
            },
            org_uuid: Some(s.org_uuid.clone()),
            org_name: Some(s.org_name.clone()),
            title: s
                .session
                .get("title")
                .and_then(Value::as_str)
                .map(String::from),
            last_event_at: s
                .session
                .get("last_event_at")
                .and_then(Value::as_str)
                .map(String::from),
        };
        bulk_upsert_entity_in_tx(tx, &[row]).await?;
        let mut events: Vec<CoworkEventRow> = Vec::with_capacity(s.events.len());
        for e in &s.events {
            events.push(CoworkEventRow {
                id_and_payload: WirePayload {
                    id: super::cowork::event_key(&s.id, e),
                    payload: serde_json::to_string(e).context("serialize cowork event")?,
                },
                session_id: s.id.clone(),
                sequence_num: super::cowork::sequence_of(e),
            });
        }
        bulk_upsert_entity_in_tx(tx, &events).await?;
        let keep: Vec<&str> = events
            .iter()
            .map(|e| e.id_and_payload.id.as_str())
            .collect();
        sql!(
            "claude.delete_cowork_events_the_session_no_longer_has",
            "DELETE FROM cowork_events INDEXED BY sqlite_autoindex_cowork_events_1 \
             WHERE session_id = ? AND id NOT IN (SELECT value FROM json_each(?))"
        )
        .query()
        .bind(&s.id)
        .bind(serde_json::to_string(&keep)?)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("prune the events of cowork session {}", s.id))?;
        let payloads: Vec<&str> = events
            .iter()
            .map(|e| e.id_and_payload.payload.as_str())
            .collect();
        datalib_etl::remote_media::list_json::<ClaudeRemoteMediaRow>(tx, &s.id, &payloads, true)
            .await?;
        list_attachments_in_tx(tx, &s.id, &super::cowork::files_of(&s.events)).await
    }

    /// The files a stored Cowork task's person attached, for the
    /// attachment loop.
    pub async fn cowork_files(&self, id: &str) -> Result<Vec<Value>> {
        let payloads: Vec<String> = sql!(
            "claude.list_cowork_task_event_payloads",
            "SELECT json(payload) FROM cowork_events WHERE session_id = ? AND payload IS NOT NULL"
        )
        .query_scalar()
        .bind(id)
        .fetch_all(self.pool())
        .await
        .context("load one cowork task's events")?;
        let events = payloads
            .iter()
            .map(|p| serde_json::from_str(p).context("parse a stored cowork event"))
            .collect::<Result<Vec<Value>>>()?;
        Ok(super::cowork::files_of(&events))
    }

    /// claude.ai no longer has the task: its row and its log go.
    pub async fn delete_cowork_session(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        id: &str,
    ) -> Result<()> {
        delete_cowork_events_of(tx, &[id.to_string()]).await?;
        delete_edges_of(tx, &[id.to_string()]).await?;
        sql!(
            "claude.delete_cowork_session",
            "DELETE FROM cowork_sessions WHERE id = ?"
        )
        .query()
        .bind(id)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("delete cowork session {id}"))?;
        Ok(())
    }

    /// This org's Cowork tasks a complete listing of it did not name:
    /// deleted with their logs, or kept with `keep_local_copy`. A task
    /// claude.ai turns into a chat leaves the listing too, and is then
    /// mirrored as that chat. Answers `(deleted, kept)`.
    pub async fn prune_org_cowork(
        &self,
        org_uuid: &str,
        keep: &HashSet<String>,
        when: WhenDeletedUpstream,
    ) -> Result<(usize, usize)> {
        let held: i64 = sql!(
            "claude.count_org_cowork_sessions",
            "SELECT COUNT(*) FROM cowork_sessions INDEXED BY cowork_sessions_by_org WHERE org_uuid = ?"
        )
        .query_scalar()
        .bind(org_uuid)
        .fetch_one(self.pool())
        .await
        .context("count org cowork sessions for prune")?;
        let mut tx = self.pool().begin().await.context("begin cowork prune tx")?;
        let unlisted = datalib_etl::prune::follow_deletions_in_tx(
            &mut tx,
            when,
            COWORK_SESSIONS,
            Scope::by(COWORK_SESSIONS_BY_ORG, &[("org_uuid", org_uuid)]),
            keep,
        )
        .await?;
        delete_cowork_events_of(&mut tx, &unlisted.deleted).await?;
        delete_edges_of(&mut tx, &unlisted.deleted).await?;
        tx.commit().await.context("commit cowork prune tx")?;
        let collection = format!("claude org {org_uuid} cowork sessions");
        datalib_etl::prune::record(&collection, held as usize, unlisted.deleted.len());
        datalib_etl::prune::record_kept(&collection, unlisted.kept.len());
        Ok((unlisted.deleted.len(), unlisted.kept.len()))
    }
}

/// One Cowork task as fetched, ready to store.
#[derive(Debug, Clone)]
pub struct CoworkSession {
    pub id: String,
    pub org_uuid: String,
    pub org_name: String,
    /// The session, canonicalized.
    pub session: Value,
    pub events: Vec<Value>,
}

/// One Cowork task as it sits between download and render: the session
/// and its log in order.
#[derive(Debug, Clone)]
pub struct LoadedCoworkSession {
    pub id: String,
    pub org_uuid: Option<String>,
    pub org_name: Option<String>,
    pub session: Value,
    pub events: Vec<Value>,
}

/// Every stored Cowork task, without its log: [`load_cowork_events_into`]
/// reads the log of the ones a render wants.
pub async fn load_cowork_sessions_from(pool: &SqlitePool) -> Result<Vec<LoadedCoworkSession>> {
    let rows = sql!(
        "claude.load_cowork_sessions",
        "SELECT id, org_uuid, org_name, json(payload) AS payload FROM cowork_sessions \
          WHERE payload IS NOT NULL ORDER BY id"
    )
    .query()
    .fetch_all(pool)
    .await
    .context("load cowork sessions")?;
    let mut sessions = Vec::with_capacity(rows.len());
    for r in &rows {
        let session = row_payload(r, COWORK_SESSIONS)?;
        sessions.push(LoadedCoworkSession {
            id: r.try_get("id")?,
            org_uuid: r.try_get("org_uuid")?,
            org_name: r.try_get("org_name")?,
            session,
            events: Vec::new(),
        });
    }
    Ok(sessions)
}

/// The logs of `sessions`, in order. `session_id` leads the table's key,
/// so each session's events are one range of the store.
pub const LOAD_COWORK_EVENTS_SQL: Sql = sql!(
    "claude.load_cowork_events_for_sessions",
    "SELECT id, session_id, json(payload) AS payload FROM cowork_events \
      WHERE session_id IN (SELECT value FROM json_each(?1)) AND payload IS NOT NULL \
      ORDER BY session_id, sequence_num, id"
);

pub async fn load_cowork_events_into(
    pool: &SqlitePool,
    sessions: &mut [LoadedCoworkSession],
) -> Result<()> {
    let ids: Vec<&str> = sessions.iter().map(|s| s.id.as_str()).collect();
    let events = LOAD_COWORK_EVENTS_SQL
        .query()
        .bind(serde_json::to_string(&ids)?)
        .fetch_all(pool)
        .await
        .context("load cowork events")?;
    let at: HashMap<String, usize> = sessions
        .iter()
        .enumerate()
        .map(|(i, s)| (s.id.clone(), i))
        .collect();
    for r in &events {
        let session_id: String = r.try_get("session_id")?;
        let Some(&i) = at.get(&session_id) else {
            continue;
        };
        sessions[i].events.push(row_payload(r, COWORK_EVENTS)?);
    }
    Ok(())
}

pub(crate) async fn record_sweep_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    key: &str,
    now: &IsoOffsetTimestamp,
) -> Result<()> {
    SWEEPS.record(&mut **tx, key, now).await
}

/// The `file_uuid` of one `chat_messages[].files[]` object.
pub fn file_uuid_of(file: &Value) -> Option<&str> {
    file.get("file_uuid").and_then(Value::as_str)
}

/// Every `chat_messages[].files[]` object the conversation names, each
/// `file_uuid` once.
pub fn files_of(conv: &Value) -> Vec<Value> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<Value> = Vec::new();
    let Some(messages) = conv.get("chat_messages").and_then(Value::as_array) else {
        return out;
    };
    for msg in messages {
        let Some(files) = msg.get("files").and_then(Value::as_array) else {
            continue;
        };
        for f in files {
            if let Some(id) = file_uuid_of(f) {
                if seen.insert(id.to_string()) {
                    out.push(f.clone());
                }
            }
        }
    }
    out
}

/// One project as it sits between download and render.
#[derive(Debug, Clone)]
pub struct LoadedProject {
    pub id: String,
    pub org_uuid: Option<String>,
    pub org_name: Option<String>,
    pub payload: Value,
}

/// One knowledge document, with its owning project surfaced out of the
/// payload so render can group docs into render units without re-parsing every one.
#[derive(Debug, Clone)]
pub struct LoadedProjectDoc {
    pub id: String,
    pub project_uuid: String,
    pub payload: Value,
}

pub async fn load_conversations_from(pool: &SqlitePool) -> Result<Vec<LoadedConversation>> {
    let rows = sql!(
        "claude.load_conversations",
        "SELECT id, org_uuid, org_name, json(payload) AS payload FROM conversations \
          WHERE payload IS NOT NULL ORDER BY id"
    )
    .query()
    .fetch_all(pool)
    .await
    .context("load_conversations")?;
    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        let payload = row_payload(r, "conversations")?;
        out.push(LoadedConversation {
            id: r.try_get("id").unwrap_or_default(),
            org_uuid: r.try_get("org_uuid")?,
            org_name: r.try_get("org_name")?,
            payload,
        });
    }
    Ok(out)
}

pub async fn first_user_uuid_from(pool: &SqlitePool) -> Result<Option<String>> {
    let row = sql!(
        "claude.find_first_user_id",
        "SELECT id FROM users ORDER BY id LIMIT 1"
    )
    .query()
    .fetch_optional(pool)
    .await
    .context("first_user_uuid")?;
    row.map(|r| r.try_get::<String, _>("id"))
        .transpose()
        .context("users id")
}

pub async fn load_projects_from(pool: &SqlitePool) -> Result<Vec<LoadedProject>> {
    let rows = sql!(
        "claude.load_projects",
        "SELECT id, org_uuid, org_name, json(payload) AS payload FROM projects \
          WHERE payload IS NOT NULL ORDER BY id"
    )
    .query()
    .fetch_all(pool)
    .await
    .context("load_projects")?;
    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        let payload = row_payload(r, "projects")?;
        out.push(LoadedProject {
            id: r.try_get("id").unwrap_or_default(),
            org_uuid: r.try_get("org_uuid")?,
            org_name: r.try_get("org_name")?,
            payload,
        });
    }
    Ok(out)
}

pub async fn load_project_docs_from(pool: &SqlitePool) -> Result<Vec<LoadedProjectDoc>> {
    let rows = sql!(
        "claude.load_project_docs",
        "SELECT id, project_uuid, json(payload) AS payload FROM project_docs \
          WHERE payload IS NOT NULL AND project_uuid IS NOT NULL ORDER BY id"
    )
    .query()
    .fetch_all(pool)
    .await
    .context("load_project_docs")?;
    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        let payload = row_payload(r, "project_docs")?;
        let project_uuid: String = r.try_get("project_uuid")?;
        out.push(LoadedProjectDoc {
            id: r.try_get("id").unwrap_or_default(),
            project_uuid,
            payload,
        });
    }
    Ok(out)
}

/// `None` only for a SQL `NULL`; a payload that does not parse is an
/// error naming the row.
fn row_payload(r: &sqlx::sqlite::SqliteRow, table: &str) -> Result<Value> {
    let id = || r.try_get::<String, _>("id").unwrap_or_default();
    let s: Option<String> = r.try_get("payload").context("payload column")?;
    let s = s.with_context(|| format!("{table} {}: the payload is NULL", id()))?;
    serde_json::from_str(&s)
        .with_context(|| format!("{table} {}: the payload does not parse", id()))
}

#[derive(Debug, Clone)]
pub struct LoadedConversation {
    pub id: String,
    /// Owning Anthropic organization, or `None`.
    pub org_uuid: Option<String>,
    pub org_name: Option<String>,
    pub payload: Value,
}

#[derive(Clone, Default)]
pub struct LoadedRaw {
    pub users: Vec<Value>,
    pub first_user_uuid: Option<String>,
    pub conversations: Vec<LoadedConversation>,
}

/// Synchronous helper for tests that want a snapshot of every entity
/// table at a fixed point in time. Production render uses
/// `datalib_etl_claude_render::render::parse::parse(..., last_render_hash)` instead;
/// this one ignores the cursor and loads everything. Attachment bytes
/// are NOT loaded here — tests that need them load a `BlobBundle`
/// via `BlobBundle::load_many(...)` directly.
pub fn block_on_load_all(db_path: &Path) -> Result<LoadedRaw> {
    let path = db_path.to_path_buf();
    tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(async move {
            let db = RawDb::open(&path).await?;
            let loaded = async {
                Ok::<_, anyhow::Error>(LoadedRaw {
                    users: db.load_users().await?,
                    first_user_uuid: db.first_user_uuid().await?,
                    conversations: db.load_conversations().await?,
                })
            }
            .await;
            // Closed, not dropped: the caller opens this store again next,
            // and a connection still closing is a writer still holding it.
            db.close().await;
            loaded
        })
    })
}

/// Deletes every event of `sessions`. An event comes inside its
/// session's fetch, so it has no sidecar and no problem of its own.
async fn delete_cowork_events_of(
    tx: &mut Transaction<'_, Sqlite>,
    sessions: &[String],
) -> Result<()> {
    sql!(
        "claude.delete_cowork_events_of_sessions",
        "DELETE FROM cowork_events INDEXED BY sqlite_autoindex_cowork_events_1 \
         WHERE session_id IN (SELECT value FROM json_each(?))"
    )
    .query()
    .bind(serde_json::to_string(sessions)?)
    .execute(&mut **tx)
    .await
    .context("delete the events of cowork sessions")?;
    Ok(())
}

/// Deletes the attachment and remote-media edges of `owners`, which go.
pub(super) async fn delete_edges_of(
    tx: &mut Transaction<'_, Sqlite>,
    owners: &[String],
) -> Result<()> {
    for (table, by) in [
        (ATTACHMENTS, ConversationAttachmentRow::OWNED_BY),
        (REMOTE_MEDIA, ClaudeRemoteMediaRow::OWNED_BY),
    ] {
        datalib_etl::prune::delete_owned_in_tx(tx, table, by, owners).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingest::schema_raw::{OrgRow, UserRow};
    use datalib_etl::bulk::bulk_upsert_in_tx;
    use datalib_etl::doltlite_raw::WirePayload;
    use serde_json::json;

    use datalib_sql::test_sql;
    fn now() -> datalib_time::IsoOffsetTimestamp {
        datalib_time::parse_strict("2026-06-11T00:00:00-07:00").unwrap()
    }

    fn later(minutes: i64) -> datalib_time::IsoOffsetTimestamp {
        datalib_time::IsoOffsetTimestamp::try_from(
            now().inner() + chrono::Duration::minutes(minutes),
        )
        .unwrap()
    }

    fn make_user(id: &str, email: &str, name: &str) -> UserRow {
        UserRow {
            id_and_payload: WirePayload {
                id: id.into(),
                payload: serde_json::to_string(
                    &json!({"uuid": id, "email_address": email, "full_name": name}),
                )
                .unwrap(),
            },
            email: Some(email.into()),
            full_name: Some(name.into()),
        }
    }

    fn make_org(id: &str, name: &str) -> OrgRow {
        OrgRow {
            id_and_payload: WirePayload {
                id: id.into(),
                payload: serde_json::to_string(&json!({"uuid": id, "name": name})).unwrap(),
            },
            name: Some(name.into()),
        }
    }

    #[tokio::test]
    async fn user_and_org_round_trip() {
        let d = tempfile::tempdir().unwrap();
        let db = RawDb::open(&d.path().join("a.doltlite_db")).await.unwrap();
        {
            let mut tx = db.pool().begin().await.unwrap();
            bulk_upsert_in_tx(&mut tx, &[make_user("u1", "x@y", "X")], &now())
                .await
                .unwrap();
            bulk_upsert_in_tx(&mut tx, &[make_org("org-a", "A Org")], &now())
                .await
                .unwrap();
            tx.commit().await.unwrap();
        }
        assert_eq!(db.first_user_uuid().await.unwrap(), Some("u1".into()));
    }

    /// A cold store has no marker, so `fetch` still makes the live
    /// `/organizations` call — which is what keeps that call working as a
    /// credential preflight on the run where a bad credential is likely.
    /// A stored payload that would not parse read as no row, so render
    /// lost the conversation without a word. `1e999` passes SQLite's
    /// `json()` and overflows serde_json's f64.
    #[tokio::test]
    async fn a_conversation_that_does_not_parse_is_an_error() {
        let d = tempfile::tempdir().unwrap();
        let db = RawDb::open(&d.path().join("a.doltlite_db")).await.unwrap();
        test_sql!(r#"INSERT INTO conversations (id, payload) VALUES ('c0', '{"uuid": "c0"}')"#)
            .query()
            .execute(db.pool())
            .await
            .unwrap();
        let loaded = load_conversations_from(db.pool()).await.unwrap();
        let ids: Vec<&str> = loaded.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["c0"]);
        assert_eq!(loaded[0].payload["uuid"], "c0");

        test_sql!(r#"INSERT INTO conversations (id, payload) VALUES ('c1', '{"uuid": "c1", "warp": 1e999}')"#).query()
        .execute(db.pool())
        .await
        .unwrap();
        let err = load_conversations_from(db.pool()).await.unwrap_err();
        assert!(format!("{err:#}").contains("conversations c1"), "{err:#}");
    }

    #[tokio::test]
    async fn sweep_age_is_none_before_any_sweep() {
        let d = tempfile::tempdir().unwrap();
        let db = RawDb::open(&d.path().join("a.doltlite_db")).await.unwrap();
        assert!(
            db.sweep_age("orgs", &now()).await.unwrap().is_none(),
            "a store that never completed a sweep must report no marker"
        );
    }

    /// After recording, the marker is fresh — so a warm store serves the
    /// stored rows instead of re-listing.
    #[tokio::test]
    async fn recorded_sweep_is_fresh_and_serves_stored_orgs() {
        let d = tempfile::tempdir().unwrap();
        let db = RawDb::open(&d.path().join("a.doltlite_db")).await.unwrap();
        {
            let mut tx = db.pool().begin().await.unwrap();
            db.store_orgs(&mut tx, &[make_org("org-a", "A Org")], &now())
                .await
                .unwrap();
            tx.commit().await.unwrap();
        }

        let age = db
            .sweep_age("orgs", &later(5))
            .await
            .unwrap()
            .expect("marker recorded");
        assert_eq!(age, chrono::Duration::minutes(5));
        assert!(
            age < super::super::ORGS_TTL,
            "a just-recorded sweep must be inside the TTL"
        );
        assert_eq!(
            db.load_orgs().await.unwrap().len(),
            1,
            "the warm path must be able to serve the stored orgs"
        );
    }

    /// Re-recording moves the marker rather than inserting a second row —
    /// the `ON CONFLICT` upsert. A duplicate would make `sweep_age`'s
    /// single-row read arbitrary.
    #[tokio::test]
    async fn record_sweep_is_idempotent() {
        let d = tempfile::tempdir().unwrap();
        let db = RawDb::open(&d.path().join("a.doltlite_db")).await.unwrap();
        db.record_sweep("orgs", &now()).await.unwrap();
        db.record_sweep("orgs", &now()).await.unwrap();
        let n: i64 =
            test_sql!("SELECT COUNT(*) FROM sync_scope_state WHERE scope = 'claude:sweep:orgs'")
                .query_scalar()
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(n, 1, "expected exactly one marker row, got {n}");
    }

    /// The marker is namespaced per provider and per key, so it can share
    /// `sync_scope_state` with slack's markers and with the real resume
    /// cursors without collisions.
    #[tokio::test]
    async fn sweep_keys_are_namespaced() {
        let d = tempfile::tempdir().unwrap();
        let db = RawDb::open(&d.path().join("a.doltlite_db")).await.unwrap();
        db.record_sweep("orgs", &now()).await.unwrap();
        assert!(db.sweep_age("orgs", &now()).await.unwrap().is_some());
        assert!(
            db.sweep_age("something-else", &now())
                .await
                .unwrap()
                .is_none(),
            "an unrelated key must not see the orgs marker"
        );
    }

    /// A project's docs listing is as old as its sidecar's stamp, which
    /// holding the listing writes; nothing else records it.
    #[tokio::test]
    async fn a_docs_listing_is_aged_by_its_sidecar() {
        let d = tempfile::tempdir().unwrap();
        let db = RawDb::open(&d.path().join("a.doltlite_db")).await.unwrap();
        let mut tx = db.pool().begin().await.unwrap();
        datalib_etl_web::owed::hold(
            &mut tx,
            crate::ingest::schema_raw::PROJECT_DOCS_LISTINGS,
            "p-1",
            Some("v1"),
            &now(),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let ages = db.project_docs_sweep_ages(&later(5)).await.unwrap();
        assert_eq!(
            ages.into_iter().collect::<Vec<_>>(),
            [("p-1".to_string(), chrono::Duration::minutes(5))]
        );
        let markers: i64 = test_sql!("SELECT COUNT(*) FROM sync_scope_state")
            .query_scalar()
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(markers, 0);
    }

    /// A sweep's age is measured from the run's now, not the wall clock:
    /// whether `/organizations` is asked for again must be the same on
    /// every replay of a run.
    #[tokio::test]
    async fn sweep_age_is_measured_from_the_runs_now() {
        let d = tempfile::tempdir().unwrap();
        let db = RawDb::open(&d.path().join("a.doltlite_db")).await.unwrap();
        db.record_sweep("orgs", &now()).await.unwrap();
        let age = db.sweep_age("orgs", &later(7 * 60)).await.unwrap().unwrap();
        assert!(age > super::super::ORGS_TTL, "{age}");
    }

    /// A conversation whose every fetch failed is an id-only stub with a
    /// problem row. One no listing names any more goes, problem and all;
    /// one still listed, and anything with a payload, stays.
    #[tokio::test]
    async fn an_unlisted_stub_goes_with_its_problem() {
        let d = tempfile::tempdir().unwrap();
        let db = RawDb::open(&d.path().join("a.doltlite_db")).await.unwrap();
        let mut tx = db.pool().begin().await.unwrap();
        for id in ["stub-gone", "stub-listed"] {
            dr::record_object_error(&mut tx, "conversations", id, "HTTP 500", &now())
                .await
                .unwrap();
        }
        tx.commit().await.unwrap();
        test_sql!("INSERT INTO conversations (id, payload) VALUES ('exported', jsonb('{}'))")
            .query()
            .execute(db.pool())
            .await
            .unwrap();
        let listed: HashSet<String> = ["stub-listed".to_string()].into_iter().collect();
        assert_eq!(db.prune_unlisted_stubs(&listed).await.unwrap(), 1);
        let ids: Vec<String> = test_sql!("SELECT id FROM conversations ORDER BY id")
            .query_scalar()
            .fetch_all(db.pool())
            .await
            .unwrap();
        assert_eq!(ids, ["exported", "stub-listed"]);
        let problems: Vec<String> = test_sql!("SELECT scope_key FROM problems ORDER BY scope_key")
            .query_scalar()
            .fetch_all(db.pool())
            .await
            .unwrap();
        assert_eq!(problems, ["conversations:stub-listed"]);
    }

    fn conversation(uuid: &str, files: &[&str]) -> Conversation {
        Conversation {
            uuid: uuid.into(),
            org_uuid: "org-a".into(),
            org_name: "A".into(),
            name: Some(uuid.into()),
            updated_at: Some("2026-01-01T00:00:00Z".into()),
            payload: json!({"uuid": uuid}).to_string(),
            files: files
                .iter()
                .map(|f| json!({"file_uuid": f, "preview_url": format!("/api/files/{f}/preview")}))
                .collect(),
        }
    }

    /// A conversation's edges are the files it names: a refetch that
    /// drops one drops its edge, an edge whose bytes landed keeps them,
    /// and every edge is listed at the conversation's held version.
    #[tokio::test]
    async fn a_conversations_edges_follow_the_files_it_names() {
        let d = tempfile::tempdir().unwrap();
        let db = RawDb::open(&d.path().join("a.doltlite_db")).await.unwrap();
        let mut tx = db.pool().begin().await.unwrap();
        db.store_conversation(&mut tx, &conversation("c1", &["f1", "f2"]))
            .await
            .unwrap();
        owed::hold(&mut tx, "conversations", "c1", Some("v1"), &now())
            .await
            .unwrap();
        db.store_blob(&mut tx, "c1#f1", &"ab".repeat(32))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(
            db.attachments_listed().await.unwrap(),
            [
                Listed::new("c1#f1", Some("v1")),
                Listed::new("c1#f2", Some("v1"))
            ]
        );

        let mut tx = db.pool().begin().await.unwrap();
        db.store_conversation(&mut tx, &conversation("c1", &["f1", "f3"]))
            .await
            .unwrap();
        owed::hold(&mut tx, "conversations", "c1", Some("v2"), &now())
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(
            db.attachments_listed().await.unwrap(),
            [
                Listed::new("c1#f1", Some("v2")),
                Listed::new("c1#f3", Some("v2"))
            ],
            "the dropped file's edge went; the kept one is owed again at the new version"
        );
        assert!(db.blake3_of_file("f1").await.unwrap().is_some());
        db.close().await;
    }

    /// A conversation lists the images its messages load from other hosts,
    /// from every string in it; a refetch that no longer loads one drops
    /// its edge.
    #[tokio::test]
    async fn a_conversation_lists_the_remote_media_it_loads() {
        let d = tempfile::tempdir().unwrap();
        let db = RawDb::open(&d.path().join("r.doltlite_db")).await.unwrap();
        let listed = |db: &RawDb| {
            let pool = db.pool().clone();
            async move {
                test_sql!("SELECT owner_id || ' ' || name FROM claude_remote_media ORDER BY name")
                    .query_scalar::<String>()
                    .fetch_all(&pool)
                    .await
                    .unwrap()
            }
        };
        for (payload, want) in [
            (
                json!({"uuid": "c1", "chat_messages": [{"text": "![a](https://cdn.example/a.png)"}, {"content": [{"text": "<img src=\"https://cdn.example/b.png\">"}]}]}),
                vec![
                    "c1 https://cdn.example/a.png",
                    "c1 https://cdn.example/b.png",
                ],
            ),
            (
                json!({"uuid": "c1", "chat_messages": [{"text": "![a](https://cdn.example/a.png)"}]}),
                vec!["c1 https://cdn.example/a.png"],
            ),
        ] {
            let c = Conversation {
                payload: payload.to_string(),
                ..conversation("c1", &[])
            };
            let mut tx = db.pool().begin().await.unwrap();
            db.store_conversation(&mut tx, &c).await.unwrap();
            tx.commit().await.unwrap();
            assert_eq!(listed(&db).await, want);
        }
        db.close().await;
    }
}
