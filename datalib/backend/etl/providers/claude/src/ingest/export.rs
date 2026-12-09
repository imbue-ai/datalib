//! Ingest an unpacked Claude **bulk export** into this provider's raw
//! store — the `claude` source's `export` method.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use datalib_etl::bulk::bulk_upsert_first_seen_in_tx;
use datalib_etl::doltlite_raw::WirePayload;
use datalib_etl::run_problems::{self, RunProblems};
use serde::Serialize;
use serde_json::Value;
use sqlx::{Sqlite, Transaction};
use tracing::{info, instrument, warn};

use super::db::RawDb;
use super::schema_raw::{
    ConversationRow as ConversationRowSchema, ProjectDocRow, ProjectRow, UserRow,
};

#[derive(Debug, Clone)]
pub struct IngestOptions {
    /// The store this run writes into, opened and closed by the caller.
    /// A download never opens a store of its own: one writer per file
    /// (`datalib/backend/etl/README.md` § "One writer per file, by
    /// construction").
    pub db: RawDb,
    /// The unpacked export directory (`common.input_path`).
    pub input_path: PathBuf,
    /// Run timestamp, shared by every `<table>_bookkeeping.fetched_at_utc`
    /// stamp this ingest writes.
    pub now: String,
    /// Whether a row the export no longer names is deleted here too or
    /// kept.
    pub when_deleted_upstream: datalib_etl_claude_config::WhenDeletedUpstream,
    pub progress: datalib_etl::progress::Progress,
    pub control: datalib_etl::control::DownloadControl,
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct IngestSummary {
    pub users: usize,
    pub conversations: usize,
    pub projects: usize,
    pub project_docs: usize,
    /// Rows dropped because the export no longer mentions them.
    pub pruned: usize,
    /// Rows the export no longer mentions, kept because
    /// `when_deleted_upstream = "keep_local_copy"`.
    pub kept_deleted_upstream: usize,
    /// Conversations and projects the export holds with no `uuid`, so
    /// with nothing to store them under.
    pub without_uuid: usize,
}

#[instrument(skip_all, fields(export = %opts.input_path.display()))]
pub async fn ingest(opts: IngestOptions) -> Result<IngestSummary> {
    let (pool, stop) = (opts.db.pool().clone(), opts.control.stop.clone());
    let now = datalib_time::parse_strict(&opts.now).context("run-pinned now")?;
    run_problems::collecting(&pool, &stop, &now, |found| read_export(opts, found)).await
}

async fn read_export(opts: IngestOptions, found: RunProblems) -> Result<IngestSummary> {
    let db = opts.db.clone();

    let mut summary = IngestSummary::default();
    ingest_all(&db, &opts, &mut summary, &found).await?;
    Ok(summary)
}

/// The whole snapshot in one transaction: a half-written export is
/// never what render sees.
async fn ingest_all(
    db: &RawDb,
    opts: &IngestOptions,
    summary: &mut IngestSummary,
    found: &RunProblems,
) -> Result<()> {
    let dir = &opts.input_path;
    // Read every file before opening the transaction, so a malformed
    // one fails the run without having touched the store.
    let users = read_json_array(&dir.join("users.json"))?;
    let conversations = read_json_array(&dir.join("conversations.json"))?.ok_or_else(|| {
        anyhow::anyhow!(
            "no conversations.json under {} — point `common.input_path` at the \
             directory you unpacked the Claude export into",
            dir.display()
        )
    })?;
    let projects = read_project_files(dir)?;

    let now = found.now().clone();
    let mut tx = db.pool().begin().await.context("begin export ingest tx")?;

    if let Some(users) = users.as_ref() {
        summary.users = upsert_users(&mut tx, users, &now).await?;
        if names_its_entries(found, "users.json", users) {
            prune_to(&mut tx, opts, summary, "users", &ids_of(users, "uuid")).await?;
        }
    } else {
        // Not fatal: every export conversation already names its own
        // `account`, so the only thing a missing users.json costs is
        // the account row itself.
        warn!(
            event = "claude_export_no_users_json",
            dir = %dir.display(),
            "the export has no users.json; users will be synthesized"
        );
    }

    if let Some(projects) = projects.as_ref() {
        let (n_projects, n_docs) = upsert_projects(&mut tx, projects, &now).await?;
        summary.projects = n_projects;
        summary.project_docs = n_docs;
        if names_its_entries(found, "projects", projects) {
            let project_ids = ids_of(projects, "uuid");
            prune_to(&mut tx, opts, summary, "projects", &project_ids).await?;
            let doc_ids = project_doc_ids(projects);
            prune_to(&mut tx, opts, summary, "project_docs", &doc_ids).await?;
        }
    }

    summary.conversations = upsert_conversations(&mut tx, &conversations, &now).await?;
    summary.without_uuid = conversations.len() - summary.conversations
        + projects.as_ref().map_or(0, |p| p.len() - summary.projects);
    if names_its_entries(found, "conversations.json", &conversations) {
        let ids = ids_of(&conversations, "uuid");
        prune_to(&mut tx, opts, summary, "conversations", &ids).await?;
    }
    opts.progress.set_message(&format!(
        "{} conversations, {} projects, {} knowledge docs",
        summary.conversations, summary.projects, summary.project_docs,
    ));

    tx.commit().await.context("commit export ingest tx")?;
    if summary.without_uuid > 0 {
        found.phase(
            "export",
            format!(
                "{} conversations or projects in the export have no uuid; they were not stored",
                summary.without_uuid
            ),
        );
    }
    if summary.pruned > 0 {
        // Loud on purpose: this is the one path that removes stored
        // rows, and "the export got smaller" is worth seeing.
        info!(
            event = "claude_export_pruned",
            rows = summary.pruned,
            "dropped rows the export no longer contains",
        );
    }
    datalib_etl::prune::record_kept("claude export rows", summary.kept_deleted_upstream);
    Ok(())
}

/// An error when `path` is a symbolic link. An export holds none, and
/// following one could read any file on the machine as part of it.
pub(super) fn refuse_link(path: &Path) -> Result<()> {
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        bail!(
            "{} is a symbolic link, which an export does not hold; it was not followed",
            path.display()
        );
    }
    Ok(())
}

/// Read one top-level JSON array file. `Ok(None)` when the file is
/// absent; an error when it is present but unreadable or not an array
/// (a corrupt export should fail loudly, not ingest half of itself).
fn read_json_array(path: &Path) -> Result<Option<Vec<Value>>> {
    refuse_link(path)?;
    if !path.exists() {
        return Ok(None);
    }
    let txt = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let v: Value =
        serde_json::from_str(&txt).with_context(|| format!("parse {}", path.display()))?;
    match v {
        Value::Array(a) => Ok(Some(a)),
        _ => bail!("{} must hold a JSON array", path.display()),
    }
}

/// Read `projects/*.json`, one project per file, in sorted filename
/// order. `Ok(None)` when there is no `projects/` directory at all —
/// which is what keeps the prune from deleting a store's projects just
/// because this export didn't include any.
fn read_project_files(dir: &Path) -> Result<Option<Vec<Value>>> {
    let projects_dir = dir.join("projects");
    refuse_link(&projects_dir)?;
    if !projects_dir.is_dir() {
        return Ok(None);
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(&projects_dir)
        .with_context(|| format!("read {}", projects_dir.display()))?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("json"))
        .collect();
    files.sort();
    let mut out = Vec::with_capacity(files.len());
    for f in files {
        refuse_link(&f)?;
        let txt = std::fs::read_to_string(&f).with_context(|| format!("read {}", f.display()))?;
        let v: Value =
            serde_json::from_str(&txt).with_context(|| format!("parse {}", f.display()))?;
        out.push(v);
    }
    Ok(Some(out))
}

/// Whether `items`, one part of the export read whole, may prune its
/// table. Entries none of which has a uuid are not an export that emptied
/// the table but one in a shape this reader does not know, so they delete
/// nothing and are a problem; an empty list is a part that holds nothing.
fn names_its_entries(found: &RunProblems, part: &str, items: &[Value]) -> bool {
    if items.is_empty() || items.iter().any(|v| str_field(v, "uuid").is_some()) {
        return true;
    }
    found.phase(
        part,
        format!(
            "none of its {} entries has a uuid, a shape this reader does not know, \
             so nothing stored was deleted",
            items.len()
        ),
    );
    false
}

fn ids_of(items: &[Value], key: &str) -> HashSet<String> {
    items
        .iter()
        .filter_map(|v| v.get(key).and_then(Value::as_str))
        .map(String::from)
        .collect()
}

fn project_doc_ids(projects: &[Value]) -> HashSet<String> {
    let mut out = HashSet::new();
    for p in projects {
        for d in docs_of(p) {
            if let Some(id) = d.get("uuid").and_then(Value::as_str) {
                out.insert(id.to_string());
            }
        }
    }
    out
}

fn docs_of(project: &Value) -> &[Value] {
    project
        .get("docs")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn str_field(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(String::from)
}

async fn upsert_users(
    tx: &mut Transaction<'_, Sqlite>,
    users: &[Value],
    now: &datalib_time::IsoOffsetTimestamp,
) -> Result<usize> {
    let mut rows = Vec::with_capacity(users.len());
    for u in users {
        let Some(id) = str_field(u, "uuid") else {
            continue;
        };
        rows.push(UserRow {
            id_and_payload: WirePayload {
                id,
                payload: serde_json::to_string(u).context("serialize export user")?,
            },
            email: str_field(u, "email_address"),
            full_name: str_field(u, "full_name"),
        });
    }
    bulk_upsert_first_seen_in_tx(tx, &rows, now).await?;
    Ok(rows.len())
}

/// Store each conversation exactly as the export wrote it, with the org
/// columns left NULL — see the module header for why both halves of
/// that matter.
async fn upsert_conversations(
    tx: &mut Transaction<'_, Sqlite>,
    convs: &[Value],
    now: &datalib_time::IsoOffsetTimestamp,
) -> Result<usize> {
    let mut rows = Vec::with_capacity(convs.len());
    for c in convs {
        let Some(id) = str_field(c, "uuid") else {
            continue;
        };
        rows.push(ConversationRowSchema {
            id_and_payload: WirePayload {
                id,
                payload: serde_json::to_string(c).context("serialize export conversation")?,
            },
            org_uuid: None,
            org_name: None,
            name: str_field(c, "name"),
            updated_at: str_field(c, "updated_at"),
        });
    }
    bulk_upsert_first_seen_in_tx(tx, &rows, now).await?;
    for r in &rows {
        datalib_etl::remote_media::list_json::<super::schema_raw::ClaudeRemoteMediaRow>(
            tx,
            &r.id_and_payload.id,
            &[&r.id_and_payload.payload],
            true,
        )
        .await?;
    }
    // Held at the `updated_at` the export carries, so an API walk over
    // an export-seeded store fetches only what moved since.
    for r in &rows {
        datalib_etl_web::owed::set_held_version(
            tx,
            super::schema_raw::CONVERSATIONS,
            &r.id_and_payload.id,
            r.updated_at.as_deref(),
        )
        .await?;
    }
    Ok(rows.len())
}

/// Split each project into its metadata row and its knowledge-document
/// rows — the same two tables the API walk fills from its two separate
/// endpoints. The nested `docs` array is bookkeeping we exploded out,
/// so it comes off the stored project payload.
async fn upsert_projects(
    tx: &mut Transaction<'_, Sqlite>,
    projects: &[Value],
    now: &datalib_time::IsoOffsetTimestamp,
) -> Result<(usize, usize)> {
    let mut project_rows = Vec::with_capacity(projects.len());
    let mut doc_rows: Vec<ProjectDocRow> = Vec::new();
    for p in projects {
        let Some(project_uuid) = str_field(p, "uuid") else {
            continue;
        };
        for d in docs_of(p) {
            let Some(doc_uuid) = str_field(d, "uuid") else {
                continue;
            };
            doc_rows.push(ProjectDocRow {
                id_and_payload: WirePayload {
                    id: doc_uuid,
                    payload: serde_json::to_string(d).context("serialize project doc")?,
                },
                project_uuid: Some(project_uuid.clone()),
                file_name: str_field(d, "file_name"),
                created_at: str_field(d, "created_at"),
            });
        }

        // The export tree carries no org scope of its own; `_source` is
        // present when the file came out of our own API mirror.
        let source = p.get("_source");
        let org_uuid = source.and_then(|s| str_field(s, "org_uuid"));
        let org_name = source.and_then(|s| str_field(s, "org_name"));

        let mut stored = super::canonicalize_project_payload(p);
        if let Some(o) = stored.as_object_mut() {
            o.remove("docs");
        }
        project_rows.push(ProjectRow {
            id_and_payload: WirePayload {
                id: project_uuid,
                payload: serde_json::to_string(&stored).context("serialize export project")?,
            },
            org_uuid,
            org_name,
            name: str_field(p, "name"),
            updated_at: str_field(p, "updated_at"),
        });
    }
    bulk_upsert_first_seen_in_tx(tx, &project_rows, now).await?;
    bulk_upsert_first_seen_in_tx(tx, &doc_rows, now).await?;
    Ok((project_rows.len(), doc_rows.len()))
}

/// The rows of `table` whose id is not in `keep`: deleted with their
/// sidecars and problems, or kept as `when_deleted_upstream` says.
async fn prune_to(
    tx: &mut Transaction<'_, Sqlite>,
    opts: &IngestOptions,
    summary: &mut IngestSummary,
    table: &'static str,
    keep: &HashSet<String>,
) -> Result<()> {
    let unlisted = datalib_etl::prune::follow_deletions_in_tx(
        tx,
        opts.when_deleted_upstream,
        table,
        datalib_etl::prune::Scope::All,
        keep,
    )
    .await?;
    if table == super::schema_raw::CONVERSATIONS {
        super::db::delete_edges_of(tx, &unlisted.deleted).await?;
    }
    summary.pruned += unlisted.deleted.len();
    summary.kept_deleted_upstream += unlisted.kept.len();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::db::db_path_for;
    use super::*;
    use serde_json::json;
    use std::collections::HashMap;

    use datalib_sql::{test_sql, test_sql_id, Sql};
    async fn dump(pool: &sqlx::SqlitePool, table: &str) -> HashMap<String, Value> {
        let rows: Vec<(String, String)> = Sql::dynamic(
            test_sql_id!(),
            format!("SELECT id, json(payload) FROM {table}"),
        )
        .query_as()
        .fetch_all(pool)
        .await
        .unwrap();
        rows.into_iter()
            .map(|(id, p)| (id, serde_json::from_str(&p).unwrap()))
            .collect()
    }

    const NOW: &str = "2026-09-04T00:00:00-07:00";

    fn write(dir: &Path, rel: &str, v: &Value) {
        let p = dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, serde_json::to_string_pretty(v).unwrap()).unwrap();
    }

    /// One store per test, opened once and handed to every `ingest`
    /// call: the file takes one writer at a time.
    async fn open_raw(raw: &Path) -> RawDb {
        RawDb::open(&db_path_for(raw)).await.unwrap()
    }

    fn opts(db: &RawDb, export: &Path) -> IngestOptions {
        IngestOptions {
            db: db.clone(),
            input_path: export.to_path_buf(),
            now: NOW.to_string(),
            when_deleted_upstream: Default::default(),
            progress: Default::default(),
            control: Default::default(),
        }
    }

    fn conv(uuid: &str, name: &str) -> Value {
        json!({
            "uuid": uuid,
            "name": name,
            "updated_at": "2026-01-02T03:04:05Z",
            "account": {"uuid": "acct-1"},
            "chat_messages": [
                {"uuid": format!("{uuid}-m1"), "sender": "human", "text": "hi",
                 "content": [{"type": "text", "text": "hi", "flags": null}]}
            ],
        })
    }

    /// A link could hand over any file on the machine as a part of the
    /// export, so it fails the run before the store is touched.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_link_in_the_export_is_refused() {
        let ex = tempfile::tempdir().unwrap();
        let raw = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        write(outside.path(), "p.json", &json!({"uuid": "p1"}));
        write(outside.path(), "c.json", &json!([conv("c1", "First")]));
        let db = open_raw(raw.path()).await;
        let link = |target: &Path, at: &str| {
            std::os::unix::fs::symlink(target, ex.path().join(at)).unwrap();
        };
        let refused = |e: anyhow::Error| {
            assert!(format!("{e:#}").contains("symbolic link"), "{e:#}");
        };

        link(&outside.path().join("c.json"), "conversations.json");
        refused(ingest(opts(&db, ex.path())).await.unwrap_err());
        std::fs::remove_file(ex.path().join("conversations.json")).unwrap();

        write(
            ex.path(),
            "conversations.json",
            &json!([conv("c1", "First")]),
        );
        link(outside.path(), "projects");
        refused(ingest(opts(&db, ex.path())).await.unwrap_err());
        std::fs::remove_file(ex.path().join("projects")).unwrap();

        std::fs::create_dir(ex.path().join("projects")).unwrap();
        link(&outside.path().join("p.json"), "projects/p.json");
        refused(ingest(opts(&db, ex.path())).await.unwrap_err());
        assert!(db.load_conversations().await.unwrap().is_empty());
    }

    /// The whole point of the ingest: an export directory becomes rows
    /// in the same tables the API downloader writes.
    #[tokio::test]
    async fn ingests_users_conversations_and_projects() {
        let ex = tempfile::tempdir().unwrap();
        let raw = tempfile::tempdir().unwrap();
        write(
            ex.path(),
            "users.json",
            &json!([{"uuid": "acct-1", "email_address": "picard@enterprise", "full_name": "JLP"}]),
        );
        write(
            ex.path(),
            "conversations.json",
            &json!([conv("c1", "First"), conv("c2", "Second")]),
        );
        write(
            ex.path(),
            "projects/bridge.json",
            &json!({
                "uuid": "p1",
                "name": "Bridge Ops",
                "creator": {"uuid": "acct-1"},
                "docs": [{"uuid": "d1", "file_name": "notes.md", "content": "hello"}],
            }),
        );

        let db = open_raw(raw.path()).await;
        let s = ingest(opts(&db, ex.path())).await.unwrap();
        assert_eq!(
            (
                s.users,
                s.conversations,
                s.projects,
                s.project_docs,
                s.pruned
            ),
            (1, 2, 1, 1, 0)
        );

        assert_eq!(dump(db.pool(), "conversations").await.len(), 2);
        assert_eq!(
            db.first_user_uuid().await.unwrap().as_deref(),
            Some("acct-1")
        );

        // `docs` is exploded into its own table, exactly as the API
        // walk's two endpoints land it.
        let projects = dump(db.pool(), "projects").await;
        assert!(
            projects["p1"].get("docs").is_none(),
            "the nested docs array must not stay on the project payload"
        );
        assert_eq!(dump(db.pool(), "project_docs").await.len(), 1);

        // NULL org is what tells render the payload is already
        // export-shaped.
        let convs = db.load_conversations().await.unwrap();
        assert!(convs.iter().all(|c| c.org_uuid.is_none()));
        db.close().await;
    }

    /// Every run reads the whole export, so reading an unchanged one
    /// again, later, must change nothing but its own `sync_runs` row: a
    /// re-stamped sidecar is a bigger store, and a new version for render
    /// to read, on every sync.
    #[tokio::test]
    async fn reading_an_unchanged_export_again_commits_only_its_run() {
        let ex = tempfile::tempdir().unwrap();
        let raw = tempfile::tempdir().unwrap();
        write(
            ex.path(),
            "users.json",
            &json!([{"uuid": "acct-1", "email_address": "picard@enterprise", "full_name": "JLP"}]),
        );
        write(
            ex.path(),
            "conversations.json",
            &json!([conv("c1", "First"), conv("c2", "Second")]),
        );
        write(
            ex.path(),
            "projects/bridge.json",
            &json!({
                "uuid": "p1",
                "name": "Bridge Ops",
                "docs": [{"uuid": "d1", "file_name": "notes.md", "content": "hello"}],
            }),
        );
        let db = open_raw(raw.path()).await;
        let mut commits = Vec::new();
        for now in [NOW, "2026-09-04T00:05:00-07:00"] {
            ingest(IngestOptions {
                now: now.to_string(),
                ..opts(&db, ex.path())
            })
            .await
            .unwrap();
            commits.push(
                datalib_etl::doltlite_raw::commit_run(db.pool(), "test")
                    .await
                    .unwrap(),
            );
        }
        let (first, second) = (commits[0].clone().unwrap(), commits[1].clone().unwrap());
        let changed = datalib_etl::doltlite_raw::tables_changed(db.pool(), &first, &second)
            .await
            .unwrap();
        db.close().await;
        assert_eq!(
            changed,
            ["sync_runs"],
            "reading an unchanged export again changes nothing but its run's row"
        );
    }

    /// A bulk export is a complete snapshot, so an id it stops
    /// mentioning is a deletion. This is the signal reading the export
    /// tree in place could never produce.
    #[tokio::test]
    async fn a_shrinking_export_deletes_the_rows_it_dropped() {
        let ex = tempfile::tempdir().unwrap();
        let raw = tempfile::tempdir().unwrap();
        write(
            ex.path(),
            "conversations.json",
            &json!([conv("c1", "First"), conv("c2", "Second")]),
        );
        let db = open_raw(raw.path()).await;
        ingest(opts(&db, ex.path())).await.unwrap();

        write(
            ex.path(),
            "conversations.json",
            &json!([conv("c1", "First")]),
        );
        let s = ingest(opts(&db, ex.path())).await.unwrap();
        assert_eq!(s.pruned, 1, "c2 vanished from the export");

        let ids: Vec<String> = db
            .load_conversations()
            .await
            .unwrap()
            .into_iter()
            .map(|c| c.id)
            .collect();
        assert_eq!(ids, vec!["c1".to_string()]);

        // The always-paired lifecycle holds through a delete too: the
        // sidecar row goes with its object row.
        let orphans: i64 =
            test_sql!("SELECT COUNT(*) FROM conversations_bookkeeping WHERE id = 'c2'")
                .query_scalar()
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(orphans, 0, "bookkeeping sidecar outlived its row");
        db.close().await;
    }

    /// With `keep_local_copy`, what a newer export leaves out (deleted on
    /// claude.ai) stays: the conversation and the project alike.
    #[tokio::test]
    async fn keep_local_copy_keeps_what_a_shrinking_export_dropped() {
        let ex = tempfile::tempdir().unwrap();
        let raw = tempfile::tempdir().unwrap();
        let db = open_raw(raw.path()).await;
        let keeping = || IngestOptions {
            when_deleted_upstream: datalib_etl_claude_config::WhenDeletedUpstream::KeepLocalCopy,
            ..opts(&db, ex.path())
        };
        write(
            ex.path(),
            "conversations.json",
            &json!([conv("c1", "First"), conv("c2", "Second")]),
        );
        write(
            ex.path(),
            "projects/bridge.json",
            &json!({"uuid": "p1", "name": "Bridge Ops"}),
        );
        ingest(keeping()).await.unwrap();

        write(
            ex.path(),
            "conversations.json",
            &json!([conv("c1", "First")]),
        );
        write(
            ex.path(),
            "projects/bridge.json",
            &json!({"uuid": "p2", "name": "Engineering"}),
        );
        let s = ingest(keeping()).await.unwrap();
        assert_eq!((s.pruned, s.kept_deleted_upstream), (0, 2));
        let mut ids: Vec<String> = db
            .load_conversations()
            .await
            .unwrap()
            .into_iter()
            .map(|c| c.id)
            .collect();
        ids.sort();
        assert_eq!(ids, ["c1", "c2"]);
        assert_eq!(dump(db.pool(), "projects").await.len(), 2);
        db.close().await;
    }

    /// Pruning is per-table and gated on the file being there, so a
    /// half-unpacked export can't wipe what a complete one ingested.
    #[tokio::test]
    async fn a_missing_projects_dir_leaves_stored_projects_alone() {
        let ex = tempfile::tempdir().unwrap();
        let raw = tempfile::tempdir().unwrap();
        write(
            ex.path(),
            "conversations.json",
            &json!([conv("c1", "First")]),
        );
        write(
            ex.path(),
            "projects/bridge.json",
            &json!({"uuid": "p1", "name": "Bridge Ops"}),
        );
        let db = open_raw(raw.path()).await;
        ingest(opts(&db, ex.path())).await.unwrap();

        std::fs::remove_dir_all(ex.path().join("projects")).unwrap();
        let s = ingest(opts(&db, ex.path())).await.unwrap();
        assert_eq!(s.pruned, 0);
        assert_eq!(dump(db.pool(), "projects").await.len(), 1);
        db.close().await;
    }

    /// Pointing the source at the wrong directory says so, rather than
    /// quietly ingesting nothing.
    #[tokio::test]
    async fn a_directory_without_conversations_json_fails_loudly() {
        let ex = tempfile::tempdir().unwrap();
        let raw = tempfile::tempdir().unwrap();
        let db = open_raw(raw.path()).await;
        let err = ingest(opts(&db, ex.path()))
            .await
            .expect_err("no conversations.json");
        let err = format!("{err:#}");
        assert!(err.contains("conversations.json"), "{err}");
        assert!(err.contains("input_path"), "{err}");
        db.close().await;
    }

    /// A conversation the export holds with no uuid was a `warn!` and
    /// nothing on the Manage row.
    #[tokio::test]
    async fn records_without_a_uuid_are_a_phase_row() {
        let ex = tempfile::tempdir().unwrap();
        let raw = tempfile::tempdir().unwrap();
        let mut nameless = conv("c2", "Second");
        nameless.as_object_mut().unwrap().remove("uuid");
        write(
            ex.path(),
            "conversations.json",
            &json!([conv("c1", "First"), nameless]),
        );
        let db = open_raw(raw.path()).await;
        let s = ingest(opts(&db, ex.path())).await.unwrap();
        assert_eq!((s.conversations, s.without_uuid), (1, 1));
        let keys: Vec<String> = test_sql!("SELECT scope_key FROM problems")
            .query_scalar()
            .fetch_all(db.pool())
            .await
            .unwrap();
        assert_eq!(keys, ["phase:export"]);

        write(
            ex.path(),
            "conversations.json",
            &json!([conv("c1", "First")]),
        );
        ingest(opts(&db, ex.path())).await.unwrap();
        let left: i64 = test_sql!("SELECT COUNT(*) FROM problems")
            .query_scalar()
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(left, 0, "a clean export clears it");
        db.close().await;
    }

    /// A `conversations.json` none of whose entries has a uuid is not an
    /// export that deleted every conversation: it is one in a shape this
    /// reader does not know, and it pruned the whole table.
    #[tokio::test]
    async fn an_export_with_no_uuid_anywhere_deletes_nothing() {
        let ex = tempfile::tempdir().unwrap();
        let raw = tempfile::tempdir().unwrap();
        write(
            ex.path(),
            "conversations.json",
            &json!([conv("c1", "First"), conv("c2", "Second")]),
        );
        write(
            ex.path(),
            "projects/bridge.json",
            &json!({"uuid": "p1", "name": "Bridge Ops",
                    "docs": [{"uuid": "d1", "file_name": "notes.md"}]}),
        );
        let db = open_raw(raw.path()).await;
        ingest(opts(&db, ex.path())).await.unwrap();

        let unkeyed = |v: Value| {
            let mut v = v;
            v.as_object_mut().unwrap().remove("uuid");
            v
        };
        write(
            ex.path(),
            "conversations.json",
            &json!([unkeyed(conv("c1", "First")), unkeyed(conv("c3", "Third"))]),
        );
        write(
            ex.path(),
            "projects/bridge.json",
            &unkeyed(json!({"name": "Bridge Ops", "docs": []})),
        );
        let s = ingest(opts(&db, ex.path())).await.unwrap();
        assert_eq!(dump(db.pool(), "conversations").await.len(), 2);
        assert_eq!(dump(db.pool(), "projects").await.len(), 1);
        assert_eq!(dump(db.pool(), "project_docs").await.len(), 1);
        assert_eq!(s.pruned, 0);
        let keys: Vec<String> = test_sql!("SELECT scope_key FROM problems ORDER BY 1")
            .query_scalar()
            .fetch_all(db.pool())
            .await
            .unwrap();
        assert_eq!(
            keys,
            ["phase:conversations.json", "phase:export", "phase:projects"]
        );

        // A well-formed export that lists nothing does empty the table.
        write(ex.path(), "conversations.json", &json!([]));
        std::fs::remove_dir_all(ex.path().join("projects")).unwrap();
        ingest(opts(&db, ex.path())).await.unwrap();
        assert!(dump(db.pool(), "conversations").await.is_empty());
        db.close().await;
    }
}
